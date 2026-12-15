//! Unit and end-to-end tests for Task 10: `stdlib/math.gob` (`std.math`).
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

fn run_both_targets(tag: &str, source: &str, expected_stdout: &str) {
  let gob = gob_binary();
  let dir = fresh_temp_dir(tag);
  let path = dir.join(format!("{tag}.gob"));
  fs::write(&path, source).expect("write source");
  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["run", "--no-cache", "--target", target, path.to_str().unwrap()])
      .output()
      .unwrap_or_else(|e| panic!("gob run --target {target} failed to launch: {e}"));
    assert!(
      out.status.success(),
      "gob run --target {target} failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&out.stdout),
      expected_stdout,
      "stdout mismatch on target {target}"
    );
  }
  let _ = fs::remove_dir_all(&dir);
}

fn assert_traps_on_both_targets(tag: &str, source: &str) {
  let gob = gob_binary();
  let dir = fresh_temp_dir(tag);
  let path = dir.join(format!("{tag}.gob"));
  fs::write(&path, source).expect("write source");
  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["run", "--no-cache", "--target", target, path.to_str().unwrap()])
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
fn e2e_math_integer_and_modular_wasi_and_native() {
  let src = r#"
use std.testing.{assert, assert_eq};
use std.math.{
  abs_i64, gcd, lcm, extended_gcd, mod_inv, mod_pow, pow_u64, isqrt, icbrt, binomial, factorial
};

fn main() with(Console) {
  // abs_i64
  assert_eq(abs_i64(0), 0);
  assert_eq(abs_i64(42), 42);
  assert_eq(abs_i64(-42), 42);
  assert_eq(abs_i64(9223372036854775807), 9223372036854775807);
  assert_eq(abs_i64(-9223372036854775807), 9223372036854775807);

  // gcd & lcm
  assert_eq(gcd(0u64, 0u64), 0u64);
  assert_eq(gcd(42u64, 0u64), 42u64);
  assert_eq(gcd(0u64, 42u64), 42u64);
  assert_eq(gcd(48u64, 18u64), 6u64);
  assert_eq(gcd(17u64, 31u64), 1u64);
  assert_eq(lcm(0u64, 0u64), 0u64);
  assert_eq(lcm(0u64, 9u64), 0u64);
  assert_eq(lcm(9u64, 0u64), 0u64);
  assert_eq(lcm(12u64, 18u64), 36u64);
  assert_eq(lcm(21u64, 6u64), 42u64);

  // extended_gcd: verify g >= 0 and a * x + b * y == g
  let (g0, x0, y0) = extended_gcd(0, 0);
  assert_eq(g0, 0);
  assert_eq(0 * x0 + 0 * y0, g0);

  let (g1, x1, y1) = extended_gcd(240, 46);
  assert_eq(g1, 2);
  assert_eq(240 * x1 + 46 * y1, g1);

  let (g2, x2, y2) = extended_gcd(-30, 12);
  assert_eq(g2, 6);
  assert_eq((-30) * x2 + 12 * y2, g2);

  let (g3, x3, y3) = extended_gcd(30, -12);
  assert_eq(g3, 6);
  assert_eq(30 * x3 + (-12) * y3, g3);

  let (g4, x4, y4) = extended_gcd(-30, -12);
  assert_eq(g4, 6);
  assert_eq((-30) * x4 + (-12) * y4, g4);

  // mod_inv (small, non-coprime, m == 1, and huge 64-bit prime)
  assert_eq(mod_inv(3u64, 11u64), Some(4u64));
  assert_eq(mod_inv(6u64, 9u64), None);
  assert_eq(mod_inv(0u64, 5u64), None);
  assert_eq(mod_inv(42u64, 1u64), Some(0u64));
  let big_p = 18446744073709551557u64; // largest prime < 2^64
  let big_a = 1234567890123456789u64;
  let inv_opt = mod_inv(big_a, big_p);
  match inv_opt {
    Some(inv) -> {
      // Verify a * inv ≡ 1 (mod big_p) via Fermat: inv == mod_pow(big_a, big_p - 2, big_p)
      assert_eq(inv, mod_pow(big_a, big_p - 2u64, big_p));
    },
    None -> {
      assert(false);
    },
  };

  // mod_pow (including u64::MAX-scale inputs requiring u128 intermediates)
  assert_eq(mod_pow(2u64, 10u64, 1000u64), 24u64);
  assert_eq(mod_pow(0u64, 0u64, 1u64), 0u64);
  assert_eq(mod_pow(5u64, 0u64, 1u64), 0u64);
  assert_eq(mod_pow(5u64, 0u64, 7u64), 1u64);
  assert_eq(mod_pow(0u64, 0u64, 7u64), 1u64);
  assert_eq(mod_pow(big_p - 1u64, 2u64, big_p), 1u64);
  assert_eq(mod_pow(big_p - 2u64, big_p - 1u64, big_p), 1u64);
  assert_eq(mod_pow(18446744073709551614u64, 3u64, 18446744073709551615u64), 18446744073709551614u64);

  // pow_u64
  assert_eq(pow_u64(0u64, 0u32), 1u64);
  assert_eq(pow_u64(3u64, 5u32), 243u64);
  assert_eq(pow_u64(2u64, 63u32), 9223372036854775808u64);
  assert_eq(pow_u64(1u64, 1000000u32), 1u64);

  // isqrt (exact across full u64 range including > 2^53)
  assert_eq(isqrt(0u64), 0u64);
  assert_eq(isqrt(1u64), 1u64);
  assert_eq(isqrt(3u64), 1u64);
  assert_eq(isqrt(4u64), 2u64);
  assert_eq(isqrt(15u64), 3u64);
  assert_eq(isqrt(16u64), 4u64);
  let r_big = 3037000499u64; // r_big^2 > 2^62 > 2^53
  let sq_big = r_big * r_big;
  assert_eq(isqrt(sq_big - 1u64), r_big - 1u64);
  assert_eq(isqrt(sq_big), r_big);
  assert_eq(isqrt(sq_big + 1u64), r_big);
  let r_max = 4294967295u64; // 2^32 - 1
  let sq_max = r_max * r_max;
  assert_eq(isqrt(sq_max - 1u64), r_max - 1u64);
  assert_eq(isqrt(sq_max), r_max);
  assert_eq(isqrt(18446744073709551615u64), r_max);

  // icbrt (exact across full u64 range including > 2^53)
  assert_eq(icbrt(0u64), 0u64);
  assert_eq(icbrt(1u64), 1u64);
  assert_eq(icbrt(7u64), 1u64);
  assert_eq(icbrt(8u64), 2u64);
  assert_eq(icbrt(26u64), 2u64);
  assert_eq(icbrt(27u64), 3u64);
  let c_max = 2642245u64;
  let cube_max = c_max * c_max * c_max;
  assert_eq(icbrt(cube_max - 1u64), c_max - 1u64);
  assert_eq(icbrt(cube_max), c_max);
  assert_eq(icbrt(18446744073709551615u64), c_max);

  // binomial
  assert_eq(binomial(10u64, 0u64), 1u64);
  assert_eq(binomial(10u64, 10u64), 1u64);
  assert_eq(binomial(10u64, 11u64), 0u64);
  assert_eq(binomial(10u64, 3u64), 120u64);
  assert_eq(binomial(66u64, 33u64), 7219428434016265740u64);
  assert_eq(binomial(67u64, 33u64), 14226520737620288370u64);

  // factorial
  assert_eq(factorial(0u64), 1u64);
  assert_eq(factorial(1u64), 1u64);
  assert_eq(factorial(5u64), 120u64);
  assert_eq(factorial(20u64), 2432902008176640000u64);

  Console.println("int_math_ok");
}
"#;
  run_both_targets("int_math", src, "int_math_ok\n");
}

