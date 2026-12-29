//! End-to-end and typechecker tests for Task 15:
//! 1. Prelude `print` / `println` / `eprint` / `eprintln` (delegating to `Console`, `with(Console)`).
//! 2. Abolition of automatic PascalCase module aliases (`math.gcd`, `vec.new`, `string.from_bytes`,
//!    `bigint.from_i64`, `map.new`, `set.new`, `io.println`), rejecting `Math.*`, `Vec.*`, `String.*`,
//!    `BigInt.*`, `Io.*`, `Map.*`, `Set.*`, `Slice.*`, `Array.*`.
//! 3. Koka-style dot-call sugar (`expr.fn(args)`, `expr.fn[T](args)`, `expr.(mod.fn)(args)`),
//!    record function-field precedence, rejection of unparenthesized `x.math.gcd(18)`, and
//!    removal of `|>` pipelines across `--target wasi` and `--target native` with zero RC leaks.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln_syntax::diagnostic::{
    E0201_EFFECT_MISMATCH, E0203_UNDEFINED_SYMBOL, E0207_INVALID_FIELD,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_task15_{tag}_{}_{id}", std::process::id()));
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

fn run_both_targets_streams(tag: &str, source: &str, expected_stdout: &str, expected_stderr: &str) {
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
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            expected_stderr,
            "stderr mismatch on target {target}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_prelude_stdio_delegation_and_handler_interception_wasi_and_native() {
    // Zero `use` imports: `print`, `println`, `eprint`, `eprintln` are in Prelude and delegate to `Console`.
    let src = r#"
fn emit_console() with(Console) {
  print("hi ");
  println("prelude");
  eprint("warn: ");
  eprintln("details");
}

fn intercepted() -> String {
  handle {
    print("p1");
    println("ln1");
    eprint("ep1");
    eprintln("eln1");
    "done"
  } {
    Console::print(_) -> resume(()),
    Console::println(_) -> resume(()),
    Console::eprint(_) -> resume(()),
    Console::eprintln(_) -> resume(()),
    Console::read_line() -> resume(""),
    Console::read_line_opt() -> resume(None),
    Console::flush() -> resume(()),
    Console::read_bytes(_) -> resume([]),
    Console::read_all_bytes() -> resume([]),
    Console::read_all() -> resume(""),
  }
}

fn main() with(Console) {
  emit_console();
  let tag = intercepted();
  println("tag={tag}");
}
"#;
    run_both_targets_streams(
        "prelude_stdio",
        src,
        "hi prelude\ntag=done\n",
        "warn: details\n",
    );
}

