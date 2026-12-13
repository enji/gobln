//! Unit and end-to-end tests for Task 11: Bottom type `!` and `stdlib/sys.gob` (`std.sys` / `Sys`).
//!
//! Verifies `!` parsing, asymmetric coercion, 0-arm match exhaustiveness, `Unreachable` lowering,
//! `Sys` effect enforcement, `Sys.args`/`env`/`exit`/`cwd`/`os`/`arch` across both `--target wasi`
//! and `--target native`, child exit status codes, and zero native memory leaks via `gob_get_live_allocs()`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_syntax::diagnostic::{E0201_EFFECT_MISMATCH, E0202_TYPE_MISMATCH, E0208_INVALID_OPERATION};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
  let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
  let dir = std::env::temp_dir().join(format!("gobln_task11_{tag}_{}_{id}", std::process::id()));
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

fn check_src(src: &str) -> Result<(), Vec<String>> {
  let ast = parse_source("test.gob", src).map_err(|ds| ds.into_iter().map(|d| d.error_code).collect::<Vec<_>>())?;
  check_program("test.gob", src, &ast)
    .map(|_| ())
    .map_err(|ds| ds.into_iter().map(|d| d.error_code).collect::<Vec<_>>())
}

#[test]
fn typeck_bottom_type_and_sys_effect_diagnostics() {
  // 1. Non-diverging functions declared `-> !` must fail with E0202_TYPE_MISMATCH.
  let errs_int = check_src("fn bad() -> ! { 42 }").unwrap_err();
  assert!(
    errs_int.iter().any(|c| c == E0202_TYPE_MISMATCH),
    "expected E0202 for `-> !` returning i64, got {errs_int:?}"
  );

  let errs_unit = check_src("fn bad() -> ! {}").unwrap_err();
  assert!(
    errs_unit.iter().any(|c| c == E0202_TYPE_MISMATCH),
    "expected E0202 for `-> !` returning (), got {errs_unit:?}"
  );

  let errs_partial = check_src(
    "use std.sys.Sys; fn bad(b: bool) -> ! with(Sys) { if b { Sys.exit(1i32) } else { () } }",
  )
  .unwrap_err();
  assert!(
    errs_partial.iter().any(|c| c == E0202_TYPE_MISMATCH),
    "expected E0202 for non-diverging else branch in `-> !`, got {errs_partial:?}"
  );

  // 2. Bottom type `!` is forbidden as a record field type.
  let errs_field = check_src("type Bad = (x: !);").unwrap_err();
  assert!(
    errs_field.iter().any(|c| c == E0208_INVALID_OPERATION),
    "expected E0208 for `!` record field, got {errs_field:?}"
  );

  // 3. Valid diverging `-> !`, 0-arm `match` on `!` and empty enum, and `Result[T, !]`.
  let valid_bottom = r#"
use std.sys.Sys;

enum Empty {}

fn die(b: bool) -> ! with(Sys) {
  if b {
    Sys.exit(1i32)
  } else {
    Sys.exit(2i32)
  }
}

fn absurd(x: !) -> i64 {
  match x {}
}

fn absurd_empty(e: Empty) -> i64 {
  match e {}
}

fn unwrap_infallible(r: Result[i64, !]) -> i64 {
  match r {
    Ok(v) -> v,
  }
}

fn pure_target_info() -> String {
  "{Sys.os()}/{Sys.arch()}"
}
"#;
  assert!(
    check_src(valid_bottom).is_ok(),
    "expected valid `!` / pure Sys.os/arch program to typecheck: {:?}",
    check_src(valid_bottom)
  );

  // 4. Effect enforcement: args, env, cwd, exit all fail without `with(Sys)`.
  for call in [
    "let _ = Sys.args();",
    "let _ = Sys.env(\"PATH\");",
    "let _ = Sys.cwd();",
    "Sys.exit(0i32);",
  ] {
    let src = format!("use std.sys.Sys; fn pure_bad() {{ {call} }}");
    let errs = check_src(&src).unwrap_err();
    assert!(
      errs.iter().any(|c| c == E0201_EFFECT_MISMATCH),
      "expected E0201_EFFECT_MISMATCH for `{call}` without `with(Sys)`, got {errs:?}"
    );
  }
}

