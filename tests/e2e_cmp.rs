//! Unit and end-to-end tests for `std.cmp` (`max`, `min`, `clamp`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_doc::{extract_stdlib, render_ai_markdown};
use gobln_syntax::diagnostic::{E0202_TYPE_MISMATCH, E0303_UNSATISFIED_TRAIT_BOUND};
use gobln_syntax::stdlib::load_all_stdlib_sources;

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
  let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
  let dir = std::env::temp_dir().join(format!("gobln_cmp_{tag}_{}_{id}", std::process::id()));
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
fn e2e_std_cmp_primitives_floats_strings_custom_ord_and_ties() {
  let dir = fresh_temp_dir("main");
  let file = dir.join("cmp_test.gob");
  let src = r#"
use std.cmp;
use std.float;
use std.testing.{assert, assert_eq};

// Custom Ord comparing only `key`, allowing tie-breaking verification via `tag`.
type Keyed = (key: i64, tag: String) derive(Eq);

impl Ord for Keyed {
  fn cmp(a: Keyed, b: Keyed) -> Ordering {
    if a.key < b.key {
      Ordering.Less
    } else if a.key > b.key {
      Ordering.Greater
    } else {
      Ordering.Equal
    }
  }
}

type Pair = (a: i64, b: i64) derive(Eq, Ord, Show);

test "cmp qualified calls on primitives, unsuffixed literals, and mixed u32/usize" {
  assert_eq(cmp.max(3, 5), 5);
  assert_eq(cmp.min(3, 5), 3);
  assert_eq(cmp.max(-10, -2), -2);
  assert_eq(cmp.min(-10, -2), -10);

  let big1 = 10_000_000_000_000_000_000u64;
  let big2 = 10_000_000_000_000_000_001u64;
  assert_eq(cmp.max(big1, big2), big2);
  assert_eq(cmp.min(big1, big2), big1);

  assert_eq(cmp.max(false, true), true);
  assert_eq(cmp.min(false, true), false);
  assert_eq(cmp.max('a', 'z'), 'z');
  assert_eq(cmp.min('a', 'z'), 'a');

  // clamp boundaries and degenerate lo == hi
  assert_eq(cmp.clamp(-5, 0, 10), 0);
  assert_eq(cmp.clamp(0, 0, 10), 0);
  assert_eq(cmp.clamp(5, 0, 10), 5);
  assert_eq(cmp.clamp(10, 0, 10), 10);
  assert_eq(cmp.clamp(12, 0, 10), 10);
  assert_eq(cmp.clamp(99, 7, 7), 7);

  // Mixed typed variable + unsuffixed literals
  let x: u32 = 15;
  assert_eq(cmp.clamp(x, 0, 10), 10u32);
  let y: usize = 2;
  assert_eq(cmp.clamp(y, 5, 10), 5usize);
}

test "cmp float total order and -0.0 / +0.0 left-bias" {
  let nan64 = 0.0 / 0.0;
  let pinf64 = 1.0 / 0.0;
  let ninf64 = -1.0 / 0.0;
  assert(float.is_nan(cmp.max(1.0, nan64)));
  assert_eq(cmp.min(1.0, nan64), 1.0);
  // In Gobln's total order, NaN > 1.0, so clamp(NaN, 0.0, 1.0) returns hi (1.0).
  assert_eq(cmp.clamp(nan64, 0.0, 1.0), 1.0);
  assert_eq(cmp.max(ninf64, pinf64), pinf64);
  assert_eq(cmp.min(ninf64, pinf64), ninf64);

  let nan32 = 0.0f32 / 0.0f32;
  assert(float.is_nan(cmp.max(1.0f32, nan32)));
  assert_eq(cmp.min(1.0f32, nan32), 1.0f32);

  // Left-bias on equal -0.0 and +0.0: verify sign bit via 1.0 / x
  let mz = cmp.max(-0.0, 0.0);
  let mn = cmp.min(-0.0, 0.0);
  assert((1.0 / mz) < 0.0);
  assert((1.0 / mn) < 0.0);
}

test "cmp String, derived Ord, and manual Ord tie-breaking" {
  assert_eq(cmp.max("apple", "banana"), "banana");
  assert_eq(cmp.min("apple", "banana"), "apple");
  assert_eq(cmp.clamp("zeta", "alpha", "mu"), "mu");

  let p1 = Pair(a: 1, b: 2);
  let p2 = Pair(a: 1, b: 5);
  assert_eq(cmp.max(p1, p2), p2);
  assert_eq(cmp.min(p1, p2), p1);

  let k1 = Keyed(key: 5, tag: "first");
  let k2 = Keyed(key: 5, tag: "second");
  assert_eq(cmp.max(k1, k2).tag, "first");
  assert_eq(cmp.min(k1, k2).tag, "first");
}
"#;
  fs::write(&file, src).expect("write cmp_test.gob");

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
fn e2e_std_cmp_qualified_dot_calls_clamp_and_prelude_coexistence() {
  let dir = fresh_temp_dir("selective");
  let file = dir.join("cmp_sel.gob");
  let src = r#"
use std.cmp;
use std.cmp.clamp;
use std.testing.assert_eq;

test "qualified dot calls, unqualified clamp, and collection max/min coexistence" {
  assert_eq(cmp.max(3, 9), 9);
  assert_eq(3.(cmp.max)(9), 9);
  assert_eq(cmp.min(3, 9), 3);
  assert_eq(3.(cmp.min)(9), 3);
  assert_eq(clamp(12, 0, 10), 10);
  assert_eq(12.clamp(0, 10), 10);
  assert_eq(12.(cmp.clamp)(0, 10), 10);
  let xs: Vec[i64] = [4, 1, 9, 2];
  assert_eq(xs.max(), Some(9));
  assert_eq(xs.min(), Some(1));
}
"#;
  fs::write(&file, src).expect("write cmp_sel.gob");

  let out = Command::new(gob_binary())
    .args(["test", file.to_str().unwrap(), "--target", "wasi"])
    .output()
    .expect("run gob test");
  assert!(
    out.status.success(),
    "gob test failed:\nstdout: {}\nstderr: {}",
    String::from_utf8_lossy(&out.stdout),
    String::from_utf8_lossy(&out.stderr)
  );
  let _ = fs::remove_dir_all(&dir);
}

#[test]
fn std_cmp_rejects_non_ord_and_mismatched_types() {
  let non_ord = r#"
use std.cmp;
type NoOrd = (x: i64);
fn bad(a: NoOrd, b: NoOrd) -> NoOrd {
  cmp.max(a, b)
}
"#;
  let ast1 = parse_source("no_ord.gob", non_ord).expect("parse ok");
  let errs1 = check_program("no_ord.gob", non_ord, &ast1).expect_err("non-Ord cmp.max must fail");
  assert!(
    errs1.iter().any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
    "expected E0303_UNSATISFIED_TRAIT_BOUND, got {errs1:?}"
  );

  let mismatch_max = r#"
use std.cmp;
fn bad(a: i64, b: u64) -> i64 {
  cmp.max(a, b)
}
"#;
  let ast2 = parse_source("mm_max.gob", mismatch_max).expect("parse ok");
  let errs2 = check_program("mm_max.gob", mismatch_max, &ast2).expect_err("mismatched cmp.max must fail");
  assert!(
    errs2.iter().any(|e| e.error_code == E0202_TYPE_MISMATCH),
    "expected E0202_TYPE_MISMATCH, got {errs2:?}"
  );

  let mismatch_clamp = r#"
use std.cmp;
fn bad(x: i64, lo: u64, hi: i64) -> i64 {
  cmp.clamp(x, lo, hi)
}
"#;
  let ast3 = parse_source("mm_clamp.gob", mismatch_clamp).expect("parse ok");
  let errs3 = check_program("mm_clamp.gob", mismatch_clamp, &ast3).expect_err("mismatched cmp.clamp must fail");
  assert!(
    errs3.iter().any(|e| e.error_code == E0202_TYPE_MISMATCH),
    "expected E0202_TYPE_MISMATCH, got {errs3:?}"
  );
}

#[test]
fn gob_doc_includes_std_cmp_with_ord_bounds_and_examples() {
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
  let cmp_mod = stdlib.module("std.cmp").expect("std.cmp must be embedded in stdlib");
  let names: Vec<&str> = cmp_mod.items.iter().map(|i| i.name.as_str()).collect();
  assert!(names.contains(&"max") && names.contains(&"min") && names.contains(&"clamp"));

  let md = render_ai_markdown(&stdlib);
  assert!(md.contains("## `std.cmp`"));
  assert!(md.contains("fn max[T: Ord](a: T, b: T) -> T"));
  assert!(md.contains("fn min[T: Ord](a: T, b: T) -> T"));
  assert!(md.contains("fn clamp[T: Ord](x: T, lo: T, hi: T) -> T"));
}