#[test]
fn e2e_math_bit_intrinsics_wasi_and_native() {
  let src = r#"
use std.testing.assert_eq;
use std.math.{popcount, leading_zeros, trailing_zeros, next_power_of_two};

fn main() with(Console) {
  // u32 overloads (unqualified, qualified Math.*, and pipeline)
  assert_eq(popcount(0u32), 0u32);
  assert_eq(popcount(0b101101u32), 4u32);
  assert_eq(Math.popcount(4294967295u32), 32u32);
  assert_eq(0b111000u32 |> popcount(), 3u32);

  assert_eq(leading_zeros(0u32), 32u32);
  assert_eq(leading_zeros(1u32), 31u32);
  assert_eq(Math.leading_zeros(2147483648u32), 0u32);
  assert_eq(16u32 |> Math.leading_zeros(), 27u32);

  assert_eq(trailing_zeros(0u32), 32u32);
  assert_eq(trailing_zeros(1u32), 0u32);
  assert_eq(trailing_zeros(16u32), 4u32);
  assert_eq(2147483648u32 |> trailing_zeros(), 31u32);

  assert_eq(next_power_of_two(0u32), 1u32);
  assert_eq(next_power_of_two(1u32), 1u32);
  assert_eq(next_power_of_two(2u32), 2u32);
  assert_eq(next_power_of_two(3u32), 4u32);
  assert_eq(next_power_of_two(5u32), 8u32);
  assert_eq(next_power_of_two(2147483648u32), 2147483648u32);

  // u64 overloads
  assert_eq(popcount(0u64), 0u32);
  assert_eq(popcount(0b10110101u64), 5u32);
  assert_eq(popcount(18446744073709551615u64), 64u32);

  assert_eq(leading_zeros(0u64), 64u32);
  assert_eq(leading_zeros(1u64), 63u32);
  assert_eq(leading_zeros(9223372036854775808u64), 0u32);

  assert_eq(trailing_zeros(0u64), 64u32);
  assert_eq(trailing_zeros(1u64), 0u32);
  assert_eq(trailing_zeros(9223372036854775808u64), 63u32);

  assert_eq(next_power_of_two(0u64), 1u64);
  assert_eq(next_power_of_two(1u64), 1u64);
  assert_eq(next_power_of_two(9u64), 16u64);
  assert_eq(next_power_of_two(9223372036854775808u64), 9223372036854775808u64);

  // usize overloads
  assert_eq(popcount(0usize), 0u32);
  assert_eq(popcount(0xFFusize), 8u32);
  assert_eq(popcount(18446744073709551615usize), 64u32);

  assert_eq(leading_zeros(0usize), 64u32);
  assert_eq(leading_zeros(1usize), 63u32);
  assert_eq(leading_zeros(9223372036854775808usize), 0u32);

  assert_eq(trailing_zeros(0usize), 64u32);
  assert_eq(trailing_zeros(32usize), 5u32);
  assert_eq(trailing_zeros(9223372036854775808usize), 63u32);

  assert_eq(next_power_of_two(0usize), 1usize);
  assert_eq(next_power_of_two(1usize), 1usize);
  assert_eq(next_power_of_two(17usize), 32usize);
  assert_eq(next_power_of_two(9223372036854775808usize), 9223372036854775808usize);

  Console.println("bit_intrinsics_ok");
}
"#;
  run_both_targets("bit_intrinsics", src, "bit_intrinsics_ok\n");
}

