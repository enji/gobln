//! Dual-backend (LLVM Native + WASI) parity tests for `requires`/`ensures` contracts
//! and `handle`/`resume` effect handlers.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_contracts_handle_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("GOB_BIN") {
            return PathBuf::from(p);
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let release = dir.join("target/release/gob");
        if release.is_file() {
            return release;
        }
        dir.join("target/debug/gob")
    })
}

fn run_exec(src: &PathBuf, target: &str) -> std::process::Output {
    Command::new(gob_binary())
        .args(["exec", "--no-cache", "--target", target, src.to_str().unwrap()])
        .output()
        .expect("run gob exec")
}

#[test]
fn contracts_pass_fail_multi_early_return_and_failed_skip_parity() {
    let dir = fresh_temp_dir("contracts");

    // 1. Passing `requires` / `ensures` on scalar, unit, and String results.
    let pass_src = dir.join("pass.gob");
    fs::write(
        &pass_src,
        r#"
fn div_pos(a: i64, b: i64) -> i64
  requires b > 0
  ensures result >= 0
{ a / b }

fn unit_ok(x: i64)
  requires x >= 0
  ensures result == ()
{ let _ = x; }

fn non_empty(s: String) -> String
  ensures len(result) > 0usize
{ s }

fn main() with(Console) {
  unit_ok(1);
  Console::println("{div_pos(10, 2)}|{non_empty("ok")}");
}
"#,
    )
    .unwrap();
    for tgt in ["llvm", "wasi"] {
        let out = run_exec(&pass_src, tgt);
        assert!(
            out.status.success(),
            "target={tgt} failed:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "5|ok\n");
    }

    // 2. Failing `requires` (exit 102 and identical stderr message across Native & WASI).
    let req_fail = dir.join("req_fail.gob");
    fs::write(
        &req_fail,
        r#"
fn f(x: i64) -> i64
  requires x > 0
  requires (100 / x) > 0
{ x }
fn main() with(Console) { Console::println("{f(0)}"); }
"#,
    )
    .unwrap();
    let req_llvm = run_exec(&req_fail, "llvm");
    let req_wasi = run_exec(&req_fail, "wasi");
    assert_eq!(req_llvm.status.code(), Some(102));
    assert_eq!(req_wasi.status.code(), Some(102));
    assert_eq!(req_llvm.stderr, req_wasi.stderr);
    let req_err = String::from_utf8_lossy(&req_llvm.stderr);
    assert!(
        req_err.contains("contract violation: `requires x > 0` failed in `f`"),
        "unexpected stderr: {req_err}"
    );

    // 3. Multiple `ensures` clauses failing on second clause (exit 102, identical stderr).
    let ens_fail = dir.join("ens_fail.gob");
    fs::write(
        &ens_fail,
        r#"
fn clamp_pos(x: i64) -> i64
  requires x >= 0
  requires x <= 100
  ensures result >= 0
  ensures result < 50
{ x }
fn main() with(Console) { Console::println("{clamp_pos(75)}"); }
"#,
    )
    .unwrap();
    let ens_llvm = run_exec(&ens_fail, "llvm");
    let ens_wasi = run_exec(&ens_fail, "wasi");
    assert_eq!(ens_llvm.status.code(), Some(102));
    assert_eq!(ens_wasi.status.code(), Some(102));
    assert_eq!(ens_llvm.stderr, ens_wasi.stderr);
    let ens_err = String::from_utf8_lossy(&ens_llvm.stderr);
    assert!(
        ens_err.contains("contract violation: `ensures result < 50` failed in `clamp_pos`"),
        "unexpected stderr: {ens_err}"
    );

    // 4. Early `return` violating `ensures` MUST trap with exit 102 (no bypass).
    let early_ret = dir.join("early_ret.gob");
    fs::write(
        &early_ret,
        r#"
fn bad_early(x: i64) -> i64
  ensures result > 0
{
  if x < 0 {
    return -1;
  } else {
    x + 1
  }
}
fn main() with(Console) { Console::println("{bad_early(-5)}"); }
"#,
    )
    .unwrap();
    let er_llvm = run_exec(&early_ret, "llvm");
    let er_wasi = run_exec(&early_ret, "wasi");
    assert_eq!(er_llvm.status.code(), Some(102));
    assert_eq!(er_wasi.status.code(), Some(102));
    assert_eq!(er_llvm.stderr, er_wasi.stderr);
    assert!(
        String::from_utf8_lossy(&er_llvm.stderr)
            .contains("contract violation: `ensures result > 0` failed in `bad_early`")
    );

    // 5. `Failed::fail` and `?` error exits skip `ensures`, while normal `Ok` return checks `ensures`.
    let fail_skip = dir.join("fail_skip.gob");
    fs::write(
        &fail_skip,
        r#"
fn check_ok(r: Result[i64, String]) -> i64 with(Failed[String])
  ensures result > 10
{
  let x = r?;
  if x == 0 {
    Failed::fail("zero");
  } else {
    x
  }
}
fn main() with(Console) {
  let a = handle { check_ok(Err("bad")) } { Failed[String]::raise(_) -> -1 };
  let b = handle { check_ok(Ok(0)) } { Failed[String]::raise(_) -> -2 };
  Console::println("a={a} b={b}");
  let c = handle { check_ok(Ok(5)) } { Failed[String]::raise(_) -> -3 };
  Console::println("c={c}");
}
"#,
    )
    .unwrap();
    let fs_llvm = run_exec(&fail_skip, "llvm");
    let fs_wasi = run_exec(&fail_skip, "wasi");
    assert_eq!(fs_llvm.status.code(), Some(102));
    assert_eq!(fs_wasi.status.code(), Some(102));
    assert_eq!(String::from_utf8_lossy(&fs_llvm.stdout), "a=-1 b=-2\n");
    assert_eq!(String::from_utf8_lossy(&fs_wasi.stdout), "a=-1 b=-2\n");
    assert_eq!(fs_llvm.stderr, fs_wasi.stderr);

    // 6. Failing `ensures` on String result (exit 102, identical stderr).
    let str_fail = dir.join("str_fail.gob");
    fs::write(
        &str_fail,
        r#"
fn tag(s: String) -> String
  ensures len(result) > 3usize
{ s }
fn main() with(Console) {
  Console::println(tag("hello"));
  Console::println(tag("hi"));
}
"#,
    )
    .unwrap();
    let sf_llvm = run_exec(&str_fail, "llvm");
    let sf_wasi = run_exec(&str_fail, "wasi");
    assert_eq!(sf_llvm.status.code(), Some(102));
    assert_eq!(sf_wasi.status.code(), Some(102));
    assert_eq!(String::from_utf8_lossy(&sf_llvm.stdout), "hello\n");
    assert_eq!(String::from_utf8_lossy(&sf_wasi.stdout), "hello\n");
    assert_eq!(sf_llvm.stderr, sf_wasi.stderr);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn handle_host_overrides_nested_and_heap_captures_parity() {
    let dir = fresh_temp_dir("handle");
    let src = dir.join("handlers.gob");
    fs::write(
        &src,
        r#"
use std::shell::{Shell, CmdOutput, ShellEvent, ShellStream};

effect Get { fn get() -> String; }

fn inner() with(Console) {
  Console::println("inner");
}

fn read_twice() -> String with(Get) {
  let a = Get::get();
  let b = Get::get();
  string::append(a, b)
}

fn main() with(Console) {
  // 1. Nested Console overrides.
  handle {
    handle { inner() } {
      Console::print(_) -> resume(()),
      Console::println(s) -> {
        Console::println("mid:{s}");
        resume(())
      },
      Console::eprint(_) -> resume(()),
      Console::eprintln(_) -> resume(()),
      Console::read_line() -> resume(""),
      Console::read_line_opt() -> resume(None),
      Console::flush() -> resume(()),
      Console::read_bytes(_) -> resume([]),
      Console::read_all_bytes() -> resume([]),
      Console::read_all() -> resume(""),
    };
  } {
    Console::print(_) -> resume(()),
    Console::println(s) -> {
      Console::println("out:{s}");
      resume(())
    },
    Console::eprint(_) -> resume(()),
    Console::eprintln(_) -> resume(()),
    Console::read_line() -> resume(""),
    Console::read_line_opt() -> resume(None),
    Console::flush() -> resume(()),
    Console::read_bytes(_) -> resume([]),
    Console::read_all_bytes() -> resume([]),
    Console::read_all() -> resume(""),
  };

  // 2. Shell override.
  let sh_out = handle {
    match Shell::run("nonexistent", []) {
      Ok(o) -> o.stdout,
      Err(e) -> e.message,
    }
  } {
    Shell::run(p, _) -> resume(Ok(CmdOutput(code: Some(0i32), stdout: "mock:{p}", stderr: ""))),
    Shell::run_with(p, _, _) -> resume(Ok(CmdOutput(code: Some(0i32), stdout: "mockw:{p}", stderr: ""))),
    Shell::open(_, _, _) -> resume(Ok(ShellStream(id: 1i64))),
    Shell::poll(_) -> resume(ShellEvent::Eof(Some(0i32))),
    Shell::stop(_) -> resume(()),
  };
  Console::println("{sh_out}");

  // 3. Capturing heap String invoked multiple times inside handler arm.
  let prefix = string::append("hel", "lo-");
  let twice = handle { read_twice() } {
    Get::get() -> resume(prefix),
  };
  Console::println("{twice}|{prefix}");
}
"#,
    )
    .unwrap();
    for tgt in ["llvm", "wasi"] {
        let out = run_exec(&src, tgt);
        assert!(
            out.status.success(),
            "target={tgt} failed:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "out:mid:inner\nmock:nonexistent\nhello-hello-|hello-\n"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_effectful_lambda_in_pure_fn_and_failed_in_handler_arm() {
    let dir = fresh_temp_dir("rejections");

    let non_cap = dir.join("non_cap.gob");
    fs::write(
        &non_cap,
        r#"
fn call_cb(cb: fn(i64) -> i64) -> i64 { cb(7) }
fn main() with(Console) {
  let _ = call_cb(|x| {
    Console::println("cb={x}");
    x + 1
  });
}
"#,
    )
    .unwrap();
    let cap = dir.join("cap.gob");
    fs::write(
        &cap,
        r#"
fn call_cb(cb: fn(i64) -> i64) -> i64 { cb(7) }
fn main() with(Console) {
  let k = 10;
  let _ = call_cb(|x| {
    Console::println("cb={x + k}");
    x + k
  });
}
"#,
    )
    .unwrap();
    let failed_arm = dir.join("failed_arm.gob");
    fs::write(
        &failed_arm,
        r#"
effect Ask { fn get() -> i64; }
fn f() -> i64 with(Failed[String]) {
  handle { Ask::get() } {
    Ask::get() -> resume(Failed::fail("nope")),
  }
}
fn main() with(Console) {
  let r = handle { f() } { Failed[String]::raise(_) -> -99 };
  Console::println("{r}");
}
"#,
    )
    .unwrap();

    for (name, path, expected_code) in [
        ("non-capturing pure fn", &non_cap, "E0201_EFFECT_MISMATCH"),
        ("capturing pure fn", &cap, "E0201_EFFECT_MISMATCH"),
        ("Failed in handler arm", &failed_arm, "E0201_EFFECT_MISMATCH"),
    ] {
        let out = run_exec(path, "llvm");
        assert!(!out.status.success(), "{name} must fail typeck");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected_code) && !stderr.contains("panicked at"),
            "{name}: expected {expected_code} without compiler panic, got:\n{stderr}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
