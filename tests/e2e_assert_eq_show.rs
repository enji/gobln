use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln_syntax::stdlib::GOB_STDLIB_DIR_ENV;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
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
        assert!(status.success(), "building gob failed");
        workspace_root().join("target/debug/gob")
    })
}

struct TempDir {
    dir: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("gobln_e2e_aeq_{label}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self { dir }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write fixture");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run_gob_in(cwd: &Path, args: &[&str]) -> std::process::Output {
    let stdlib_dir = workspace_root().join("library/std");
    Command::new(gob_binary())
        .args(args)
        .env(GOB_STDLIB_DIR_ENV, &stdlib_dir)
        .current_dir(cwd)
        .output()
        .expect("run gob")
}

fn assert_native_and_wasi_fail_match(src: &str, label: &str, expected_stderr: &str) {
    let tmp = TempDir::new(label);
    let file = tmp.write("prog.gob", src);
    let native = run_gob_in(
        &tmp.dir,
        &["exec", "--target", "native", file.to_str().unwrap()],
    );
    assert_eq!(
        native.status.code(),
        Some(101),
        "[{label}] native expected exit 101, got {:?}, stdout={}, stderr={}",
        native.status.code(),
        String::from_utf8_lossy(&native.stdout),
        String::from_utf8_lossy(&native.stderr)
    );
    let n_err = String::from_utf8(native.stderr).expect("utf8 native stderr");
    assert_eq!(n_err, expected_stderr, "[{label}] native stderr mismatch");

    let wasi = run_gob_in(
        &tmp.dir,
        &["exec", "--target", "wasi", file.to_str().unwrap()],
    );
    assert!(
        !wasi.status.success(),
        "[{label}] wasi unexpectedly succeeded"
    );
    let w_err = String::from_utf8(wasi.stderr).expect("utf8 wasi stderr");
    // Wasmtime wraps trapped output or prints raw fd_write stderr depending on runner; verify exact message text.
    assert!(
        w_err.contains(expected_stderr),
        "[{label}] wasi stderr did not contain exact expected message:\nexpected:\n{expected_stderr:?}\ngot:\n{w_err:?}"
    );
    assert!(
        !w_err.contains(&format!("{expected_stderr}\n")),
        "[{label}] double trailing newline in wasi stderr: {w_err:?}"
    );
}

#[test]
fn assert_eq_pure_generic_rc_custom_show_float_and_plain_assert() {
    // 1. Passing pure calls (incl. String, Vec, -0.0 == 0.0, custom Show) produce empty stdout & stderr.
    let tmp = TempDir::new("pass");
    let pass_file = tmp.write(
        "pass.gob",
        r#"
use std::testing::assert_eq;

type Tag = (id: i64) derive(Eq);
impl Show for Tag {
  fn show(t: Tag) -> String { "Tag#{t.id}" }
}

fn check[T: Eq + Show](a: T, b: T) {
  assert_eq(a, b);
}

fn main() {
  check(42, 42);
  check("hello", "hello");
  let v1: Vec[i64] = [1, 2, 3];
  let v2: Vec[i64] = [1, 2, 3];
  assert_eq(v1, v2);
  assert_eq(Tag(id: 7), Tag(id: 7));
  assert_eq(-0.0, 0.0);
}
"#,
    );
    for target in ["native", "wasi"] {
        let out = run_gob_in(
            &tmp.dir,
            &["exec", "--target", target, pass_file.to_str().unwrap()],
        );
        assert!(
            out.status.success(),
            "{target} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty(), "{target} unexpected stdout");
        assert!(out.stderr.is_empty(), "{target} unexpected stderr");
    }

    // 2. Pure int failure (exact format + exit 101 + single trailing newline).
    assert_native_and_wasi_fail_match(
        "use std::testing::assert_eq;\nfn pure_check() { assert_eq(1, 2); }\nfn main() { pure_check(); }\n",
        "pure_i64",
        "assertion failed: actual != expected\n  actual:   1\n  expected: 2\n",
    );

    // 3. Generic wrapper `check(1, 2)` and `check("foo", "bar")`.
    assert_native_and_wasi_fail_match(
        "use std::testing::assert_eq;\nfn check[T: Eq + Show](a: T, b: T) { assert_eq(a, b); }\nfn main() { check(1, 2); }\n",
        "generic_i64",
        "assertion failed: actual != expected\n  actual:   1\n  expected: 2\n",
    );
    assert_native_and_wasi_fail_match(
        "use std::testing::assert_eq;\nfn check[T: Eq + Show](a: T, b: T) { assert_eq(a, b); }\nfn main() { check(\"foo\", \"bar\"); }\n",
        "generic_str",
        "assertion failed: actual != expected\n  actual:   foo\n  expected: bar\n",
    );

    // 4. Non-POD RC `Vec[i64]`.
    assert_native_and_wasi_fail_match(
        "use std::testing::assert_eq;\nfn main() { let a: Vec[i64] = [1, 2]; let b: Vec[i64] = [1, 3]; assert_eq(a, b); }\n",
        "vec_i64",
        "assertion failed: actual != expected\n  actual:   [1, 2]\n  expected: [1, 3]\n",
    );

    // 5. Custom pure `impl Show`.
    assert_native_and_wasi_fail_match(
        r#"
use std::testing::assert_eq;
type Tag = (id: i64) derive(Eq);
impl Show for Tag {
  fn show(t: Tag) -> String { "Tag#{t.id}" }
}
fn main() {
  assert_eq(Tag(id: 3), Tag(id: 9));
}
"#,
        "custom_show",
        "assertion failed: actual != expected\n  actual:   Tag#3\n  expected: Tag#9\n",
    );

    // 6. `f64` `NaN` vs `1.0`.
    assert_native_and_wasi_fail_match(
        "use std::testing::assert_eq;\nfn main() { let nan = 0.0 / 0.0; assert_eq(nan, 1.0); }\n",
        "f64_nan",
        "assertion failed: actual != expected\n  actual:   NaN\n  expected: 1.0\n",
    );

    // 7. Plain `assert(false)` keeps exact legacy text & exit 101.
    let tmp_plain = TempDir::new("plain_assert");
    let plain_file = tmp_plain.write("plain.gob", "fn main() { assert(false); }\n");
    let n_plain = run_gob_in(
        &tmp_plain.dir,
        &["exec", "--target", "native", plain_file.to_str().unwrap()],
    );
    assert_eq!(n_plain.status.code(), Some(101));
    assert_eq!(
        String::from_utf8_lossy(&n_plain.stderr),
        "assertion failed\n"
    );
    let w_plain = run_gob_in(
        &tmp_plain.dir,
        &["exec", "--target", "wasi", plain_file.to_str().unwrap()],
    );
    assert!(!w_plain.status.success());
    assert!(String::from_utf8_lossy(&w_plain.stderr).contains("assertion failed"));
}

#[test]
fn assert_eq_evaluates_each_argument_exactly_once() {
    let src = r#"
use std::testing::assert_eq;

fn bump(tag: String, val: i64) -> i64 with(Console) {
  println("eval:{tag}");
  val
}

fn main() with(Console) {
  assert_eq(bump("a", 5), bump("b", 5));
  assert_eq(bump("c", 1), bump("d", 2));
}
"#;
    let tmp = TempDir::new("single_eval");
    let file = tmp.write("eval.gob", src);
    for target in ["native", "wasi"] {
        let out = run_gob_in(
            &tmp.dir,
            &["exec", "--target", target, file.to_str().unwrap()],
        );
        assert!(
            !out.status.success(),
            "{target} should fail on second assert_eq"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stdout.matches("eval:a").count(),
            1,
            "{target} stdout={stdout}"
        );
        assert_eq!(
            stdout.matches("eval:b").count(),
            1,
            "{target} stdout={stdout}"
        );
        assert_eq!(
            stdout.matches("eval:c").count(),
            1,
            "{target} stdout={stdout}"
        );
        assert_eq!(
            stdout.matches("eval:d").count(),
            1,
            "{target} stdout={stdout}"
        );
        assert!(stderr.contains("actual:   1"), "{target} stderr={stderr}");
        assert!(stderr.contains("expected: 2"), "{target} stderr={stderr}");
    }
}

#[test]
fn assert_eq_wasm_zero_live_allocs_on_passing_rc_values() {
    let src = r#"
use std::testing::assert_eq;

fn main() {
  let s1 = "hello_".concat("world");
  let s2 = "hello_world";
  assert_eq(s1, s2);
  let v1: Vec[String] = ["alpha", "beta"];
  let v2: Vec[String] = ["alpha", "beta"];
  assert_eq(v1, v2);
}
"#;
    let ast = gobln::parse_source("rc.gob", src).expect("parse");
    let typed = gobln::check_program("rc.gob", src, &ast).expect("typeck");
    let ir = gobln::lower_program(&typed);
    let wasm = gobln::emit_wasm(&ir);

    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(&engine, &wasm).expect("load wasm");
    let mut linker = wasmtime::Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_: i32| -> Result<(), wasmtime::Error> { Err(wasmtime::Error::msg("proc_exit")) },
        )
        .unwrap();
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |_: i32, _: i32, _: i32, _: i32| -> i32 { 0 },
        )
        .unwrap();
    let mut store = wasmtime::Store::new(&engine, ());
    let inst = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let main_fn = inst
        .get_typed_func::<(), ()>(&mut store, "main")
        .expect("main export");
    let live_fn = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("live_allocs export");
    main_fn.call(&mut store, ()).expect("run main");
    assert_eq!(
        live_fn.call(&mut store, ()).expect("live_allocs"),
        0,
        "passing assert_eq leaked RC allocations"
    );
}

