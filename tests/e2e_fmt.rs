//! End-to-end CLI contract tests for `gob fmt`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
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

struct TempDir {
    dir: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("gobln_e2e_fmt_{tag}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self { dir }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&p, content).expect("write temp file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run_fmt_stdin(args: &[&str], input: &str) -> std::process::Output {
    let mut child = Command::new(gob_binary())
        .arg("fmt")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn gob fmt");
    child
        .stdin
        .as_mut()
        .expect("stdin pipe")
        .write_all(input.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait gob fmt")
}

#[test]
fn fmt_check_in_place_and_idempotence() {
    let tmp = TempDir::new("check_inplace");
    let unfmt = "fn   add( a :i64,b:i64 ) ->i64{\r\n    a+b\r\n}\r\n";
    let file = tmp.write("demo.gob", unfmt);

    // 1. `--check` on unformatted file exits 1, prints path on stderr, leaves file unchanged.
    let chk1 = Command::new(gob_binary())
        .args(["fmt", "--check", file.to_str().unwrap()])
        .output()
        .expect("run gob fmt --check");
    assert_eq!(chk1.status.code(), Some(1), "expected exit 1");
    let stderr1 = String::from_utf8_lossy(&chk1.stderr);
    assert!(
        stderr1.contains(&file.display().to_string()),
        "expected path in stderr, got: {stderr1:?}"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        unfmt,
        "--check must not modify file"
    );

    // 2. In-place format exits 0 and rewrites canonically.
    let fmt1 = Command::new(gob_binary())
        .args(["fmt", file.to_str().unwrap()])
        .output()
        .expect("run gob fmt");
    assert_eq!(
        fmt1.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&fmt1.stderr)
    );
    let formatted_once = fs::read_to_string(&file).unwrap();
    assert_eq!(formatted_once, "fn add(a: i64, b: i64) -> i64 {\n  a + b\n}\n");

    // 3. Subsequent `--check` exits 0 with empty stderr.
    let chk2 = Command::new(gob_binary())
        .args(["fmt", "--check", file.to_str().unwrap()])
        .output()
        .expect("run gob fmt --check clean");
    assert_eq!(chk2.status.code(), Some(0), "expected exit 0");
    assert!(
        chk2.stderr.is_empty(),
        "expected empty stderr, got: {}",
        String::from_utf8_lossy(&chk2.stderr)
    );

    // 4. Formatting a second time produces byte-identical output.
    let fmt2 = Command::new(gob_binary())
        .args(["fmt", file.to_str().unwrap()])
        .output()
        .expect("run gob fmt twice");
    assert_eq!(fmt2.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&file).unwrap(), formatted_once);
}

#[test]
fn fmt_directory_discovery_recurses_and_ignores_non_gob() {
    let tmp = TempDir::new("dir_discover");
    let clean = tmp.write("ok.gob", "fn ok() -> i64 { 1 }\n");
    let nested_bad = tmp.write("sub/deep/bad.gob", "fn  bad()->i64{1+2}\n");
    let explicit_lib = tmp.write("library/mod_a.gob", "fn  lib_fn( x:i64 )->i64{x}\n");
    let ignored_txt = tmp.write("sub/notes.txt", "fn  not_gob(){}\n");
    let ignored_target = tmp.write("target/gen.gob", "fn  gen(){}\n");

    let out = Command::new(gob_binary())
        .args(["fmt", "--check", tmp.dir.to_str().unwrap()])
        .output()
        .expect("run gob fmt --check <dir>");
    assert_eq!(out.status.code(), Some(1), "expected exit 1");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&nested_bad.display().to_string()),
        "expected nested .gob in stderr: {stderr}"
    );
    assert!(
        stderr.contains(&explicit_lib.display().to_string()),
        "explicit dir must not skip library/: {stderr}"
    );
    assert!(
        !stderr.contains(&clean.display().to_string()),
        "clean file should not be reported: {stderr}"
    );
    assert!(
        !stderr.contains(&ignored_txt.display().to_string()),
        "non-.gob file must be ignored: {stderr}"
    );
    assert!(
        !stderr.contains(&ignored_target.display().to_string()),
        "target/ must be skipped: {stderr}"
    );
}

#[test]
fn fmt_stdin_format_and_check_modes() {
    let dirty = "fn  mul( a:i64,b:i64 )->i64{a*b}\n";
    let expected = "fn mul(a: i64, b: i64) -> i64 { a * b }\n";

    let fmt_out = run_fmt_stdin(&["--stdin"], dirty);
    assert_eq!(
        fmt_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&fmt_out.stderr)
    );
    assert_eq!(String::from_utf8(fmt_out.stdout).unwrap(), expected);

    let chk_ok = run_fmt_stdin(&["--stdin", "--check"], expected);
    assert_eq!(chk_ok.status.code(), Some(0));
    assert!(chk_ok.stderr.is_empty());

    let chk_dirty = run_fmt_stdin(&["--stdin", "--check"], dirty);
    assert_eq!(chk_dirty.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&chk_dirty.stderr);
    assert!(
        stderr.contains("<stdin>"),
        "expected <stdin> on stderr, got: {stderr:?}"
    );
}

