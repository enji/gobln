//! End-to-end and negative tests for normalized lowercase stdlib modules,
//! `std.collections.slice`, `error.gob` / `float.gob` cleanup, and new pure helpers.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_doc::{extract_stdlib, render_ai_markdown};
use gobln_syntax::diagnostic::{E0202_TYPE_MISMATCH, E0203_UNDEFINED_SYMBOL};
use gobln_syntax::stdlib::load_all_stdlib_sources;

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_stdlib_norm_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");
        manifest_dir.join("target/debug/gob")
    })
}

#[test]
fn e2e_normalized_modules_and_pure_helpers() {
    let dir = fresh_temp_dir("helpers");
    let file = dir.join("norm_test.gob");
    let src = r#"
use std::collections::arena::{self, Arena, Id};
use std::collections::deque::{self, Deque};
use std::collections::heap::{self, Heap};
use std::collections::priority_queue::{self, PriorityQueue};
use std::collections::nonempty::{self, NonEmpty};
use std::collections::sorted_map::{self, SortedMap};
use std::collections::slice::{self, Slice};
use std::error;
use std::float;
use std::testing::{assert, assert_eq};

test "arena helpers with primitives and strings" {
  let a0: arena::Arena[i64] = arena::new();
  assert(a0.is_empty());
  let (a1, id0) = a0.alloc(10);
  let (a2, id1) = a1.alloc(42);
  assert(!a2.is_empty());
  assert_eq(arena::len(a2), 2);
  assert_eq(a2.get(id0), 10);
  assert_eq(a2.get(id1), 42);
  let (sa, sid) = arena::new[String]().alloc("hi");
  assert_eq(sa.get(sid), "hi");
}

test "deque helpers and empty/oob edge cases" {
  let empty: deque::Deque[i64] = deque::new();
  assert(empty.is_empty());
  assert_eq(empty.front(), None);
  assert_eq(empty.back(), None);
  assert_eq(empty.get_or(0, -1), -1);

  let dq = empty.push_back(10).push_back(20).push_front(5);
  assert(!dq.is_empty());
  assert_eq(dq.len(), 3);
  assert_eq(dq.front(), Some(5));
  assert_eq(dq.back(), Some(20));
  assert_eq(dq.get_or(1, -1), 10);
  assert_eq(dq.get_or(9, -1), -1);

  let sdq = deque::new[String]().push_back("a").push_back("b");
  assert_eq(sdq.front(), Some("a"));
  assert_eq(sdq.back(), Some("b"));
  assert_eq(sdq.get_or(0, ""), "a");
}

test "heap helpers" {
  let h0: heap::Heap[i64] = heap::new();
  assert(h0.is_empty());
  assert_eq(h0.peek_or(-1), -1);

  let h1 = h0.push(8).push(2).push(5);
  assert(!h1.is_empty());
  assert_eq(h1.peek_or(-1), 2);

  let hu = heap::new[u32]().push(9u32).push(3u32);
  assert_eq(hu.peek_or(0u32), 3u32);

  let sh = priority_queue::new[String]().push("only");
  assert_eq(sh.len(), 1);
  assert_eq(sh.peek(), Some("only"));
}

test "nonempty helpers" {
  let s = nonempty::singleton(7);
  assert_eq(s.len(), 1);
  assert_eq(s.head(), 7);
  assert_eq(s.last(), 7);
  assert_eq(s.get_or(0, -1), 7);
  assert_eq(s.get_or(1, -1), -1);

  let ne = nonempty::new(1, [2, 3]);
  assert_eq(ne.len(), 3);
  assert_eq(ne.last(), 3);

  let sne = nonempty::singleton("only");
  assert_eq(sne.last(), "only");
  assert_eq(sne.get_or(2, "miss"), "miss");
}

test "sorted_map helpers" {
  let m0: sorted_map::SortedMap[i64, String] = sorted_map::new();
  assert(m0.is_empty());
  assert(!m0.contains_key(1));
  assert_eq(m0.get_or(1, "miss"), "miss");
  assert_eq(m0.min_entry(), None);

  let m1 = m0.insert(5, "five").insert(2, "two").insert(9, "nine");
  assert(!m1.is_empty());
  assert(m1.contains_key(2));
  assert(!m1.contains_key(3));
  assert_eq(m1.get_or(5, "miss"), "five");
  assert_eq(m1.get_or(6, "miss"), "miss");
  assert_eq(m1.min_entry(), Some((2, "two")));
}

test "slice module path and get_or" {
  let xs: Vec[i64] = [10, 20, 30, 40];
  let s: slice::Slice[i64] = xs.slice(1usize, 3usize);
  assert_eq(slice::len(s), 2);
  assert_eq(s.get_or(0, -1), 20);
  assert_eq(s.get_or(5, -1), -1);
}

test "error constructors and Option/Result built-ins" {
  let e1 = error::new(ErrorKind::NotFound, "missing");
  let e2 = error::other("misc");
  let e3 = error::with_cause("load failed", "io error");
  assert_eq(e1.kind, ErrorKind::NotFound);
  assert_eq(e1.message, "missing");
  assert_eq(e1.cause, None);
  assert_eq(e2.kind, ErrorKind::Other);
  assert_eq(e2.message, "misc");
  assert_eq(e3.kind, ErrorKind::Other);
  assert_eq(e3.cause, Some("io error"));
  let none_i: Option[i64] = None;
  assert_eq(none_i.get_or(7), 7);
  assert_eq(none_i.get_or_else(|| 9), 9);
  assert_eq(Some(3).and_then(|x| Some(x * 2)), Some(6));
}

test "float lowercase and ADL helpers for f32 and f64" {
  let nan64 = 0.0 / 0.0;
  let inf64 = 1.0 / 0.0;
  assert(float::is_nan(nan64));
  assert(nan64.is_nan());
  assert(!float::is_finite(inf64));
  assert(!inf64.is_finite());
  assert(float::is_finite(1.5));
  assert(float::ieee_eq(-0.0, 0.0));
  assert(!float::ieee_eq(nan64, nan64));
  assert(!nan64.ieee_eq(nan64));

  let nan32 = 0.0f32 / 0.0f32;
  let inf32 = 1.0f32 / 0.0f32;
  assert(float::is_nan(nan32));
  assert(!float::is_finite(inf32));
  assert(float::is_finite(1.5f32));
  assert(float::ieee_eq(-0.0f32, 0.0f32));
  assert(!float::ieee_eq(nan32, nan32));
}
"#;
    fs::write(&file, src).expect("write norm_test.gob");

    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args(["test", file.to_str().unwrap(), "--target", target])
            .output()
            .expect("run gob test");
        assert!(
            out.status.success(),
            "gob test --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_legacy_pascal_module_calls_and_i64_indices() {
    for (code, expected_lower) in [
        (
            "use std::collections::arena::Arena;\nfn f() { let _ = Arena::new[i64](); }",
            "arena::new",
        ),
        (
            "use std::collections::deque::Deque;\nfn f() { let _ = Deque::new[i64](); }",
            "deque::new",
        ),
        (
            "use std::collections::heap::Heap;\nfn f() { let _ = Heap::new[i64](); }",
            "heap::new",
        ),
        (
            "use std::collections::nonempty::NonEmpty;\nfn f() { let _ = NonEmpty::new(1, []); }",
            "nonempty::new",
        ),
        (
            "use std::collections::sorted_map::SortedMap;\nfn f() { let _ = SortedMap::new[i64, i64](); }",
            "sorted_map::new",
        ),
        (
            "use std::collections::slice::Slice;\nfn f(s: Slice[i64]) { let _ = Slice::len(s); }",
            "slice::len",
        ),
        (
            "use std::float;\nfn f(x: f64) { let _ = Float::ieee_eq(x, x); }",
            "float::ieee_eq",
        ),
        ("fn f() { let _ = Error::other(\"x\"); }", "error::other"),
    ] {
        let ast = parse_source("legacy.gob", code).expect("parse ok");
        let errs = check_program("legacy.gob", code, &ast)
            .expect_err(&format!("expected rejection for `{code}`"));
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0203_UNDEFINED_SYMBOL
                    && e.message.contains(expected_lower)),
            "for `{code}`, expected E0203 mentioning `{expected_lower}`, got {errs:?}"
        );
    }

    // Old `std.slice` path must fail.
    let old_slice = "use std::slice::Slice;\nfn f(s: Slice[i64]) -> usize { slice::len(s) }\n";
    let ast = parse_source("old_slice.gob", old_slice).expect("parse ok");
    assert!(check_program("old_slice.gob", old_slice, &ast).is_err());

    // `i64` index variables must fail where `usize` is required.
    let bad_idx = r#"
