use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::gobln_doc::{
    DEFAULT_AI_MD_OUTPUT, DEFAULT_STDLIB_DIR, check_stdlib, compare_generated, extract_stdlib,
    load_stdlib_dir, render_ai_markdown,
};
use gobln_syntax::diagnostic::{
    E0604_BUILTIN_STUB_MISMATCH, E0606_STALE_GENERATED_DOC, E0607_DOCTEST_FAILED,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli"])
            .current_dir(workspace_root())
            .status()
            .expect("failed to build gobln-cli");
        assert!(status.success(), "building gobln-cli failed");
        workspace_root().join("target/debug/gob")
    })
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("gobln_docgen_{label}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dir");
    for entry in fs::read_dir(src).expect("read dir").flatten() {
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            copy_dir_recursive(&p, &target);
        } else {
            fs::copy(&p, &target).expect("copy file");
        }
    }
}

/// Strategy B bidirectional sync test (`spec/docgen.md` §2):
/// verifies that `library/std/` parses cleanly, all `///` doc rules hold, every `builtin fn` stub
/// matches `gobln-typeck`, `library/std/prelude.gob` matches compiler Prelude bindings, and
/// `doc/ai/stdlib.md` has zero drift.
#[test]
fn stdlib_builtins_prelude_and_generated_doc_stay_in_sync() {
    let ws = workspace_root();
    let files = load_stdlib_dir(&ws.join(DEFAULT_STDLIB_DIR)).expect("load library/std/");
    let stdlib =
        extract_stdlib(DEFAULT_STDLIB_DIR, &files).expect("library/std/*.gob must parse cleanly");
    let diags = check_stdlib(&stdlib);
    assert!(
        diags.is_empty(),
        "stdlib doc/builtin/prelude sync failed:\n{}",
        diags.iter().map(|d| d.format_human()).collect::<String>()
    );

    let expected = render_ai_markdown(&stdlib);
    let actual = fs::read_to_string(ws.join(DEFAULT_AI_MD_OUTPUT)).ok();
    let drift = compare_generated(DEFAULT_AI_MD_OUTPUT, &expected, actual.as_deref());
    assert!(
        drift.is_none(),
        "doc/ai/stdlib.md is out of sync:\n{}",
        drift.unwrap().format_human()
    );
}

