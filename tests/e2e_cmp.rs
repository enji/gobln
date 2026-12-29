//! Unit and end-to-end tests for unified `Ord.{max, min, clamp}` dispatch,
//! traversal `max`/`min` coexistence, and removal of `std.cmp`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_doc::{extract_stdlib, render_ai_markdown};
use gobln_syntax::diagnostic::{
    E0202_TYPE_MISMATCH, E0206_ARITY_MISMATCH, E0303_UNSATISFIED_TRAIT_BOUND,
};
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
fn e2e_ord_max_min_clamp_primitives_floats_strings_generics_and_ties() {
    let dir = fresh_temp_dir("main");
    let file = dir.join("ord_cmp_test.gob");
    let src = r#"
use std::float;
use std::testing::{assert, assert_eq};

// Custom Ord comparing only `key`, allowing tie-breaking verification via `tag`.
type Keyed = (key: i64, tag: String) derive(Eq);

impl Ord for Keyed {
  fn cmp(a: Keyed, b: Keyed) -> Ordering {
    if a.key < b.key {
      Ordering::Less
    } else if a.key > b.key {
      Ordering::Greater
    } else {
      Ordering::Equal
    }
  }
}

type Pair = (a: i64, b: i64) derive(Eq, Ord, Show);

fn prod4_at(a: i64, b: i64) -> i64 {
  a * b
}

fn generic_bounds[T: Ord](x: T, lo: T, hi: T) -> (T, T, T) {
  (x.max(hi), x.min(lo), x.clamp(lo, hi))
}

fn trace_val(label: String, v: i64) -> i64 with(Console) {
  print("{label}");
  v
}

test "Ord qualified, unqualified, dot-call, and chained dispatch with no std.cmp import" {
  let horiz = 12;
  let vert = 40;
  let diag_r = 25;
  let diag_l = 30;
  assert_eq(horiz.max(vert).max(diag_r).max(diag_l), 40);
  assert_eq(10.max(prod4_at(6, 7)), 42);
  assert_eq(horiz.min(vert).min(diag_r).min(diag_l), 12);

  assert_eq(Ord::max(3, 5), 5);
  assert_eq(Ord::min(3, 5), 3);
  assert_eq(max(3, 5), 5);
  assert_eq(min(3, 5), 3);
  assert_eq(Ord::max(-10, -2), -2);
  assert_eq(Ord::min(-10, -2), -10);

  let big1 = 10_000_000_000_000_000_000u64;
  let big2 = 10_000_000_000_000_000_001u64;
  assert_eq(big1.max(big2), big2);
  assert_eq(big1.min(big2), big1);

  assert_eq(false.max(true), true);
  assert_eq(false.min(true), false);
  assert_eq('a'.max('z'), 'z');
  assert_eq('a'.min('z'), 'a');

  // clamp forms and boundaries (including degenerate lo == hi)
  assert_eq(Ord::clamp(-5, 0, 10), 0);
  assert_eq(clamp(0, 0, 10), 0);
  assert_eq(5.clamp(0, 10), 5);
  assert_eq(10.clamp(0, 10), 10);
  assert_eq(12.clamp(0, 10), 10);
  assert_eq(3.clamp(5, 10), 5);
  assert_eq(99.clamp(7, 7), 7);

  // Nested calls with zero temp-name collisions
  assert_eq(4.max(9).min(7), 7);
  assert_eq(8.clamp(2.max(5), 10.min(7)), 7);

  // Mixed typed variable + unsuffixed literals
  let x: u32 = 15;
  assert_eq(x.clamp(0, 10), 10u32);
  let y: usize = 2;
  assert_eq(y.clamp(5, 10), 5usize);

  // Generic [T: Ord]
  let (gm, gn, gc) = generic_bounds(12, 0, 10);
  assert_eq(gm, 12);
  assert_eq(gn, 0);
  assert_eq(gc, 10);

  // 1-arg traversal coexistence
  let xs: Vec[i64] = [3, 1, 2];
  assert_eq(xs.max(), Some(3));
  assert_eq(xs.min(), Some(1));
  assert_eq((0..5).min(), Some(0));
  assert_eq((0..5).max(), Some(4));
}

test "Ord float total order and -0.0 / +0.0 left-bias" {
  let nan64 = 0.0 / 0.0;
  let pinf64 = 1.0 / 0.0;
  let ninf64 = -1.0 / 0.0;
  assert(float::is_nan(Ord::max(1.0, nan64)));
  assert_eq(Ord::min(1.0, nan64), 1.0);
  // In Gobln's total order, NaN > 1.0, so clamp(NaN, 0.0, 1.0) returns hi (1.0).
  assert_eq(Ord::clamp(nan64, 0.0, 1.0), 1.0);
  assert_eq(nan64.clamp(0.0, 1.0), 1.0);
  assert_eq(Ord::max(ninf64, pinf64), pinf64);
  assert_eq(Ord::min(ninf64, pinf64), ninf64);

  let nan32 = 0.0f32 / 0.0f32;
  assert(float::is_nan(Ord::max(1.0f32, nan32)));
  assert_eq(Ord::min(1.0f32, nan32), 1.0f32);
  assert_eq(Ord::clamp(nan32, 0.0f32, 1.0f32), 1.0f32);

  // Left-bias on equal -0.0 and +0.0: verify sign bit via 1.0 / x
  let mz = (-0.0).max(0.0);
  let mn = (-0.0).min(0.0);
  assert((1.0 / mz) < 0.0);
  assert((1.0 / mn) < 0.0);
}

test "Ord String RC safety, derived Ord, and manual Ord tie-breaking" {
  let s_lo = "alpha".append("");
  let s_hi = "mu".append("");
  assert_eq("apple".max("banana"), "banana");
  assert_eq("apple".min("banana"), "apple");
  assert_eq("aaa".clamp(s_lo, s_hi), "alpha");
  assert_eq("beta".clamp(s_lo, s_hi), "beta");
  assert_eq("zeta".clamp(s_lo, s_hi), "mu");

  let p1 = Pair(a: 1, b: 2);
  let p2 = Pair(a: 1, b: 5);
  assert_eq(p1.max(p2), p2);
  assert_eq(p1.min(p2), p1);

  let k1 = Keyed(key: 5, tag: "first");
  let k2 = Keyed(key: 5, tag: "second");
  assert_eq(k1.max(k2).tag, "first");
  assert_eq(k1.min(k2).tag, "first");

  // clamp preserves `x` on ties `x == lo` and `x == hi`
  let lo = Keyed(key: 1, tag: "lo");
  let hi = Keyed(key: 10, tag: "hi");
  let x_eq_lo = Keyed(key: 1, tag: "x_lo");
  let x_eq_hi = Keyed(key: 10, tag: "x_hi");
  assert_eq(x_eq_lo.clamp(lo, hi).tag, "x_lo");
  assert_eq(x_eq_hi.clamp(lo, hi).tag, "x_hi");
}

fn main() with(Console) {
  let r = trace_val("X", 5).clamp(trace_val("L", 1), trace_val("H", 10));
  assert_eq(r, 5);
  println("ok");
}
"#;
    fs::write(&file, src).expect("write ord_cmp_test.gob");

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

        let run = Command::new(gob_binary())
            .args(["exec", "--target", target, file.to_str().unwrap()])
            .output()
            .expect("run gob run");
        assert!(
            run.status.success(),
            "gob run --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            "XLHok\n",
            "each Ord::clamp argument must evaluate exactly once on target `{target}`"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_user_defined_max_and_clamp_are_not_shadowed() {
    let dir = fresh_temp_dir("user_shadow");
    let file = dir.join("user_shadow.gob");
    let src = r#"
use std::testing::assert_eq;

fn max(a: i64, b: i64) -> i64 {
  a + b + 100
}

fn clamp(x: i64, lo: i64, hi: i64) -> i64 {
  x + lo + hi + 1000
}

test "user-defined max and clamp win over Ord max and clamp" {
  assert_eq(max(2, 3), 105);
  assert_eq(2.max(3), 105);
  assert_eq(clamp(1, 2, 3), 1006);
  assert_eq(1.clamp(2, 3), 1006);
  // Explicit Ord.* still works directly
  assert_eq(Ord::max(2, 3), 3);
  assert_eq(Ord::clamp(12, 0, 10), 10);
}
"#;
    fs::write(&file, src).expect("write user_shadow.gob");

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
fn ord_cmp_diagnostics_and_std_cmp_removed() {
    // Non-Ord type rejected with E0303_UNSATISFIED_TRAIT_BOUND
    let non_ord = r#"
type NoOrd = (x: i64);
fn bad_max(a: NoOrd, b: NoOrd) -> NoOrd {
  a.max(b)
}
fn bad_clamp(x: NoOrd, lo: NoOrd, hi: NoOrd) -> NoOrd {
  x.clamp(lo, hi)
}
"#;
    let ast1 = parse_source("no_ord.gob", non_ord).expect("parse ok");
    let errs1 = check_program("no_ord.gob", non_ord, &ast1).expect_err("non-Ord must fail");
    let e303_count = errs1
        .iter()
        .filter(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND)
        .count();
    assert_eq!(
        e303_count, 2,
        "expected 2 E0303_UNSATISFIED_TRAIT_BOUND, got {errs1:?}"
    );

    // Mismatched types rejected with E0202_TYPE_MISMATCH
    let mismatch_max = "fn bad(a: i64, b: u64) -> i64 { a.max(b) }";
    let ast2 = parse_source("mm_max.gob", mismatch_max).expect("parse ok");
    let errs2 =
        check_program("mm_max.gob", mismatch_max, &ast2).expect_err("mismatched max must fail");
    assert!(
        errs2.iter().any(|e| e.error_code == E0202_TYPE_MISMATCH),
        "expected E0202_TYPE_MISMATCH, got {errs2:?}"
    );

    let mismatch_clamp = "fn bad(x: i64, lo: u64, hi: i64) -> i64 { x.clamp(lo, hi) }";
    let ast3 = parse_source("mm_clamp.gob", mismatch_clamp).expect("parse ok");
    let errs3 = check_program("mm_clamp.gob", mismatch_clamp, &ast3)
        .expect_err("mismatched clamp must fail");
    assert!(
        errs3.iter().any(|e| e.error_code == E0202_TYPE_MISMATCH),
        "expected E0202_TYPE_MISMATCH, got {errs3:?}"
    );

    // Wrong arities rejected with E0206_ARITY_MISMATCH
    for bad in [
        "fn bad() { let _ = Ord::clamp(1, 2); }",
        "fn bad() { let _ = clamp(1, 2); }",
        "fn bad() { let _ = max(1, 2, 3); }",
        "fn bad() { let _ = std::iter::max([1, 2], [3, 4]); }",
        "fn bad() { let _ = std::iter::min([1, 2], [3, 4]); }",
    ] {
        let ast = parse_source("arity.gob", bad).expect("parse ok");
        let errs = check_program("arity.gob", bad, &ast)
            .expect_err(&format!("expected arity error for `{bad}`"));
        assert!(
            errs.iter().any(|e| e.error_code == E0206_ARITY_MISMATCH),
            "`{bad}` expected E0206_ARITY_MISMATCH, got {errs:?}"
        );
    }

    // `use std.cmp;` and `use std.cmp.max;` fail as missing module
    for bad in ["use std::cmp;", "use std::cmp::max;"] {
        let ast = parse_source("missing_cmp.gob", bad).expect("parse ok");
        let errs =
            check_program("missing_cmp.gob", bad, &ast).expect_err(&format!("`{bad}` must fail"));
        assert!(!errs.is_empty(), "`{bad}` must emit missing-module error");
    }
}

#[test]
fn gob_doc_removes_std_cmp_and_documents_ord_clamp() {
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
        stdlib.module("std::cmp").is_none(),
        "std::cmp must be removed from stdlib"
    );

    let md = render_ai_markdown(&stdlib);
    assert!(
        !md.contains("## `std::cmp`"),
        "rendered stdlib.md must not contain std::cmp"
    );
    assert!(
        md.contains("`Ord::clamp`"),
        "rendered stdlib.md must document Ord::clamp"
    );
}