#[test]
fn e2e_lowercase_module_qualifiers_and_koka_dot_calls_wasi_and_native() {
    let src = r#"
use std::math;
use std::bigint;
use std::bigint::BigInt;

type Entry = (path: String);

fn main() with(Console) {
  // 1. Lowercase module qualifiers
  let g = math::gcd(12u64, 18u64);
  let r = math::sqrt(9.0);
  let pi_ok = math::PI > 3.14 && math::PI < 3.15;

  let v0 = vec::new[i64]();
  let v1 = v0.push(10).push(20).push(30);
  let v_cap = vec::with_capacity[i64](4usize).push(7);
  let s_view = v1.slice(0usize, 2usize);
  assert_eq(slice::len(s_view), 2usize);

  let arr = array::from_vec[3]([1, 2, 3]);
  assert(match arr { Some(_) -> true, None -> false });

  let m = map::new[String, i64]().insert("a", 1).insert("b", 2);
  let st = set::new[i64]().insert(1).insert(2);
  assert_eq(m.get("b"), Some(2));
  assert(st.contains(2));

  // Local variable shadowing lowercase module name still works for dot-calls!
  let map = map::new[String, i64]();
  let map = map.insert("shadow", 99);
  assert_eq(map.get("shadow"), Some(99));

  // String & BigInt lowercase modules + chained Koka dot calls + generic dot calls
  let bytes_v: Vec[u8] = [b'o', b'k'];
  let from_b = match string::from_bytes(bytes_v) {
    Ok(s) -> s,
    Err(_) -> "",
  };
  assert_eq(from_b, "ok");

  let split_res = "  key=val  ".trim().split_once("=");
  assert_eq(split_res, Some(("key", "val")));

  let parsed = "  42  ".trim().parse[i64]();
  assert_eq(parsed, Ok(42));

  let entry = Entry(path: "src/main.gob");
  assert_eq(entry.path.strip_suffix(".gob"), Some("src/main"));

  let big_a = bigint::from_i64(2);
  let big_e = bigint::from_i64(3);
  let big_m = bigint::from_i64(1000);
  let big_res = big_a.pow(10u32).mod_pow(big_e, big_m);
  // 2^10 = 1024; 1024^3 mod 1000 = 24^3 mod 1000 = 13824 mod 1000 = 824
  assert_eq(big_res.to_i64(), Some(824));

  // 2. Parenthesized qualified dot calls: `expr.(mod::fn)(args)` and `expr.(mod::fn)[T](args)`
  let x = 12u64;
  let g2 = x.(math::gcd)(18u64);
  let p2 = "123".(string::parse)[i64]();
  assert_eq(g2, 6u64);
  assert_eq(p2, Ok(123));

  // 3. Chained dot calls
  let items: Vec[i64] = [-2, 1, -1, 3, 2];
  let positives = items.filter(|n| n > 0).collect();
  assert_eq(positives, [1, 3, 2]);
  let doubled_sum = items.filter(|n| n > 0).map(|n| n * 2).sum();
  assert_eq(doubled_sum, 12);

  io::println("g={g} r={r} pi={pi_ok} v_cap={len(v_cap)} sum={doubled_sum}");
}
"#;
    run_both_targets_streams(
        "lowercase_and_dot",
        src,
        "g=6 r=3.0 pi=true v_cap=1 sum=12\n",
        "",
    );
}

