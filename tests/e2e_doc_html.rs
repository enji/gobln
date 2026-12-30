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
            .expect("failed to build gob");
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
        let dir = std::env::temp_dir().join(format!(
            "gobln_e2e_doc_html_{label}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self { dir }
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write fixture");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run_gob(cwd: &Path, args: &[&str]) -> std::process::Output {
    let stdlib_dir = workspace_root().join("library/std");
    Command::new(gob_binary())
        .args(args)
        .env(GOB_STDLIB_DIR_ENV, &stdlib_dir)
        .current_dir(cwd)
        .output()
        .expect("run gob doc")
}

fn collect_html_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let p = entry.path();
        if p.is_dir() {
            collect_html_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("html") {
            out.push(p);
        }
    }
}

fn extract_attr_values<'a>(html: &'a str, attr: &str) -> Vec<&'a str> {
    let needle = format!("{attr}=\"");
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(idx) = rest.find(&needle) {
        let after = &rest[idx + needle.len()..];
        if let Some(end) = after.find('"') {
            out.push(&after[..end]);
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    out
}

fn verify_all_local_links_and_anchors(out_dir: &Path) {
    let mut html_files = Vec::new();
    collect_html_files(out_dir, &mut html_files);
    assert!(
        !html_files.is_empty(),
        "expected generated HTML files under {}",
        out_dir.display()
    );
    for file in &html_files {
        let html = fs::read_to_string(file).expect("read html");
        let parent = file.parent().unwrap();
        for attr in ["href", "src"] {
            for target in extract_attr_values(&html, attr) {
                if target.starts_with("http://") || target.starts_with("https://") {
                    continue;
                }
                let (path_part, anchor_part) = match target.split_once('#') {
                    Some((p, a)) => (p, Some(a)),
                    None => (target, None),
                };
                let target_file = if path_part.is_empty() {
                    file.clone()
                } else {
                    parent.join(path_part)
                };
                assert!(
                    target_file.is_file(),
                    "broken {attr}=\"{target}\" in {} -> {} does not exist",
                    file.display(),
                    target_file.display()
                );
                if let Some(anchor) = anchor_part
                    && !anchor.is_empty()
                {
                    let target_html = fs::read_to_string(&target_file).expect("read target html");
                    let id_needle = format!("id=\"{anchor}\"");
                    assert!(
                        target_html.contains(&id_needle),
                        "broken anchor {attr}=\"{target}\" in {}: missing {id_needle} in {}",
                        file.display(),
                        target_file.display()
                    );
                }
            }
        }
    }
}

#[test]
fn html_bare_project_mode_root_nested_privacy_and_links() {
    let proj = TempDir::new("project");
    proj.write(
        "gob.toml",
        "[package]\nname = \"myproj\"\nversion = \"0.1.0\"\n",
    );
    proj.write(
    "src/lib.gob",
    "//! Root library.\n\n/// Adds two numbers.\nfn add(a: i64, b: i64) -> i64 { a + b }\n\nfn undoc_pub(x: i64) -> i64 { x }\n\n/// Hidden helper.\nfn _secret_only(x: i64) -> i64 { x }\n",
  );
    proj.write(
        "src/sub/deep.gob",
        "//! Nested module.\n\n/// Deep helper.\nfn deep_fn() -> i64 { 1 }\n",
    );

    // Run bare `gob doc` from project root and from nested `src/sub/`.
    for cwd in [proj.dir.clone(), proj.dir.join("src/sub")] {
        let out = run_gob(&cwd, &["doc"]);
        assert!(
            out.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let doc_dir = proj.dir.join("target/doc");
        for expected in [
            "index.html",
            "style.css",
            "search.js",
            "search-index.js",
            "myproj.html",
            "myproj/sub/deep.html",
            "traits.html",
            "std/collections/vec.html",
            "std/math.html",
        ] {
            assert!(
                doc_dir.join(expected).is_file(),
                "missing {expected} from cwd={}",
                cwd.display()
            );
        }
        verify_all_local_links_and_anchors(&doc_dir);

        let root_html = fs::read_to_string(doc_dir.join("myproj.html")).unwrap();
        assert!(root_html.contains("fn add(a: i64, b: i64) -&gt; i64"));
        assert!(root_html.contains("fn undoc_pub(x: i64) -&gt; i64"));
        assert!(root_html.contains("src/lib.gob:"));
        assert!(!root_html.contains("_secret_only"));

        let search_idx = fs::read_to_string(doc_dir.join("search-index.js")).unwrap();
        assert!(!search_idx.contains("_secret_only"));
        assert!(search_idx.contains("myproj::sub::deep::deep_fn"));

        let search_js = fs::read_to_string(doc_dir.join("search.js")).unwrap();
        assert!(
            !search_js.contains("fetch("),
            "search.js must not use fetch() for file://"
        );
    }
}

#[test]
fn html_no_stdlib_and_standalone_stdlib_modes() {
    let proj = TempDir::new("nostdlib");
    proj.write("gob.toml", "[package]\nname = \"solo\"\n");
    proj.write("src/main.gob", "/// Entry.\nfn main() {}\n");

    let no_std = run_gob(&proj.dir, &["doc", "--no-stdlib"]);
    assert!(
        no_std.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&no_std.stderr)
    );
    let doc_dir = proj.dir.join("target/doc");
    assert!(doc_dir.join("index.html").is_file());
    assert!(doc_dir.join("solo.html").is_file());
    assert!(!doc_dir.join("std").exists(), "--no-stdlib must omit std/");
    assert!(
        !doc_dir.join("traits.html").exists(),
        "--no-stdlib must omit traits.html"
    );
    verify_all_local_links_and_anchors(&doc_dir);
    let idx = fs::read_to_string(doc_dir.join("index.html")).unwrap();
    assert!(!idx.contains("traits.html") && !idx.contains("std/"));

    let outside = TempDir::new("standalone_std");
    let std_out = outside.dir.join("out");
    let std_res = run_gob(
        &outside.dir,
        &["doc", "--stdlib", "-o", std_out.to_str().unwrap()],
    );
    assert!(
        std_res.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&std_res.stderr)
    );
    assert!(std_out.join("index.html").is_file());
    assert!(std_out.join("traits.html").is_file());
    assert!(std_out.join("std/collections/vec.html").is_file());
    verify_all_local_links_and_anchors(&std_out);
}

