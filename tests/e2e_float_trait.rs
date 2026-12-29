//! End-to-end and type-check tests for the minimal closed built-in `Float` trait (`f32`/`f64`),
//! IEEE 754 edge values, negative bounds/impl/derive checks, and `math::abs` compat.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln_syntax::diagnostic::{
    E0303_UNSATISFIED_TRAIT_BOUND, E0305_NON_DERIVABLE_TRAIT, E0306_BUILTIN_IMPL_TARGET,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "gobln_e2e_float_trait_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gobln-runtime");
        assert!(rt_status.success(), "cargo build -p gobln-runtime failed");

        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");

        manifest_dir.join("target/debug/gob")
    })
}

#[test]
fn float_trait_rejects_ints_derive_and_manual_impl() {
    // i64 passed to [T: Float]
    let bad_i64 = "fn g[T: Float](x: T) -> T { Float::abs(x) }\nfn main() { let _ = g(42); }";
    let ast = gobln::parse_source("bad_i64.gob", bad_i64).expect("parse");
    let errs =
        gobln::check_program("bad_i64.gob", bad_i64, &ast).expect_err("i64 must fail Float bound");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303 for i64, got: {errs:?}"
    );

    // i128 is not a Float / not a valid Gobln type (rejected by parser as unknown primitive)
    let bad_i128 =
        "fn g[T: Float](x: T) -> T { Float::abs(x) }\nfn f(x: i128) -> i128 { g(x) }\nfn main() {}";
    let parsed_i128 = gobln::parse_source("bad_i128.gob", bad_i128);
    assert!(
        parsed_i128.is_err(),
        "i128 must be rejected (not a valid Gobln float/primitive type), got: {parsed_i128:?}"
    );

    // Direct Float::sqrt on i64 and integer literal
    for src in [
        "fn main() { let _ = Float::sqrt(9i64); }",
        "fn main() { let _ = Float::is_nan(0); }",
    ] {
        let ast = gobln::parse_source("bad_direct.gob", src).expect("parse");
        let errs =
            gobln::check_program("bad_direct.gob", src, &ast).expect_err("int must fail Float::*");
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
            "expected E0303 for {src}, got: {errs:?}"
        );
    }

    // derive(Float) rejected
    let bad_derive = "type Foo = (x: f64) derive(Float);";
    let ast = gobln::parse_source("bad_derive.gob", bad_derive).expect("parse");
    let errs = gobln::check_program("bad_derive.gob", bad_derive, &ast)
        .expect_err("derive(Float) must fail");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0305_NON_DERIVABLE_TRAIT),
        "expected E0305 for derive(Float), got: {errs:?}"
    );

    // manual impl Float rejected
    let bad_impl = r#"
type Foo = (x: f64);
impl Float for Foo {
  fn abs(a: Foo) -> Foo { a }
}
"#;
    let ast = gobln::parse_source("bad_impl.gob", bad_impl).expect("parse");
    let errs =
        gobln::check_program("bad_impl.gob", bad_impl, &ast).expect_err("impl Float must fail");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0306_BUILTIN_IMPL_TARGET),
        "expected E0306 for impl Float, got: {errs:?}"
    );
}