#[test]
fn e2e_gob_doc_check_and_test_pass_on_clean_repo() {
    let ws = workspace_root();
    let gob = gob_binary();

    let check = Command::new(gob)
        .args(["doc", "--check"])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --check");
    assert!(
        check.status.success(),
        "gob doc --check failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );

    let doctest = Command::new(gob)
        .args(["doc", "--test", "--error-format=json"])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --test");
    assert!(
        doctest.status.success(),
        "gob doc --test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&doctest.stdout),
        String::from_utf8_lossy(&doctest.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&doctest.stdout).expect("valid JSON doctest report");
    assert_eq!(report["failed"].as_u64(), Some(0));
    assert!(report["passed"].as_u64().unwrap_or(0) >= 1);
}

#[test]
fn e2e_gob_doc_generates_ai_md_and_md_and_detects_stale_files() {
    let ws = workspace_root();
    let gob = gob_binary();
    let tmp = fresh_temp_dir("formats");

    // 1. Generate compact AI reference (`--format ai-md`).
    let ai_out = tmp.join("stdlib.md");
    let gen_ai = Command::new(gob)
        .args(["doc", "--format", "ai-md", "-o", ai_out.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --format ai-md");
    assert!(
        gen_ai.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&gen_ai.stderr)
    );
    let generated = fs::read_to_string(&ai_out).expect("read generated stdlib.md");
    assert!(generated.contains("## Prelude"));
    assert!(generated.contains("`builtin fn assert(cond: bool)` *(prelude)*"));
    assert!(!generated.contains("assert(cond: bool) -> ()"));
    assert!(generated.contains(
        "`builtin fn event_loop[S](init: S, f: fn(S) -> Step[S]) -> S with(Diverge)` *(prelude)*"
    ));

    // `--check` passes on clean generated file (skip doctests here; full sweep covered above).
    let chk_ok = Command::new(gob)
        .args([
            "doc",
            "--check",
            "--skip-doctests",
            "--format",
            "ai-md",
            "-o",
            ai_out.to_str().unwrap(),
        ])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --check clean");
    assert!(
        chk_ok.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&chk_ok.stderr)
    );

    // Mutate file -> `--check` MUST fail with E0606_STALE_GENERATED_DOC and NOT overwrite the file.
    let stale_body = "# Stale docs\n";
    fs::write(&ai_out, stale_body).expect("write stale body");
    let chk_stale = Command::new(gob)
        .args([
            "doc",
            "--check",
            "--skip-doctests",
            "--format",
            "ai-md",
            "-o",
            ai_out.to_str().unwrap(),
            "--error-format=json",
        ])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --check stale");
    assert!(!chk_stale.status.success(), "stale doc must fail --check");
    let diags: serde_json::Value =
        serde_json::from_slice(&chk_stale.stderr).expect("JSON diagnostics");
    let codes: Vec<&str> = diags
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|d| d["error_code"].as_str())
        .collect();
    assert!(
        codes.contains(&E0606_STALE_GENERATED_DOC),
        "expected {E0606_STALE_GENERATED_DOC}, got {codes:?}"
    );
    assert_eq!(
        fs::read_to_string(&ai_out).unwrap(),
        stale_body,
        "`gob doc --check` must never modify files on disk"
    );

    // 2. Generate full per-module Markdown (`--format md`) and verify `--check`.
    let md_dir = tmp.join("api_md");
    let gen_md = Command::new(gob)
        .args(["doc", "--format", "md", "-o", md_dir.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --format md");
    assert!(
        gen_md.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&gen_md.stderr)
    );
    assert!(md_dir.join("index.md").is_file());
    assert!(md_dir.join("std.iter.md").is_file());

    let chk_md_ok = Command::new(gob)
        .args([
            "doc",
            "--check",
            "--skip-doctests",
            "--format",
            "md",
            "-o",
            md_dir.to_str().unwrap(),
        ])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --check --format md");
    assert!(
        chk_md_ok.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&chk_md_ok.stderr)
    );

    // Mutate one generated module page -> `--check` must fail.
    fs::write(md_dir.join("std.iter.md"), "# Drift\n").expect("corrupt std.iter.md");
    let chk_md_bad = Command::new(gob)
        .args([
            "doc",
            "--check",
            "--skip-doctests",
            "--format",
            "md",
            "-o",
            md_dir.to_str().unwrap(),
        ])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --check --format md stale");
    assert!(
        !chk_md_bad.status.success(),
        "drifted md page must fail --check"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn e2e_gob_doc_check_detects_builtin_drift_and_failing_doctests() {
    let ws = workspace_root();
    let gob = gob_binary();
    let tmp = fresh_temp_dir("drift");
    let stdlib_copy = tmp.join("stdlib");
    copy_dir_recursive(&ws.join(DEFAULT_STDLIB_DIR), &stdlib_copy);
    let out_md = tmp.join("stdlib.md");

    // 1. Mutate `event_loop` stub in copied `library/std/iter.gob` to drop `with(Diverge)`.
    let iter_path = stdlib_copy.join("iter.gob");
    let orig_iter = fs::read_to_string(&iter_path).expect("read iter.gob");
    let bad_iter = orig_iter.replace(
        "builtin fn event_loop[S](init: S, f: fn(S) -> Step[S]) -> S with(Diverge);",
        "builtin fn event_loop[S](init: S, f: fn(S) -> Step[S]) -> S;",
    );
    assert_ne!(orig_iter, bad_iter);
    fs::write(&iter_path, &bad_iter).expect("write mutated iter.gob");

    let drift_out = Command::new(gob)
        .args([
            "doc",
            "--check",
            "--stdlib-dir",
            stdlib_copy.to_str().unwrap(),
            "-o",
            out_md.to_str().unwrap(),
            "--error-format=json",
        ])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --check on drifted stub");
    assert!(
        !drift_out.status.success(),
        "effect drift must fail --check"
    );
    let diags: serde_json::Value =
        serde_json::from_slice(&drift_out.stderr).expect("JSON diagnostics");
    let codes: Vec<&str> = diags
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|d| d["error_code"].as_str())
        .collect();
    assert!(
        codes.contains(&E0604_BUILTIN_STUB_MISMATCH),
        "expected {E0604_BUILTIN_STUB_MISMATCH}, got {codes:?}"
    );

    // 2. Restore valid stub, then inject an assertion-failing doctest.
    let bad_doctest =
        orig_iter.replace("assert_eq(sum(1..=5), 15);", "assert_eq(sum(1..=5), 999);");
    assert_ne!(orig_iter, bad_doctest);
    fs::write(&iter_path, &bad_doctest).expect("write failing doctest");

    let doctest_out = Command::new(gob)
        .args([
            "doc",
            "--check",
            "--stdlib-dir",
            stdlib_copy.to_str().unwrap(),
            "-o",
            out_md.to_str().unwrap(),
            "--error-format=json",
        ])
        .current_dir(&ws)
        .output()
        .expect("run gob doc --check on failing doctest");
    assert!(
        !doctest_out.status.success(),
        "failing doctest must fail --check"
    );
    let diags: serde_json::Value =
        serde_json::from_slice(&doctest_out.stderr).expect("JSON diagnostics");
    let codes: Vec<&str> = diags
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|d| d["error_code"].as_str())
        .collect();
    assert!(
        codes.contains(&E0607_DOCTEST_FAILED),
        "expected {E0607_DOCTEST_FAILED}, got {codes:?}"
    );

    let _ = fs::remove_dir_all(&tmp);
}