#[test]
fn html_bare_outside_project_and_invalid_flags_exit_2() {
    let empty = TempDir::new("empty");
    let bare = run_gob(&empty.dir, &["doc"]);
    assert_eq!(bare.status.code(), Some(2));
    let err = String::from_utf8(bare.stderr).unwrap();
    assert!(
        err.contains("--stdlib") && err.contains("--format ai-md") && err.contains("--check"),
        "err={err}"
    );

    for bad in [
        vec!["doc", "--stdlib", "--no-stdlib"],
        vec!["doc", "--no-stdlib"],
        vec!["doc", "--stdlib", "--format", "ai-md"],
        vec!["doc", "--no-stdlib", "--format", "md"],
        vec!["doc", "--stdlib", "--check"],
        vec!["doc", "--no-stdlib", "--test"],
        vec!["doc", "--format", "html", "--check"],
        vec!["doc", "--skip-doctests"],
    ] {
        let out = run_gob(&empty.dir, &bad);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {bad:?}, got {:?}",
            out.status.code()
        );
    }
}

#[test]
fn html_broken_file_warns_malformed_toml_fails_and_duplicate_root_merges() {
    // Broken `.gob` warns on stderr and continues with exit 0.
    let broken = TempDir::new("broken");
    broken.write("gob.toml", "[package]\nname = \"brk\"\n");
    broken.write("src/good.gob", "/// Good.\nfn good_fn() -> i64 { 1 }\n");
    broken.write("src/bad.gob", "fn oops( { {\n");
    let out = run_gob(&broken.dir, &["doc", "--no-stdlib"]);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("warning: src/bad.gob:")
    );
    assert!(broken.dir.join("target/doc/brk/good.html").is_file());

    // Malformed `gob.toml` exits 1 with diagnostic.
    let bad_toml = TempDir::new("bad_toml");
    bad_toml.write("gob.toml", "[package]\nname = 123\n");
    let bt = run_gob(&bad_toml.dir, &["doc"]);
    assert_eq!(bt.status.code(), Some(1));
    assert!(
        String::from_utf8(bt.stderr)
            .unwrap()
            .contains("failed to parse")
    );

    // Duplicate `<pkg>` root modules (`src/main.gob` + `src/lib.gob`) merge onto one page with unique anchors.
    let dup = TempDir::new("dup_root");
    dup.write("gob.toml", "[package]\nname = \"dual\"\n");
    dup.write(
        "src/lib.gob",
        "/// From lib.\nfn run() -> i64 { 1 }\n/// Only lib.\nfn lib_only() -> i64 { 1 }\n",
    );
    dup.write(
        "src/main.gob",
        "/// From main.\nfn run() -> i64 { 2 }\n/// Only main.\nfn main_only() -> i64 { 2 }\n",
    );
    let dr = run_gob(&dup.dir, &["doc", "--no-stdlib"]);
    assert!(
        dr.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&dr.stderr)
    );
    assert!(String::from_utf8(dr.stderr).unwrap().contains("warning:"));
    let page = fs::read_to_string(dup.dir.join("target/doc/dual.html")).unwrap();
    assert!(page.contains("id=\"fn-run\"") && page.contains("id=\"fn-run-2\""));
    assert!(page.contains("lib_only") && page.contains("main_only"));
    verify_all_local_links_and_anchors(&dup.dir.join("target/doc"));
}