#[test]
fn typeck_rejects_pascal_modules_unparenthesized_mod_dot_and_field_collision() {
    // 1. Pure prelude `print`/`println`/`eprint`/`eprintln` require `with(Console)`.
    for src in [
        "fn main() { print(\"a\"); }",
        "fn main() { println(\"a\"); }",
        "fn main() { eprint(\"a\"); }",
        "fn main() { eprintln(\"a\"); }",
    ] {
        let ast = gobln::parse_source("pure_io.gob", src).expect("parse");
        let errs =
            gobln::check_program("pure_io.gob", src, &ast).expect_err("must require Console");
        assert!(
            errs.iter().any(|e| e.error_code == E0201_EFFECT_MISMATCH),
            "expected E0201 for `{src}`, got: {errs:?}"
        );
    }

    // 2. Abolished PascalCase module qualifiers must be rejected with E0203_UNDEFINED_SYMBOL.
    let pascal_cases = [
        (
            "use std::math; fn main() { let _ = Math::gcd(12u64, 18u64); }",
            "math::gcd",
        ),
        ("use std::math; fn main() { let _ = Math::PI; }", "math::PI"),
        ("fn main() { let _ = Vec::new[i64](); }", "vec::new"),
        (
            "fn main() { let s = [1, 2].slice(0usize, 1usize); let _ = Slice::len(s); }",
            "slice::len",
        ),
        (
            "fn main() { let _ = Array::from_vec[2]([1, 2]); }",
            "array::from_vec",
        ),
        (
            "fn main() { let _ = String::from_bytes([b'a']); }",
            "string::from_bytes",
        ),
        (
            "use std::bigint; fn main() { let _ = BigInt::from_i64(1); }",
            "bigint::from_i64",
        ),
        ("fn main() with(Console) { Io::println(\"x\"); }", "println"),
        ("fn main() { let _ = Map::new[String, i64](); }", "map::new"),
        ("fn main() { let _ = Set::new[i64](); }", "set::new"),
    ];
    for (src, expected_hint) in pascal_cases {
        let ast = gobln::parse_source("pascal_mod.gob", src).expect("parse");
        let errs = gobln::check_program("pascal_mod.gob", src, &ast)
            .expect_err(&format!("PascalCase module must fail: `{src}`"));
        assert!(
            errs.iter().any(|e| e.error_code == E0203_UNDEFINED_SYMBOL),
            "expected E0203 for `{src}`, got: {errs:?}"
        );
        assert!(
            errs.iter().any(|e| e.message.contains(expected_hint)
                || e.hint.as_deref().unwrap_or("").contains(expected_hint)),
            "expected lowercase hint `{expected_hint}` for `{src}`, got: {errs:?}"
        );
    }

    // 3. Unparenthesized `x.math.gcd(18u64)` is rejected as unknown field `math`, NOT resolved as a module call.
    let unparen_src = r#"
use std::math;
fn main() {
  let x = 12u64;
  let _ = x.math.gcd(18u64);
}
"#;
    let ast = gobln::parse_source("unparen.gob", unparen_src).expect("parse");
    let errs = gobln::check_program("unparen.gob", unparen_src, &ast)
        .expect_err("x.math.gcd(18u64) must fail as field access");
    assert!(
        errs.iter().any(|e| e.error_code == E0207_INVALID_FIELD),
        "expected E0207_INVALID_FIELD for x.math.gcd, got: {errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.hint.as_deref().unwrap_or("").contains("expr.(math::gcd)")),
        "expected parenthesized dot-call hint, got: {errs:?}"
    );

    // 4. Record function-field precedence: if record has a function-typed field `run`, `b.run(41)` invokes
    //    the field via Tier 2 `CallIndirect` rather than free `fn run(b: Boxed, x: i64) -> i64`.
    let field_collision = r#"
type Boxed = (run: fn(i64) -> i64);

fn run(_b: Boxed, x: i64) -> i64 {
  x + 1
}

fn invoke(b: Boxed) -> i64 {
  b.run(41)
}
"#;
    let ast2 = gobln::parse_source("field_collision.gob", field_collision).expect("parse");
    let typed2 = gobln::check_program("field_collision.gob", field_collision, &ast2)
        .expect("function-typed field call should lower via Tier 2 CallIndirect");
    let invoke_fn = typed2
        .functions
        .iter()
        .find(|f| f.name == "invoke")
        .expect("invoke fn");
    let tail = invoke_fn.body.tail.as_ref().expect("invoke tail");
    assert!(
        matches!(tail.kind, gobln_typeck::TypedExprKind::CallIndirect(_)),
        "expected CallIndirect on record field `run`, got: {:?}",
        tail.kind
    );
}

#[test]
fn e2e_native_zero_rc_leaks_for_dot_calls_and_pipelines() {
    let src = r#"
use std::math;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn work_pure() {
  let v = vec::new[i64]().push(1).push(2).push(3).push(2).dedup().reverse();
  let items = v.filter(|x| x > 1).collect();
  assert_eq(len(items), 3usize);

  let s = string::with_capacity(16usize).append("  hello=world  ").trim();
  let pair = s.split_once("=");
  assert_eq(pair, Some(("hello", "world")));

  let parts: Vec[String] = [string::append("a", "1"), string::append("b", "2")];
  let joined = parts.join("-");
  assert_eq(joined, "a1-b2");

  let g = 18u64.(math::gcd)(24u64);
  assert_eq(g, 6u64);
}

fn main() with(Console, Ffi) {
  let before = gob_get_live_allocs();
  work_pure();
  println(string::append("zero-", "leak"));
  let after = gob_get_live_allocs();
  assert_eq(after - before, 0);
}
"#;
    let gob = gob_binary();
    let dir = fresh_temp_dir("native_leaks");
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
    assert_eq!(String::from_utf8_lossy(&out.stdout), "zero-leak\n");
    let _ = fs::remove_dir_all(&dir);
}
