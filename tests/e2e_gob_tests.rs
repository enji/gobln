//! Auto-discovery runner for pure `.gob` `test "..." { ... }` suites under `tests/gob/`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn gob_binary() -> PathBuf {
    // `gob` lives in `crates/gobln-cli`, so `CARGO_BIN_EXE_gob` is not set for root-package tests.
    if let Some(p) = option_env!("CARGO_BIN_EXE_gob") {
        return PathBuf::from(p);
    }
    let bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob");
    assert!(
        bin.is_file(),
        "expected prebuilt `gob` binary at `{}` (run `cargo build --offline -p gobln-cli --bin gob`)",
        bin.display()
    );
    bin
}

fn collect_gob_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to read `{}`: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_gob_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("gob") {
            out.push(path);
        }
    }
}

fn run_gob_suite(target: &str) {
    let gob_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/gob");
    let mut discovered = Vec::new();
    collect_gob_files(&gob_dir, &mut discovered);
    assert!(
        !discovered.is_empty(),
        "expected at least one `.gob` file under `{}`",
        gob_dir.display()
    );

    let output = Command::new(gob_binary())
        .args(["test", "--target", target, "--error-format=json"])
        .arg(&gob_dir)
        .output()
        .unwrap_or_else(|e| panic!("failed to launch `gob test --target {target}`: {e}"));

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`gob test --target {target}` failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );

    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
    .unwrap_or_else(|e| panic!("invalid JSON from `gob test --target {target}`: {e}\nstdout:\n{stdout}\nstderr:\n{stderr}"));

    assert_eq!(
        report["target"].as_str(),
        Some(target),
        "unexpected report target: {report}"
    );
    let passed = report["passed"].as_u64().expect("passed count") as usize;
    let failed = report["failed"].as_u64().expect("failed count") as usize;
    let results = report["results"].as_array().expect("results array");

    assert_eq!(failed, 0, "expected 0 failed tests on `{target}`: {report}");
    assert!(
        passed > 0,
        "expected at least 1 passing test on `{target}`: {report}"
    );
    assert_eq!(
        results.len(),
        passed,
        "results length must match passed count on `{target}`: {report}"
    );

    let mut covered_files: BTreeSet<PathBuf> = BTreeSet::new();
    for entry in results {
        assert_eq!(
            entry["status"].as_str(),
            Some("ok"),
            "expected status `ok` for entry on `{target}`: {entry}"
        );
        let file_str = entry["file"].as_str().expect("result file string");
        let canon = fs::canonicalize(file_str).unwrap_or_else(|_| PathBuf::from(file_str));
        covered_files.insert(canon);
    }

    for file in &discovered {
        let canon = fs::canonicalize(file).unwrap_or_else(|_| file.clone());
        assert!(
            covered_files.contains(&canon),
            "discovered `.gob` file `{}` produced no passing test result on `{target}` (covered: {covered_files:?})",
            file.display()
        );
    }
}

#[test]
fn e2e_gob_tests_wasi() {
    run_gob_suite("wasi");
}

#[test]
fn e2e_gob_tests_native() {
    run_gob_suite("native");
}