#[test]
fn e2e_math_f64_wasi_and_native() {
  let src = r#"
use std.testing.{assert, assert_eq};
use std.math.{
  PI, TAU, E, sqrt, cbrt, hypot, lerp, to_radians, to_degrees,
  floor, ceil, round, abs, ln, log2, log10, exp, sin, cos, tan, atan2
};

fn approx(a: f64, b: f64, eps: f64) -> bool {
  abs(a - b) <= eps
}

fn main() with(Console) {
  // Constants (bare and qualified Math.*)
  assert(approx(PI, 3.141592653589793, 1.0e-15));
  assert(approx(TAU, 2.0 * PI, 1.0e-15));
  assert(approx(E, 2.718281828459045, 1.0e-15));
  assert_eq(Math.PI, PI);
  assert_eq(Math.TAU, TAU);
  assert_eq(Math.E, E);

  // sqrt, cbrt, hypot, lerp, angle conversion
  assert_eq(sqrt(9.0), 3.0);
  assert(approx(sqrt(2.0), 1.4142135623730951, 1.0e-14));
  assert(approx(cbrt(27.0), 3.0, 1.0e-14));
  assert(approx(cbrt(-27.0), -3.0, 1.0e-14));
  assert_eq(cbrt(0.0), 0.0);
  assert(approx(cbrt(1.0e300), 1.0e100, 1.0e86));
  assert(approx(cbrt(1.0e-300), 1.0e-100, 1.0e-114));

  assert_eq(hypot(3.0, 4.0), 5.0);
  assert_eq(hypot(0.0, 0.0), 0.0);
  assert(approx(hypot(3.0e200, 4.0e200), 5.0e200, 1.0e186));

  assert_eq(lerp(10.0, 20.0, 0.0), 10.0);
  assert_eq(lerp(10.0, 20.0, 1.0), 20.0);
  assert_eq(lerp(10.0, 20.0, 0.25), 12.5);
  assert(approx(to_radians(180.0), PI, 1.0e-14));
  assert(approx(to_degrees(PI), 180.0, 1.0e-14));

  // floor, ceil, round (strictly half-away-from-zero), abs
  assert_eq(floor(2.7), 2.0);
  assert_eq(floor(-2.1), -3.0);
  assert_eq(ceil(2.1), 3.0);
  assert_eq(ceil(-2.7), -2.0);
  assert_eq(round(2.5), 3.0);
  assert_eq(round(-2.5), -3.0);
  assert_eq(round(0.5), 1.0);
  assert_eq(round(-0.5), -1.0);
  assert_eq(round(0.49999999999999994), 0.0);
  assert_eq(round(1.5), 2.0);
  assert_eq(abs(-3.5), 3.5);
  assert_eq(abs(3.5), 3.5);

  // exp, ln, log2, log10
  assert_eq(exp(0.0), 1.0);
  assert(approx(exp(1.0), E, 1.0e-14));
  assert(approx(exp(-1.0), 1.0 / E, 1.0e-14));
  assert(approx(exp(10.0), 22026.465794806718, 1.0e-9));
  assert(exp(-740.0) > 0.0);

  assert_eq(ln(1.0), 0.0);
  assert(approx(ln(E), 1.0, 1.0e-14));
  assert(approx(ln(exp(7.25)), 7.25, 1.0e-13));
  assert_eq(log2(1.0), 0.0);
  assert_eq(log2(8.0), 3.0);
  assert_eq(log2(1024.0), 10.0);
  assert_eq(log2(0.25), -2.0);
  assert(approx(log10(1.0), 0.0, 1.0e-15));
  assert(approx(log10(10.0), 1.0, 1.0e-14));
  assert(approx(log10(1000.0), 3.0, 1.0e-14));
  assert(approx(log10(0.01), -2.0, 1.0e-14));

  // sin, cos, tan, atan2
  assert(approx(sin(0.0), 0.0, 1.0e-15));
  assert(approx(sin(PI / 2.0), 1.0, 1.0e-14));
  assert(approx(sin(PI), 0.0, 1.0e-14));
  assert(approx(sin(-PI / 2.0), -1.0, 1.0e-14));
  assert(approx(cos(0.0), 1.0, 1.0e-15));
  assert(approx(cos(PI / 2.0), 0.0, 1.0e-14));
  assert(approx(cos(PI), -1.0, 1.0e-14));
  assert(approx(tan(0.0), 0.0, 1.0e-15));
  assert(approx(tan(PI / 4.0), 1.0, 1.0e-14));
  assert(approx(tan(-PI / 4.0), -1.0, 1.0e-14));

  assert(approx(atan2(1.0, 1.0), PI / 4.0, 1.0e-14));
  assert(approx(atan2(1.0, -1.0), 3.0 * PI / 4.0, 1.0e-14));
  assert(approx(atan2(-1.0, -1.0), -3.0 * PI / 4.0, 1.0e-14));
  assert(approx(atan2(-1.0, 1.0), -PI / 4.0, 1.0e-14));
  assert(approx(atan2(1.0, 0.0), PI / 2.0, 1.0e-14));
  assert(approx(atan2(-1.0, 0.0), -PI / 2.0, 1.0e-14));
  assert(approx(atan2(0.0, -1.0), PI, 1.0e-14));
  assert(approx(atan2(0.0, 1.0), 0.0, 1.0e-15));

  Console.println("f64_math_ok");
}
"#;
  run_both_targets("f64_math", src, "f64_math_ok\n");
}

