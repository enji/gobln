//! Unit and end-to-end tests for Task 12: closed traits `Parse` / `ParseRadix`,
//! `ParseError` / `ParseError.to_error`, and `library/std/string.gob` (`std.string`).
//!
//! Covers `--target wasi` and `--target native` parity, all `Parse`/`ParseRadix` types and
//! error cases, `ParseError.to_error` + `or_fail()`, FBIP `rc == 1` vs. `rc > 1` CoW behavior,
//! strict UTF-8 `from_bytes`, `lines`/`split`/`split_whitespace`/`trim*`/`replace`, empty-sep
//! trap, and native zero-leak verification (`gob_get_live_allocs() == 0`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_task12_{tag}_{}_{id}", std::process::id()));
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
fn e2e_parse_and_parse_radix_all_types_wasi_and_native() {
    let src = r#"
use std::testing::{assert, assert_eq};
use std::float::Float;

fn parse_with_default[T: Parse](s: String, fallback: T) -> T {
  match string::parse[T](s) {
    Ok(v) -> v,
    Err(_) -> fallback,
  }
}

fn parse_hex_with_default[T: ParseRadix](s: String, fallback: T) -> T {
  match s.parse_radix[T](16u32) {
    Ok(v) -> v,
    Err(_) -> fallback,
  }
}

fn main() with(Console) {
  // 1. Expected-type inference & turbofish & ADL
  let inferred: Result[i64, ParseError] = string::parse("42");
  assert_eq(inferred, Ok(42));
  assert_eq(string::parse[i64]("+99"), Ok(99));
  assert_eq("-9223372036854775808".parse[i64](), Ok(-9223372036854775807 - 1));
  assert_eq("9223372036854775807".parse[i64](), Ok(9223372036854775807));
  assert_eq("9223372036854775808".parse[i64](), Err(ParseError::Overflow));
  assert_eq("-9223372036854775809".parse[i64](), Err(ParseError::Overflow));
  assert_eq("-0".parse[i64](), Ok(0));

  // i32 boundaries
  assert_eq("-2147483648".parse[i32](), Ok(-2147483647i32 - 1i32));
  assert_eq("2147483647".parse[i32](), Ok(2147483647i32));
  assert_eq("2147483648".parse[i32](), Err(ParseError::Overflow));
  assert_eq("-2147483649".parse[i32](), Err(ParseError::Overflow));

  // Unsigned types (u8, u16, u32, u64, usize)
  assert_eq("0".parse[u8](), Ok(0u8));
  assert_eq("+255".parse[u8](), Ok(255u8));
  assert_eq("256".parse[u8](), Err(ParseError::Overflow));
  assert_eq("-1".parse[u8](), Err(ParseError::InvalidDigit));
  assert_eq("65535".parse[u16](), Ok(65535u16));
  assert_eq("65536".parse[u16](), Err(ParseError::Overflow));
  assert_eq("4294967295".parse[u32](), Ok(4294967295u32));
  assert_eq("4294967296".parse[u32](), Err(ParseError::Overflow));
  assert_eq("18446744073709551615".parse[u64](), Ok(18446744073709551615u64));
  assert_eq("18446744073709551616".parse[u64](), Err(ParseError::Overflow));
  assert_eq("123456".parse[usize](), Ok(123456usize));

  // Strictness: no implicit whitespace trimming, no underscores, bare sign rejected
  assert_eq("".parse[i64](), Err(ParseError::Empty));
  assert_eq(" 42 ".parse[i64](), Err(ParseError::InvalidDigit));
  assert_eq("42 ".parse[i64](), Err(ParseError::InvalidDigit));
  assert_eq("+".parse[i64](), Err(ParseError::InvalidDigit));
  assert_eq("-".parse[i64](), Err(ParseError::InvalidDigit));
  assert_eq("1_000".parse[i64](), Err(ParseError::InvalidDigit));

  // bool
  assert_eq("true".parse[bool](), Ok(true));
  assert_eq("false".parse[bool](), Ok(false));
  assert_eq("".parse[bool](), Err(ParseError::Empty));
  assert_eq("True".parse[bool](), Err(ParseError::InvalidDigit));
  assert_eq(" true".parse[bool](), Err(ParseError::InvalidDigit));

  // f64 & f32 (normal, scientific, special values, errors, overflow)
  assert_eq("3.25".parse[f64](), Ok(3.25));
  assert_eq("-0.5".parse[f64](), Ok(-0.5));
  assert_eq(".25".parse[f64](), Ok(0.25));
  assert_eq("1e3".parse[f64](), Ok(1000.0));
  assert_eq("2.5E-2".parse[f64](), Ok(0.025));
  assert_eq("".parse[f64](), Err(ParseError::Empty));
  assert_eq(" 1.0".parse[f64](), Err(ParseError::InvalidDigit));
  assert_eq(".".parse[f64](), Err(ParseError::InvalidDigit));
  assert_eq("1e".parse[f64](), Err(ParseError::InvalidDigit));
  assert_eq("1e+".parse[f64](), Err(ParseError::InvalidDigit));
  assert_eq("1e309".parse[f64](), Err(ParseError::Overflow));

  match "inf".parse[f64]() {
    Ok(v) -> assert(!float::is_finite(v) && v > 0.0),
    Err(_) -> assert(false),
  };
  match "-Infinity".parse[f64]() {
    Ok(v) -> assert(!float::is_finite(v) && v < 0.0),
    Err(_) -> assert(false),
  };
  match "NaN".parse[f64]() {
    Ok(v) -> assert(float::is_nan(v)),
    Err(_) -> assert(false),
  };

  assert_eq("1.5".parse[f32](), Ok(1.5f32));
  assert_eq("-2.25".parse[f32](), Ok(-2.25f32));
  assert_eq("1e39".parse[f32](), Err(ParseError::Overflow));
  match "+inf".parse[f32]() {
    Ok(v) -> assert(!float::is_finite(v) && v > 0.0f32),
    Err(_) -> assert(false),
  };

  // parse_radix (bases 2, 8, 10, 16, 36 + validation order)
  assert_eq("101101".parse_radix[u32](2u32), Ok(45u32));
  assert_eq("755".parse_radix[u32](8u32), Ok(493u32));
  assert_eq("-deadBEEF".parse_radix[i64](16u32), Ok(-3735928559));
  assert_eq("zz".parse_radix[u32](36u32), Ok(1295u32));
  assert_eq("ZZ".parse_radix[u16](36u32), Ok(1295u16));
  assert_eq("8".parse_radix[u32](8u32), Err(ParseError::InvalidDigit));
  assert_eq("".parse_radix[u32](16u32), Err(ParseError::Empty));
  // InvalidRadix checked BEFORE Empty
  assert_eq("".parse_radix[u32](1u32), Err(ParseError::InvalidRadix));
  assert_eq("10".parse_radix[u32](0u32), Err(ParseError::InvalidRadix));
  assert_eq("10".parse_radix[u32](37u32), Err(ParseError::InvalidRadix));
  assert_eq("100".parse_radix[u8](16u32), Err(ParseError::Overflow));

  // Generic [T: Parse] and [T: ParseRadix] helpers
  assert_eq(parse_with_default("123", 0), 123);
  assert_eq(parse_with_default("nope", -7), -7);
  assert_eq(parse_with_default("true", false), true);
  assert_eq(parse_hex_with_default("ff", 0u32), 255u32);
  assert_eq(parse_hex_with_default("xyz", 9u32), 9u32);

  Console::println("parse_ok");
}
"#;
    run_both_targets("parse_all", src, "parse_ok\n");
}

