//! Unit and end-to-end tests for Task 13: Conditional Runtime Crate Linking
//! (`required_runtime_features`, `gobln-rt-bigint`) and `library/std/bigint.gob` (`std.bigint`).
//!
//! Covers:
//! - Conditional linking & post-DCE reachability (verifying `gob_bigint_*` symbols and Wasm
//!   `__bi_*` helpers are completely absent when `std.bigint` is unused or dead-code eliminated,
//!   and linked/emitted automatically when reachable including via `string.parse[BigInt]`).
//! - Full `--target wasi` and `--target native` parity for constructors, checked conversions,
//!   arbitrary-precision arithmetic, `pow`, `gcd`, `mod_pow`, `bit_len`, `signum`, `is_zero`,
//!   and Controlled First-Argument ADL.
//! - Closed built-in traits on `BigInt`: `Eq`, `Ord`, `Hash` (`Map[BigInt, String]` /
//!   `Set[BigInt]`), `Show`, `Numeric` (`+`, `-`, `*`, `/`, `%`, unary `-`, `sum`, `product`),
//!   `Parse`, and `ParseRadix`.
//! - Runtime traps (`div`/`rem` by zero, `mod_pow` negative exp or non-positive modulus).
//! - Native zero-leak verification (`gob_get_live_allocs() == 0`) including `Failed.fail` unwind.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_task13_{tag}_{}_{id}", std::process::id()));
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

