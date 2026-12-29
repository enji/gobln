//! Dual-backend tests for `Heap[T]` (Option H2):
//! - Signed-i64-safe scalar `Ord` types (`i64`, `i32` with negatives, `u32` full range, `u8`, `u16`, `bool`, `char`).
//! - Core Wasm (`__gob_live_allocs == 0`) & Native LLVM (`gob_alloc_telemetry_enabled() == 1`, `delta == 0`).
//! - Compile-time `E0208_INVALID_OPERATION` rejection for `String`, `u64`, `f64`, `usize`, `fn(...)`, structs, and inferred `heap.new().push("hi")`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::lower_program;
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, optimize_llvm_ir};
use gobln_syntax::diagnostic::E0208_INVALID_OPERATION;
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
    let dir = std::env::temp_dir().join(format!("gobln_heap_rc_{tag}_{}_{id}", std::process::id()));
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

fn run_wasm_checked(src: &str) -> (i32, String, i32) {
    let owned = src.to_string();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let ast = parse_source("heap_rc.gob", &owned).expect("parse ok");
            let typed = check_program("heap_rc.gob", &owned, &ast).expect("typeck ok");
            let ir = lower_program(&typed);
            let wasm = emit_wasm(&ir);
            wasmparser::Validator::new()
                .validate_all(&wasm)
                .expect("valid wasm");

            let engine = Engine::default();
            let module = Module::new(&engine, &wasm).expect("load wasm");
            let mut linker = Linker::new(&engine);
            linker
                .func_wrap(
                    "wasi_snapshot_preview1",
                    "fd_write",
                    |mut caller: Caller<'_, Vec<u8>>,
                     fd: i32,
                     iovs: i32,
                     iovs_len: i32,
                     nwritten: i32|
                     -> i32 {
                        if fd != 1 && fd != 2 {
                            return 8;
                        }
                        let mem = caller.get_export("memory").unwrap().into_memory().unwrap();
                        let mut total = 0u32;
                        for i in 0..iovs_len {
                            let base = (iovs + i * 8) as usize;
                            let ptr = u32::from_le_bytes(
                                mem.data(&caller)[base..base + 4].try_into().unwrap(),
                            ) as usize;
                            let len = u32::from_le_bytes(
                                mem.data(&caller)[base + 4..base + 8].try_into().unwrap(),
                            ) as usize;
                            if fd == 1 {
                                let bytes = mem.data(&caller)[ptr..ptr + len].to_vec();
                                caller.data_mut().extend_from_slice(&bytes);
                            }
                            total += len as u32;
                        }
                        mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                            .copy_from_slice(&total.to_le_bytes());
                        0
                    },
                )
                .unwrap();
            linker
                .func_wrap(
                    "wasi_snapshot_preview1",
                    "proc_exit",
                    |_caller: Caller<'_, Vec<u8>>, code: i32| -> Result<(), wasmtime::Error> {
                        Err(wasmtime::Error::new(ProcExit(code)))
                    },
                )
                .unwrap();

            let mut store = Store::new(&engine, Vec::new());
            let instance = linker
                .instantiate(&mut store, &module)
                .expect("instantiate");
            let start = instance
                .get_typed_func::<(), ()>(&mut store, "_start")
                .unwrap();
            let live_fn = instance
                .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
                .unwrap();
            let code = match start.call(&mut store, ()) {
                Ok(()) => 0,
                Err(err) => err
                    .downcast_ref::<ProcExit>()
                    .map(|p| p.0)
                    .unwrap_or_else(|| panic!("trap: {err}")),
            };
            let live = live_fn.call(&mut store, ()).unwrap();
            let out = String::from_utf8(store.into_data()).unwrap();
            (code, out, live)
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn heap_scalar_ordering_cow_and_zero_leak_dual_backend() {
    let body = r#"
fn run_all() with(Console) {
  // i64 ordering + CoW + pop/peek
  let h0: Heap[i64] = heap::new();
  let h1 = h0.push(40).push(-5).push(12).push(0).push(7);
  let h_alias = h1.push(-100);
  let p1 = h1.peek().get_or(999);
  let p_alias = h_alias.peek().get_or(999);
  let (h2, m1) = h1.pop();
  let (h3, m2) = h2.pop();
  let (h4, m3) = h3.pop();
  let v1 = m1.get_or(999);
  let v2 = m2.get_or(999);
  let v3 = m3.get_or(999);

  // i32 negative ordering (verifies sext on Native LLVM, not zext)
  let hi32 = heap::new[i32]().push(5i32).push(-1i32).push(-100i32).push(0i32);
  let (hi32_2, i1) = hi32.pop();
  let (_, i2) = hi32_2.pop();

  // u32 full range (verifies zext on Wasm, not sext)
  let hu32 = heap::new[u32]().push(4294967295u32).push(10u32).push(0u32).push(42u32);
  let (hu32_2, u1) = hu32.pop();
  let (_, u2) = hu32_2.pop();

  // u8, u16, bool, char
  let hb = heap::new[bool]().push(true).push(false).peek().get_or(true);
  let hc = heap::new[char]().push('z').push('a').peek().get_or('?');
  let hu8 = heap::new[u8]().push(250u8).push(3u8).peek().get_or(0u8);
  let hu16 = heap::new[u16]().push(60000u16).push(7u16).peek().get_or(0u16);

  Console::println("{p1},{p_alias},{v1},{v2},{v3},{len(h4)}|{i1.get_or(0i32)},{i2.get_or(0i32)}|{u1.get_or(0u32)},{u2.get_or(0u32)}|{hb},{hc},{hu8},{hu16}");
}
"#;
    let expected = "-5,-100,-5,0,7,2|-100,-1|0,10|false,a,3,7\n";
    let wasm_src = format!(
        "use std::collections::heap::{{self, Heap}};\n{body}\nfn main() with(Console) {{ run_all(); }}\n"
    );
    let (wcode, wout, wlive) = run_wasm_checked(&wasm_src);
    assert_eq!(wcode, 0);
    assert_eq!(wout, expected);
    assert_eq!(wlive, 0, "wasm leaked {wlive} allocations");

    let ast = parse_source("heap_rc.gob", &wasm_src).unwrap();
    let typed = check_program("heap_rc.gob", &wasm_src, &ast).unwrap();
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 must pass");

    let native_src = format!(
        r#"use std::collections::heap::{{self, Heap}};
extern "C" {{
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
}}
{body}
fn main() with(Console, Ffi) {{
  assert(gob_alloc_telemetry_enabled() == 1i32);
  let before = gob_get_live_allocs();
  run_all();
  let after = gob_get_live_allocs();
  assert(after == before);
}}
"#
    );
    let bin = gob_binary();
    let dir = fresh_temp_dir("scalar");
    let file = dir.join("scalar.gob");
    fs::write(&file, native_src).unwrap();
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "native heap test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn heap_rejects_non_scalar_types_with_e0208() {
    let cases = [
        (
            "string_explicit",
            "use std::collections::heap;\nfn main() { let _h = heap::new[String](); }",
        ),
        (
            "string_inferred",
            "use std::collections::heap;\nfn main() { let _h = heap::new().push(\"hi\"); }",
        ),
        (
            "u64_explicit",
            "use std::collections::heap;\nfn main() { let _h = heap::new[u64](); }",
        ),
        (
            "f64_explicit",
            "use std::collections::heap;\nfn main() { let _h = heap::new[f64](); }",
        ),
        (
            "usize_explicit",
            "use std::collections::heap;\nfn main() { let _h = heap::new[usize](); }",
        ),
        (
            "fn_explicit",
            "use std::collections::heap;\nfn main() { let _h = heap::new[fn(i64) -> i64](); }",
        ),
        (
            "vec_explicit",
            "use std::collections::heap;\nfn main() { let _h = heap::new[Vec[i64]](); }",
        ),
    ];
    for (name, src) in cases {
        let ast = parse_source("neg_heap.gob", src).expect("parse ok");
        let errs = check_program("neg_heap.gob", src, &ast)
            .expect_err(&format!("case `{name}` must fail"));
        assert!(
            errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION),
            "case `{name}` expected {E0208_INVALID_OPERATION}, got {errs:?}"
        );
    }
}
