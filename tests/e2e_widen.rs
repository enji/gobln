//! Core Wasm & Native LLVM tests for target-independent lossless `widen[T]` conversions,
//! Phase 1 `const_fold` parity, and category-specific `E0209_INVALID_CONVERSION` hints.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{IrInst, IrModule, OptOptions, lower_program, lower_program_raw, optimize_pre_rc};
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, optimize_llvm_ir};
use gobln_syntax::diagnostic::E0209_INVALID_CONVERSION;
use gobln_wasm::emit_wasm;
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug)]
struct ProcExit(i32);

impl std::fmt::Display for ProcExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_widen_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gobln-runtime");
        assert!(rt_status.success());
        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gob");
        assert!(cli_status.success());
        manifest_dir.join("target/debug/gob")
    })
}

fn compile_ir(src: &str) -> IrModule {
    let ast = parse_source("test.gob", src).expect("parse ok");
    let typed =
        check_program("test.gob", src, &ast).unwrap_or_else(|e| panic!("typeck failed: {e:?}"));
    lower_program(&typed)
}

fn run_wasm_checked(src: &str) -> (i32, String, i32) {
    let ir = compile_ir(src);
    let wasm_bytes = emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("emitted .wasm must pass wasmparser validation");

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("wasmtime load");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, Vec<u8>>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, Vec<u8>>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let mut total = 0u32;
                for i in 0..iovs_len {
                    let base = (iovs + i * 8) as usize;
                    let mut buf = [0u8; 8];
                    mem.read(&caller, base, &mut buf).unwrap();
                    let ptr = u32::from_le_bytes(buf[0..4].try_into().unwrap()) as usize;
                    let len = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
                    let mut data = vec![0u8; len];
                    mem.read(&caller, ptr, &mut data).unwrap();
                    caller.data_mut().extend_from_slice(&data);
                    total += len as u32;
                }
                mem.write(&mut caller, nwritten as usize, &total.to_le_bytes())
                    .unwrap();
                0
            },
        )
        .expect("fd_write");

    let mut store = Store::new(&engine, Vec::new());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let live_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(c)) => *c,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };
    let live = live_fn.call(&mut store, ()).expect("live_allocs");
    let stdout = String::from_utf8(store.into_data()).expect("utf8 stdout");
    (code, stdout, live)
}

