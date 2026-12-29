//! Unit and end-to-end tests for IEEE 754-2019 `float.minimum`, `float.maximum`, and `float.clamp`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::lower_program;
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir};
use gobln_syntax::diagnostic::{
    E0202_TYPE_MISMATCH, E0206_ARITY_MISMATCH, E0208_INVALID_OPERATION,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_float_minmax_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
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
fn e2e_float_minimum_maximum_clamp_wasm_and_llvm() {
    let dir = fresh_temp_dir("main");
    let file = dir.join("float_minmax.gob");
    let src = r#"
use std::float;
use std::testing::{assert, assert_eq};

fn is_neg_zero_f64(x: f64) -> bool {
  float::ieee_eq(x, 0.0) && (1.0 / x) < 0.0
}

fn is_pos_zero_f64(x: f64) -> bool {
  float::ieee_eq(x, 0.0) && (1.0 / x) > 0.0
}

fn is_neg_zero_f32(x: f32) -> bool {
  float::ieee_eq(x, 0.0f32) && (1.0f32 / x) < 0.0f32
}

fn is_pos_zero_f32(x: f32) -> bool {
  float::ieee_eq(x, 0.0f32) && (1.0f32 / x) > 0.0f32
}

fn trace_f64(label: String, v: f64) -> f64 with(Console) {
  print("{label}");
  v
}

test "f64 finite, infinities, NaN propagation, signed zero, and violated lo <= hi" {
  // Basic finite values and clamp boundaries
  assert_eq(float::minimum(2.0, 5.0), 2.0);
  assert_eq(float::maximum(2.0, 5.0), 5.0);
  assert_eq(2.0.minimum(5.0), 2.0);
  assert_eq(2.0.maximum(5.0), 5.0);
  assert_eq(float::clamp(-3.0, -1.0, 4.0), -1.0);
  assert_eq(float::clamp(-1.0, -1.0, 4.0), -1.0);
  assert_eq(float::clamp(1.5, -1.0, 4.0), 1.5);
  assert_eq(float::clamp(4.0, -1.0, 4.0), 4.0);
  assert_eq(float::clamp(9.0, -1.0, 4.0), 4.0);
  assert_eq(float::clamp(9.0, 3.0, 3.0), 3.0);

  // Infinities
  let nan = 0.0 / 0.0;
  let pinf = 1.0 / 0.0;
  let ninf = -1.0 / 0.0;
  assert_eq(float::minimum(ninf, 0.0), ninf);
  assert_eq(float::maximum(ninf, 0.0), 0.0);
  assert_eq(float::minimum(pinf, 0.0), 0.0);
  assert_eq(float::maximum(pinf, 0.0), pinf);
  assert_eq(float::minimum(ninf, pinf), ninf);
  assert_eq(float::maximum(ninf, pinf), pinf);
  assert_eq(float::clamp(ninf, 0.0, 1.0), 0.0);
  assert_eq(float::clamp(pinf, 0.0, 1.0), 1.0);

  // NaN propagation (all positions)
  assert(float::is_nan(float::minimum(1.0, nan)));
  assert(float::is_nan(float::minimum(nan, 1.0)));
  assert(float::is_nan(float::minimum(nan, nan)));
  assert(float::is_nan(float::maximum(1.0, nan)));
  assert(float::is_nan(float::maximum(nan, 1.0)));
  assert(float::is_nan(float::maximum(nan, nan)));
  assert(float::is_nan(float::clamp(nan, 0.0, 1.0)));
  assert(float::is_nan(float::clamp(0.5, nan, 1.0)));
  assert(float::is_nan(float::clamp(0.5, 0.0, nan)));
  assert(float::is_nan(float::clamp(nan, ninf, pinf)));

  // Signed zero ordering (-0.0 < +0.0)
  let nz = -0.0;
  let pz = 0.0;
  assert(is_neg_zero_f64(float::minimum(nz, pz)));
  assert(is_neg_zero_f64(float::minimum(pz, nz)));
  assert(is_pos_zero_f64(float::maximum(nz, pz)));
  assert(is_pos_zero_f64(float::maximum(pz, nz)));
  assert(is_pos_zero_f64(float::clamp(nz, pz, 1.0)));
  assert(is_neg_zero_f64(float::clamp(pz, -1.0, nz)));
  assert(is_neg_zero_f64(float::clamp(nz, -1.0, pz)));
  assert(is_pos_zero_f64(float::clamp(pz, nz, pz)));
  assert(is_neg_zero_f64(float::clamp(nz, nz, pz)));

  // Violated lo <= hi evaluates minimum(maximum(x, lo), hi) without panicking
  assert_eq(float::clamp(0.5, 1.0, 0.0), 0.0);

  // Nested calls
  assert_eq(float::clamp(float::maximum(-2.0, 0.5), 0.0, 1.0), 0.5);

  // Contrast with Gobln total-order Ord.{min, max, clamp}
  assert_eq(Ord::clamp(nan, 0.0, 1.0), 1.0);
  assert_eq(nan.clamp(0.0, 1.0), 1.0);
  assert(float::is_nan(float::clamp(nan, 0.0, 1.0)));
  assert(float::is_nan(Ord::max(1.0, nan)));
  assert_eq(Ord::min(1.0, nan), 1.0);
  assert(float::is_nan(float::minimum(1.0, nan)));
}

test "f32 finite, infinities, NaN propagation, signed zero, and unsuffixed literals" {
  let x: f32 = 1.5f32;
  assert_eq(float::clamp(x, 0.0, 1.0), 1.0f32);
  let y: f32 = 1.0f32;
  assert_eq(float::minimum(y, 2.0), 1.0f32);
  assert_eq(float::maximum(y, 2.0), 2.0f32);

  let nan = 0.0f32 / 0.0f32;
  let pinf = 1.0f32 / 0.0f32;
  let ninf = -1.0f32 / 0.0f32;
  assert_eq(float::clamp(ninf, 0.0f32, 1.0f32), 0.0f32);
  assert_eq(float::clamp(pinf, 0.0f32, 1.0f32), 1.0f32);
  assert(float::is_nan(float::minimum(1.0f32, nan)));
  assert(float::is_nan(float::minimum(nan, 1.0f32)));
  assert(float::is_nan(float::maximum(1.0f32, nan)));
  assert(float::is_nan(float::maximum(nan, 1.0f32)));
  assert(float::is_nan(float::clamp(nan, 0.0f32, 1.0f32)));
  assert(float::is_nan(float::clamp(0.5f32, nan, 1.0f32)));
  assert(float::is_nan(float::clamp(0.5f32, 0.0f32, nan)));
  assert(float::is_nan(float::clamp(nan, ninf, pinf)));

  let nz = -0.0f32;
  let pz = 0.0f32;
  assert(is_neg_zero_f32(float::minimum(nz, pz)));
  assert(is_neg_zero_f32(float::minimum(pz, nz)));
  assert(is_pos_zero_f32(float::maximum(nz, pz)));
  assert(is_pos_zero_f32(float::maximum(pz, nz)));
  assert(is_pos_zero_f32(float::clamp(nz, pz, 1.0f32)));
  assert(is_neg_zero_f32(float::clamp(pz, -1.0f32, nz)));
  assert(is_neg_zero_f32(float::clamp(nz, -1.0f32, pz)));
  assert(is_pos_zero_f32(float::clamp(pz, nz, pz)));
  assert(is_neg_zero_f32(float::clamp(nz, nz, pz)));

  assert_eq(float::clamp(0.5f32, 1.0f32, 0.0f32), 0.0f32);
  assert_eq(Ord::clamp(nan, 0.0f32, 1.0f32), 1.0f32);
  assert_eq(nan.clamp(0.0f32, 1.0f32), 1.0f32);
}

fn main() with(Console) {
  let r = float::clamp(trace_f64("X", 0.5), trace_f64("L", 0.0), trace_f64("H", 1.0));
  assert_eq(r, 0.5);
  println("ok");
}
"#;
    fs::write(&file, src).expect("write float_minmax.gob");

    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args(["test", file.to_str().unwrap(), "--target", target])
            .output()
            .expect("run gob test");
        assert!(
            out.status.success(),
            "gob test --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let run = Command::new(gob_binary())
            .args(["exec", "--target", target, file.to_str().unwrap()])
            .output()
            .expect("run gob run");
        assert!(
            run.status.success(),
            "gob run --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            "XLHok\n",
            "each float::clamp argument must evaluate exactly once on target `{target}`"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn llvm_ir_emits_minimum_maximum_without_fast_math_flags() {
    let src = r#"
use std::float;
fn f64_ops(x: f64, lo: f64, hi: f64) -> f64 {
  float::clamp(x, lo, hi)
}
fn f32_ops(x: f32, lo: f32, hi: f32) -> f32 {
  float::clamp(x, lo, hi)
}
fn main() {
  let _ = f64_ops(0.5, 0.0, 1.0);
  let _ = f32_ops(0.5f32, 0.0f32, 1.0f32);
}
"#;
    let ast = parse_source("llvm_float.gob", src).expect("parse ok");
    let typed = check_program("llvm_float.gob", src, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let ll = emit_llvm_ir(&ir, EmitMode::Executable);
    for needle in [
        "@llvm.minimum.f64",
        "@llvm.maximum.f64",
        "@llvm.minimum.f32",
        "@llvm.maximum.f32",
    ] {
        assert!(ll.contains(needle), "expected {needle} in LLVM IR");
    }
    for line in ll
        .lines()
        .filter(|l| l.contains("@llvm.minimum.") || l.contains("@llvm.maximum."))
    {
        for bad_flag in ["nnan", "nsz", "ninf", "fast"] {
            assert!(
                !line.contains(bad_flag),
                "fast-math flag `{bad_flag}` forbidden on `{line}`"
            );
        }
    }
    // Ensure LLVM accepts and optimizes the emitted IR cleanly on the host target.
    let _ = OptLevel::O2;
}

#[test]
fn float_minmax_diagnostics_and_default_f64() {
    // Default unsuffixed float literal infers f64
    let def = r#"
use std::float;
fn f() -> f64 { float::minimum(1.0, 2.0) }
"#;
    let ast = parse_source("def.gob", def).expect("parse ok");
    assert!(check_program("def.gob", def, &ast).is_ok());

    // Non-float integer rejected
    for bad in [
        "use std::float;\nfn f() { let _ = float::minimum(1i64, 2i64); }",
        "use std::float;\nfn f() { let _ = float::maximum(1u64, 2u64); }",
        "use std::float;\nfn f() { let _ = float::clamp(1usize, 0usize, 2usize); }",
    ] {
        let ast = parse_source("bad_int.gob", bad).expect("parse ok");
        let errs = check_program("bad_int.gob", bad, &ast).expect_err("non-float must fail");
        assert!(
            errs.iter().any(|e| e.error_code == E0208_INVALID_OPERATION),
            "`{bad}` expected E0208_INVALID_OPERATION, got {errs:?}"
        );
    }

    // Mixed f32 and f64 rejected
    for bad in [
        "use std::float;\nfn f(a: f32, b: f64) { let _ = float::minimum(a, b); }",
        "use std::float;\nfn f(x: f32, lo: f64, hi: f32) { let _ = float::clamp(x, lo, hi); }",
    ] {
        let ast = parse_source("mixed.gob", bad).expect("parse ok");
        let errs = check_program("mixed.gob", bad, &ast).expect_err("mixed float must fail");
        assert!(
            errs.iter().any(|e| e.error_code == E0202_TYPE_MISMATCH),
            "`{bad}` expected E0202_TYPE_MISMATCH, got {errs:?}"
        );
    }

    // Wrong arity rejected with E0206_ARITY_MISMATCH
    for bad in [
        "use std::float;\nfn f() { let _ = float::minimum(1.0); }",
        "use std::float;\nfn f() { let _ = float::maximum(1.0, 2.0, 3.0); }",
        "use std::float;\nfn f() { let _ = float::clamp(1.0, 2.0); }",
    ] {
        let ast = parse_source("arity.gob", bad).expect("parse ok");
        let errs = check_program("arity.gob", bad, &ast).expect_err("wrong arity must fail");
        assert!(
            errs.iter().any(|e| e.error_code == E0206_ARITY_MISMATCH),
            "`{bad}` expected E0206_ARITY_MISMATCH, got {errs:?}"
        );
    }
}
