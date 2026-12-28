//! Unit and end-to-end tests for Task 12: closed traits `Parse` / `ParseRadix`,
//! `ParseError` / `ParseError.to_error`, and `stdlib/string.gob` (`std.string`).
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
                "run",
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
                "run",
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

    // 1. stdlib/string.gob contains zero `pub` keywords and zero `__` internal helpers.
    let string_src = load_stdlib_module_source("std::string")
        .expect("load std::string")
        .expect("std::string");
    assert!(
        !string_src
            .lines()
            .any(|l| l.trim_start().starts_with("pub ")),
        "stdlib/string.gob must not contain `pub`"
    );
    assert!(
        !string_src.contains("__"),
        "stdlib/string.gob must not contain `__*` internal symbols"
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
            "run",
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
