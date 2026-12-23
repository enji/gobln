//! Unit and end-to-end tests for `std.collections.grid` (`grid.*`, `Grid[T]`, `(width, height)` / `(x, y)` `usize` API, and helpers).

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
fn e2e_grid_width_height_xy_nonsquare_helpers_and_string_elems() {
  let dir = fresh_temp_dir("main");
  let file = dir.join("grid_test.gob");
  let src = r#"
use std.collections.grid.{self, Grid};
use std.testing.{assert, assert_eq};

fn sum_grid(g: grid.Grid[u32]) -> u32 {
  (0..g.height()).fold(0u32, |acc, y| {
    (0..g.width()).fold(acc, |inner, x| {
      inner + g.get_or(x, y, 0u32)
    })
  })
}

test "grid casing, qualified type, usize interop, and explicit type arg" {
  let w: usize = 20;
  let h: usize = 12;
  let g0: grid.Grid[u32] = grid.new[u32](w, h, 0);
  assert_eq(g0.width(), w);
  assert_eq(g0.height(), h);
  assert_eq(g0.len(), 240);
  assert(!g0.is_empty());
  assert(g0.in_bounds(19, 11));
  assert(!g0.in_bounds(20, 0));
  assert(!g0.in_bounds(0, 12));

  let g1 = g0.set(18, 2, 10u32).set(10, 11, 32u32);
  assert_eq(sum_grid(g1), 42u32);
  assert_eq(g1.get(18, 2), Some(10u32));
  assert_eq(g1.get(2, 18), None);
  assert_eq(g1.get(20, 0), None);
  assert_eq(g1.get_or(0, 12, 99u32), 99u32);
}

test "non-square grid (width=3, height=2) asymmetric coordinates, row, col, swap, and CoW" {
  let g0 = grid.new[i64](3, 2, 0);
  assert_eq(g0.width(), 3);
  assert_eq(g0.height(), 2);
  assert_eq(g0.len(), 6);

  let g = (0usize..2).fold(g0, |acc, y| {
    (0usize..3).fold(acc, |acc2, x| {
      acc2.set(x, y, (10 * y + x) as i64)
    })
  });

  // Verify every cell reads back identically under (x, y)
  (0usize..2).each(|y| {
    (0usize..3).each(|x| {
      assert_eq(g.get(x, y), Some((10 * y + x) as i64));
    });
  });

  // Asymmetric bounds checks catch width/height swaps
  assert(g.in_bounds(2, 1));
  assert(!g.in_bounds(3, 0));
  assert(!g.in_bounds(0, 2));
  assert(!g.in_bounds(1, 2));

  // Row-major row/col slices
  assert_eq(g.row(0), Some([0, 1, 2]));
  assert_eq(g.row(1), Some([10, 11, 12]));
  assert_eq(g.row(2), None);
  assert_eq(g.col(0), Some([0, 10]));
  assert_eq(g.col(1), Some([1, 11]));
  assert_eq(g.col(2), Some([2, 12]));
  assert_eq(g.col(3), None);

  // CoW: keeping `g` alive forces copy on `sw`; swaps (x=2, y=0) [2] with (x=0, y=1) [10]
  let sw = g.swap(2, 0, 0, 1);
  assert_eq(g.get(2, 0), Some(2));
  assert_eq(g.get(0, 1), Some(10));
  assert_eq(sw.get(2, 0), Some(10));
  assert_eq(sw.get(0, 1), Some(2));
  assert_eq(sw.row(0), Some([0, 1, 10]));
  assert_eq(sw.row(1), Some([2, 11, 12]));

  // Self-swap and OOB swap return unchanged
  let same = sw.swap(2, 0, 2, 0);
  assert_eq(same.get(2, 0), Some(10));
  let oob = same.swap(0, 0, 0, 2);
  assert_eq(oob.get(0, 0), Some(0));
  let oob2 = oob.swap(3, 0, 0, 0);
  assert_eq(oob2.get(0, 0), Some(0));

  let filled = oob2.fill(7);
  assert_eq(filled.width(), 3);
  assert_eq(filled.height(), 2);
  assert_eq(filled.get(0, 0), Some(7));
  assert_eq(filled.get(2, 1), Some(7));
}

test "grid zero-sized dimensions" {
  let z00 = grid.new[i64](0, 0, 1);
  let z03 = grid.new[i64](0, 3, 1);
  let z30 = grid.new[i64](3, 0, 1);
  assert_eq(z00.len(), 0);
  assert_eq(z03.len(), 0);
  assert_eq(z30.len(), 0);
  assert(z00.is_empty());
  assert(z03.is_empty());
  assert(z30.is_empty());
  assert(!z00.in_bounds(0, 0));
  assert(!z03.in_bounds(0, 0));
  assert(!z30.in_bounds(0, 0));
  assert_eq(z00.get(0, 0), None);
  assert_eq(z03.get(0, 0), None);
  assert_eq(z30.get(0, 0), None);
  assert_eq(z00.row(0), None);
  assert_eq(z03.row(0), Some([]));
  assert_eq(z30.row(0), None);
  assert_eq(z00.col(0), None);
  assert_eq(z03.col(0), None);
  assert_eq(z30.col(0), Some([]));
}

test "grid helpers with String elements" {
  let g = grid.new[String](3, 2, "x")
    .set(2, 0, "c")
    .set(0, 1, "b")
    .swap(2, 0, 0, 1);
  assert_eq(g.get(2, 0), Some("b"));
  assert_eq(g.get(0, 1), Some("c"));
  assert_eq(g.get_or(3, 0, "fallback"), "fallback");
  assert_eq(g.get_or(0, 2, "fallback"), "fallback");
  assert_eq(g.row(0), Some(["x", "x", "b"]));
  assert_eq(g.col(0), Some(["x", "c"]));
  let f = g.fill("z");
  assert_eq(f.width(), 3);
  assert_eq(f.height(), 2);
  assert_eq(f.get(2, 1), Some("z"));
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
  let file_x = dir.join("oob_x.gob");
  let file_y = dir.join("oob_y.gob");
  fs::write(
    &file_x,
    r#"
use std.collections.grid.{self, Grid};

fn main() {
  let g = grid.new[i64](3, 2, 0);
  let _ = g.set(3, 0, 1);
}
"#,
  )
  .expect("write oob_x.gob");
  fs::write(
    &file_y,
    r#"
use std.collections.grid.{self, Grid};

fn main() {
  let g = grid.new[i64](3, 2, 0);
  let _ = g.set(0, 2, 1);
}
"#,
  )
  .expect("write oob_y.gob");

  for file in [&file_x, &file_y] {
    for target in ["wasi", "native"] {
      let out = Command::new(gob_binary())
        .args(["run", file.to_str().unwrap(), "--target", target])
        .output()
        .expect("run gob run");
      assert!(
        !out.status.success(),
        "expected OOB grid.set ({}) to trap on --target {target}, but exited 0",
        file.display()
      );
    }
  }
  let _ = fs::remove_dir_all(&dir);
}

#[test]
fn grid_rejects_removed_rows_cols_i64_indices_and_legacy_pascal_module_calls() {
  // 1. Legacy `Grid.new` fails with E0203 and lowercase migration hint.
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

  // 2. Removed `rows` / `cols` aliases fail with E0203 (no stale wrapper aliases).
  let old_methods = r#"
use std.collections.grid.{self, Grid};
fn bad_dims(g: Grid[i64]) -> usize {
  g.rows() + g.cols() + grid.rows(g) + grid.cols(g)
}
"#;
  let ast_old = parse_source("old_grid_methods.gob", old_methods).expect("parse ok");
  let errs_old = check_program("old_grid_methods.gob", old_methods, &ast_old).expect_err("rows/cols must be rejected");
  let undefs = errs_old.iter().filter(|e| e.error_code == E0203_UNDEFINED_SYMBOL).count();
  assert!(
    undefs >= 4,
    "expected >= 4 E0203_UNDEFINED_SYMBOL diagnostics for removed rows/cols, got {errs_old:?}"
  );

  // 3. Explicit `i64` variables rejected for `width`, `height`, `x`, `y` (expect `usize`).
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
    "expected >= 4 E0202_TYPE_MISMATCH diagnostics for i64 width/height/x/y, got {errs2:?}"
  );
}

#[test]
fn gob_doc_for_grid_uses_width_height_xy_and_row_major() {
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
  assert!(md.contains("grid.new[T](width: usize, height: usize, fill: T) -> Grid[T]"));
  assert!(md.contains("grid.width[T](g: Grid[T]) -> usize"));
  assert!(md.contains("grid.height[T](g: Grid[T]) -> usize"));
  assert!(md.contains("y * width + x"));
  assert!(!md.contains("grid.rows"));
  assert!(!md.contains("grid.cols"));
  assert!(!md.contains("Grid.new"));
}