#[test]
fn e2e_math_traps_wasi_and_native() {
  let cases: &[(&str, &str)] = &[
    (
      "abs_i64_min",
      "use std.math.abs_i64; fn main() { let _ = abs_i64(-9223372036854775807 - 1); }",
    ),
    (
      "lcm_overflow",
      "use std.math.lcm; fn main() { let _ = lcm(9223372036854775808u64, 3u64); }",
    ),
    (
      "mod_inv_zero",
      "use std.math.mod_inv; fn main() { let _ = mod_inv(3u64, 0u64); }",
    ),
    (
      "mod_pow_zero",
      "use std.math.mod_pow; fn main() { let _ = mod_pow(2u64, 3u64, 0u64); }",
    ),
    (
      "pow_u64_overflow",
      "use std.math.pow_u64; fn main() { let _ = pow_u64(2u64, 64u32); }",
    ),
    (
      "binomial_overflow",
      "use std.math.binomial; fn main() { let _ = binomial(68u64, 34u64); }",
    ),
    (
      "factorial_overflow",
      "use std.math.factorial; fn main() { let _ = factorial(21u64); }",
    ),
    (
      "next_pow2_u32_overflow",
      "use std.math.next_power_of_two; fn main() { let _ = next_power_of_two(2147483649u32); }",
    ),
    (
      "next_pow2_u64_overflow",
      "use std.math.next_power_of_two; fn main() { let _ = next_power_of_two(9223372036854775809u64); }",
    ),
    (
      "next_pow2_usize_overflow",
      "use std.math.next_power_of_two; fn main() { let _ = next_power_of_two(9223372036854775809usize); }",
    ),
  ];

  for &(tag, src) in cases {
    assert_traps_on_both_targets(tag, src);
  }
}