#[test]
fn e2e_bottom_type_branch_coercion_wasi_and_native() {
  let src = r#"
use std.testing.assert_eq;
use std.sys.Sys;

fn fatal(code: i32) -> ! with(Sys) {
  Sys.exit(code);
}

fn pick_if(fail: bool) -> i64 with(Sys) {
  if fail {
    fatal(9i32)
  } else {
    123
  }
}

fn pick_if_rev(ok: bool) -> i64 with(Sys) {
  if ok {
    456
  } else {
    Sys.exit(9i32)
  }
}

fn pick_match(opt: Option[i64]) -> i64 with(Sys) {
  match opt {
    Some(v) -> v,
    None -> Sys.exit(9i32),
  }
}

fn pick_match_rev(opt: Option[i64]) -> i64 with(Sys) {
  match opt {
    None -> fatal(9i32),
    Some(v) -> v,
  }
}

fn infallible() -> Result[i64, !] {
  Ok(77)
}

fn main() with(Console, Sys) {
  assert_eq(pick_if(false), 123);
  assert_eq(pick_if_rev(true), 456);
  assert_eq(pick_match(Some(88)), 88);
  assert_eq(pick_match_rev(Some(99)), 99);
  let v = match infallible() {
    Ok(x) -> x,
  };
  assert_eq(v, 77);
  Console.println("bottom_ok");
}
"#;
  let gob = gob_binary();
  let dir = fresh_temp_dir("bottom");
  let path = dir.join("bottom.gob");
  fs::write(&path, src).expect("write source");

  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["run", "--no-cache", "--target", target, path.to_str().unwrap()])
      .output()
      .unwrap_or_else(|e| panic!("gob run --target {target} failed: {e}"));
    assert!(
      out.status.success(),
      "gob run --target {target} failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "bottom_ok\n");
  }
  let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_sys_exit_codes_wasi_and_native() {
  let gob = gob_binary();
  let dir = fresh_temp_dir("exit");

  for (tag, code) in [("exit0", 0i32), ("exit42", 42i32)] {
    let src = format!(
      r#"
use std.sys.Sys;

fn main() with(Console, Sys) {{
  Console.println("before_exit_{code}");
  Sys.exit({code}i32);
}}
"#
    );
    let path = dir.join(format!("{tag}.gob"));
    fs::write(&path, &src).expect("write source");

    for target in ["wasi", "native"] {
      let out = Command::new(gob)
        .args(["run", "--no-cache", "--target", target, path.to_str().unwrap()])
        .output()
        .unwrap_or_else(|e| panic!("gob run --target {target} failed: {e}"));
      assert_eq!(
        out.status.code(),
        Some(code),
        "expected exit code {code} on target {target}, got {:?}\nstdout={}\nstderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
      );
      assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("before_exit_{code}\n"),
        "expected flushed stdout before Sys.exit({code}) on {target}"
      );
    }
  }
  let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_sys_args_env_cwd_os_arch_wasi_and_native() {
  let src = r#"
use std.testing.{assert, assert_eq};
use std.sys.{Sys, args, env, cwd, os, arch};

fn pure_info() -> String {
  "{os()}:{arch()}"
}

fn main() with(Console, Sys) {
  let av = args();
  assert(len(av) >= 4usize);
  assert_eq(av[1usize], "hello");
  assert_eq(av[2usize], "--flag");
  assert_eq(av[3usize], "123");

  assert_eq(env("GOBLN_TASK11_TEST_VAR"), Some("gobln_val_42"));
  assert_eq(Sys.env("GOBLN_TASK11_UNSET_99999"), None);

  let cwd_ok = match cwd() {
    Ok(p) -> !is_empty(p),
    Err(e) -> !is_empty(e),
  };
  assert(cwd_ok);

  assert_eq(Sys.os(), os());
  assert_eq(Sys.arch(), arch());
  Console.println(pure_info());
}
"#;
  let gob = gob_binary();
  let dir = fresh_temp_dir("sys_all");
  let path = dir.join("sys_all.gob");
  fs::write(&path, src).expect("write source");

  let expected_wasi = "wasi:wasm32\n".to_string();
  let expected_native = format!("{}:{}\n", std::env::consts::OS, std::env::consts::ARCH);

  for (target, expected_out) in [("wasi", expected_wasi), ("native", expected_native)] {
    let out = Command::new(gob)
      .env("GOBLN_TASK11_TEST_VAR", "gobln_val_42")
      .env_remove("GOBLN_TASK11_UNSET_99999")
      .args([
        "run",
        "--no-cache",
        "--target",
        target,
        path.to_str().unwrap(),
        "--",
        "hello",
        "--flag",
        "123",
      ])
      .output()
      .unwrap_or_else(|e| panic!("gob run --target {target} failed: {e}"));
    assert!(
      out.status.success(),
      "gob run --target {target} failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&out.stdout),
      expected_out,
      "stdout mismatch on target {target}"
    );
  }
  let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_native_zero_leak_sys_fbip() {
  let src = r#"
use std.testing.{assert, assert_eq};
use std.sys.Sys;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn exercise_sys() -> i64 with(Sys) {
  // 1. Sys.args() returns RC-managed Vec[String]; verify dropping frees all String elements too.
  let argv = Sys.args();
  let n_args = len(argv) as i64;

  // 2. Sys.env() with both static and dynamically built key strings (present & absent).
  let dyn_key = String.append("GOBLN_TASK11_", "LEAK_VAR");
  let found = match Sys.env(dyn_key) {
    Some(v) -> len(v) as i64,
    None -> -1,
  };
  let missing = match Sys.env("GOBLN_TASK11_ABSENT_XYZ") {
    Some(_) -> 1,
    None -> 0,
  };

  // 3. Sys.cwd() returning Ok(path) on native.
  let cwd_len = match Sys.cwd() {
    Ok(p) -> len(p) as i64,
    Err(_) -> 0,
  };

  // 4. Pure target queries (static immortal strings, zero heap allocation).
  let o = Sys.os();
  let a = Sys.arch();
  assert(!is_empty(o));
  assert(!is_empty(a));

  assert(n_args >= 2);
  assert_eq(found, 5);
  assert_eq(missing, 0);
  assert(cwd_len > 0);
  n_args + found + cwd_len
}

fn main() with(Console, Sys, Ffi) {
  let before = gob_get_live_allocs();
  let total = exercise_sys();
  let after = gob_get_live_allocs();
  assert(total > 0);
  assert_eq(after, before);
  Console.println("zero_leak_sys_ok");
}
"#;
  let gob = gob_binary();
  let dir = fresh_temp_dir("sys_leak");
  let path = dir.join("sys_leak.gob");
  fs::write(&path, src).expect("write source");

  let out = Command::new(gob)
    .env("GOBLN_TASK11_LEAK_VAR", "hello")
    .env_remove("GOBLN_TASK11_ABSENT_XYZ")
    .args([
      "run",
      "--no-cache",
      "--target",
      "native",
      path.to_str().unwrap(),
      "--",
      "arg1",
      "arg2",
    ])
    .output()
    .expect("gob run --target native failed");
  assert!(
    out.status.success(),
    "native leak check failed:\nstdout={}\nstderr={}",
    String::from_utf8_lossy(&out.stdout),
    String::from_utf8_lossy(&out.stderr)
  );
  assert_eq!(String::from_utf8_lossy(&out.stdout), "zero_leak_sys_ok\n");
  let _ = fs::remove_dir_all(&dir);
}