#[test]
fn e2e_parse_error_to_error_and_or_fail_wasi_and_native() {
    let src = r#"
use std::testing::{assert, assert_eq};

fn parse_port(raw: String) -> u16 with(Failed[Error]) {
  raw.trim().parse[u16]().map_err(to_error).or_fail()
}

fn parse_hex_u32(raw: String) -> u32 with(Failed[Error]) {
  raw.trim().parse_radix[u32](16u32).map_err(ParseError::to_error).or_fail()
}

fn main() with(Console) {
  // All 5 variants via both ParseError::to_error and ADL `err.to_error()`
  assert_eq(ParseError::to_error(ParseError::Empty).kind, ErrorKind::InvalidInput);
  assert_eq((ParseError::InvalidDigit.to_error()).kind, ErrorKind::InvalidData);
  assert_eq((ParseError::Overflow.to_error()).kind, ErrorKind::InvalidData);
  assert_eq((ParseError::InvalidRadix.to_error()).kind, ErrorKind::InvalidInput);
  assert_eq((ParseError::InvalidUtf8.to_error()).kind, ErrorKind::InvalidData);

  // End-to-end promotion with Failed::catch
  assert_eq(Failed::catch(|| parse_port("  8080\n")), Ok(8080u16));
  match Failed::catch(|| parse_port("   ")) {
    Err(e) -> assert_eq(e.kind, ErrorKind::InvalidInput),
    Ok(_) -> assert(false),
  };
  match Failed::catch(|| parse_port("70000")) {
    Err(e) -> assert_eq(e.kind, ErrorKind::InvalidData),
    Ok(_) -> assert(false),
  };
  assert_eq(Failed::catch(|| parse_hex_u32("  CAFE ")), Ok(51966u32));
  match Failed::catch(|| parse_hex_u32("GGGG")) {
    Err(e) -> assert_eq(e.kind, ErrorKind::InvalidData),
    Ok(_) -> assert(false),
  };

  Console::println("to_error_ok");
}
"#;
    run_both_targets("parse_to_error", src, "to_error_ok\n");
}