#[test]
fn html_xss_escaping_url_allowlist_and_display_path_hygiene() {
    let proj = TempDir::new("xss");
    proj.write("gob.toml", "[package]\nname = \"sec\"\n");
    proj.write(
    "src/lib.gob",
    "/// Unsafe <script>alert(1)</script> </script> \" onerror=\"x [bad](javascript:alert(1)) [ok](https://example.com) [rel](index.html)\nfn check_xss() {}\n",
  );
    let custom_std = TempDir::new("custom_std");
    custom_std.write(
        "math.gob",
        "//! Custom stdlib.\n\n/// Adds.\nfn plus(a: i64, b: i64) -> i64 { a + b }\n",
    );

    let out = Command::new(gob_binary())
        .args(["doc", "--stdlib-dir", custom_std.dir.to_str().unwrap()])
        .current_dir(&proj.dir)
        .output()
        .expect("run gob doc");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let doc_dir = proj.dir.join("target/doc");
    let page = fs::read_to_string(doc_dir.join("sec.html")).unwrap();
    assert!(!page.contains("<script>alert"));
    assert!(!page.contains("javascript:"));
    assert!(page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(page.contains("&quot; onerror=&quot;x"));
    assert!(page.contains("<a href=\"https://example.com\">ok</a>"));
    assert!(page.contains("<a href=\"index.html\">rel</a>"));

    let idx_js = fs::read_to_string(doc_dir.join("search-index.js")).unwrap();
    assert!(!idx_js.contains("</script>"));
    assert!(!idx_js.contains("<script>alert"));
    assert!(!idx_js.contains("javascript:"));
    assert!(idx_js.contains("\\u003c/script\\u003e"));

    let std_math = fs::read_to_string(doc_dir.join("std/math.html")).unwrap();
    assert!(
        !std_math.contains(custom_std.dir.to_str().unwrap()),
        "host absolute stdlib path leaked into std/math.html:\n{std_math}"
    );
    assert!(std_math.contains("library/std/math.gob:"));
}

#[test]
fn project_doctests_cache_invalidation_privacy_zero_and_stdlib_flag() {
    let proj = TempDir::new("doctests");
    proj.write("gob.toml", "[package]\nname = \"dtpkg\"\n");
    proj.write(
    "src/math.gob",
    "//! Math module.\n\n/// Doubles `x`.\nfn double(x: i64) -> i64 { x * 2 }\n\n/// Hidden helper with broken doctest.\n///\n/// # Examples\n/// ```gobln\n/// assert(false);\n/// ```\nfn _broken_priv() -> i64 { 0 }\n",
  );
    proj.write(
    "src/lib.gob",
    "//! Root module.\n\n/// Uses sibling `math::double`.\n///\n/// # Examples\n/// ```gobln\n/// use math::double;\n/// use std::testing::assert_eq;\n/// assert_eq(double(21), 42);\n/// ```\nfn check_double() -> i64 { 42 }\n",
  );

    // 1. Cold pass + warm pass (hits `.cwasm` cache).
    let r1 = run_gob(&proj.dir, &["doc", "--test", "--error-format=json"]);
    assert!(
        r1.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&r1.stdout),
        String::from_utf8_lossy(&r1.stderr)
    );
    let j1: serde_json::Value = serde_json::from_slice(&r1.stdout).expect("valid json");
    assert_eq!(j1["passed"], 1);
    assert_eq!(j1["failed"], 0);
    assert_eq!(j1["total"], 1);

    let r2 = run_gob(&proj.dir, &["doc", "--test", "--error-format=json"]);
    assert!(
        r2.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&r2.stderr)
    );

    // 2. Cache invalidation: mutate `src/math.gob` WITHOUT editing `# Examples` in `src/lib.gob`.
    proj.write(
    "src/math.gob",
    "//! Math module.\n\n/// Doubles `x` (deliberately broken).\nfn double(x: i64) -> i64 { x * 3 }\n\n/// Hidden helper.\n///\n/// # Examples\n/// ```gobln\n/// assert(false);\n/// ```\nfn _broken_priv() -> i64 { 0 }\n",
  );
    let r3 = run_gob(&proj.dir, &["doc", "--test"]);
    assert_eq!(
        r3.status.code(),
        Some(1),
        "mutated helper must invalidate .cwasm cache and fail"
    );
    let e3 = String::from_utf8_lossy(&r3.stderr);
    assert!(e3.contains("E0607_DOCTEST_FAILED"), "stderr={e3}");

    // 3. Broken sibling file warns and still runs valid doctests.
    proj.write(
        "src/math.gob",
        "/// Restored.\nfn double(x: i64) -> i64 { x * 2 }\n",
    );
    proj.write("src/bad.gob", "fn broken( { {\n");
    let r4 = run_gob(&proj.dir, &["doc", "--test"]);
    assert!(
        r4.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&r4.stderr)
    );
    assert!(String::from_utf8_lossy(&r4.stderr).contains("warning: src/bad.gob:"));

    // 4. `--test --stdlib` inside a project runs stdlib doctests (independent of exact count).
    let r_std = run_gob(
        &proj.dir,
        &["doc", "--test", "--stdlib", "--error-format=json"],
    );
    assert!(
        r_std.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&r_std.stderr)
    );
    let js: serde_json::Value = serde_json::from_slice(&r_std.stdout).expect("valid json");
    let std_total = js["total"].as_u64().expect("integer total");
    let proj_total = j1["total"].as_u64().expect("integer project total");
    assert!(
        std_total > proj_total,
        "expected `--test --stdlib` to run more doctests than project-only ({proj_total}), got {std_total}: {js}"
    );
    assert_eq!(js["passed"].as_u64(), Some(std_total));
    assert_eq!(js["failed"], 0);

    // 5. `--test --no-stdlib` exits 2.
    let r_ns = run_gob(&proj.dir, &["doc", "--test", "--no-stdlib"]);
    assert_eq!(r_ns.status.code(), Some(2));

    // 6. Zero-doctest project exits 0 cleanly.
    let zero = TempDir::new("zero_dt");
    zero.write("gob.toml", "[package]\nname = \"zero\"\n");
    zero.write("src/lib.gob", "/// No examples here.\nfn noop() {}\n");
    let rz = run_gob(&zero.dir, &["doc", "--test", "--error-format=json"]);
    assert!(
        rz.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&rz.stderr)
    );
    let jz: serde_json::Value = serde_json::from_slice(&rz.stdout).expect("valid json");
    assert_eq!(jz["passed"], 0);
    assert_eq!(jz["failed"], 0);
    assert_eq!(jz["total"], 0);

    // 7. Malformed `gob.toml` exits 1.
    let bad_toml = TempDir::new("dt_bad_toml");
    bad_toml.write("gob.toml", "[package]\nname = 123\n");
    let rb = run_gob(&bad_toml.dir, &["doc", "--test"]);
    assert_eq!(rb.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&rb.stderr).contains("failed to parse"));
}

