//! End-to-end tests for `gob repl`.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(workspace_root())
            .status()
            .expect("build gob");
        assert!(status.success(), "cargo build --bin gob failed");
        workspace_root().join("target/debug/gob")
    })
}

fn run_repl(script: &str) -> std::process::Output {
    let mut child = Command::new(gob_binary())
        .arg("repl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn gob repl");
    child
        .stdin
        .as_mut()
        .expect("stdin pipe")
        .write_all(script.as_bytes())
        .expect("write repl script");
    child.wait_with_output().expect("wait gob repl")
}

#[test]
fn repl_basic_bindings_expressions_not_reprinted_and_type() {
    let out = run_repl(
        "\
let x = 10;
x + 5
x * 2
:type x + 5
:quit
",
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    assert_eq!(stdout, "15\n20\ni64\n");
}

#[test]
fn repl_use_fn_and_multiline_inputs() {
    let out = run_repl(
        "\
use std::math::gcd;
fn add_scaled(a: u64, b: u64) -> u64 {
  a + b * 2u64
}
add_scaled(gcd(12u64, 18u64), 4u64)
let n = 2;
match n {
  1 -> \"one\",
  2 -> \"two\",
  _ -> \"other\",
}
",
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    assert_eq!(stdout, "14\ntwo\n");
}

#[test]
fn repl_error_rollback_history_and_reset() {
    let out = run_repl(
        "\
let a = 7;
let bad: i64 = \"nope\";
a + 3
:unknown_cmd
:history
:reset
a + 1
:q
",
    );
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    let stderr = String::from_utf8(out.stderr).expect("utf-8 stderr");

    // Failed binding did not break `a`; `:history` excludes failed entries.
    assert!(
        stdout.starts_with("10\n1: let a = 7;\n2: a + 3\n"),
        "stdout={stdout:?}\nstderr={stderr:?}"
    );
    assert!(
        stderr.contains("E0202") || stderr.contains("mismatch"),
        "expected type error in stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("unknown REPL command `:unknown_cmd`"),
        "expected unknown command error in stderr:\n{stderr}"
    );
    // After `:reset`, `a` is undefined.
    assert!(
        stderr.contains("undefined") && stderr.contains("`a`"),
        "expected undefined `a` after :reset:\n{stderr}"
    );
}

#[test]
fn repl_help_and_eof_exit_zero() {
    let help = Command::new(gob_binary())
        .args(["repl", "--help"])
        .output()
        .expect("run gob repl --help");
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("repl"));

    let eof = run_repl(":help\n");
    assert_eq!(eof.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&eof.stdout).contains(":reset"));
}

#[test]
fn repl_unit_silent_and_unshowable_fallback() {
    let out = run_repl(
        "\
()
println(\"hi\")
type Foo = (x: i64);
Foo(x: 1)
|x: i64| x + 1
:quit
",
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    assert_eq!(stdout, "hi\n<val: Foo>\n<val: fn(i64) -> i64>\n");
}

#[test]
fn repl_query_and_alias_are_read_only_and_survive_errors() {
    let out = run_repl(
        "\
:help
let x = 41;
:query Option
:? --search \"gcd\" --limit 2
:? --bogus-flag
x + 1
:history
:quit
",
    );
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    let stderr = String::from_utf8(out.stderr).expect("utf-8 stderr");

    assert!(
        stdout.contains(":query <args...>") && stdout.contains(":?"),
        "help missing :query / :?:\n{stdout}"
    );
    assert!(stdout.contains("Option"), "expected Option query output:\n{stdout}");
    assert!(stdout.contains("gcd"), "expected gcd search output:\n{stdout}");
    assert!(
        stdout.contains("42\n1: let x = 41;\n2: x + 1\n"),
        "expected :query/:? excluded from :history and binding intact:\nstdout={stdout:?}\nstderr={stderr:?}"
    );
    assert!(
        stderr.contains("unknown `:query` flag `--bogus-flag`"),
        "expected bad flag error on stderr:\n{stderr}"
    );
}

#[test]
fn repl_partial_reset_layers_warnings_and_errors() {
    let out = run_repl(
        "\
:help
use std::math::gcd;
fn dbl(n: u64) -> u64 { n * 2u64 }
let base = 6u64;
:reset foo
dbl(gcd(base, 9u64))
:reset bindings
dbl(gcd(12u64, 18u64))
let keep = 1u64;
:reset items
gcd(12u64, 18u64) + keep
:reset imports
gcd(12u64, 18u64)
:reset all
:history
:quit
",
    );
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    let stderr = String::from_utf8(out.stderr).expect("utf-8 stderr");

    assert!(
        stdout.contains(":reset [all|imports|items|bindings]"),
        "help missing partial reset usage:\n{stdout}"
    );
    assert!(
        stdout.contains("\n6\n12\n7\n"),
        "expected dbl(gcd(6,9))=6, dbl(gcd(12,18))=12, gcd(12,18)+keep=7:\nstdout={stdout:?}\nstderr={stderr:?}"
    );
    assert!(
        stderr.contains("usage: :reset [all|imports|items|bindings]"),
        "expected :reset foo usage error:\n{stderr}"
    );
    assert!(
        stderr.contains("warning: cleared items; existing bindings may fail to compile"),
        "expected items dependency warning:\n{stderr}"
    );
    assert!(
        stderr.contains("warning: cleared imports; existing items/bindings may fail to compile"),
        "expected imports dependency warning:\n{stderr}"
    );
    // After `:reset imports`, `gcd` is undefined.
    assert!(
        stderr.contains("undefined") && stderr.contains("`gcd`"),
        "expected undefined gcd after :reset imports:\n{stderr}"
    );
}

#[test]
fn repl_explicit_multiline_block_chains_multi_items_and_rollback() {
    let out = run_repl(
        "\
:help
:{
[1, 2, 3]
  .map(|x| x * 2)
  .sum()
:}
:{
fn inc(n: i64) -> i64 { n + 1 }
let a = 10;
let b = inc(a);
:}
a + b
:{
let should_not_exist = 99;
let broken: i64 = \"bad\";
:}
should_not_exist
:{
:}
:quit
",
    );
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    let stderr = String::from_utf8(out.stderr).expect("utf-8 stderr");

    assert!(
        stdout.contains(":{ ... :}"),
        "help missing explicit block syntax:\n{stdout}"
    );
    assert!(
        stdout.contains("\n12\n21\n"),
        "expected chain sum=12 and persisted a+b=21:\nstdout={stdout:?}\nstderr={stderr:?}"
    );
    assert!(
        stderr.contains("undefined") && stderr.contains("`should_not_exist`"),
        "expected atomic rollback so should_not_exist is undefined:\n{stderr}"
    );
}
