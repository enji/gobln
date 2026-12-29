//! Integration and end-to-end tests for explicit generic type arguments `[T, ...]`
//! on lowercase (`snake_case`) module-qualified function calls:
//! - Single-segment module: `mod_name.func[T](args...)`, `mod_name.func[T, U](args...)`
//! - Nested module path: `a.b.func[T](args...)`, short module qualifier `b.func[T](args...)`,
//!   and aliased module qualifier `use a.b as m; m.func[T](args...)`
//! - Parenthesized dot-call module-qualified calls: `x.(mod_name.func)[T](...)` and `x.(a.b.func)[T](...)`
//! - Stdlib lowercase module-qualified generic calls: `std.string.parse[i64](...)`
//! - Diagnostics for arity mismatch, unsatisfied trait bounds, private generic functions,
//!   and non-generic functions called with explicit type arguments.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, format_diagnostics_json, parse_source};
use gobln_syntax::diagnostic::{
    E0101_UNEXPECTED_TOKEN, E0203_UNDEFINED_SYMBOL, E0206_ARITY_MISMATCH,
    E0303_UNSATISFIED_TRAIT_BOUND,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_mod_generic_{tag}_{}_{id}",
        std::process::id()
    ));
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

fn run_file_on_wasi_and_native(path: &std::path::Path) -> String {
    let gob = gob_binary();
    let mut outputs = Vec::new();
    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args(["exec", "--target", target, path.to_str().unwrap()])
            .output()
            .unwrap_or_else(|e| panic!("gob run --target {target} failed to launch: {e}"));
        assert!(
            out.status.success(),
            "gob run --target {target} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        outputs.push(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    assert_eq!(outputs[0], outputs[1], "wasi and native outputs must match");
    outputs.remove(0)
}

#[test]
fn e2e_module_qualified_generic_calls_wasi_and_native() {
    let dir = fresh_temp_dir("calls");
    let nested_dir = dir.join("a");
    fs::create_dir_all(&nested_dir).expect("create a dir");

    // Single-segment module written without `pub` (canonical Gobln style), mirroring `cmdopt.require_pos[T]`.
    fs::write(
        dir.join("cmdopt.gob"),
        r#"
type SubArgs = (
  entries: Map[String, String],
);

fn new_sub(entries: Map[String, String]) -> SubArgs {
  SubArgs(entries)
}

fn _lookup_raw(sub: SubArgs, key: String) -> Option[String] {
  map::get(sub.entries, key)
}

fn require_pos[T: Parse](sub: SubArgs, key: String) -> Result[T, String] {
  match _lookup_raw(sub, key) {
    None -> Err("missing:{key}"),
    Some(raw) -> match string::parse[T](raw) {
      Ok(v) -> Ok(v),
      Err(_) -> Err("bad:{key}"),
    },
  }
}

fn pick_or[T](opt: Option[T], fallback: T) -> T {
  match opt {
    Some(v) -> v,
    None -> fallback,
  }
}

fn make_pair[T, U](first: T, second: U) -> (T, U) {
  (first, second)
}
"#,
    )
    .expect("write cmdopt.gob");

    // Nested module `a/b.gob` with exported items and an `_`-prefixed internal helper.
    fs::write(
        nested_dir.join("b.gob"),
        r#"
type Holder[T] = (value: T);

fn secret_generic[T](x: T) -> T {
  x
}

fn wrap[T](x: T) -> Holder[T] {
  Holder(secret_generic[T](x))
}

fn unwrap[T](h: Holder[T]) -> T {
  h.value
}

fn zip_pair[T, U](x: T, y: U) -> (T, U) {
  (x, y)
}

fn non_generic(x: i64) -> i64 {
  x + 1
}
"#,
    )
    .expect("write a/b.gob");

    let main_src = r#"
use cmdopt;
use a::b;
use a::b as ab_alias;
use std::string as str_mod;
use std::testing::assert_eq;

fn main() with(Console) {
  let m: Map[String, String] = map::new().insert("port", "8080").insert("flag", "true");
  let sub = cmdopt::new_sub(m);

  // 1. Single-segment module-qualified generic calls: `mod.func[T](args)` and `mod.func[T, U](args)`.
  let port = cmdopt::require_pos[i64](sub, "port");
  let flag = cmdopt::require_pos[bool](sub, "flag");
  let picked = cmdopt::pick_or[String](Some("config.toml"), "default.toml");
  let pair = cmdopt::make_pair[i64, String](42, "ok");

  // 2. Parenthesized dot-call module-qualified generic calls: `x.(mod::func)[T](...)`.
  let port_piped = sub.(cmdopt::require_pos)[i64]("port");

  // 3. Nested module-qualified generic calls: `a.b.func[T](...)`, short `b.func[T](...)`, alias `ab_alias.func[T, U](...)`.
  let h1 = a::b::wrap[String]("hello");
  let v1 = a::b::unwrap[String](h1);
  let h2 = b::wrap[i64](99);
  let v2 = h2.(b::unwrap)[i64]();
  let zp = ab_alias::zip_pair[String, i64]("age", 7);

  // 4. Stdlib lowercase module-qualified generic calls.
  let p1 = std::string::parse[i64]("123");
  let p2 = string::parse[u32]("45");
  let p3 = str_mod::parse[bool]("false");

  assert_eq(port, Ok(8080));
  assert_eq(flag, Ok(true));
  assert_eq(picked, "config.toml");
  assert_eq(pair.0, 42);
  assert_eq(pair.1, "ok");
  assert_eq(port_piped, Ok(8080));
  assert_eq(v1, "hello");
  assert_eq(v2, 99);
  assert_eq(zp.0, "age");
  assert_eq(zp.1, 7);
  assert_eq(p1, Ok(123));
  assert_eq(p2, Ok(45u32));
  assert_eq(p3, Ok(false));

  Console::println("mod-generic-ok:{picked}:{v1}:{v2}:{zp.0}:{zp.1}");
}
"#;

    let main_path = dir.join("main.gob");
    fs::write(&main_path, main_src).expect("write main.gob");

    let ast = parse_source(main_path.to_str().unwrap(), main_src)
        .unwrap_or_else(|d| panic!("parse failed:\n{}", format_diagnostics_json(&d)));
    let _typed = check_program(main_path.to_str().unwrap(), main_src, &ast)
        .unwrap_or_else(|d| panic!("typeck failed:\n{}", format_diagnostics_json(&d)));

    let output = run_file_on_wasi_and_native(&main_path);
    assert_eq!(output, "mod-generic-ok:config.toml:hello:99:age:7");

    // Verify error cases for module-qualified generic calls.
    // A. Wrong type argument arity (`E0206_ARITY_MISMATCH`).
    let bad_arity_src = r#"
use cmdopt;
fn main() {
  let _ = cmdopt::make_pair[i64](1, "two");
}
"#;
    let bad_arity_path = dir.join("bad_arity.gob");
    fs::write(&bad_arity_path, bad_arity_src).expect("write bad_arity.gob");
    let ast = parse_source(bad_arity_path.to_str().unwrap(), bad_arity_src).unwrap();
    let errs = check_program(bad_arity_path.to_str().unwrap(), bad_arity_src, &ast)
        .expect_err("wrong type-arg count must fail");
    assert!(
        errs.iter().any(|e| e.error_code == E0206_ARITY_MISMATCH),
        "expected E0206_ARITY_MISMATCH, got: {errs:?}"
    );

    // B. Unsatisfied trait bound on module-qualified generic call (`E0303_UNSATISFIED_TRAIT_BOUND`).
    let bad_bound_src = r#"
use cmdopt;
fn main() {
  let m: Map[String, String] = map::new();
  let sub = cmdopt::new_sub(m);
  let _ = cmdopt::require_pos[Vec[i64]](sub, "xs");
}
"#;
    let bad_bound_path = dir.join("bad_bound.gob");
    fs::write(&bad_bound_path, bad_bound_src).expect("write bad_bound.gob");
    let ast = parse_source(bad_bound_path.to_str().unwrap(), bad_bound_src).unwrap();
    let errs = check_program(bad_bound_path.to_str().unwrap(), bad_bound_src, &ast)
        .expect_err("unsatisfied Parse bound must fail");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303_UNSATISFIED_TRAIT_BOUND, got: {errs:?}"
    );

    // C. With no `pub` visibility keyword, all functions in an imported module are accessible;
    //    missing/unimported functions still fail with `E0203_UNDEFINED_SYMBOL`.
    let priv_src = r#"
use a::b;
fn main() {
  let _ = a::b::secret_generic[i64](42);
}
"#;
    let priv_path = dir.join("priv_generic.gob");
    fs::write(&priv_path, priv_src).expect("write priv_generic.gob");
    let ast = parse_source(priv_path.to_str().unwrap(), priv_src).unwrap();
    check_program(priv_path.to_str().unwrap(), priv_src, &ast)
        .expect("imported module generic fn must be accessible without `pub`");

    let missing_src = r#"
use a::b;
fn main() {
  let _ = a::b::nonexistent_generic[i64](42);
}
"#;
    let missing_path = dir.join("missing_generic.gob");
    fs::write(&missing_path, missing_src).expect("write missing_generic.gob");
    let ast_m = parse_source(missing_path.to_str().unwrap(), missing_src).unwrap();
    let errs = check_program(missing_path.to_str().unwrap(), missing_src, &ast_m)
        .expect_err("missing generic fn must be rejected");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0203_UNDEFINED_SYMBOL),
        "expected E0203_UNDEFINED_SYMBOL, got: {errs:?}"
    );

    // D. Calling a non-generic module-qualified function with type arguments (`E0206_ARITY_MISMATCH`).
    let nongen_src = r#"
use a::b;
fn main() {
  let _ = a::b::non_generic[i64](1);
}
"#;
    let nongen_path = dir.join("nongen.gob");
    fs::write(&nongen_path, nongen_src).expect("write nongen.gob");
    let ast = parse_source(nongen_path.to_str().unwrap(), nongen_src).unwrap();
    let errs = check_program(nongen_path.to_str().unwrap(), nongen_src, &ast)
        .expect_err("type args on non-generic fn must fail");
    assert!(
        errs.iter().any(|e| e.error_code == E0206_ARITY_MISMATCH),
        "expected E0206_ARITY_MISMATCH, got: {errs:?}"
    );

    // E. Postfix `[T]` without `(...)` fails in parser with clear `E0101_UNEXPECTED_TOKEN`.
    let non_call_src = r#"
use cmdopt;
fn main() {
  let _ = cmdopt::require_pos[String];
}
"#;
    let errs = parse_source("non_call.gob", non_call_src)
        .expect_err("non-call postfix [String] must fail");
    assert!(
        errs.iter().any(|e| e.error_code == E0101_UNEXPECTED_TOKEN),
        "expected E0101_UNEXPECTED_TOKEN, got: {errs:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}