#[test]
#[cfg(unix)]
fn html_open_flag_uses_browser_override_handles_missing_and_rejects_conflicts() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let proj = TempDir::new("open_flag");
    proj.write("gob.toml", "[package]\nname = \"openpkg\"\n");
    proj.write("src/lib.gob", "/// Entry.\nfn hello() -> i64 { 1 }\n");

    let marker = proj.dir.join("opened.txt");
    let stub = proj.dir.join("fake-browser.sh");
    fs::write(
        &stub,
        format!("#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n", marker.display()),
    )
    .unwrap();
    let mut perms = fs::metadata(&stub).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&stub, perms).unwrap();

    let stdlib_dir = workspace_root().join("library/std");
    let out = Command::new(gob_binary())
        .args(["doc", "--no-stdlib", "--open"])
        .env(GOB_STDLIB_DIR_ENV, &stdlib_dir)
        .env("BROWSER", &stub)
        .current_dir(&proj.dir)
        .output()
        .expect("run gob doc --open");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let expected_index = proj.dir.join("target/doc/index.html");
    assert!(expected_index.is_file());
    let deadline = Instant::now() + Duration::from_secs(3);
    while !marker.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let opened_arg = fs::read_to_string(&marker).expect("BROWSER stub must write opened path");
    assert_eq!(PathBuf::from(opened_arg), expected_index);

    // Missing BROWSER binary exits 1 while leaving index.html intact.
    let miss = Command::new(gob_binary())
        .args(["doc", "--no-stdlib", "--open"])
        .env(GOB_STDLIB_DIR_ENV, &stdlib_dir)
        .env("BROWSER", proj.dir.join("does-not-exist-browser"))
        .current_dir(&proj.dir)
        .output()
        .expect("run gob doc --open with missing browser");
    assert_eq!(miss.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&miss.stderr).contains("index.html"));
    assert!(expected_index.is_file());

    // Conflicting flags with `--open` exit 2.
    let empty = TempDir::new("open_empty");
    for bad in [
        vec!["doc", "--open"],
        vec!["doc", "--open", "--check"],
        vec!["doc", "--open", "--test"],
        vec!["doc", "--open", "--format", "ai-md"],
        vec!["doc", "--open", "--format", "md"],
    ] {
        let r = run_gob(&empty.dir, &bad);
        assert_eq!(
            r.status.code(),
            Some(2),
            "expected exit 2 for {bad:?}, got {:?}",
            r.status.code()
        );
    }
}
