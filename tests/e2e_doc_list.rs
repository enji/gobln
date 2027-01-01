use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

use gobln::gobln_doc::{DocItemKind, extract_stdlib, load_stdlib_sources};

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

#[test]
fn doc_list_schema_determinism_and_reconciliation() {
    let gob = gob_binary();

    // Run 1: stdout
    let run1 = Command::new(gob)
        .args(["query", "--list"])
        .current_dir(workspace_root())
        .output()
        .expect("run gob query --list (1)");
    assert!(
        run1.status.success(),
        "gob query --list failed:\nstderr={}",
        String::from_utf8_lossy(&run1.stderr)
    );
    assert!(
        run1.stderr.is_empty(),
        "expected clean stderr, got: {}",
        String::from_utf8_lossy(&run1.stderr)
    );
    let stdout1 = String::from_utf8(run1.stdout).expect("UTF-8 stdout");

    // Run 2: stdout determinism
    let run2 = Command::new(gob)
        .args(["query", "--list"])
        .current_dir(workspace_root())
        .output()
        .expect("run gob query --list (2)");
    assert!(run2.status.success());
    let stdout2 = String::from_utf8(run2.stdout).expect("UTF-8 stdout");
    assert_eq!(
        stdout1, stdout2,
        "consecutive gob query --list runs must be byte-identical"
    );

    // Line-ending & 7-column TSV invariants (no CR, no blank/header lines, trailing LF)
    assert!(
        !stdout1.contains('\r'),
        "output must use pure LF line endings"
    );
    assert!(
        stdout1.ends_with('\n'),
        "non-empty output must end with newline"
    );
    let lines: Vec<&str> = stdout1.lines().collect();
    assert!(!lines.is_empty(), "expected at least one symbol line");

    let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    let mut prev_key: Option<(&str, &str, &str, &str, &str)> = None;
    let mut has_heap = false;
    let mut has_grid = false;
    let mut has_string = false;

    for line in &lines {
        assert!(!line.is_empty(), "no blank lines allowed");
        assert!(!line.contains('\x1b'), "no ANSI escapes allowed");
        assert_eq!(
            line.matches('\t').count(),
            6,
            "expected exactly 7 TSV columns: {line:?}"
        );
        let cols: Vec<&str> = line.split('\t').collect();
        let (origin, kind, module, name, sig, loc, summary) = (
            cols[0], cols[1], cols[2], cols[3], cols[4], cols[5], cols[6],
        );

        assert!(
            origin == "stdlib" || origin == "builtin",
            "unexpected origin `{origin}`"
        );
        assert!(!kind.is_empty() && !module.is_empty() && !name.is_empty() && !sig.is_empty());
        assert!(!loc.is_empty() && !summary.is_empty());
        if loc != "-" {
            let (_, line_str) = loc.rsplit_once(':').expect("location must be file:line");
            assert!(
                line_str.parse::<usize>().is_ok_and(|n| n >= 1),
                "invalid line number in `{loc}`"
            );
        }

        let key = (origin, module, kind, name, sig);
        if let Some(prev) = prev_key {
            assert!(prev <= key, "rows out of sort order: {prev:?} > {key:?}");
        }
        prev_key = Some(key);
        *counts.entry((origin, kind)).or_default() += 1;

        if module == "std::collections::heap" {
            has_heap = true;
        }
        if module == "std::collections::grid" {
            has_grid = true;
        }
        if module == "std::string" {
            has_string = true;
        }
    }

    assert!(has_heap, "expected symbols from std::collections::heap");
    assert!(has_grid, "expected symbols from std::collections::grid");
    assert!(has_string, "expected symbols from std::string");

    // Reconcile dynamically against gobln-doc's extracted Stdlib model (count-free).
    let (root, files) = load_stdlib_sources(None).expect("load stdlib sources");
    let stdlib = extract_stdlib(&root, &files).expect("extract stdlib");

    let mut expected_counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for m in &stdlib.modules {
        for it in &m.items {
            let key = match it.kind {
                DocItemKind::BuiltinFn => ("builtin", "fn"),
                DocItemKind::Fn => ("stdlib", "fn"),
                DocItemKind::Type => ("stdlib", "type"),
                DocItemKind::Enum => ("stdlib", "enum"),
                DocItemKind::Effect | DocItemKind::EffectAlias => ("stdlib", "effect"),
                DocItemKind::Const => ("stdlib", "const"),
            };
            *expected_counts.entry(key).or_default() += 1;
            if it.kind == DocItemKind::Effect && !it.members.is_empty() {
                *expected_counts.entry(("stdlib", "effect_op")).or_default() += it.members.len();
            }
        }
    }

    assert_eq!(
        counts, expected_counts,
        "TSV counts must reconcile with gobln-doc model"
    );
    let public_stub_count = stdlib
        .stubs
        .iter()
        .filter(|s| !s.sig.name.starts_with('_'))
        .count();
    assert_eq!(
        counts.get(&("builtin", "fn")).copied().unwrap_or(0),
        public_stub_count,
        "public builtin fn rows must reconcile with public stdlib.stubs"
    );
    assert!(
        counts.get(&("stdlib", "fn")).copied().unwrap_or(0) > 0,
        "expected stdlib fn entries"
    );
    assert!(
        counts.get(&("builtin", "fn")).copied().unwrap_or(0) > 0,
        "expected builtin fn entries"
    );
}

#[test]
fn doc_invalid_format_still_fails_cleanly() {
    let gob = gob_binary();
    for bad in ["bogus", "list"] {
        let out = Command::new(gob)
            .args(["doc", "--format", bad])
            .current_dir(workspace_root())
            .output()
            .expect("run gob doc --format invalid");
        assert_eq!(
            out.status.code(),
            Some(2),
            "invalid --format `{bad}` must exit 2"
        );
        assert!(
            out.stdout.is_empty(),
            "invalid --format must not write to stdout"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("invalid value"),
            "expected clap invalid value error, got: {stderr}"
        );
    }
}