use std::collections::deque::{self, Deque};
use std::collections::nonempty::{self, NonEmpty};
use std::collections::slice::{self, Slice};
fn f(i: i64, dq: Deque[i64], ne: NonEmpty[i64], s: Slice[i64]) {
  let _ = dq.get(i);
  let _ = ne.get(i);
  let _ = s.get(i);
}
"#;
    let ast2 = parse_source("bad_idx.gob", bad_idx).expect("parse ok");
    let errs2 = check_program("bad_idx.gob", bad_idx, &ast2).expect_err("i64 indices must fail");
    let mismatches = errs2
        .iter()
        .filter(|e| e.error_code == E0202_TYPE_MISMATCH)
        .count();
    assert!(
        mismatches >= 3,
        "expected >= 3 E0202_TYPE_MISMATCH errors, got {errs2:?}"
    );
}

#[test]
fn gob_doc_checks_moved_slice_and_cleaned_modules() {
    let (root, sources) = load_all_stdlib_sources(None).expect("load stdlib");
    let files: Vec<gobln_doc::SourceFile> = sources
        .into_iter()
        .map(|s| gobln_doc::SourceFile {
            path: s.display_path,
            rel: s.rel_path,
            source: s.source,
        })
        .collect();
    let stdlib = extract_stdlib(&root, &files).expect("extract_stdlib ok");
    assert!(
        stdlib.module("std::slice").is_none(),
        "std::slice must be gone"
    );
    assert!(
        stdlib.module("std::collections::slice").is_some(),
        "std::collections::slice must exist"
    );

    let err_mod = stdlib.module("std::error").expect("std::error exists");
    let err_names: Vec<&str> = err_mod.items.iter().map(|i| i.name.as_str()).collect();
    assert!(
        !err_names.contains(&"error_new"),
        "error_new must be removed"
    );
    assert!(
        !err_names.contains(&"error_with_cause"),
        "error_with_cause must be renamed"
    );
    assert!(err_names.contains(&"with_cause"), "with_cause must exist");

    let md = render_ai_markdown(&stdlib);
    assert!(md.contains("std::collections::slice"));
    assert!(md.contains("float::is_nan"));
    assert!(!md.contains("Float.is_nan"));
    assert!(!md.contains("Arena.new"));
    assert!(!md.contains("Deque.new"));
    assert!(!md.contains("Heap.new"));
    assert!(!md.contains("NonEmpty.new"));
    assert!(!md.contains("SortedMap.new"));
}