#[test]
fn conditional_runtime_linking_and_dce_omits_bigint_when_unused() {
    // 1. Program using std.math + std.collections.vec + an unreachable dead BigInt helper:
    //    DCE must eliminate `dead_bigint_fn`, leaving `required_runtime_features` empty!
    let unused_src = r#"
use std::math::gcd;
use std::bigint::BigInt;

fn dead_bigint_fn() -> BigInt {
  bigint::from_i64(123456).pow(10u32)
}

fn main() with(Console) {
  let g = gcd(48u64, 18u64);
  let xs: Vec[u64] = [g, 10u64, 20u64];
  Console::println("{vec::len(xs)}:{g}");
}
"#;
    let ast = gobln_syntax::parse_source("unused_bi.gob", unused_src).expect("parse ok");
    let typed = gobln_typeck::check_program("unused_bi.gob", unused_src, &ast).expect("typeck ok");
    let ir = gobln_ir::lower_program(&typed);
    assert!(
        !ir.required_runtime_features.contains("bigint"),
        "post-DCE required_runtime_features must NOT contain `bigint` when only referenced in dead code: {:?}",
        ir.required_runtime_features
    );

    // Verify Wasm emits 0 BigInt helpers when unused.
    let wasm = gobln_wasm::emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm)
        .expect("valid wasm");
    let mut wasm_names = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&wasm) {
        if let wasmparser::Payload::CustomSection(s) = payload.expect("payload")
            && s.name() == "name"
        {
            let reader =
                wasmparser::NameSectionReader::new(wasmparser::BinaryReader::new(s.data(), 0));
            for name in reader {
                if let wasmparser::Name::Function(map) = name.expect("name") {
                    for naming in map {
                        wasm_names.push(naming.expect("naming").name.to_string());
                    }
                }
            }
        }
    }
    assert!(
        !wasm_names.iter().any(|n| n.starts_with("__bi_")),
        "Wasm must emit ZERO __bi_* helpers when bigint is unused, found: {wasm_names:?}"
    );

    // Verify native executable does NOT link `gobln-rt-bigint` (no `gob_bigint_*` symbols).
    let gob = gob_binary();
    let dir = fresh_temp_dir("cond_link");
    let unused_path = dir.join("unused.gob");
    let unused_bin = dir.join("unused_bin");
    fs::write(&unused_path, unused_src).expect("write");
    let build_out = Command::new(gob)
        .args([
            "build",
            "--target",
            "native",
            unused_path.to_str().unwrap(),
            "-o",
            unused_bin.to_str().unwrap(),
        ])
        .output()
        .expect("gob build native");
    assert!(
        build_out.status.success(),
        "gob build failed: {}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    let nm_out = Command::new("nm")
        .arg(&unused_bin)
        .output()
        .expect("run nm");
    let nm_str = String::from_utf8_lossy(&nm_out.stdout);
    assert!(
        !nm_str.contains("gob_bigint_"),
        "native binary without BigInt must NOT link gob_bigint_* symbols"
    );
    let run_unused = Command::new(&unused_bin).output().expect("run unused_bin");
    assert!(run_unused.status.success());
    assert_eq!(String::from_utf8_lossy(&run_unused.stdout), "3:6\n");

    // 2. Program that uses BigInt solely via `string.parse[BigInt]` MUST detect `"bigint"` and link it.
    let parse_only_src = r#"
use std::bigint::BigInt;

fn main() with(Console) {
  match string::parse[BigInt]("123456789012345678901234567890") {
    Ok(n) -> Console::println("{n}"),
    Err(_) -> Console::println("err"),
  }
}
"#;
    let ast2 = gobln_syntax::parse_source("parse_bi.gob", parse_only_src).expect("parse ok");
    let typed2 =
        gobln_typeck::check_program("parse_bi.gob", parse_only_src, &ast2).expect("typeck ok");
    let ir2 = gobln_ir::lower_program(&typed2);
    assert!(
        ir2.required_runtime_features.contains("bigint"),
        "string::parse[BigInt] must require runtime feature `bigint`"
    );

    let used_path = dir.join("used.gob");
    let used_bin = dir.join("used_bin");
    fs::write(&used_path, parse_only_src).expect("write");
    let build_used = Command::new(gob)
        .args([
            "build",
            "--target",
            "native",
            used_path.to_str().unwrap(),
            "-o",
            used_bin.to_str().unwrap(),
        ])
        .output()
        .expect("gob build native used");
    assert!(
        build_used.status.success(),
        "gob build used failed: {}",
        String::from_utf8_lossy(&build_used.stderr)
    );
    let nm_used = Command::new("nm")
        .arg(&used_bin)
        .output()
        .expect("run nm used");
    assert!(
        String::from_utf8_lossy(&nm_used.stdout).contains("gob_bigint_parse_radix"),
        "native binary using BigInt must link gob_bigint_parse_radix"
    );
    let run_used = Command::new(&used_bin).output().expect("run used_bin");
    assert!(run_used.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run_used.stdout),
        "123456789012345678901234567890\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_bigint_arithmetic_conversions_and_adl_wasi_and_native() {
    let src = r#"
use std::bigint::BigInt;
use std::testing::{assert, assert_eq};
use std::float::Float;

fn main() with(Console) {
  // Constructors & checked narrowing conversions
  let z = bigint::from_i64(0);
  let imin = bigint::from_i64(-9223372036854775807 - 1);
  let imax = bigint::from_i64(9223372036854775807);
  let umax = bigint::from_u64(18446744073709551615u64);
  let one = bigint::from_i64(1);

  assert_eq(z.is_zero(), true);
  assert_eq(one.is_zero(), false);
  assert_eq(z.signum(), 0i32);
  assert_eq(imin.signum(), -1i32);
  assert_eq(umax.signum(), 1i32);

  assert_eq(z.bit_len(), 0u64);
  assert_eq(one.bit_len(), 1u64);
  assert_eq(bigint::from_i64(-255).bit_len(), 8u64);
  assert_eq(umax.bit_len(), 64u64);

  assert_eq(imin.to_i64(), Option::Some(-9223372036854775807 - 1));
  assert_eq(imax.to_i64(), Option::Some(9223372036854775807));
  assert_eq((imax + one).to_i64(), Option::None);
  assert_eq((imin - one).to_i64(), Option::None);

  assert_eq(z.to_u64(), Option::Some(0u64));
  assert_eq(umax.to_u64(), Option::Some(18446744073709551615u64));
  assert_eq((umax + one).to_u64(), Option::None);
  assert_eq(bigint::from_i64(-1).to_u64(), Option::None);

  // to_f64 exact & overflow to +/-Inf
  assert_eq(bigint::from_i64(-1024).to_f64(), -1024.0);
  let huge = bigint::from_i64(2).pow(2048u32);
  assert(!float::is_finite(huge.to_f64()) && !float::is_nan(huge.to_f64()));
  assert((huge.to_f64()) > 0.0);
  assert(!float::is_finite((-huge).to_f64()) && !float::is_nan((-huge).to_f64()));
  assert(((-huge).to_f64()) < 0.0);

  // Arbitrary-precision pow, add, sub, mul, div, rem, neg, abs
  let p256 = bigint::from_i64(2).pow(256u32);
  assert_eq(
    to_string(p256),
    "115792089237316195423570985008687907853269984665640564039457584007913129639936"
  );
  assert_eq(p256.bit_len(), 257u64);
  assert_eq(bigint::from_i64(0).pow(0u32), one);

  // Truncated division & remainder signs: (-17) / 5 == -3, (-17) % 5 == -2; 17 / (-5) == -3, 17 % (-5) == 2
  let a = bigint::from_i64(-17);
  let b = bigint::from_i64(5);
  assert_eq(a / b, bigint::from_i64(-3));
  assert_eq(a % b, bigint::from_i64(-2));
  assert_eq(bigint::from_i64(17) / bigint::from_i64(-5), bigint::from_i64(-3));
  assert_eq(bigint::from_i64(17) % bigint::from_i64(-5), bigint::from_i64(2));
  assert_eq(bigint::from_i64(-17) / bigint::from_i64(-5), bigint::from_i64(3));
  assert_eq(bigint::from_i64(-17) % bigint::from_i64(-5), bigint::from_i64(-2));

  // Large division identity: p256 == (p256 / d) * d + (p256 % d)
  let d = bigint::from_i64(10).pow(30u32);
  let q = p256 / d;
  let r = p256 % d;
  assert_eq(q * d + r, p256);
  assert_eq(bigint::add(bigint::mul(q, d), r), p256);

  // neg & abs via ADL
  assert_eq(bigint::from_i64(-99).abs(), bigint::from_i64(99));
  assert_eq(bigint::from_i64(99).neg(), bigint::from_i64(-99));
  assert_eq(-bigint::from_i64(-99), bigint::from_i64(99));

  // gcd (including 0, negative, and huge values)
  assert_eq(bigint::gcd(z, z), z);
  assert_eq(bigint::gcd(bigint::from_i64(-48), bigint::from_i64(18)), bigint::from_i64(6));
  let big_g = bigint::from_i64(1000000007).pow(5u32);
  let g1 = big_g * bigint::from_i64(17);
  let g2 = big_g * bigint::from_i64(29);
  assert_eq(g1.gcd(g2), big_g);

  // mod_pow (chained ADL, huge exponent, negative base, modulus == 1, exp == 0)
  let mp = bigint::from_i64(2).pow(10u32).mod_pow(bigint::from_i64(20), bigint::from_i64(1000000007));
  // (2^10)^20 mod 1000000007 = 2^200 mod 1000000007 = 499445072
  assert_eq(mp, bigint::from_i64(499445072));
  assert_eq(bigint::from_i64(-2).mod_pow(bigint::from_i64(3), bigint::from_i64(5)), bigint::from_i64(2));
  assert_eq(bigint::from_i64(123).mod_pow(bigint::from_i64(0), bigint::from_i64(1)), z);
  assert_eq(bigint::from_i64(123).mod_pow(bigint::from_i64(0), bigint::from_i64(7)), one);

  Console::println("arith_ok:{mp}");
}
"#;
    run_both_targets("arith", src, "arith_ok:499445072\n");
}