#[test]
fn widen_all_lossless_pairs_wasm_and_llvm_parity() {
    let src = r#"
use std::testing::assert;

fn check_runtime(a8: u8, a16: u16, a32: u32, s32: i32, uz: usize, f: f32, negz: f32) {
  // Unsigned -> wider unsigned (zext: 255u8 MUST NOT sign-extend!)
  assert(widen[u16](a8) == 255u16);
  assert(widen[u32](a8) == 255u32);
  assert(widen[u64](a8) == 255u64);
  assert(widen[u32](a16) == 65535u32);
  assert(widen[u64](a16) == 65535u64);
  assert(widen[u64](a32) == 4294967295u64);

  // Byte subtraction digit idiom (doc/ai/idioms.md block #3)
  let digit: u8 = b'9' - b'0';
  assert(widen[u64](digit) == 9u64);

  // Signed -> wider signed (sext)
  assert(widen[i64](s32) == -2147483648i64);
  assert(widen[i64](-1i32) == -1i64);

  // Unsigned -> strictly wider signed (zext: 255u8 -> 255, NOT -1!)
  assert(widen[i32](a8) == 255i32);
  assert(widen[i64](a8) == 255i64);
  assert(widen[i32](a16) == 65535i32);
  assert(widen[i64](a16) == 65535i64);
  assert(widen[i64](a32) == 4294967295i64);

  // Target-independent `usize` widenings
  assert(widen[usize](a8) == 255usize);
  assert(widen[usize](a16) == 65535usize);
  assert(widen[usize](a32) == 4294967295usize);
  assert(widen[u64](uz) == 4294967295u64);

  // Exact integer -> IEEE 754 float (u32::MAX must be positive, NOT -1.0!)
  assert(widen[f32](a8) == 255.0f32);
  assert(widen[f32](a16) == 65535.0f32);
  assert(widen[f64](a8) == 255.0);
  assert(widen[f64](a16) == 65535.0);
  assert(widen[f64](a32) == 4294967295.0);
  assert(widen[f64](s32) == -2147483648.0);
  assert(widen[f64](f) == 2.5);

  // f32 -> f64 preserves -0.0 sign bit and NaN
  let negz64 = widen[f64](negz);
  assert(bitcast[u64](negz64) == 0x8000_0000_0000_0000u64);
}

fn check_const_folded() {
  assert(widen[u64](255u8) == 255u64);
  assert(widen[i64](255u8) == 255i64);
  assert(widen[i64](-1i32) == -1i64);
  assert(widen[u64](4294967295u32) == 4294967295u64);
  assert(widen[f64](4294967295u32) == 4294967295.0);
  assert(widen[f32](65535u16) == 65535.0f32);
  assert(widen[u64](12345usize) == 12345u64);
  assert(widen[usize](255u8) == 255usize);
  assert(widen[f64](1.5f32) == 1.5);
}

fn main() with(Console) {
  let negz = bitcast[f32](0x8000_0000u32);
  check_runtime(255u8, 65535u16, 4294967295u32, -2147483648i32, 4294967295usize, 2.5f32, negz);
  check_const_folded();
  Console::println("widen_ok");
}
"#;
    let (code, wout, live) = run_wasm_checked(src);
    assert_eq!(code, 0, "wasm failed:\n{wout}");
    assert_eq!(wout, "widen_ok\n");
    assert_eq!(live, 0, "wasm leaked {live} allocations");

    let ir = compile_ir(src);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 verifier must pass");

    let bin = gob_binary();
    let dir = fresh_temp_dir("parity");
    let file = dir.join("widen.gob");
    fs::write(&file, src).expect("write");
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .expect("run native");
    assert!(
        out.status.success(),
        "native failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "widen_ok\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn widen_const_fold_eliminates_widen_inst_in_ir() {
    let src = r#"
fn folded() -> u64 {
  widen[u64](255u8) + widen[u64](4294967295u32) + widen[u64](10usize)
}
fn main() { let _ = folded(); }
"#;
    let ast = parse_source("cf.gob", src).expect("parse");
    let typed = check_program("cf.gob", src, &ast).expect("typeck");
    let mut ir = lower_program_raw(&typed);
    optimize_pre_rc(&mut ir, &OptOptions::default());
    let f = ir
        .functions
        .iter()
        .find(|f| f.name == "folded")
        .expect("folded");
    let widen_count: usize = f
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::Widen { .. }))
        .count();
    assert_eq!(
        widen_count, 0,
        "Phase 1 const_fold must fold constant widen ops"
    );
}