#[test]
fn e2e_float_trait_parity_native_wasi_wasmtime_cwasm() {
    let dir = TempDirGuard::new("parity");
    let src = r#"
use std::math;

fn classify[T: Float + Show](x: T) -> String {
  let a = Float::abs(x);
  let n = Float::is_nan(x);
  let inf = Float::is_infinite(x);
  let fin = Float::is_finite(x);
  "{a}|{n}|{inf}|{fin}"
}

fn ops_f32(x: f32) -> String {
  "{Float::abs(x)}|{Float::floor(x)}|{Float::ceil(x)}|{Float::round(x)}|{Float::trunc(x)}|{Float::sqrt(Float::abs(x))}"
}

fn ops_f64(x: f64) -> String {
  "{Float::abs(x)}|{Float::floor(x)}|{Float::ceil(x)}|{Float::round(x)}|{Float::trunc(x)}|{Float::sqrt(Float::abs(x))}"
}

fn main() with(Console) {
  let nz64 = bitcast[f64](0x8000_0000_0000_0000u64);
  let nz32 = bitcast[f32](0x8000_0000u32);
  let nan64 = 0.0 / 0.0;
  let pinf64 = 1.0 / 0.0;
  let ninf64 = -1.0 / 0.0;
  let nan32 = 0.0f32 / 0.0f32;
  let pinf32 = 1.0f32 / 0.0f32;
  let ninf32 = -1.0f32 / 0.0f32;

  Console::println("f64_ops={ops_f64(-2.5)}");
  Console::println("f32_ops={ops_f32(-2.5f32)}");
  Console::println("nz64_bits={bitcast[u64](Float::abs(nz64))}");
  Console::println("nz32_bits={bitcast[u32](Float::abs(nz32))}");
  Console::println("c64_nz={classify(nz64)}");
  Console::println("c64_pz={classify(0.0)}");
  Console::println("c64_nan={classify(nan64)}");
  Console::println("c64_pinf={classify(pinf64)}");
  Console::println("c64_ninf={classify(ninf64)}");
  Console::println("c32_nz={classify(nz32)}");
  Console::println("c32_nan={classify(nan32)}");
  Console::println("c32_pinf={classify(pinf32)}");
  Console::println("c32_ninf={classify(ninf32)}");
  Console::println("compat={math::abs(-3.5)}|{Signed::abs(0)}|{Signed::abs(7)}|{Signed::abs(-7)}");
}
"#;
    let gob = gob_binary();
    let src_path = dir.0.join("float_trait.gob");
    let native_path = dir.0.join("float_trait_native");
    let wasm_path = dir.0.join("float_trait.wasm");
    let cwasm_path = dir.0.join("float_trait.cwasm");
    fs::write(&src_path, src).expect("write src");

    let build_nat = Command::new(gob)
        .args([
            "build",
            "--target",
            "native",
            "-o",
            native_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("build native");
    assert!(
        build_nat.status.success(),
        "native build failed:\n{}",
        String::from_utf8_lossy(&build_nat.stderr)
    );
    let build_wasm = Command::new(gob)
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            wasm_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("build wasi");
    assert!(
        build_wasm.status.success(),
        "wasi build failed:\n{}",
        String::from_utf8_lossy(&build_wasm.stderr)
    );

    let nat_out = Command::new(&native_path).output().expect("run native");
    assert!(
        nat_out.status.success(),
        "native run failed: {}",
        String::from_utf8_lossy(&nat_out.stderr)
    );
    let expected = String::from_utf8(nat_out.stdout).expect("utf8 stdout");

    let wasi_out = Command::new(gob)
        .args([
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob run wasi");
    assert!(
        wasi_out.status.success(),
        "gob run wasi failed: {}",
        String::from_utf8_lossy(&wasi_out.stderr)
    );
    assert_eq!(
        String::from_utf8(wasi_out.stdout).unwrap(),
        expected,
        "gob run wasi mismatch"
    );

    let engine = wasmtime::Engine::default();
    let wasm_mod = wasmtime::Module::new(&engine, fs::read(&wasm_path).expect("read wasm"))
        .expect("compile wasm");
    let serialized = wasm_mod.serialize().expect("serialize cwasm");
    fs::write(&cwasm_path, serialized).expect("write cwasm");
    let cwasm_mod = unsafe { wasmtime::Module::deserialize_file(&engine, &cwasm_path) }
        .expect("deserialize cwasm");

    for (label, module) in [("wasm", &wasm_mod), ("cwasm", &cwasm_mod)] {
        let stdout_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let stdout_w = std::sync::Arc::clone(&stdout_buf);
        let mut linker = wasmtime::Linker::new(&engine);
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "proc_exit",
                |_c: wasmtime::Caller<'_, ()>, _code: i32| -> Result<(), wasmtime::Error> {
                    Ok(())
                },
            )
            .expect("proc_exit");
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_write",
                move |mut caller: wasmtime::Caller<'_, ()>,
                      fd: i32,
                      iovs: i32,
                      iovs_len: i32,
                      nwritten: i32|
                      -> i32 {
                    let mem = caller
                        .get_export("memory")
                        .and_then(|e| e.into_memory())
                        .unwrap();
                    let data = mem.data(&caller);
                    let mut total = 0usize;
                    for i in 0..(iovs_len as usize) {
                        let base = iovs as usize + i * 8;
                        let ptr =
                            u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
                        let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap())
                            as usize;
                        if fd == 1 {
                            stdout_w
                                .lock()
                                .unwrap()
                                .extend_from_slice(&data[ptr..ptr + len]);
                        }
                        total += len;
                    }
                    mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                        .copy_from_slice(&(total as u32).to_le_bytes());
                    0
                },
            )
            .expect("fd_write");

        let mut store = wasmtime::Store::new(&engine, ());
        let inst = linker.instantiate(&mut store, module).expect("instantiate");
        let start = inst
            .get_typed_func::<(), ()>(&mut store, "_start")
            .expect("_start");
        let live = inst
            .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
            .expect("__gob_live_allocs");
        start.call(&mut store, ()).expect("run _start");
        let got = String::from_utf8(stdout_buf.lock().unwrap().clone()).expect("utf8 stdout");
        assert_eq!(got, expected, "{label} stdout mismatch");
        assert_eq!(
            live.call(&mut store, ()).unwrap(),
            0,
            "{label} leaked allocations"
        );
    }

    assert!(expected.contains("nz64_bits=0\n"), "got:\n{expected}");
    assert!(expected.contains("nz32_bits=0\n"), "got:\n{expected}");
    assert!(
        expected.contains("c64_nan=NaN|true|false|false\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("c64_pinf=inf|false|true|false\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("c64_ninf=inf|false|true|false\n"),
        "got:\n{expected}"
    );
    assert!(expected.contains("compat=3.5|0|7|7\n"), "got:\n{expected}");
}