#[test]
fn assert_eq_surfaces_in_gob_test_and_gob_doc_test() {
    // 1. `gob test --error-format=json` and human mode (no duplicate output).
    let tproj = TempDir::new("gob_test");
    let tfile = tproj.write(
        "sample.gob",
        "use std::testing::assert_eq;\ntest \"fails with values\" {\n  assert_eq(10, 20);\n}\n",
    );
    let j_out = run_gob_in(
        &tproj.dir,
        &[
            "test",
            "--target",
            "wasi",
            "--error-format=json",
            tfile.to_str().unwrap(),
        ],
    );
    assert!(!j_out.status.success());
    let jv: serde_json::Value = serde_json::from_slice(&j_out.stdout).expect("valid json");
    let err_msg = jv["results"][0]["error"].as_str().expect("error string");
    assert!(
        err_msg.contains("actual:   10") && err_msg.contains("expected: 20"),
        "err_msg={err_msg}"
    );
    assert!(
        j_out.stderr.is_empty(),
        "json mode should not leak stderr: {}",
        String::from_utf8_lossy(&j_out.stderr)
    );

    let h_out = run_gob_in(
        &tproj.dir,
        &["test", "--target", "wasi", tfile.to_str().unwrap()],
    );
    assert!(!h_out.status.success());
    let h_err = String::from_utf8_lossy(&h_out.stderr);
    assert_eq!(
        h_err.matches("actual:   10").count(),
        1,
        "human stderr must print actual once:\n{h_err}"
    );
    assert_eq!(
        h_err.matches("expected: 20").count(),
        1,
        "human stderr must print expected once:\n{h_err}"
    );

    // 2. `gob doc --test` failing doctest reports `actual:` and `expected:` under `E0607`.
    let dproj = TempDir::new("gob_doc_test");
    dproj.write("gob.toml", "[package]\nname = \"dtshow\"\n");
    dproj.write(
    "src/lib.gob",
    "/// Demo.\n///\n/// # Examples\n/// ```gobln\n/// use std::testing::assert_eq;\n/// assert_eq(\"left\", \"right\");\n/// ```\nfn demo() {}\n",
  );
    let d_out = run_gob_in(&dproj.dir, &["doc", "--test"]);
    assert!(!d_out.status.success());
    let d_err = String::from_utf8_lossy(&d_out.stderr);
    assert!(d_err.contains("E0607_DOCTEST_FAILED"), "d_err={d_err}");
    assert!(
        d_err.contains("actual:   left") && d_err.contains("expected: right"),
        "d_err={d_err}"
    );
}
