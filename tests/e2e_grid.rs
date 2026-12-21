//! Unit and end-to-end tests for `std.collections.grid` (`grid.*`, `Grid[T]`, `usize` indices, and helpers).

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
  let dir = std::env::temp_dir().join(format!("gobln_grid_{tag}_{}_{id}", std::process::id()));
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
fn e2e_grid_casing_usize_helpers_and_string_elems() {
  let dir = fresh_temp_dir("main");
  let file = dir.join("grid_test.gob");
  let src = r#"
use std.collections.grid.{self, Grid};
use std.testing.{assert, assert_eq};

fn sum_grid(g: grid.Grid[u32]) -> u32 {
  (0..g.rows()).fold(0u32, |acc, r| {
    (0..g.cols()).fold(acc, |inner, c| {
      inner + g.get_or(r, c, 0u32)
    })
  })
}

test "grid casing, qualified type, usize interop, and explicit type arg" {
  let r: usize = 20;
  let c: usize = 20;
  let g0: grid.Grid[u32] = grid.new[u32](20, 20, 0);
  assert_eq(g0.rows(), r);
  assert_eq(g0.cols(), c);
  assert_eq(g0.len(), 400);
  assert(!g0.is_empty());
  assert(g0.in_bounds(19, 19));
  assert(!g0.in_bounds(20, 0));
  assert(!g0.in_bounds(0, 20));

  let g1 = g0.set(1, 2, 10u32).set(10, 15, 32u32);
  assert_eq(sum_grid(g1), 42u32);
  assert_eq(g1.get(1, 2), Some(10u32));
  assert_eq(g1.get(20, 0), None);
  assert_eq(g1.get_or(20, 0, 99u32), 99u32);
}

test "grid zero-sized dimensions" {
  let z00 = grid.new[i64](0, 0, 1);
  let z04 = grid.new[i64](0, 4, 1);
  let z40 = grid.new[i64](4, 0, 1);
  assert_eq(z00.len(), 0);
  assert_eq(z04.len(), 0);
  assert_eq(z40.len(), 0);
  assert(z00.is_empty());
  assert(z04.is_empty());
  assert(z40.is_empty());
  assert(!z00.in_bounds(0, 0));
  assert(!z04.in_bounds(0, 0));
  assert(!z40.in_bounds(0, 0));
  assert_eq(z00.get(0, 0), None);
  assert_eq(z04.get(0, 0), None);
  assert_eq(z40.get(0, 0), None);
  assert_eq(z00.row(0), None);
  assert_eq(z04.row(0), None);
  assert_eq(z40.row(0), Some([]));
  assert_eq(z00.col(0), None);
  assert_eq(z04.col(0), Some([]));
  assert_eq(z40.col(0), None);
}

test "grid row, col, swap, fill, and CoW on primitives" {
  let g = grid.new[i64](2, 3, 0)
    .set(0, 0, 1)
    .set(0, 2, 3)
    .set(1, 1, 5);
  assert_eq(g.row(0), Some([1, 0, 3]));
  assert_eq(g.row(1), Some([0, 5, 0]));
  assert_eq(g.row(2), None);
  assert_eq(g.col(0), Some([1, 0]));
  assert_eq(g.col(1), Some([0, 5]));
  assert_eq(g.col(2), Some([3, 0]));
  assert_eq(g.col(3), None);

  // CoW: keeping `g` alive forces copy on `sw`
  let sw = g.swap(0, 0, 1, 1);
  assert_eq(g.get(0, 0), Some(1));
  assert_eq(g.get(1, 1), Some(5));
  assert_eq(sw.get(0, 0), Some(5));
  assert_eq(sw.get(1, 1), Some(1));

  // Self-swap and OOB swap return unchanged
  let same = sw.swap(0, 0, 0, 0);
  assert_eq(same.get(0, 0), Some(5));
  let oob = same.swap(0, 0, 9, 0);
  assert_eq(oob.get(0, 0), Some(5));

  let filled = oob.fill(7);
  assert_eq(filled.rows(), 2);
  assert_eq(filled.cols(), 3);
  assert_eq(filled.get(0, 0), Some(7));
  assert_eq(filled.get(1, 2), Some(7));
}

test "grid helpers with String elements" {
  let g = grid.new[String](2, 2, "x")
    .set(0, 1, "b")
    .set(1, 0, "c")
    .swap(0, 1, 1, 0);
  assert_eq(g.get(0, 1), Some("c"));
  assert_eq(g.get(1, 0), Some("b"));
  assert_eq(g.get_or(5, 5, "fallback"), "fallback");
  assert_eq(g.row(0), Some(["x", "c"]));
  assert_eq(g.col(0), Some(["x", "b"]));
  let f = g.fill("z");
  assert_eq(f.get(0, 0), Some("z"));
  assert_eq(f.get(1, 1), Some("z"));
}
"#;
  fs::write(&file, src).expect("write grid_test.gob");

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
fn e2e_grid_set_oob_traps_on_wasi_and_native() {
  let dir = fresh_temp_dir("oob");
  let file = dir.join("oob.gob");
  fs::write(
    &file,
    r#"
use std.collections.grid.{self, Grid};

fn main() {
  let g = grid.new[i64](2, 2, 0);
  let _ = g.set(2, 0, 1);
}
"#,
  )
  .expect("write oob.gob");

  for target in ["wasi", "native"] {
    let out = Command::new(gob_binary())
      .args(["run", file.to_str().unwrap(), "--target", target])
      .output()
      .expect("run gob run");
    assert!(
      !out.status.success(),
      "expected OOB grid.set to trap on --target {target}, but exited 0"
    );
  }
  let _ = fs::remove_dir_all(&dir);
}

#[test]
fn grid_rejects_i64_indices_and_legacy_pascal_module_calls() {
  // 1. Legacy `Grid.new` / `Grid.rows` fail with E0203 and lowercase migration hint.
  let leg = r#"
use std.collections.grid.Grid;
fn bad() -> Grid[i64] {
  Grid.new(2, 2, 0)
}
"#;
  let ast = parse_source("legacy_grid.gob", leg).expect("parse ok");
  let errs = check_program("legacy_grid.gob", leg, &ast).expect_err("Grid.new must be rejected");
  assert!(
    errs.iter().any(|e| e.error_code == E0203_UNDEFINED_SYMBOL && e.message.contains("grid.new")),
    "expected E0203 mentioning grid.new, got {errs:?}"
  );

  // 2. Explicit `i64` variables rejected for `rows`, `cols`, `r`, `c` (expect `usize`).
  let bad_ty = r#"
use std.collections.grid.{self, Grid};
fn bad(n: i64) -> Option[i64] {
  let g = grid.new[i64](n, n, 0);
  let g2 = g.set(n, 0, 1);
  g2.get(0, n)
}
"#;
  let ast2 = parse_source("bad_grid_ty.gob", bad_ty).expect("parse ok");
  let errs2 = check_program("bad_grid_ty.gob", bad_ty, &ast2).expect_err("i64 grid indices must fail");
  let mismatches = errs2.iter().filter(|e| e.error_code == E0202_TYPE_MISMATCH).count();
  assert!(
    mismatches >= 4,
    "expected >= 4 E0202_TYPE_MISMATCH diagnostics for i64 rows/cols/r/c, got {errs2:?}"
  );
}

#[test]
fn gob_doc_for_grid_uses_lowercase_usize_and_omits_removed_helpers() {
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
  let grid_mod = stdlib.module("std.collections.grid").expect("std.collections.grid exists");
  let names: Vec<&str> = grid_mod.items.iter().map(|i| i.name.as_str()).collect();
  for expected in ["len", "is_empty", "in_bounds", "get_or", "row", "col", "swap", "fill"] {
    assert!(names.contains(&expected), "missing `{expected}` in std.collections.grid docs: {names:?}");
  }
  assert!(!names.contains(&"grid_area"), "grid_area must be removed");
  assert!(!names.contains(&"unused_collections_helper"), "unused_collections_helper must be removed");

  let md = render_ai_markdown(&stdlib);
  assert!(md.contains("grid.new[T](rows: usize, cols: usize, fill: T) -> Grid[T]"));
  assert!(!md.contains("Grid.new"));
  assert!(!md.contains("grid_area"));
  assert!(!md.contains("unused_collections_helper"));
}
