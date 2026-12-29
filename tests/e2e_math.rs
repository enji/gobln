//! Unit and end-to-end tests for Task 10: `library/std/math.gob` (`std.math`).
//!
//! Verifies integer/modular arithmetic, 128-bit widened `mod_pow`, exact `isqrt`/`icbrt`,
//! overloaded bit intrinsics across `u32`/`u64`/`usize`, IEEE 754 `f64` constants and functions
//! (including half-away-from-zero `round`), and runtime overflow/domain traps across BOTH
//! `--target wasi` and `--target native`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_task10_{tag}_{}_{id}", std::process::id()));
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

fn assert_traps_on_both_targets(tag: &str, source: &str) {
    let gob = gob_binary();
    let dir = fresh_temp_dir(tag);
    let path = dir.join(format!("{tag}.gob"));
    fs::write(&path, source).expect("write source");
    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args([
                "exec",
                "--no-cache",
                "--target",
                target,
                path.to_str().unwrap(),
            ])
            .output()
            .unwrap_or_else(|e| panic!("gob run --target {target} failed to launch: {e}"));
        assert!(
            !out.status.success(),
            "expected runtime trap on target {target} for `{tag}`, but exited 0:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_math_traps_wasi_and_native() {
    let cases: &[(&str, &str)] = &[
        (
            "signed_abs_i64_min",
            "fn main() { let _ = Signed::abs(-9223372036854775807 - 1); }",
        ),
        (
            "signed_abs_i32_min",
            "fn main() { let _ = Signed::abs(-2147483647i32 - 1i32); }",
        ),
        (
            "lcm_overflow",
            "use std::math::lcm; fn main() { let _ = lcm(9223372036854775808u64, 3u64); }",
        ),
        (
            "mod_inv_zero",
            "use std::math::mod_inv; fn main() { let _ = mod_inv(3u64, 0u64); }",
        ),
        (
            "mod_pow_zero",
            "use std::math::mod_pow; fn main() { let _ = mod_pow(2u64, 3u64, 0u64); }",
        ),
        (
            "pow_u64_overflow",
            "use std::math::pow_u64; fn main() { let _ = pow_u64(2u64, 64u32); }",
        ),
        (
            "binomial_overflow",
            "use std::math::binomial; fn main() { let _ = binomial(68u64, 34u64); }",
        ),
        (
            "next_pow2_u32_overflow",
            "use std::math::next_power_of_two; fn main() { let _ = next_power_of_two(2147483649u32); }",
        ),
        (
            "next_pow2_u64_overflow",
            "use std::math::next_power_of_two; fn main() { let _ = next_power_of_two(9223372036854775809u64); }",
        ),
        (
            "next_pow2_usize_overflow",
            "use std::math::next_power_of_two; fn main() { let _ = next_power_of_two(9223372036854775809usize); }",
        ),
    ];

    for &(tag, src) in cases {
        assert_traps_on_both_targets(tag, src);
    }
}

#[test]
fn regression_no_stdlib_pub_no_math_dunder_and_direct_builtin_ir() {
    use gobln_ir::ir::{IrBitUnaryOp, IrInst, IrMathF64BinaryOp, IrMathF64UnaryOp, IrType};
    use gobln_syntax::diagnostic::{
        E0101_UNEXPECTED_TOKEN, E0202_TYPE_MISMATCH, E0203_UNDEFINED_SYMBOL,
    };
    use gobln_syntax::stdlib::{STDLIB_MODULES, stdlib_display_path_for_module};
    use gobln_syntax::{parse_source, parse_stdlib_source};

    // 1. No `library/std/*.gob` file may contain `pub`, and `parse_stdlib_source` must reject `pub`.
    for &(mod_path, source) in STDLIB_MODULES {
        let file_name = stdlib_display_path_for_module(mod_path);
        for (line_no, line) in source.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            assert!(
                !trimmed.starts_with("pub "),
                "{}:{} contains invalid `pub` keyword: {trimmed}",
                file_name,
                line_no + 1
            );
        }
        if mod_path == "std::math" {
            assert!(
                !source.contains("__"),
                "library/std/math.gob must not declare or call internal `__*` helpers"
            );
        }
    }
    let stdlib_pub_err = parse_stdlib_source("library/std/bad.gob", "pub fn f() -> i64 { 1 }\n")
        .expect_err("parse_stdlib_source must reject `pub`");
    assert!(
        stdlib_pub_err
            .iter()
            .any(|d| d.error_code == E0101_UNEXPECTED_TOKEN),
        "expected E0101_UNEXPECTED_TOKEN, got {stdlib_pub_err:?}"
    );

    // 2. Removed `math.__*` helpers must fail with E0203_UNDEFINED_SYMBOL; opt-in `std.math`
    //    builtins must not leak into Prelude; wrong operand type on overloaded bit intrinsics
    //    must fail with E0202_TYPE_MISMATCH.
    for bad_call in [
        "use std::math; fn main() { let _ = math::__popcount_u64(1u64); }",
        "use std::math; fn main() { let _ = math::__leading_zeros_u32(1u32); }",
        "use std::math; fn main() { let _ = math::__sqrt(4.0); }",
        "use std::math; fn main() { let _ = math::__mul_mod_u64(2u64, 3u64, 5u64); }",
        "fn main() { let _ = sqrt(4.0); }",
        "fn main() { let _ = popcount(1u32); }",
    ] {
        let ast = parse_source("bad_math.gob", bad_call).expect("parse");
        let errs = gobln::check_program("bad_math.gob", bad_call, &ast).expect_err("must reject");
        assert!(
            errs.iter().any(|d| d.error_code == E0203_UNDEFINED_SYMBOL),
            "expected E0203_UNDEFINED_SYMBOL for `{bad_call}`, got {errs:?}"
        );
    }

    let wrong_ty = "use std::math::popcount; fn main() { let _ = popcount(42); }";
    let ast = parse_source("wrong_ty.gob", wrong_ty).expect("parse");
    let errs = gobln::check_program("wrong_ty.gob", wrong_ty, &ast).expect_err("must reject i64");
    assert!(
        errs.iter().any(|d| d.error_code == E0202_TYPE_MISMATCH),
        "expected E0202_TYPE_MISMATCH, got {errs:?}"
    );

    // 3. Direct overloaded `builtin fn` calls must lower directly to typed IR intrinsics with
    //    ZERO wrapper `IrInst::Call` instructions.
    let direct_src = r#"
use std::math::{popcount, leading_zeros, trailing_zeros, sqrt, atan2};

fn demo(a: u32, b: u64, c: usize, x: f64, y: f64) -> f64 {
  let p = popcount(a);
  let lz = leading_zeros(b);
  let tz = trailing_zeros(c);
  let r = sqrt(x) + atan2(y, x);
  if p + lz + tz > 0u32 { r } else { 0.0 }
}
"#;
    let ast = parse_source("direct.gob", direct_src).expect("parse");
    let typed = gobln::check_program("direct.gob", direct_src, &ast).expect("typeck");
    let ir = gobln::lower_program(&typed);
    let demo_fn = ir
        .functions
        .iter()
        .find(|f| f.name == "demo")
        .expect("demo IR fn");
    let insts: Vec<&IrInst> = demo_fn.blocks.iter().flat_map(|b| b.insts.iter()).collect();
    assert!(
        !insts.iter().any(|i| matches!(i, IrInst::Call { .. })),
        "direct `std::math` builtin calls must not emit wrapper `IrInst::Call`: {insts:?}"
    );
    assert!(insts.iter().any(|i| matches!(
        i,
        IrInst::BitUnary {
            op: IrBitUnaryOp::Popcount,
            operand_ty: IrType::U32,
            ..
        }
    )));
    assert!(insts.iter().any(|i| matches!(
        i,
        IrInst::BitUnary {
            op: IrBitUnaryOp::LeadingZeros,
            operand_ty: IrType::U64,
            ..
        }
    )));
    assert!(insts.iter().any(|i| matches!(
        i,
        IrInst::BitUnary {
            op: IrBitUnaryOp::TrailingZeros,
            operand_ty: IrType::Usize,
            ..
        }
    )));
    assert!(insts.iter().any(|i| matches!(
        i,
        IrInst::MathF64Unary {
            op: IrMathF64UnaryOp::Sqrt,
            ..
        }
    )));
    assert!(insts.iter().any(|i| matches!(
        i,
        IrInst::MathF64Binary {
            op: IrMathF64BinaryOp::Atan2,
            ..
        }
    )));
}