#[test]
fn widen_negative_diagnostics_and_category_hints() {
    let cases = [
        // Platform-width `usize` rejections (MUST NOT claim plain narrowing or stale wasm32 32-bit lowering!)
        (
            "usize_to_i64",
            "fn f(x: usize) -> i64 { widen[i64](x) }",
            "platform-width",
        ),
        (
            "usize_to_u32",
            "fn f(x: usize) -> u32 { widen[u32](x) }",
            "platform-width",
        ),
        (
            "u64_to_usize",
            "fn f(x: u64) -> usize { widen[usize](x) }",
            "platform-width",
        ),
        (
            "i64_to_usize",
            "fn f(x: i64) -> usize { widen[usize](x) }",
            "platform-width",
        ),
        (
            "i32_to_usize",
            "fn f(x: i32) -> usize { widen[usize](x) }",
            "platform-width",
        ),
        (
            "usize_to_f64",
            "fn f(x: usize) -> f64 { widen[f64](x) }",
            "platform-width",
        ),
        // Lossy int <-> float rejections
        (
            "i64_to_f64",
            "fn f(x: i64) -> f64 { widen[f64](x) }",
            "significand precision",
        ),
        (
            "u64_to_f64",
            "fn f(x: u64) -> f64 { widen[f64](x) }",
            "significand precision",
        ),
        (
            "i32_to_f32",
            "fn f(x: i32) -> f32 { widen[f32](x) }",
            "significand precision",
        ),
        (
            "u32_to_f32",
            "fn f(x: u32) -> f32 { widen[f32](x) }",
            "significand precision",
        ),
        (
            "f64_to_i64",
            "fn f(x: f64) -> i64 { widen[i64](x) }",
            "narrow[i64]",
        ),
        (
            "f64_to_i32",
            "fn f(x: f64) -> i32 { widen[i32](x) }",
            "narrow[i32]",
        ),
        (
            "f32_to_i32",
            "fn f(x: f32) -> i32 { widen[i32](x) }",
            "narrow[i32]",
        ),
        (
            "f64_to_u64",
            "fn f(x: f64) -> u64 { widen[u64](x) }",
            "fractional precision",
        ),
        (
            "f32_to_i64",
            "fn f(x: f32) -> i64 { widen[i64](x) }",
            "fractional precision",
        ),
        // Signedness flips
        (
            "i32_to_u64",
            "fn f(x: i32) -> u64 { widen[u64](x) }",
            "Negative",
        ),
        (
            "i64_to_u64",
            "fn f(x: i64) -> u64 { widen[u64](x) }",
            "bitcast[u64]",
        ),
        (
            "u64_to_i64",
            "fn f(x: u64) -> i64 { widen[i64](x) }",
            "bitcast[i64]",
        ),
        (
            "u32_to_i32",
            "fn f(x: u32) -> i32 { widen[i32](x) }",
            "bitcast[i32]",
        ),
        // Narrowing
        (
            "i64_to_i32",
            "fn f(x: i64) -> i32 { widen[i32](x) }",
            "narrow[i32]",
        ),
        (
            "f64_to_f32",
            "fn f(x: f64) -> f32 { widen[f32](x) }",
            "narrow[f32]",
        ),
        (
            "u32_to_u16",
            "fn f(x: u32) -> u16 { widen[u16](x) }",
            "narrow[u16]",
        ),
        // Identity
        (
            "identity_i64",
            "fn f(x: i64) -> i64 { widen[i64](x) }",
            "remove `widen[i64]`",
        ),
    ];

    for (name, src, hint_substr) in cases {
        let ast = parse_source("neg.gob", src).expect("parse ok");
        let errs =
            check_program("neg.gob", src, &ast).expect_err(&format!("case `{name}` must fail"));
        let d = errs
            .iter()
            .find(|d| d.error_code == E0209_INVALID_CONVERSION)
            .unwrap_or_else(|| {
                panic!("case `{name}` expected E0209_INVALID_CONVERSION, got {errs:?}")
            });
        assert!(
            d.hint.as_deref().is_some_and(|h| h.contains(hint_substr)),
            "case `{name}` expected hint containing `{hint_substr}`, got {:?}",
            d.hint
        );
        if matches!(name, "f64_to_u64" | "f32_to_i64") {
            assert!(
                d.hint.as_deref().is_some_and(|h| !h.contains("narrow[")),
                "unsupported float->int case `{name}` must NOT suggest narrow[...], got {:?}",
                d.hint
            );
        }
        if name.starts_with("usize_") || name.ends_with("_usize") {
            assert!(
                d.hint
                    .as_deref()
                    .is_some_and(|h| !h.contains("32-bit on `wasm32`")),
                "usize case `{name}` must NOT contain stale 32-bit wasm32 claim, got {:?}",
                d.hint
            );
        }
        if name == "usize_to_i64" {
            assert!(
                d.hint.as_deref().is_some_and(|h| h.contains("64-bit")),
                "usize_to_i64 hint must mention 64-bit target width, got {:?}",
                d.hint
            );
        }
    }
}