#[test]
fn e2e_math_module_and_multi_imports_wasi_and_native() {
  let src = r#"
use std.testing.assert_eq;
use std.math.gcd;
use std.math.lcm;
use std.math.PI;

fn main() with(Console) {
  assert_eq(gcd(24u64, 36u64), 12u64);
  assert_eq(lcm(4u64, 6u64), 12u64);
  assert_eq(Math.gcd(15u64, 25u64), 5u64);
  assert_eq(Math.popcount(0b1011u32), 3u32);
  assert_eq(Math.PI, PI);
  assert_eq(Math.round(-2.5), -3.0);
  Console.println("imports_ok");
}
"#;
  run_both_targets("math_imports", src, "imports_ok\n");
}

#[test]
fn regression_no_stdlib_pub_no_math_dunder_and_direct_builtin_ir() {
  use gobln_ir::ir::{IrBitUnaryOp, IrInst, IrMathF64BinaryOp, IrMathF64UnaryOp, IrType};
  use gobln_syntax::diagnostic::{E0101_UNEXPECTED_TOKEN, E0202_TYPE_MISMATCH, E0203_UNDEFINED_SYMBOL};
  use gobln_syntax::stdlib::{STDLIB_MODULES, stdlib_display_path_for_module};
  use gobln_syntax::{parse_source, parse_stdlib_source};

  // 1. No `stdlib/*.gob` file may contain `pub`, and `parse_stdlib_source` must reject `pub`.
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
    if mod_path == "std.math" {
      assert!(
        !source.contains("__"),
        "stdlib/math.gob must not declare or call internal `__*` helpers"
      );
    }
  }
  let stdlib_pub_err = parse_stdlib_source("stdlib/bad.gob", "pub fn f() -> i64 { 1 }\n")
    .expect_err("parse_stdlib_source must reject `pub`");
  assert!(
    stdlib_pub_err.iter().any(|d| d.error_code == E0101_UNEXPECTED_TOKEN),
    "expected E0101_UNEXPECTED_TOKEN, got {stdlib_pub_err:?}"
  );

  // 2. Removed `Math.__*` helpers must fail with E0203_UNDEFINED_SYMBOL; opt-in `std.math`
  //    builtins must not leak into Prelude; wrong operand type on overloaded bit intrinsics
  //    must fail with E0202_TYPE_MISMATCH.
  for bad_call in [
    "use std.math; fn main() { let _ = Math.__popcount_u64(1u64); }",
    "use std.math; fn main() { let _ = Math.__leading_zeros_u32(1u32); }",
    "use std.math; fn main() { let _ = Math.__sqrt(4.0); }",
    "use std.math; fn main() { let _ = Math.__mul_mod_u64(2u64, 3u64, 5u64); }",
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

  let wrong_ty = "use std.math.popcount; fn main() { let _ = popcount(42); }";
  let ast = parse_source("wrong_ty.gob", wrong_ty).expect("parse");
  let errs = gobln::check_program("wrong_ty.gob", wrong_ty, &ast).expect_err("must reject i64");
  assert!(
    errs.iter().any(|d| d.error_code == E0202_TYPE_MISMATCH),
    "expected E0202_TYPE_MISMATCH, got {errs:?}"
  );

  // 3. Direct overloaded `builtin fn` calls must lower directly to typed IR intrinsics with
  //    ZERO wrapper `IrInst::Call` instructions.
  let direct_src = r#"
use std.math.{popcount, leading_zeros, trailing_zeros, sqrt, atan2};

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
  let demo_fn = ir.functions.iter().find(|f| f.name == "demo").expect("demo IR fn");
  let insts: Vec<&IrInst> = demo_fn.blocks.iter().flat_map(|b| b.insts.iter()).collect();
  assert!(
    !insts.iter().any(|i| matches!(i, IrInst::Call { .. })),
    "direct `std.math` builtin calls must not emit wrapper `IrInst::Call`: {insts:?}"
  );
  assert!(insts.iter().any(|i| matches!(
    i,
    IrInst::BitUnary { op: IrBitUnaryOp::Popcount, operand_ty: IrType::U32, .. }
  )));
  assert!(insts.iter().any(|i| matches!(
    i,
    IrInst::BitUnary { op: IrBitUnaryOp::LeadingZeros, operand_ty: IrType::U64, .. }
  )));
  assert!(insts.iter().any(|i| matches!(
    i,
    IrInst::BitUnary { op: IrBitUnaryOp::TrailingZeros, operand_ty: IrType::Usize, .. }
  )));
  assert!(insts.iter().any(|i| matches!(
    i,
    IrInst::MathF64Unary { op: IrMathF64UnaryOp::Sqrt, .. }
  )));
  assert!(insts.iter().any(|i| matches!(
    i,
    IrInst::MathF64Binary { op: IrMathF64BinaryOp::Atan2, .. }
  )));
}