#[test]
fn e2e_bigint_closed_traits_parse_hash_show_numeric_wasi_and_native() {
    let src = r#"
use std::bigint::BigInt;
use std::testing::{assert, assert_eq};

fn parse_generic[T: Parse](s: String) -> Result[T, ParseError] {
  string::parse[T](s)
}

fn parse_radix_generic[T: ParseRadix](s: String, r: u32) -> Result[T, ParseError] {
  s.parse_radix[T](r)
}

fn main() with(Console) {
  // 1. Parse & ParseRadix (strict validation)
  let big_str = "9999999999999999999999999999999999999999";
  let parsed: Result[BigInt, ParseError] = string::parse(big_str);
  let big = match parsed {
    Ok(v) -> v,
    Err(_) -> bigint::from_i64(0),
  };
  assert_eq(to_string(big), big_str);
  assert_eq(to_string(big + bigint::from_i64(1)), "10000000000000000000000000000000000000000");

  assert_eq(parse_generic[BigInt]("-0"), Ok(bigint::from_i64(0)));
  assert_eq(parse_generic[BigInt]("+12345"), Ok(bigint::from_i64(12345)));
  assert_eq(parse_generic[BigInt](""), Err(ParseError::Empty));
  assert_eq(parse_generic[BigInt](" 42"), Err(ParseError::InvalidDigit));
  assert_eq(parse_generic[BigInt]("1_000"), Err(ParseError::InvalidDigit));
  assert_eq(parse_generic[BigInt]("+"), Err(ParseError::InvalidDigit));
  assert_eq(parse_generic[BigInt]("-"), Err(ParseError::InvalidDigit));

  assert_eq(parse_radix_generic[BigInt]("11111111", 2u32), Ok(bigint::from_i64(255)));
  assert_eq(parse_radix_generic[BigInt]("-deadbeef", 16u32), Ok(bigint::from_i64(-3735928559)));
  assert_eq(parse_radix_generic[BigInt]("zz", 36u32), Ok(bigint::from_i64(1295)));
  assert_eq(parse_radix_generic[BigInt]("10", 1u32), Err(ParseError::InvalidRadix));
  assert_eq(parse_radix_generic[BigInt]("10", 37u32), Err(ParseError::InvalidRadix));
  assert_eq(parse_radix_generic[BigInt]("2", 2u32), Err(ParseError::InvalidDigit));

  // 2. Eq & Ord
  let n1 = bigint::from_i64(-100);
  let n2 = bigint::from_i64(0);
  let n3 = bigint::from_i64(2).pow(128u32);
  let n4 = n3 + bigint::from_i64(1);
  assert(n1 < n2);
  assert(n2 < n3);
  assert(n3 < n4);
  assert(n4 > n3);
  assert(n3 <= n3);
  assert(n3 != n4);
  assert_eq(n3, bigint::from_i64(2).pow(128u32));

  // 3. Hash + Map[BigInt, String] + Set[BigInt]
  let m0 = map::new[BigInt, String]();
  let m1 = map::insert(m0, n3, "two128");
  let m2 = map::insert(m1, n4, "two128_plus_1");
  let m3 = map::insert(m2, n1, "neg100");
  assert_eq(map::get(m3, bigint::from_i64(2).pow(128u32)), Option::Some("two128"));
  assert_eq(map::get(m3, n4), Option::Some("two128_plus_1"));
  assert_eq(map::get(m3, n2), Option::None);
  assert_eq(map::len(m3), 3usize);

  let s0 = set::new[BigInt]();
  let s1 = set::insert(s0, n3);
  let s2 = set::insert(s1, bigint::from_i64(2).pow(128u32));
  let s3 = set::insert(s2, n4);
  assert_eq(set::len(s3), 2usize);
  assert(set::contains(s3, n3));
  assert(!set::contains(s3, n2));

  // 4. Numeric: sum() and product() over Vec[BigInt]
  let xs: Vec[BigInt] = [
    bigint::from_i64(10).pow(30u32),
    bigint::from_i64(20).pow(30u32),
    bigint::from_i64(-10).pow(30u32)
  ];
  let total = xs.sum();
  // (-10)^30 == +10^30, so total = 2 * 10^30 + 20^30
  let expected_total = bigint::from_i64(2) * (bigint::from_i64(10).pow(30u32)) + (bigint::from_i64(20).pow(30u32));
  assert_eq(total, expected_total);

  let facts: Vec[BigInt] = [
    bigint::from_i64(1000000000),
    bigint::from_i64(1000000000),
    bigint::from_i64(1000000000)
  ];
  let prod = facts.product();
  assert_eq(to_string(prod), "1000000000000000000000000000");

  // 5. Show interpolation + deterministic Hash across WASI & native
  let h = Hash::hash(n3);
  Console::println("traits_ok:{prod}:{h}");
}
"#;
    // Verify BOTH WASI and native succeed AND produce the EXACT SAME output (including deterministic Hash.hash(2^128))!
    let gob = gob_binary();
    let dir = fresh_temp_dir("traits");
    let path = dir.join("traits.gob");
    fs::write(&path, src).expect("write");
    let wasi_out = Command::new(gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "wasi",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("wasi run");
    assert!(
        wasi_out.status.success(),
        "wasi failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&wasi_out.stdout),
        String::from_utf8_lossy(&wasi_out.stderr)
    );
    let native_out = Command::new(gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("native run");
    assert!(
        native_out.status.success(),
        "native failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&native_out.stdout),
        String::from_utf8_lossy(&native_out.stderr)
    );
    let ws = String::from_utf8_lossy(&wasi_out.stdout);
    let ns = String::from_utf8_lossy(&native_out.stdout);
    assert!(
        ws.starts_with("traits_ok:1000000000000000000000000000:"),
        "got: {ws}"
    );
    assert_eq!(
        ws, ns,
        "WASI and native output (including BigInt hash) must be identical"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_bigint_runtime_traps_wasi_and_native() {
    let cases = [
        (
            "div_zero",
            r#"
use std::bigint::BigInt;
fn main() {
  let _ = bigint::from_i64(10) / bigint::from_i64(0);
}
"#,
        ),
        (
            "rem_zero",
            r#"
use std::bigint::BigInt;
fn main() {
  let _ = bigint::from_i64(10) % bigint::from_i64(0);
}
"#,
        ),
        (
            "mod_pow_neg_exp",
            r#"
use std::bigint::BigInt;
fn main() {
  let _ = bigint::mod_pow(bigint::from_i64(2), bigint::from_i64(-1), bigint::from_i64(5));
}
"#,
        ),
        (
            "mod_pow_zero_mod",
            r#"
use std::bigint::BigInt;
fn main() {
  let _ = bigint::mod_pow(bigint::from_i64(2), bigint::from_i64(3), bigint::from_i64(0));
}
"#,
        ),
        (
            "mod_pow_neg_mod",
            r#"
use std::bigint::BigInt;
fn main() {
  let _ = bigint::mod_pow(bigint::from_i64(2), bigint::from_i64(3), bigint::from_i64(-5));
}
"#,
        ),
    ];

    let gob = gob_binary();
    let dir = fresh_temp_dir("traps");
    for (name, src) in cases {
        let path = dir.join(format!("{name}.gob"));
        fs::write(&path, src).expect("write");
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
                .expect("run trap");
            assert!(
                !out.status.success(),
                "case `{name}` on `{target}` MUST trap at runtime, but exited 0"
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_bigint_native_zero_rc_leaks_and_stdlib_conventions() {
    // 1. Verify library/std/bigint.gob has no `pub` keyword and no `__` internal functions.
    let stdlib_src =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("library/std/bigint.gob"))
            .expect("read library/std/bigint.gob");
    for line in stdlib_src.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        assert!(
            !trimmed.starts_with("pub "),
            "library/std/bigint.gob must not use `pub`: `{trimmed}`"
        );
        assert!(
            !trimmed.contains("fn __"),
            "library/std/bigint.gob must not declare `__*` internal functions: `{trimmed}`"
        );
    }

    // 2. Native zero-leak verification: chained BigInt ops, Vec[BigInt] sum/product,
    //    Map[BigInt, String], Set[BigInt], Parse Ok/Err, and Failed.fail unwind -> live_allocs == 0!
    let src = r#"
use std::bigint::BigInt;
use std::testing::assert_eq;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn failing_with_live_bigints() -> i64 with(Failed[Error]) {
  let a = bigint::from_i64(2).pow(128u32);
  let b = bigint::from_i64(3).pow(64u32);
  let c = a * b;
  let _s = to_string(c);
  let _ = string::parse[BigInt]("not_a_number").map_err(ParseError::to_error).or_fail();
  42
}

fn work() {
  let a = bigint::from_i64(2).pow(128u32);
  let b = bigint::from_i64(3).pow(64u32);
  let sum_ab = a + b;
  let prod_ab = a * b;
  let g = bigint::gcd(prod_ab, a);
  let mp = a.mod_pow(bigint::from_i64(17), b);
  let s = to_string(sum_ab);
  match string::parse[BigInt](s) {
    Ok(v) -> assert_eq(v, sum_ab),
    Err(_) -> assert_eq(0, 1),
  };
  match string::parse_radix[BigInt]("bad!", 16u32) {
    Ok(_) -> assert_eq(0, 1),
    Err(e) -> assert_eq(e, ParseError::InvalidDigit),
  };
  assert_eq(g, a);
  let _ = mp;

  let xs: Vec[BigInt] = [bigint::from_i64(10), bigint::from_i64(20), bigint::from_i64(30)];
  let total = xs.sum();
  let prod = xs.product();
  assert_eq(total, bigint::from_i64(60));
  assert_eq(prod, bigint::from_i64(6000));

  let m0 = map::new[BigInt, String]();
  let m1 = map::insert(m0, bigint::from_i64(1), string::append("v", "1"));
  let m2 = map::insert(m1, bigint::from_i64(2), string::append("v", "2"));
  let m3 = map::insert(m2, bigint::from_i64(1), string::append("v", "1_new"));
  let m4 = map::remove(m3, bigint::from_i64(2));
  assert_eq(map::len(m4), 1usize);

  let st0 = set::new[BigInt]();
  let st1 = set::insert(st0, bigint::from_i64(100));
  let st2 = set::insert(st1, bigint::from_i64(200));
  assert_eq(set::len(st2), 2usize);

  let res = Failed::catch(|| failing_with_live_bigints());
  match res {
    Ok(_) -> assert_eq(0, 1),
    Err(e) -> assert_eq(e.kind, ErrorKind::InvalidData),
  }
}

fn main() with(Console, Ffi) {
  let before = gob_get_live_allocs();
  work();
  let after = gob_get_live_allocs();
  let delta = after - before;
  Console::println("delta={delta}");
}
"#;
    let gob = gob_binary();
    let dir = fresh_temp_dir("leaks");
    let path = dir.join("leaks.gob");
    fs::write(&path, src).expect("write");
    let out = Command::new(gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("run native leaks");
    assert!(
        out.status.success(),
        "native leak test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "delta=0\n",
        "BigInt native program leaked allocations"
    );

    // Also verify absolute `gob_get_live_allocs() == 0` in a `main` without Console effect dict.
    let abs_src = r#"
use std::bigint::BigInt;
use std::testing::assert_eq;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn work() {
  let a = bigint::from_i64(2).pow(128u32);
  let b = bigint::from_i64(3).pow(64u32);
  let c = (a * b) / (a + b);
  let s = to_string(c);
  match string::parse[BigInt](s) {
    Ok(v) -> assert_eq(v, c),
    Err(_) -> assert_eq(0, 1),
  };
}

fn main() with(Ffi) {
  work();
  assert_eq(gob_get_live_allocs(), 0);
}
"#;
    let abs_path = dir.join("abs_leaks.gob");
    fs::write(&abs_path, abs_src).expect("write");
    let abs_out = Command::new(gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            abs_path.to_str().unwrap(),
        ])
        .output()
        .expect("run abs leaks");
    assert_eq!(
        abs_out.status.code(),
        Some(0),
        "expected absolute gob_get_live_allocs() == 0, got exit {:?}, stderr={}",
        abs_out.status.code(),
        String::from_utf8_lossy(&abs_out.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bigint_loop_stack_alloc_no_overflow_wasm_and_native() {
    // 10,000 iterations of `parse_radix[BigInt]` (valid & invalid), `to_i64`, and `to_u64`.
    // Without restoring GLOBAL_STACK_PTR, each 8B scratch slot leaks on Wasm's 64 KB shadow stack
    // (3 * 8B * 10,000 = 240 KB) and crashes.
    let wasm_src = r#"
use std::bigint::BigInt;

fn main() {
  let ok_sum = (0..10000).fold(0, |acc, i| {
    let parsed = match string::parse_radix[BigInt]("1a", 16u32) {
      Ok(v) -> v,
      Err(_) -> bigint::from_i64(0),
    };
    let bad = match string::parse_radix[BigInt]("zz", 16u32) {
      Ok(_) -> 1,
      Err(_) -> 0,
    };
    let vi = parsed.to_i64().get_or(0);
    let vu = parsed.to_u64().get_or(0u64) as i64;
    let _ = i;
    acc + vi + vu + bad
  });
  // Each iter: vi = 26, vu = 26, bad = 0 => 52 * 10000 = 520000.
  assert(ok_sum == 520000);
}
"#;
    let ast = gobln_syntax::parse_source("bi_loop.gob", wasm_src).expect("parse ok");
    let typed = gobln_typeck::check_program("bi_loop.gob", wasm_src, &ast).expect("typeck ok");
    let ir = gobln_ir::lower_program(&typed);
    let wasm = gobln_wasm::emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm)
        .expect("valid wasm");

    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(&engine, &wasm).expect("load wasm module");
    let mut linker = wasmtime::Linker::new(&engine);
    #[derive(Debug)]
    struct ProcExit(i32);
    impl std::fmt::Display for ProcExit {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "proc_exit({})", self.0)
        }
    }
    impl std::error::Error for ProcExit {}
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: wasmtime::Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("register proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |_caller: wasmtime::Caller<'_, ()>,
             _fd: i32,
             _iovs: i32,
             _iovs_len: i32,
             _nwritten: i32|
             -> i32 { 0 },
        )
        .expect("register fd_write");
    let mut store = wasmtime::Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let live_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => err
            .downcast_ref::<ProcExit>()
            .map(|p| p.0)
            .unwrap_or_else(|| panic!("unexpected wasm trap: {err}")),
    };
    assert_eq!(exit_code, 0, "bigint loop wasm exited non-zero");
    let live = live_fn
        .call(&mut store, ())
        .expect("call __gob_live_allocs");
    assert_eq!(live, 0, "bigint loop wasm leaked {live} allocations");

    // Native LLVM parity + telemetry delta == 0.
    let native_src = r#"
use std::bigint::BigInt;

extern "C" {
  fn gob_alloc_telemetry_enabled() -> i64;
  fn gob_get_live_allocs() -> i64;
}

fn work() -> i64 {
  (0..10000).fold(0, |acc, i| {
    let parsed = match string::parse_radix[BigInt]("1a", 16u32) {
      Ok(v) -> v,
      Err(_) -> bigint::from_i64(0),
    };
    let bad = match string::parse_radix[BigInt]("zz", 16u32) {
      Ok(_) -> 1,
      Err(_) -> 0,
    };
    let vi = parsed.to_i64().get_or(0);
    let vu = parsed.to_u64().get_or(0u64) as i64;
    let _ = i;
    acc + vi + vu + bad
  })
}

fn main() with(Console, Ffi) {
  let en = gob_alloc_telemetry_enabled();
  let before = gob_get_live_allocs();
  let res = work();
  let after = gob_get_live_allocs();
  Console::println("en={en} res={res} delta={after - before}");
}
"#;
    let gob = gob_binary();
    let dir = fresh_temp_dir("bi_loop_native");
    let path = dir.join("bi_loop_native.gob");
    fs::write(&path, native_src).expect("write");
    let out = Command::new(gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("run native bigint loop");
    assert!(
        out.status.success(),
        "native bigint loop failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "en=1 res=520000 delta=0\n",
        "native bigint loop mismatch"
    );
    let _ = fs::remove_dir_all(&dir);
}