#[test]
fn e2e_string_ops_fbip_cow_utf8_split_trim_replace_wasi_and_native() {
    let src = r#"
use std::testing::{assert, assert_eq};

fn main() with(Console) {
  // 1. with_capacity, append, push_char (rc == 1 in-place + rc > 1 CoW + static literal CoW)
  let e0 = string::with_capacity(0usize);
  assert_eq(len(e0), 0usize);
  let built = string::with_capacity(32usize)
    .append("hi")
    .push_char(' ')
    .push_char('é')
    .push_char('日')
    .push_char('🦀');
  assert_eq(built, "hi é日🦀");

  // CoW isolation when rc > 1
  let shared = string::with_capacity(16usize).append("base");
  let branch_a = shared.append("-a");
  let branch_b = shared.push_char('!');
  assert_eq(shared, "base");
  assert_eq(branch_a, "base-a");
  assert_eq(branch_b, "base!");

  // CoW on static string literal
  let lit_ext = "static".append("-ok").push_char('?');
  assert_eq(lit_ext, "static-ok?");

  // 2. bytes / from_bytes / chars / from_chars round-trips + strict UTF-8 rejection
  let sample = "Aé日🦀";
  let bs = sample.bytes();
  assert_eq(len(bs), 10usize);
  assert_eq(string::from_bytes(bs), Ok("Aé日🦀"));
  let empty_bs: Vec[u8] = [];
  assert_eq(string::from_bytes(empty_bs), Ok(""));

  // Invalid UTF-8 sequences -> Err(ParseError::InvalidUtf8)
  let bad_cont: Vec[u8] = [0x80u8];
  let bad_overlong2: Vec[u8] = [0xC0u8, 0xAFu8];
  let bad_overlong3: Vec[u8] = [0xE0u8, 0x80u8, 0xAFu8];
  let bad_surrogate: Vec[u8] = [0xEDu8, 0xA0u8, 0x80u8];
  let bad_overlong4: Vec[u8] = [0xF0u8, 0x80u8, 0x80u8, 0xAFu8];
  let bad_high: Vec[u8] = [0xF4u8, 0x90u8, 0x80u8, 0x80u8];
  let bad_trunc: Vec[u8] = [0xE2u8, 0x82u8];
  assert_eq(string::from_bytes(bad_cont), Err(ParseError::InvalidUtf8));
  assert_eq(string::from_bytes(bad_overlong2), Err(ParseError::InvalidUtf8));
  assert_eq(string::from_bytes(bad_overlong3), Err(ParseError::InvalidUtf8));
  assert_eq(string::from_bytes(bad_surrogate), Err(ParseError::InvalidUtf8));
  assert_eq(string::from_bytes(bad_overlong4), Err(ParseError::InvalidUtf8));
  assert_eq(string::from_bytes(bad_high), Err(ParseError::InvalidUtf8));
  assert_eq(string::from_bytes(bad_trunc), Err(ParseError::InvalidUtf8));

  let cs = sample.chars();
  assert_eq(len(cs), 4usize);
  assert_eq(string::from_chars(cs), "Aé日🦀");

  // 3. lines
  let empty_lines: Vec[String] = [];
  assert_eq("".lines(), empty_lines);
  assert_eq("\n".lines(), [""]);
  assert_eq("\r\n".lines(), [""]);
  assert_eq("a\nb\nc".lines(), ["a", "b", "c"]);
  assert_eq("a\r\nb\r\n".lines(), ["a", "b"]);
  assert_eq("a\n\nb\n".lines(), ["a", "", "b"]);
  assert_eq("a\rb".lines(), ["a\rb"]);

  // 4. split
  assert_eq("a,b,c".split(","), ["a", "b", "c"]);
  assert_eq("a,,b".split(","), ["a", "", "b"]);
  assert_eq(",a,".split(","), ["", "a", ""]);
  assert_eq("".split(","), [""]);
  assert_eq("a::b::c".split("::"), ["a", "b", "c"]);
  assert_eq("aaaa".split("aa"), ["", "", ""]);
  assert_eq("日本語::テスト".split("::"), ["日本語", "テスト"]);

  // 5. split_whitespace (ASCII + Unicode whitespace)
  assert_eq("  one\t\ntwo\r\n\u{000B}\u{000C}three\u{00A0}\u{3000}four  ".split_whitespace(), ["one", "two", "three", "four"]);
  assert_eq("   \t\n\u{3000}  ".split_whitespace(), empty_lines);
  assert_eq("".split_whitespace(), empty_lines);

  // 6. trim, trim_start, trim_end
  assert_eq(" \t\n\u{3000}hello world\u{00A0}\r\n ".trim(), "hello world");
  assert_eq(" \t\u{3000}hi  ".trim_start(), "hi  ");
  assert_eq("  hi\t\u{00A0} ".trim_end(), "  hi");
  assert_eq("clean".trim(), "clean");
  assert_eq("   \t\n ".trim(), "");

  // 7. contains, starts_with, ends_with, replace
  assert("hello world".contains("world"));
  assert(!("hello world".contains("xyz")));
  assert("abc".contains(""));
  assert("".contains(""));
  assert(!("".contains("a")));

  assert("gobln".starts_with("gob"));
  assert(!("gobln".starts_with("gobln!")));
  assert("gobln".starts_with(""));
  assert("gobln".ends_with("bln"));
  assert(!("gobln".ends_with("gob")));
  assert("gobln".ends_with(""));

  assert_eq("a-b-c".replace("-", "::"), "a::b::c");
  assert_eq("aaaa".replace("aa", "b"), "bb");
  assert_eq("abc".replace("", "X"), "abc");
  assert_eq("a-b-c".replace("-", ""), "abc");
  assert_eq("🦀foo🦀bar".replace("🦀", "日"), "日foo日bar");

  Console::println("string_ops_ok");
}
"#;
    run_both_targets("string_ops", src, "string_ops_ok\n");
}

