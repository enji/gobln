//! End-to-end parity tests for Batch 4b (`std::shell`):
//! `Result[CmdOutput, IoError]`, `code: Option[i32]`, `default_options`, `success`,
//! `CmdOptions`, `Shell::run_with`, unified `String::from_utf8_lossy` (`U+FFFD`),
//! `BrokenPipe` handling on stdin, and signal termination (`code: None`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("gobln_e2e_b4b_{tag}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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
            .expect("failed to build gob");
        assert!(cli_status.success(), "cargo build -p gobln-cli failed");
        manifest_dir.join("target/debug/gob")
    })
}

#[test]
fn e2e_batch4b_shell_run_and_run_with_parity_native_and_wasi() {
    let dir = TempDirGuard::new("shell");
    let work_dir = dir.0.join("workdir");
    let missing_dir = dir.0.join("no_such_dir");
    fs::create_dir_all(&work_dir).expect("create workdir");
    let work_canon = fs::canonicalize(&work_dir).expect("canon workdir");
    let big_input = "x".repeat(131072);

    let sig_check = if cfg!(unix) {
        r#"
  let sig_ok = match Shell::run("sh", ["-c", "kill -TERM $$"]) {
    Ok(o) -> o.code == None && !shell::success(o),
    Err(_) -> false,
  };
  assert(sig_ok);
"#
    } else {
        ""
    };

    let src = format!(
        r#"
use std::shell;
use std::shell::{{Shell, CmdOutput, CmdOptions}};

fn main() with(Io, Shell) {{
  // 1. Normal exit 0
  let ok0 = match Shell::run("sh", ["-c", "printf out; printf err >&2"]) {{
    Ok(o) -> shell::success(o) && o.code == Some(0i32) && o.stdout == "out" && o.stderr == "err",
    Err(_) -> false,
  }};
  assert(ok0);

  // 2. Non-zero exit 42
  let nz = match Shell::run("sh", ["-c", "exit 42"]) {{
    Ok(o) -> !shell::success(o) && o.code == Some(42i32),
    Err(_) -> false,
  }};
  assert(nz);

  // 3. Spawn failure -> Err(NotFound)
  let missing_prog = match Shell::run("gobln_definitely_missing_binary_xyz", []) {{
    Ok(_) -> false,
    Err(e) -> e.kind == ErrorKind::NotFound && len(e.message) > 0,
  }};
  assert(missing_prog);

  // 4. Invalid cwd -> Err(NotFound)
  let bad_cwd_opts = CmdOptions(
    cwd: Some("{missing_dir}"),
    env: [],
    env_remove: [],
    stdin: None,
  );
  let bad_cwd = match Shell::run_with("printf", ["nope"], bad_cwd_opts) {{
    Ok(_) -> false,
    Err(e) -> e.kind == ErrorKind::NotFound,
  }};
  assert(bad_cwd);

  // 5. Valid cwd
  let cwd_opts = CmdOptions(
    cwd: Some("{work_dir}"),
    env: [],
    env_remove: [],
    stdin: None,
  );
  let cwd_ok = match Shell::run_with("pwd", ["-P"], cwd_opts) {{
    Ok(o) -> shell::success(o) && o.stdout == "{work_canon}\n",
    Err(_) -> false,
  }};
  assert(cwd_ok);

  // 6. env_remove applied before env (so env wins on same key)
  let env_opts = CmdOptions(
    cwd: None,
    env: [("GOB_ADD", "added"), ("GOB_BOTH", "from_env")],
    env_remove: ["GOB_DROP", "GOB_BOTH"],
    stdin: None,
  );
  let env_ok = match Shell::run_with("sh", ["-c", "printf '%s|%s|%s' \"${{{{GOB_DROP:-unset}}}}\" \"${{{{GOB_ADD:-unset}}}}\" \"${{{{GOB_BOTH:-unset}}}}\""], env_opts) {{
    Ok(o) -> shell::success(o) && o.stdout == "unset|added|from_env",
    Err(_) -> false,
  }};
  assert(env_ok);

  // 7. default_options helper
  let def_ok = match Shell::run_with("printf", ["def"], shell::default_options()) {{
    Ok(o) -> shell::success(o) && o.stdout == "def",
    Err(_) -> false,
  }};
  assert(def_ok);

  // 8. stdin Some(...) echoed back
  let si_opts = CmdOptions(
    cwd: None,
    env: [],
    env_remove: [],
    stdin: Some("hello\nworld"),
  );
  let si_ok = match Shell::run_with("cat", [], si_opts) {{
    Ok(o) -> shell::success(o) && o.stdout == "hello\nworld",
    Err(_) -> false,
  }};
  assert(si_ok);

  // 9. Early-exit child ignoring BrokenPipe on large stdin
  let bp_opts = CmdOptions(
    cwd: None,
    env: [],
    env_remove: [],
    stdin: Some("{big_input}"),
  );
  let bp_ok = match Shell::run_with("sh", ["-c", "exit 0"], bp_opts) {{
    Ok(o) -> shell::success(o),
    Err(_) -> false,
  }};
  assert(bp_ok);

  // 10. Non-UTF-8 stdout & stderr replaced identically with U+FFFD on both Native and Wasm
  let utf8_ok = match Shell::run("sh", ["-c", "printf '\\377'; printf '\\376' >&2"]) {{
    Ok(o) -> shell::success(o) && o.stdout == "\u{{FFFD}}" && o.stderr == "\u{{FFFD}}",
    Err(_) -> false,
  }};
  assert(utf8_ok);
{sig_check}
  Console::println("b4b_shell_ok");
}}
"#,
        missing_dir = missing_dir.display(),
        work_dir = work_dir.display(),
        work_canon = work_canon.display(),
        big_input = big_input,
        sig_check = sig_check,
    );

    let gob = gob_binary();
    let src_path = dir.0.join("b4b_shell.gob");
    let native_path = dir.0.join("b4b_shell_native");
    fs::write(&src_path, src).expect("write b4b_shell.gob");

    let nat = Command::new(gob)
        .args([
            "build",
            "--target",
            "native",
            "-o",
            native_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("build native");
    assert!(
        nat.status.success(),
        "native build failed:\n{}",
        String::from_utf8_lossy(&nat.stderr)
    );

    let nat_out = Command::new(&native_path)
        .env("GOB_DROP", "should_be_removed")
        .env("GOB_BOTH", "should_be_overridden")
        .output()
        .expect("run native");
    assert!(
        nat_out.status.success(),
        "native run failed: {}",
        String::from_utf8_lossy(&nat_out.stderr)
    );
    assert_eq!(String::from_utf8(nat_out.stdout).unwrap(), "b4b_shell_ok\n");

    let wasi_out = Command::new(gob)
        .args([
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src_path.to_str().unwrap(),
        ])
        .env("GOB_DROP", "should_be_removed")
        .env("GOB_BOTH", "should_be_overridden")
        .output()
        .expect("gob run wasi");
    assert!(
        wasi_out.status.success(),
        "gob run wasi failed: {}",
        String::from_utf8_lossy(&wasi_out.stderr)
    );
    assert_eq!(
        String::from_utf8(wasi_out.stdout).unwrap(),
        "b4b_shell_ok\n"
    );
}