#[test]
fn fmt_errors_exit_2_and_never_overwrite_broken_files() {
    let tmp = TempDir::new("errors");
    let valid = tmp.write("valid.gob", "fn ok() -> i64 { 1 }\n");

    // `--stdin` combined with positional path -> exit 2
    let conflict = Command::new(gob_binary())
        .args(["fmt", "--stdin", valid.to_str().unwrap()])
        .output()
        .expect("run gob fmt --stdin <file>");
    assert_eq!(conflict.status.code(), Some(2));

    // Nonexistent path -> exit 2
    let missing = tmp.dir.join("does_not_exist.gob");
    assert!(!Path::new(&missing).exists());
    let miss_out = Command::new(gob_binary())
        .args(["fmt", missing.to_str().unwrap()])
        .output()
        .expect("run gob fmt <missing>");
    assert_eq!(miss_out.status.code(), Some(2));

    // File with syntax error -> exit 2, content byte-for-byte unchanged
    let broken_src = "fn broken( { {\r\n";
    let broken = tmp.write("broken.gob", broken_src);
    let broken_out = Command::new(gob_binary())
        .args(["fmt", broken.to_str().unwrap()])
        .output()
        .expect("run gob fmt <broken>");
    assert_eq!(broken_out.status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(&broken).unwrap(),
        broken_src,
        "broken file must remain byte-for-byte unchanged"
    );

    // Invalid syntax via `--stdin` -> exit 2, empty stdout
    let stdin_bad = run_fmt_stdin(&["--stdin"], broken_src);
    assert_eq!(stdin_bad.status.code(), Some(2));
    assert!(
        stdin_bad.stdout.is_empty(),
        "invalid stdin must not write stdout: {:?}",
        String::from_utf8_lossy(&stdin_bad.stdout)
    );
}

#[test]
fn fmt_lossless_shebang_doc_comments_trailing_comments_and_multiline_strings() {
    let tmp = TempDir::new("lossless");
    let src = "\
#!/usr/bin/env -S gob exec   
//! Module docs.  

/// Returns a greeting.  
/// Preserves adjacency.
fn greet(name: String) -> String {
    let tpl = \"\"\"
        hello
        world
        \"\"\";
    let out = tpl + name;   // trailing note  
    out
}
";
    let file = tmp.write("lossless.gob", src);

    let out = Command::new(gob_binary())
        .args(["fmt", file.to_str().unwrap()])
        .output()
        .expect("run gob fmt lossless");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got = fs::read_to_string(&file).unwrap();

    // Shebang preserved at top
    assert!(got.starts_with("#!/usr/bin/env -S gob exec\n"), "{got}");
    // Module doc preserved with separating blank line
    assert!(got.contains("//! Module docs.\n\n/// Returns a greeting.\n"), "{got}");
    // Outer doc comment remains directly adjacent to `fn greet` (no blank line inserted)
    assert!(
        got.contains("/// Preserves adjacency.\nfn greet(name: String) -> String {"),
        "{got}"
    );
    // Multiline string opening/interior/closing indentation preserved verbatim
    assert!(
        got.contains("    let tpl = \"\"\"\n        hello\n        world\n        \"\"\";\n"),
        "multiline string shifted:\n{got}"
    );
    // Trailing comment preserved on same line with normalized single space and trimmed tail
    assert!(got.contains("  let out = tpl + name; // trailing note\n"), "{got}");

    // Formatted file must now pass `--check` cleanly.
    let chk = Command::new(gob_binary())
        .args(["fmt", "--check", file.to_str().unwrap()])
        .output()
        .expect("run gob fmt --check lossless");
    assert_eq!(chk.status.code(), Some(0));
    assert!(chk.stderr.is_empty());
}

#[test]
fn fmt_loads_gob_toml_fmt_section_and_rejects_invalid_config() {
    let tmp = TempDir::new("gob_toml_fmt");
    tmp.write(
        "gob.toml",
        "[package]\nname = \"cfgdemo\"\n\n[fmt]\ncolon_space_after = false\nchain_max_calls_per_line = 2\n",
    );
    let src = tmp.write(
        "src/app.gob",
        "fn run(xs: Vec[i64]) -> Vec[i64] {\n  xs.map(|x| x + 1).filter(|x| x > 0).collect()\n}\n",
    );

    let fmt_out = Command::new(gob_binary())
        .args(["fmt", src.to_str().unwrap()])
        .current_dir(&tmp.dir)
        .output()
        .expect("run gob fmt with gob.toml");
    assert_eq!(
        fmt_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&fmt_out.stderr)
    );
    let got = fs::read_to_string(&src).unwrap();
    assert_eq!(
        got,
        "fn run(xs:Vec[i64]) -> Vec[i64] {\n  xs\n    .map(|x| x + 1)\n    .filter(|x| x > 0)\n    .collect()\n}\n"
    );

    // Invalid `[fmt]` key -> exit 2 with error on stderr.
    let bad_key = TempDir::new("gob_toml_bad_key");
    bad_key.write("gob.toml", "[fmt]\nunknown_option = true\n");
    let bad_file = bad_key.write("src/main.gob", "fn main() {}\n");
    let bad_out = Command::new(gob_binary())
        .args(["fmt", "--check", bad_file.to_str().unwrap()])
        .current_dir(&bad_key.dir)
        .output()
        .expect("run gob fmt invalid key");
    assert_eq!(bad_out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad_out.stderr).contains("unknown key `unknown_option`"),
        "stderr={}",
        String::from_utf8_lossy(&bad_out.stderr)
    );

    // Invalid `[fmt]` enum value -> exit 2 with error on stderr (also via --stdin).
    let bad_enum = TempDir::new("gob_toml_bad_enum");
    bad_enum.write("gob.toml", "[fmt]\nlambda_closing = \"weird\"\n");
    let mut child = Command::new(gob_binary())
        .args(["fmt", "--stdin"])
        .current_dir(&bad_enum.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn gob fmt --stdin invalid enum");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"fn main() {}\n")
        .unwrap();
    let bad_stdin_out = child.wait_with_output().expect("wait gob fmt --stdin");
    assert_eq!(bad_stdin_out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad_stdin_out.stderr).contains("invalid `lambda_closing`"),
        "stderr={}",
        String::from_utf8_lossy(&bad_stdin_out.stderr)
    );
}
