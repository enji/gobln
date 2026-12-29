//! Unit and end-to-end tests for `library/std/collections/*.gob`
//! (`map.update`, `set.union`/`intersection`/`difference`, `PriorityQueue[T]`, `BitSet`).
//!
//! Verifies both `--target wasi` and `--target native`, Controlled First-Argument ADL,
//! FBIP `rc == 1` vs. CoW `rc > 1`, non-64-multiple `BitSet` padding masking, runtime traps,
//! and zero native memory leaks via `gob_get_live_allocs()`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, format_diagnostics_json, parse_source};
use gobln_syntax::diagnostic::{E0203_UNDEFINED_SYMBOL, E0303_UNSATISFIED_TRAIT_BOUND};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_task09_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gobln-runtime");
        assert!(rt_status.success(), "cargo build -p gobln-runtime failed");

        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");

        manifest_dir.join("target/debug/gob")
    })
}

fn assert_traps_on_both_targets(tag: &str, source: &str) {
    let gob = gob_binary();
    let dir = fresh_temp_dir(tag);
    let path = dir.join(format!("{tag}.gob"));
    fs::write(&path, source).expect("write source");
    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args([
                "exec",
                "--no-cache",
                "--target",
                target,
                path.to_str().unwrap(),
            ])
            .output()
            .unwrap_or_else(|e| panic!("gob run --target {target} failed to launch: {e}"));
        assert!(
            !out.status.success(),
            "expected runtime trap on target {target} for `{tag}`, but exited 0:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_bitset_ops_padding_cow_adl_and_traps_wasi_and_native() {
    // Pure BitSet ops, padding, CoW, and ADL assertions live in `tests/gob/collections.gob`.
    // Runtime traps: OOB inside last word (`idx == 65` when `len == 65`), OOB set/clear/toggle, length mismatch on and/or/xor
    assert_traps_on_both_targets(
        "bitset_get_oob",
        r#"
use std::collections::bitset::BitSet;
fn main() {
  let bs = BitSet::new(65usize);
  let _ = bs.get(65usize);
}
"#,
    );
    assert_traps_on_both_targets(
        "bitset_set_oob",
        r#"
use std::collections::bitset::BitSet;
fn main() {
  let bs = BitSet::new(10usize);
  let _ = bs.set(10usize);
}
"#,
    );
    assert_traps_on_both_targets(
        "bitset_clear_oob",
        r#"
use std::collections::bitset::BitSet;
fn main() {
  let bs = BitSet::ones(10usize);
  let _ = bs.clear(12usize);
}
"#,
    );
    assert_traps_on_both_targets(
        "bitset_toggle_oob",
        r#"
use std::collections::bitset::BitSet;
fn main() {
  let bs = BitSet::new(0usize);
  let _ = bs.toggle(0usize);
}
"#,
    );
    assert_traps_on_both_targets(
        "bitset_and_len_mismatch",
        r#"
use std::collections::bitset::BitSet;
fn main() {
  let a = BitSet::new(10usize);
  let b = BitSet::new(20usize);
  let _ = a.and(b);
}
"#,
    );
    assert_traps_on_both_targets(
        "bitset_or_len_mismatch",
        r#"
use std::collections::bitset::BitSet;
fn main() {
  let a = BitSet::ones(64usize);
  let b = BitSet::ones(65usize);
  let _ = a.or(b);
}
"#,
    );
    assert_traps_on_both_targets(
        "bitset_xor_len_mismatch",
        r#"
use std::collections::bitset::BitSet;
fn main() {
  let a = BitSet::new(1usize);
  let b = BitSet::new(2usize);
  let _ = a.xor(b);
}
"#,
    );
}

#[test]
fn e2e_native_zero_leak_collections_fbip() {
    let src = r#"
use std::collections::bitset::BitSet;
use std::collections::priority_queue::PriorityQueue;
use std::testing::assert;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn work() -> i64 {
  // 1. map::update with dynamic heap-allocated String default dropped on present keys (zero leaks!)
  let m0: Map[i64, String] = map::new()
    .(map::update)(1, "base-1", |s| s)
    .(map::update)(2, "base-2", |s| s);
  let m1 = (0..5).fold(m0, |acc, i| {
    let unused_def = "drop-default-{i}";
    acc.update(1, unused_def, |s| s)
  });
  let mc = (0..10).fold(map::new[i64, i64](), |acc, i| acc.update(i % 3, 1, |n| n + 1));
  let map_score = (len(m1) + len(mc)) as i64;

  // 2. set::union / intersection / difference with Set[String]
  let sa: Set[String] = set::new().insert("a").insert("b").insert("c");
  let sb: Set[String] = set::new().insert("b").insert("c").insert("d");
  let su = sa.union(sb);
  let si = sa.intersection(sb);
  let sd = sa.difference(sb);
  let set_score = (len(su) + len(si) + len(sd)) as i64;

  // 3. PriorityQueue[i64] + PriorityQueue[String] with FBIP push/pop + CoW fork
  let pq = (0..12).fold(PriorityQueue::new[i64](), |q, i| q.push((i * 7) % 11));
  let pq_fork = pq.push(99);
  let (pq_a, top_a) = pq.pop();
  let (pq_b, top_b) = pq_fork.pop();
  let pq_score = (top_a.get_or(0)) + (top_b.get_or(0)) + (len(pq_a) as i64) + (len(pq_b) as i64);

  let pqs = PriorityQueue::new[String]()
    .push("alpha")
    .push("omega")
    .push("mid");
  let (_, top_s) = pqs.pop();
  let pqs_len = len(top_s.get_or("")) as i64;

  // 4. BitSet with FBIP in-place set/clear/toggle/and/or/xor + CoW fork
  let bs0 = BitSet::new(130usize)
    .set(1usize)
    .set(63usize)
    .set(64usize)
    .set(129usize)
    .toggle(63usize)
    .clear(1usize);
  let bs1 = BitSet::ones(130usize);
  let bs_and = bs0.and(bs1);
  let bs_or = bs0.or(bs1);
  let bs_xor = bs_and.xor(bs_or);
  let bs_score = (bs_xor.count_ones()) as i64;

  map_score + set_score + pq_score + pqs_len + bs_score
}

fn main() with(Ffi, Console) {
  let before = gob_get_live_allocs();
  let res = work();
  let after = gob_get_live_allocs();
  assert(after == before);
  Console::println("collections-leak-free:{res}");
}
"#;
    let gob = gob_binary();
    let dir = fresh_temp_dir("native_zero_leak_collections");
    let path = dir.join("native_zero_leak_collections.gob");
    fs::write(&path, src).expect("write source");

    let out = Command::new(gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("run native zero-leak test");
    assert!(
        out.status.success(),
        "native zero-leak test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("collections-leak-free:"),
        "unexpected stdout: {stdout}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn typeck_enforces_collections_trait_bounds() {
    let bad_pq_ord = r#"
use std::collections::priority_queue::PriorityQueue;
type NoOrd = (x: i64);
fn f() -> PriorityQueue[NoOrd] {
  PriorityQueue::new[NoOrd]().push(NoOrd(1))
}
"#;
    let ast = parse_source("bad_pq.gob", bad_pq_ord).unwrap();
    let errs = check_program("bad_pq.gob", bad_pq_ord, &ast).expect_err("NoOrd must fail T: Ord");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303 for PriorityQueue::push[NoOrd], got: {}",
        format_diagnostics_json(&errs)
    );

    let bad_set_hash = r#"
use std::collections::set::Set;
type NoHash = (x: i64);
fn f(a: Set[NoHash], b: Set[NoHash]) -> Set[NoHash] {
  set::union(a, b)
}
"#;
    let ast2 = parse_source("bad_set.gob", bad_set_hash).unwrap();
    let errs2 =
        check_program("bad_set.gob", bad_set_hash, &ast2).expect_err("NoHash must fail T: Hash");
    assert!(
        errs2
            .iter()
            .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303 for set::union[NoHash], got: {}",
        format_diagnostics_json(&errs2)
    );
}

#[test]
fn submodules_disambiguate_new_support_import_forms_override_and_reject_old_path() {
    // Sub-case 1 (dual `bitset` and `priority_queue` imports) lives in `tests/gob/collections.gob`.

    // 2. Braced multi-item import `use std.collections.bitset.{BitSet, new};`
    let braced_src = r#"
use std::collections::bitset::{BitSet, new};
use std::testing::assert_eq;

fn main() {
  let bs: BitSet = new(8usize).set(5usize);
  assert_eq(bs.len(), 8usize);
  assert_eq(bs.count_ones(), 1usize);
}
"#;
    let braced_ast = parse_source("braced.gob", braced_src).expect("parse braced ok");
    check_program("braced.gob", braced_src, &braced_ast)
        .unwrap_or_else(|d| panic!("braced import failed: {}", format_diagnostics_json(&d)));

    // 3. Old flat paths (`use std.collections.BitSet;` and `use std.collections;`) fail cleanly with E0203
    for old in [
        "use std::collections::BitSet;\nfn main() {}",
        "use std::collections::Map;\nfn main() {}",
        "use std::collections;\nfn main() {}",
    ] {
        let ast = parse_source("old_coll.gob", old).expect("parse ok");
        let errs = check_program("old_coll.gob", old, &ast)
            .expect_err(&format!("old import must fail: `{old}`"));
        assert!(
            errs.iter().any(|e| e.error_code == E0203_UNDEFINED_SYMBOL),
            "expected E0203 for `{old}`, got: {}",
            format_diagnostics_json(&errs)
        );
    }

    // 4. `GOB_STDLIB_DIR` override resolves nested `std.collections.bitset`
    let ovr_dir = fresh_temp_dir("override_stdlib");
    let ovr_coll = ovr_dir.join("collections");
    fs::create_dir_all(&ovr_coll).expect("create override collections dir");
    let ovr_bitset = r#"
type BitSet = (words: Vec[u64], len: usize);
fn new(len: usize) -> BitSet {
  let empty: Vec[u64] = [];
  BitSet(words: empty, len: len)
}
fn len(bs: BitSet) -> usize {
  bs.len + 100usize
}
"#;
    fs::write(ovr_coll.join("bitset.gob"), ovr_bitset).expect("write override bitset.gob");
    let ovr_main = r#"
use std::collections::bitset;
use std::testing::assert_eq;

fn main() {
  let bs = bitset::new(5usize);
  assert_eq(bitset::len(bs), 105usize);
}
"#;
    let ovr_main_path = ovr_dir.join("main.gob");
    fs::write(&ovr_main_path, ovr_main).expect("write override main.gob");
    let ovr_out = Command::new(gob_binary())
        .env("GOB_STDLIB_DIR", &ovr_dir)
        .args(["exec", "--target", "wasi"])
        .arg(&ovr_main_path)
        .output()
        .expect("run gob with GOB_STDLIB_DIR");
    assert!(
        ovr_out.status.success(),
        "GOB_STDLIB_DIR override failed:\nstderr={}",
        String::from_utf8_lossy(&ovr_out.stderr)
    );

    let _ = fs::remove_dir_all(&ovr_dir);
}