#[test]
fn e2e_string_split_empty_sep_traps_wasi_and_native() {
    let gob = gob_binary();
    let dir = fresh_temp_dir("split_empty_trap");
    let path = dir.join("split_trap.gob");
    fs::write(&path, "fn main() { let _ = \"abc\".split(\"\"); }\n").expect("write source");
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
            "expected runtime trap on split(\"abc\", \"\") for target {target}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn typeck_enforces_parse_traits_and_no_stdlib_pub_or_dunder() {
    use gobln_syntax::diagnostic::{E0202_TYPE_MISMATCH, E0303_UNSATISFIED_TRAIT_BOUND};
    use gobln_syntax::parse_source;
    use gobln_syntax::stdlib::load_stdlib_module_source;

    // 1. library/std/string.gob contains zero `pub` keywords and zero `__` internal helpers.
    let string_src = load_stdlib_module_source("std::string")
        .expect("load std::string")
        .expect("std::string");
    assert!(
        !string_src
            .lines()
            .any(|l| l.trim_start().starts_with("pub ")),
        "library/std/string.gob must not contain `pub`"
    );
    assert!(
        !string_src.contains("__"),
        "library/std/string.gob must not contain `__*` internal symbols"
    );

    // 2. Reject invalid `Parse` / `ParseRadix` target types and unconstrained inference with E0202.
    for bad in [
        "fn main() { let _ = string::parse[Vec[i64]](\"1\"); }",
        "fn main() { let _ = string::parse(\"1\"); }",
        "fn main() { let _ = \"1\".parse(); }",
        "fn main() { let _ = string::parse_radix[f64](\"1.5\", 10u32); }",
        "fn main() { let _ = string::parse_radix[bool](\"true\", 10u32); }",
        "fn main() { let _ = \"ff\".parse_radix(16u32); }",
    ] {
        let ast = parse_source("bad_parse.gob", bad).expect("parse");
        let errs = gobln::check_program("bad_parse.gob", bad, &ast)
            .expect_err(&format!("must reject: {bad}"));
        assert!(
            errs.iter().any(|d| d.error_code == E0202_TYPE_MISMATCH),
            "expected E0202_TYPE_MISMATCH for `{bad}`, got {errs:?}"
        );
    }

    // 3. Reject generic `[T: Parse]` call with non-Parse type via E0303_UNSATISFIED_TRAIT_BOUND.
    let bad_gen = r#"
fn parse_or[T: Parse](s: String, def: T) -> T {
  match string::parse[T](s) {
    Ok(v) -> v,
    Err(_) -> def,
  }
}
fn main() {
  let xs: Vec[i64] = [1];
  let _ = parse_or("1", xs);
}
"#;
    let ast = parse_source("bad_gen_parse.gob", bad_gen).expect("parse");
    let errs = gobln::check_program("bad_gen_parse.gob", bad_gen, &ast)
        .expect_err("must reject Vec[i64] for [T: Parse]");
    assert!(
        errs.iter()
            .any(|d| d.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303_UNSATISFIED_TRAIT_BOUND, got {errs:?}"
    );
}

#[test]
fn e2e_native_zero_leak_string_fbip() {
    let gob = gob_binary();
    let dir = fresh_temp_dir("native_string_zero_leak");
    let src = r#"
use std::testing::{assert, assert_eq};
use std::ffi::Ffi;

extern "C" {
  fn gob_get_alloc_count() -> i64;
  fn gob_get_live_allocs() -> i64;
}

fn exercise_strings() -> i64 {
  let s = string::with_capacity(16usize)
    .append("alpha")
    .push_char(':')
    .append("β")
    .push_char('🦀');
  let shared = s;
  let s1 = shared.append("-1");
  let s2 = shared.push_char('2');
  assert_eq(s1, "alpha:β🦀-1");
  assert_eq(s2, "alpha:β🦀2");

  let bs = s1.bytes();
  let rt = match string::from_bytes(bs) {
    Ok(v) -> v,
    Err(_) -> "",
  };
  assert_eq(rt, "alpha:β🦀-1");

  let bad: Vec[u8] = [0xEDu8, 0xA0u8, 0x80u8];
  assert_eq(string::from_bytes(bad), Err(ParseError::InvalidUtf8));

  let cs = rt.chars();
  let rt2 = string::from_chars(cs);
  assert_eq(rt2, "alpha:β🦀-1");

  let ls = "x\r\ny\nz\n".lines();
  assert_eq(len(ls), 3usize);
  let sp = "a::b::c".split("::");
  assert_eq(len(sp), 3usize);
  let ws = "  one\t\u{3000}two  ".split_whitespace();
  assert_eq(len(ws), 2usize);
  let tr = "  42  ".trim();
  assert_eq(tr, "42");
  let rp = "foo-bar-foo".replace("foo", "baz");
  assert_eq(rp, "baz-bar-baz");
  assert(rp.contains("bar"));
  assert(rp.starts_with("baz"));
  assert(rp.ends_with("baz"));

  let n = match tr.parse[i64]() {
    Ok(v) -> v,
    Err(_) -> 0,
  };
  let hx = match "ff".parse_radix[u32](16u32) {
    Ok(v) -> v as i64,
    Err(_) -> 0,
  };
  let f = match "1.5e2".parse[f64]() {
    Ok(v) -> v as i64,
    Err(_) -> 0,
  };
  let err_ok = match Failed::catch(|| {
    "bad".parse[i64]().map_err(to_error).or_fail()
  }) {
    Err(e) -> if e.kind == ErrorKind::InvalidData { 1 } else { 0 },
    Ok(_) -> 0,
  };
  n + hx + f + err_ok
}

fn exercise_zero_cap() -> usize {
  let z = string::with_capacity(0usize);
  len(z)
}

fn main() with(Ffi) {
  let alloc_before_z = gob_get_alloc_count();
  let zlen = exercise_zero_cap();
  let alloc_after_z = gob_get_alloc_count();
  assert_eq(zlen, 0usize);
  assert_eq(alloc_after_z, alloc_before_z);

  let live_before = gob_get_live_allocs();
  let total = (0..16).fold(0, |acc, _| acc + exercise_strings());
  let live_after = gob_get_live_allocs();
  assert_eq(total, 16 * (42 + 255 + 150 + 1));
  assert_eq(live_before, 0);
  assert_eq(live_after, 0);
}
"#;
    let path = dir.join("leak_str.gob");
    fs::write(&path, src).expect("write source");
    let out = Command::new(gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("run native zero-leak test");
    assert!(
        out.status.success(),
        "native zero-leak test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_string_from_bytes_m2_steal_parity_and_zero_leak() {
    let gob = gob_binary();
    let dir = fresh_temp_dir("m2_from_bytes");
    let data_file = dir.join("roundtrip.txt");
    let data_file_str = data_file.to_str().unwrap().replace('\\', "/");

    let src = format!(
        r#"use std::collections::vec;
use std::io::Fs;
use std::string;

fn unwrap_s(r: Result[String, ParseError]) -> String {{
  match r {{
    Ok(s) -> s,
    Err(_) -> "ERR",
  }}
}}

fn check_cases() with(Console, Fs) {{
  // 1. Unique heap (rc == 1): ASCII & multi-byte UTF-8 (2, 3, 4-byte)
  let u_ascii: Vec[u8] = [104u8, 101u8, 108u8, 108u8, 111u8];
  assert_eq(unwrap_s(string::from_bytes(u_ascii)), "hello");
  let u_utf8: Vec[u8] = [
    0xC3u8, 0xA9u8,
    0xE3u8, 0x81u8, 0x82u8,
    0xF0u8, 0x9Fu8, 0xA6u8, 0x80u8,
  ];
  assert_eq(unwrap_s(string::from_bytes(u_utf8)), "éあ🦀");

  // 2. Shared (rc >= 2): mutate original after conversion; String must stay unchanged
  let sh: Vec[u8] = [65u8, 66u8, 67u8, 68u8];
  let sh_str = unwrap_s(string::from_bytes(sh));
  let sh2 = sh.set(0usize, 90u8).push(69u8);
  assert_eq(sh_str, "ABCD");
  assert_eq(len(sh2), 5usize);
  assert_eq(sh2[0usize], 90u8);
  assert_eq(sh2[4usize], 69u8);

  // 3. Empty with cap == 0 (null data) and cap > 0 (must free buffer without leak)
  let e0: Vec[u8] = vec::new[u8]();
  assert_eq(unwrap_s(string::from_bytes(e0)), "");
  let e_cap: Vec[u8] = vec::with_capacity[u8](1024usize);
  assert_eq(unwrap_s(string::from_bytes(e_cap)), "");

  // 4. Over-allocated (cap > len): push then pop, check eq/hash/concat
  let ov0: Vec[u8] = vec::with_capacity[u8](256usize);
  let ov1 = (0..10).fold(ov0, |acc, i| acc.push((97 + i) as u8));
  let (ov2, _) = ov1.pop();
  let (ov3, _) = ov2.pop();
  let ov_s = unwrap_s(string::from_bytes(ov3));
  assert_eq(ov_s, "abcdefgh");
  assert_eq(Hash::hash(ov_s), Hash::hash("abcdefgh"));
  assert_eq(string::concat(ov_s, "!"), "abcdefgh!");

  // 5. Odd lengths (1, 3, 5, 7, 9) and boundary bytes (0x00, 0x7F, 2/3/4-byte)
  let b1: Vec[u8] = [0x00u8];
  assert_eq(len(unwrap_s(string::from_bytes(b1))), 1usize);
  let b3: Vec[u8] = [0x7Fu8, 0xC3u8, 0xA9u8];
  assert_eq(len(unwrap_s(string::from_bytes(b3))), 3usize);
  let b5: Vec[u8] = [0x61u8, 0xF0u8, 0x9Fu8, 0xA6u8, 0x80u8];
  assert_eq(unwrap_s(string::from_bytes(b5)), "a🦀");
  let b7: Vec[u8] = [0x61u8, 0x62u8, 0x63u8, 0x64u8, 0xE3u8, 0x81u8, 0x82u8];
  assert_eq(unwrap_s(string::from_bytes(b7)), "abcdあ");
  let b9: Vec[u8] = [0x61u8, 0x62u8, 0x63u8, 0x64u8, 0x65u8, 0x66u8, 0x67u8, 0x68u8, 0x69u8];
  assert_eq(unwrap_s(string::from_bytes(b9)), "abcdefghi");

  // 6. Invalid UTF-8: unique last-use and shared
  let bad_u: Vec[u8] = [0xEDu8, 0xA0u8, 0x80u8];
  assert_eq(string::from_bytes(bad_u), Err(ParseError::InvalidUtf8));
  let bad_sh: Vec[u8] = [0x41u8, 0xFFu8, 0x42u8];
  assert_eq(string::from_bytes(bad_sh), Err(ParseError::InvalidUtf8));
  assert_eq(len(bad_sh), 3usize);
  assert_eq(bad_sh[0usize], 0x41u8);
  assert_eq(bad_sh[1usize], 0xFFu8);
  assert_eq(bad_sh[2usize], 0x42u8);

  // 7. Discarded result inside loop
  let _ = (0..16).fold(0, |acc, i| {{
    let tmp = vec::repeat(65u8, 32usize);
    let _ = string::from_bytes(tmp);
    acc + i
  }});

  // 8. Chained callers: to_ascii_lowercase / to_ascii_uppercase + Fs::read round-trip
  assert_eq(string::to_ascii_lowercase("HeLLo-🦀-あ!"), "hello-🦀-あ!");
  assert_eq(string::to_ascii_uppercase("HeLLo-🦀-あ!"), "HELLO-🦀-あ!");
  let p = path::new("{data_file_str}");
  let _ = Fs::write_string(p, "fs-roundtrip-é🦀");
  let raw_fs = match Fs::read(p) {{
    Ok(v) -> v,
    Err(_) -> vec::new[u8](),
  }};
  assert_eq(unwrap_s(string::from_bytes(raw_fs)), "fs-roundtrip-é🦀");

  // 9. Repeated 1000-iteration loop stress
  let total = (0..1000).fold(0usize, |acc, _| {{
    let buf = vec::repeat(97u8, 64usize);
    acc + len(unwrap_s(string::from_bytes(buf)))
  }});
  assert_eq(total, 64000usize);
  println("M2_OK");
}}

fn main() with(Console, Fs) {{
  check_cases();
}}
"#
    );
    let path = dir.join("m2_cases.gob");
    fs::write(&path, &src).expect("write m2_cases.gob");

    // Native run
    let nat_out = Command::new(&gob)
        .args(["exec", "--no-cache", "--target", "native", path.to_str().unwrap()])
        .output()
        .expect("run native m2_cases");
    assert!(
        nat_out.status.success(),
        "native m2_cases failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&nat_out.stdout),
        String::from_utf8_lossy(&nat_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&nat_out.stdout), "M2_OK\n");

    // WASI run
    let wasi_out = Command::new(&gob)
        .args(["exec", "--no-cache", "--target", "wasi", path.to_str().unwrap()])
        .output()
        .expect("run wasi m2_cases");
    assert!(
        wasi_out.status.success(),
        "wasi m2_cases failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&wasi_out.stdout),
        String::from_utf8_lossy(&wasi_out.stderr)
    );
    assert_eq!(wasi_out.stdout, nat_out.stdout);

    // Core Wasm telemetry check: verify rc == 1 steal allocates ONLY 1 header (no payload alloc!)
    // and __gob_live_allocs == 0 across empty/cap>0/unique/shared/invalid/stress.
    let wasm_src = r#"use std::collections::vec;
use std::string;

fn run_steal_once() -> usize {
  let bs = vec::repeat(65u8, 1024usize);
  match string::from_bytes(bs) {
    Ok(s) -> len(s),
    Err(_) -> 0usize,
  }
}

fn run_shared_once() -> usize {
  let bs = vec::repeat(66u8, 1024usize);
  let n = match string::from_bytes(bs) {
    Ok(s) -> len(s),
    Err(_) -> 0usize,
  };
  n + len(bs)
}

fn run_empty_cap() -> usize {
  let bs: Vec[u8] = vec::with_capacity[u8](1024usize);
  match string::from_bytes(bs) {
    Ok(s) -> len(s),
    Err(_) -> 999usize,
  }
}

fn run_stress() -> usize {
  (0..1000).fold(0usize, |acc, _| acc + run_steal_once())
}

fn main() with(Console) {
  println("{run_steal_once()},{run_shared_once()},{run_empty_cap()},{run_stress()}");
}
"#;
    let wasm_gob = dir.join("m2_wasm_tel.gob");
    let wasm_out = dir.join("m2_wasm_tel.wasm");
    fs::write(&wasm_gob, wasm_src).expect("write m2_wasm_tel.gob");
    let build = Command::new(&gob)
        .args([
            "build",
            "--target",
            "wasi",
            "--reactor",
            "--export",
            "run_steal_once,run_shared_once,run_empty_cap,run_stress",
            wasm_gob.to_str().unwrap(),
            "-o",
            wasm_out.to_str().unwrap(),
        ])
        .output()
        .expect("build reactor wasm");
    assert!(
        build.status.success(),
        "reactor wasm build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let wasm_bytes = fs::read(&wasm_out).expect("read reactor wasm");
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(&engine, &wasm_bytes).expect("compile wasm");
    let mut linker = wasmtime::Linker::<()>::new(&engine);
    linker
        .func_wrap("wasi_snapshot_preview1", "proc_exit", |_: i32| -> Result<(), wasmtime::Error> {
            Err(wasmtime::Error::msg("proc_exit"))
        })
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |_: i32, _: i32, _: i32, _: i32| -> i32 { 0 },
        )
        .expect("fd_write");
    let mut store = wasmtime::Store::new(&engine, ());
    let inst = linker.instantiate(&mut store, &module).expect("instantiate");
    let alloc_count = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .expect("__gob_alloc_count");
    let live_allocs = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let run_steal = inst
        .get_typed_func::<(), i64>(&mut store, "run_steal_once")
        .expect("run_steal_once");
    let run_shared = inst
        .get_typed_func::<(), i64>(&mut store, "run_shared_once")
        .expect("run_shared_once");
    let run_empty_cap = inst
        .get_typed_func::<(), i64>(&mut store, "run_empty_cap")
        .expect("run_empty_cap");
    let run_stress = inst
        .get_typed_func::<(), i64>(&mut store, "run_stress")
        .expect("run_stress");

    let live0 = live_allocs.call(&mut store, ()).unwrap();
    let a0 = alloc_count.call(&mut store, ()).unwrap();
    assert_eq!(run_steal.call(&mut store, ()).unwrap(), 1024);
    let a1 = alloc_count.call(&mut store, ()).unwrap();
    let live1 = live_allocs.call(&mut store, ()).unwrap();
    // Steal path: Vec hdr + Vec data + stolen String hdr + Ok(s) enum box = 4 (NO 2nd payload!)
    let steal_allocs = a1 - a0;
    assert_eq!(steal_allocs, 4, "expected 4 allocs (Vec hdr + data + stolen String hdr + Ok box, NO payload copy), got {steal_allocs}");
    assert_eq!(live1, live0, "unique steal leaked");

    let a2 = alloc_count.call(&mut store, ()).unwrap();
    assert_eq!(run_shared.call(&mut store, ()).unwrap(), 2048);
    let a3 = alloc_count.call(&mut store, ()).unwrap();
    let live2 = live_allocs.call(&mut store, ()).unwrap();
    // Shared path: Vec hdr + Vec data + String hdr + String data copy + Ok(s) enum box = 5 (steal + 1 payload copy!)
    let shared_allocs = a3 - a2;
    assert_eq!(shared_allocs, 5, "expected 5 allocs (Vec hdr + data + copied String hdr + data + Ok box), got {shared_allocs}");
    assert_eq!(shared_allocs - steal_allocs, 1, "shared path must allocate exactly 1 more block (payload copy)");
    assert_eq!(live2, live0, "shared copy leaked");

    assert_eq!(run_empty_cap.call(&mut store, ()).unwrap(), 0);
    assert_eq!(live_allocs.call(&mut store, ()).unwrap(), live0, "empty cap>0 leaked");

    assert_eq!(run_stress.call(&mut store, ()).unwrap(), 1_024_000);
    assert_eq!(live_allocs.call(&mut store, ()).unwrap(), live0, "1000-iter stress leaked");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_string_bytes_m2_steal_parity_and_zero_leak() {
    let gob = gob_binary();
    let dir = fresh_temp_dir("m2_bytes_steal");

    let src = r#"use std::collections::vec;
use std::string;

fn unwrap_s(r: Result[String, ParseError]) -> String {
  match r {
    Ok(s) -> s,
    Err(_) -> "ERR",
  }
}

fn make_heap_str(seed: u8, n: usize) -> String {
  unwrap_s(string::from_bytes(vec::repeat(seed, n)))
}

fn main() with(Console) {
  // 1. Unique heap String (rc == 1): ASCII & multi-byte UTF-8
  let u_ascii = string::append(string::with_capacity(64usize), "hello");
  let bu = string::bytes(u_ascii);
  assert_eq(len(bu), 5usize);
  assert_eq(bu[0usize], 104u8);
  assert_eq(bu[4usize], 111u8);
  let u_utf8 = string::append(string::with_capacity(64usize), "éあ🦀");
  let bu8 = string::bytes(u_utf8);
  assert_eq(len(bu8), 9usize);
  assert_eq(bu8[0usize], 0xC3u8);
  assert_eq(bu8[2usize], 0xE3u8);
  assert_eq(bu8[5usize], 0xF0u8);

  // 2. Shared heap String (rc >= 2): mutate returned Vec[u8]; String must stay unchanged
  let sh = make_heap_str(65u8, 4usize);
  let sh_b = string::bytes(sh).set(0usize, 90u8).push(69u8);
  assert_eq(sh, "AAAA");
  assert_eq(len(sh_b), 5usize);
  assert_eq(sh_b[0usize], 90u8);
  assert_eq(sh_b[4usize], 69u8);

  // 3. Static / immortal literals (rc == -1): ASCII, multi-byte UTF-8, empty ""
  let lit_ok = (0..16).fold(0usize, |acc, _| {
    let b1 = string::bytes("hello").set(0usize, 88u8);
    let b2 = string::bytes("éあ🦀").push(33u8);
    let b3 = string::bytes("");
    assert_eq(b1[0usize], 88u8);
    assert_eq("hello", "hello");
    assert_eq(len(b2), 10usize);
    assert_eq(len(b3), 0usize);
    acc + len(b1) + len(b2) + len(b3)
  });
  assert_eq(lit_ok, 16usize * 15usize);

  // 4. Empty heap String (cap == 0 and cap > 0)
  let e0 = string::with_capacity(0usize);
  assert_eq(len(string::bytes(e0)), 0usize);
  let e_cap = string::with_capacity(1024usize);
  assert_eq(len(string::bytes(e_cap)), 0usize);

  // 5. Over-allocated heap String (cap > len): steal, read, set & push past cap
  let ov = string::append(string::with_capacity(8usize), "abc");
  let ov_b0 = string::bytes(ov).set(0usize, 65u8);
  let ov_b1 = (0..16).fold(ov_b0, |acc, i| acc.push((66 + i) as u8));
  assert_eq(len(ov_b1), 19usize);
  assert_eq(ov_b1[0usize], 65u8);
  assert_eq(ov_b1[18usize], 81u8);

  // 6. Odd lengths (1, 3, 5, 7, 9) and boundary bytes (0x00, 0x7F, UTF-8)
  let b1 = string::bytes(unwrap_s(string::from_bytes([0x00u8])));
  assert_eq(len(b1), 1usize);
  assert_eq(b1[0usize], 0x00u8);
  let b3 = string::bytes(unwrap_s(string::from_bytes([0x7Fu8, 0xC3u8, 0xA9u8])));
  assert_eq(len(b3), 3usize);
  assert_eq(b3[0usize], 0x7Fu8);
  let b5 = string::bytes(string::append(string::with_capacity(16usize), "a🦀"));
  assert_eq(len(b5), 5usize);
  let b7 = string::bytes(string::append(string::with_capacity(16usize), "abcdあ"));
  assert_eq(len(b7), 7usize);
  let b9 = string::bytes(string::append(string::with_capacity(16usize), "abcdefghi"));
  assert_eq(len(b9), 9usize);

  // 7. Full Phase 1 + Phase 2 round-trip (unique & shared)
  let rt0: Vec[u8] = vec::repeat(70u8, 32usize);
  let rt_s = unwrap_s(string::from_bytes(rt0));
  let rt_b = string::bytes(rt_s).set(0usize, 71u8).push(72u8);
  assert_eq(len(rt_b), 33usize);
  assert_eq(rt_b[0usize], 71u8);
  assert_eq(rt_b[32usize], 72u8);

  let sh0: Vec[u8] = vec::repeat(75u8, 8usize);
  let sh_s = unwrap_s(string::from_bytes(sh0));
  let sh_b2 = string::bytes(sh_s).set(0usize, 76u8);
  assert_eq(sh0[0usize], 75u8);
  assert_eq(sh_s, "KKKKKKKK");
  assert_eq(sh_b2[0usize], 76u8);

  // 8. Fused pipeline regression (SourceLoop::StringBytes)
  let fused_sum = string::bytes("ABC").fold(0u32, |acc, b| acc + (b as u32));
  assert_eq(fused_sum, 198u32);
  let fused_cnt = string::bytes("a1b2c3").filter(|b| b >= b'0' && b <= b'9').count();
  assert_eq(fused_cnt, 3usize);

  // 9. Discarded result + 1000-iteration loop stress
  let _ = (0..16).fold(0, |acc, i| {
    let tmp = make_heap_str(90u8, 32usize);
    let _ = string::bytes(tmp);
    acc + i
  });
  let total = (0..1000).fold(0usize, |acc, _| {
    let s = make_heap_str(97u8, 64usize);
    acc + len(string::bytes(s))
  });
  assert_eq(total, 64000usize);
  println("M2_P2_OK");
}
"#;

    let path = dir.join("m2_p2_cases.gob");
    fs::write(&path, src).expect("write m2_p2_cases.gob");

    // Verify fused pipeline still uses SourceLoop::StringBytes (zero U8VecFromString in fused helper)
    let fused_src = r#"use std::string;
fn fused_only(s: String) -> usize {
  s.bytes().filter(|b| b >= b'0' && b <= b'9').count()
}
fn main() with(Console) {
  println("{fused_only("a1b2c3")}");
}
"#;
    let fused_path = dir.join("m2_p2_fused.gob");
    fs::write(&fused_path, fused_src).expect("write m2_p2_fused.gob");
    let emit_ir = Command::new(gob)
        .args(["build", "--target", "wasi", "--emit-ir", fused_path.to_str().unwrap()])
        .output()
        .expect("emit ir fused");
    assert!(emit_ir.status.success(), "emit ir failed: {}", String::from_utf8_lossy(&emit_ir.stderr));
    let ir_text = String::from_utf8_lossy(&emit_ir.stdout);
    assert!(
        !ir_text.contains("U8VecFromString"),
        "fused s.bytes().filter().count() must keep SourceLoop::StringBytes, not emit U8VecFromString"
    );

    // Native run
    let nat_out = Command::new(gob)
        .args(["exec", "--no-cache", "--target", "native", path.to_str().unwrap()])
        .output()
        .expect("run native m2_p2_cases");
    assert!(
        nat_out.status.success(),
        "native m2_p2_cases failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&nat_out.stdout),
        String::from_utf8_lossy(&nat_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&nat_out.stdout), "M2_P2_OK\n");

    // WASI run
    let wasi_out = Command::new(gob)
        .args(["exec", "--no-cache", "--target", "wasi", path.to_str().unwrap()])
        .output()
        .expect("run wasi m2_p2_cases");
    assert!(
        wasi_out.status.success(),
        "wasi m2_p2_cases failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&wasi_out.stdout),
        String::from_utf8_lossy(&wasi_out.stderr)
    );
    assert_eq!(wasi_out.stdout, nat_out.stdout);

    // Core Wasm reactor telemetry check: prove rc == 1 steal allocates 1 fewer block than rc >= 2
    // and __gob_live_allocs stays exact across empty cap > 0, static literals, round-trip, and stress.
    let wasm_src = r#"use std::collections::vec;
use std::string;

fn run_steal_once() -> usize {
  let s = match string::from_bytes(vec::repeat(65u8, 1024usize)) {
    Ok(v) -> v,
    Err(_) -> "",
  };
  len(string::bytes(s))
}

fn run_shared_once() -> usize {
  let s = match string::from_bytes(vec::repeat(66u8, 1024usize)) {
    Ok(v) -> v,
    Err(_) -> "",
  };
  len(string::bytes(s)) + len(s)
}

fn run_empty_cap() -> usize {
  let s = string::with_capacity(1024usize);
  len(string::bytes(s))
}

fn run_static_lit() -> usize {
  len(string::bytes("hello-🦀-あ!"))
}

fn run_stress() -> usize {
  (0..1000).fold(0usize, |acc, _| acc + run_steal_once())
}

fn main() with(Console) {
  println("{run_steal_once()},{run_shared_once()},{run_empty_cap()},{run_static_lit()},{run_stress()}");
}
"#;
    let wasm_gob = dir.join("m2_p2_wasm_tel.gob");
    let wasm_out = dir.join("m2_p2_wasm_tel.wasm");
    fs::write(&wasm_gob, wasm_src).expect("write m2_p2_wasm_tel.gob");
    let build = Command::new(gob)
        .args([
            "build",
            "--target",
            "wasi",
            "--reactor",
            "--export",
            "run_steal_once,run_shared_once,run_empty_cap,run_static_lit,run_stress",
            wasm_gob.to_str().unwrap(),
            "-o",
            wasm_out.to_str().unwrap(),
        ])
        .output()
        .expect("build reactor wasm");
    assert!(
        build.status.success(),
        "reactor wasm build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let wasm_bytes = fs::read(&wasm_out).expect("read reactor wasm");
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(&engine, &wasm_bytes).expect("compile wasm");
    let mut linker = wasmtime::Linker::<()>::new(&engine);
    linker
        .func_wrap("wasi_snapshot_preview1", "proc_exit", |_: i32| -> Result<(), wasmtime::Error> {
            Err(wasmtime::Error::msg("proc_exit"))
        })
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |_: i32, _: i32, _: i32, _: i32| -> i32 { 0 },
        )
        .expect("fd_write");
    let mut store = wasmtime::Store::new(&engine, ());
    let inst = linker.instantiate(&mut store, &module).expect("instantiate");
    let alloc_count = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .expect("__gob_alloc_count");
    let live_allocs = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let run_steal = inst
        .get_typed_func::<(), i64>(&mut store, "run_steal_once")
        .expect("run_steal_once");
    let run_shared = inst
        .get_typed_func::<(), i64>(&mut store, "run_shared_once")
        .expect("run_shared_once");
    let run_empty_cap = inst
        .get_typed_func::<(), i64>(&mut store, "run_empty_cap")
        .expect("run_empty_cap");
    let run_static_lit = inst
        .get_typed_func::<(), i64>(&mut store, "run_static_lit")
        .expect("run_static_lit");
    let run_stress = inst
        .get_typed_func::<(), i64>(&mut store, "run_stress")
        .expect("run_stress");

    let live0 = live_allocs.call(&mut store, ()).unwrap();
    let a0 = alloc_count.call(&mut store, ()).unwrap();
    assert_eq!(run_steal.call(&mut store, ()).unwrap(), 1024);
    let a1 = alloc_count.call(&mut store, ()).unwrap();
    let live1 = live_allocs.call(&mut store, ()).unwrap();
    let steal_allocs = a1 - a0;
    // Phase 1 + Phase 2 round-trip: Vec0(hdr+data) + Str hdr + Ok box + Vec1 hdr = 5 allocs (NO 2nd payload!)
    assert_eq!(steal_allocs, 5, "expected 5 allocs on unique round-trip steal, got {steal_allocs}");
    assert_eq!(live1, live0, "unique steal leaked");

    let a2 = alloc_count.call(&mut store, ()).unwrap();
    assert_eq!(run_shared.call(&mut store, ()).unwrap(), 2048);
    let a3 = alloc_count.call(&mut store, ()).unwrap();
    let live2 = live_allocs.call(&mut store, ()).unwrap();
    let shared_allocs = a3 - a2;
    assert_eq!(shared_allocs, 6, "expected 6 allocs on shared string::bytes copy, got {shared_allocs}");
    assert_eq!(shared_allocs - steal_allocs, 1, "shared path must allocate exactly 1 more block (payload copy)");
    assert_eq!(live2, live0, "shared copy leaked");

    assert_eq!(run_empty_cap.call(&mut store, ()).unwrap(), 0);
    assert_eq!(live_allocs.call(&mut store, ()).unwrap(), live0, "empty cap>0 leaked");

    assert_eq!(run_static_lit.call(&mut store, ()).unwrap(), 15);
    assert_eq!(live_allocs.call(&mut store, ()).unwrap(), live0, "static literal leaked");

    assert_eq!(run_stress.call(&mut store, ()).unwrap(), 1_024_000);
    assert_eq!(live_allocs.call(&mut store, ()).unwrap(), live0, "1000-iter stress leaked");

    let _ = fs::remove_dir_all(&dir);
}
