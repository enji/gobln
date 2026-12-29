//! End-to-end and type-check tests for the closed built-in `Signed` trait (`i32`, `i64`, `BigInt`),
//! removal of `std::math::abs_i64`, `MIN` overflow traps, negative bounds/impl/derive checks,
//! `math::abs(f64)` compatibility, and Native / CLI WASI / Wasmtime `.wasm` / `.cwasm` parity.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln_syntax::diagnostic::{
    E0203_UNDEFINED_SYMBOL, E0303_UNSATISFIED_TRAIT_BOUND, E0305_NON_DERIVABLE_TRAIT,
    E0306_BUILTIN_IMPL_TARGET,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "gobln_e2e_signed_trait_{tag}_{}_{id}",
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
fn signed_trait_rejects_unsigned_floats_i128_derive_impl_and_abs_i64() {
    // Removed `std::math::abs_i64` must fail with E0203_UNDEFINED_SYMBOL.
    for src in [
        "use std::math::abs_i64;\nfn main() { let _ = abs_i64(-5); }",
        "use std::math;\nfn main() { let _ = math::abs_i64(-5); }",
        "fn main() { let _ = std::math::abs_i64(-5); }",
    ] {
        let ast = gobln::parse_source("abs_i64.gob", src).expect("parse");
        let errs =
            gobln::check_program("abs_i64.gob", src, &ast).expect_err("abs_i64 must be rejected");
        assert!(
            errs.iter().any(|e| e.error_code == E0203_UNDEFINED_SYMBOL),
            "expected E0203 for `{src}`, got: {errs:?}"
        );
    }

    // `i128` is still not a Gobln primitive type (parse error E0101).
    let bad_i128 = "fn g[T: Signed](x: T) -> T { Signed::abs(x) }\nfn f(x: i128) -> i128 { g(x) }\nfn main() {}";
    let parsed_i128 = gobln::parse_source("bad_i128.gob", bad_i128);
    assert!(
        parsed_i128.is_err(),
        "i128 must still fail parsing, got: {parsed_i128:?}"
    );

    // Unsigned integers, floats, bool, and String must fail Signed bound with E0303.
    for src in [
        "fn g[T: Signed](x: T) -> T { Signed::abs(x) }\nfn main() { let _ = g(42u32); }",
        "fn g[T: Signed](x: T) -> T { Signed::abs(x) }\nfn main() { let _ = g(42u64); }",
        "fn g[T: Signed](x: T) -> T { Signed::abs(x) }\nfn main() { let _ = g(42usize); }",
        "fn g[T: Signed](x: T) -> T { Signed::abs(x) }\nfn main() { let _ = g(-3.5); }",
        "fn g[T: Signed](x: T) -> T { Signed::abs(x) }\nfn main() { let _ = g(-3.5f32); }",
        "fn main() { let _ = Signed::is_negative(true); }",
        "fn main() { let _ = Signed::signum(\"x\"); }",
    ] {
        let ast = gobln::parse_source("bad_signed.gob", src).expect("parse");
        let errs =
            gobln::check_program("bad_signed.gob", src, &ast).expect_err("type must fail Signed");
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
            "expected E0303 for `{src}`, got: {errs:?}"
        );
    }

    // derive(Signed) rejected with E0305.
    let bad_derive = "type Foo = (x: i64) derive(Signed);";
    let ast = gobln::parse_source("bad_derive.gob", bad_derive).expect("parse");
    let errs = gobln::check_program("bad_derive.gob", bad_derive, &ast)
        .expect_err("derive(Signed) must fail");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0305_NON_DERIVABLE_TRAIT),
        "expected E0305 for derive(Signed), got: {errs:?}"
    );

    // Manual impl Signed rejected with E0306.
    let bad_impl = r#"
type Foo = (x: i64);
impl Signed for Foo {
  fn abs(a: Foo) -> Foo { a }
}
"#;
    let ast = gobln::parse_source("bad_impl.gob", bad_impl).expect("parse");
    let errs =
        gobln::check_program("bad_impl.gob", bad_impl, &ast).expect_err("impl Signed must fail");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0306_BUILTIN_IMPL_TARGET),
        "expected E0306 for impl Signed, got: {errs:?}"
    );
}

#[test]
fn e2e_signed_trait_parity_native_wasi_wasmtime_cwasm() {
    let dir = TempDirGuard::new("parity");
    let src = r#"
use std::bigint;
use std::math;

fn describe[T: Signed + Show](x: T) -> String {
  let a = Signed::abs(x);
  let n = Signed::is_negative(x);
  let p = Signed::is_positive(x);
  let s = Signed::signum(x);
  "{a}|{n}|{p}|{s}"
}

fn main() with(Console) {
  let bneg = bigint::from_i64(-9223372036854775807 - 1);
  let bzero = bigint::from_i64(0);
  let bpos = bigint::from_i64(123456);
  let lit32: i32 = Signed::abs(-9);

  Console::println("i64_neg={describe(-42)}");
  Console::println("i64_zero={describe(0)}");
  Console::println("i64_pos={describe(42)}");
  Console::println("i32_neg={describe(-7i32)}");
  Console::println("i32_zero={describe(0i32)}");
  Console::println("i32_pos={describe(7i32)}");
  Console::println("lit={lit32}|{Signed::abs(-9) + 1i32}");
  Console::println("bi_min={describe(bneg)}");
  Console::println("bi_zero={describe(bzero)}");
  Console::println("bi_pos={describe(bpos)}");
  Console::println("compat={math::abs(-3.5)}|{Float::abs(-2.5)}|{Float::abs(-1.5f32)}");
}
"#;
    let gob = gob_binary();
    let src_path = dir.0.join("signed_trait.gob");
    let native_path = dir.0.join("signed_trait_native");
    let wasm_path = dir.0.join("signed_trait.wasm");
    let cwasm_path = dir.0.join("signed_trait.cwasm");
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

    assert!(
        expected.contains("i64_neg=42|true|false|-1\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("i64_zero=0|false|false|0\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("i64_pos=42|false|true|1\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("i32_neg=7|true|false|-1\n"),
        "got:\n{expected}"
    );
    assert!(expected.contains("lit=9|10\n"), "got:\n{expected}");
    assert!(
        expected.contains("bi_min=9223372036854775808|true|false|-1\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("bi_zero=0|false|false|0\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("bi_pos=123456|false|true|1\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("compat=3.5|2.5|1.5\n"),
        "got:\n{expected}"
    );
}
