//! Unit and end-to-end tests for `stdlib/collections/*.gob`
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

fn run_both_targets(tag: &str, source: &str, expected_stdout: &str) {
  let gob = gob_binary();
  let dir = fresh_temp_dir(tag);
  let path = dir.join(format!("{tag}.gob"));
  fs::write(&path, source).expect("write source");
  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["run", "--no-cache", "--target", target, path.to_str().unwrap()])
      .output()
      .unwrap_or_else(|e| panic!("gob run --target {target} failed to launch: {e}"));
    assert!(
      out.status.success(),
      "gob run --target {target} failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&out.stdout),
      expected_stdout,
      "stdout mismatch on target {target}"
    );
  }
  let _ = fs::remove_dir_all(&dir);
}

fn assert_traps_on_both_targets(tag: &str, source: &str) {
  let gob = gob_binary();
  let dir = fresh_temp_dir(tag);
  let path = dir.join(format!("{tag}.gob"));
  fs::write(&path, source).expect("write source");
  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["run", "--no-cache", "--target", target, path.to_str().unwrap()])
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
fn e2e_map_update_and_set_algebra_wasi_and_native() {
  let src = r#"
use std::testing::{assert, assert_eq};

effect Audit {
  fn tick(n: i64);
}

fn bump_with_audit(m: Map[String, i64], k: String) -> Map[String, i64] with(Audit) {
  m.update(k, 1, |n| {
    Audit::tick(n);
    n + 1
  })
}

fn main() with(Console) {
  // 1. map::update: absent inserts default WITHOUT invoking callback; present updates with f(v) & propagates effects.
  let m0: Map[String, i64] = map::new();
  let m1 = handle {
    m0
      .bump_with_audit("a")
      .bump_with_audit("b")
      .bump_with_audit("a")
      .bump_with_audit("a")
  } {
    Audit::tick(prev) -> {
      // Must only fire when key "a" was already present (prev == 1, then prev == 2)
      assert(prev == 1 || prev == 2);
      resume(())
    },
  };
  assert_eq(m1.get("a"), Some(3));
  assert_eq(m1.get("b"), Some(1));

  // CoW isolation when rc > 1
  let m2 = m1.update("a", 0, |n| n * 10);
  assert_eq(m1.get("a"), Some(3));
  assert_eq(m2.get("a"), Some(30));

  // Dynamic String values & defaults (default dropped on hit)
  let ms0: Map[String, String] = map::new()
    .(map::update)("k", "init", |s| string::append(s, "!"));
  let ms1 = ms0.update("k", "unused-default", |s| string::append(s, "+ok"));
  assert_eq(ms1.get("k"), Some("init+ok"));

  // 2. set::union, set::intersection, set::difference (empty, disjoint, overlapping, identical, CoW, ADL)
  let e1: Set[i64] = set::new();
  let e2: Set[i64] = set::new();
  assert_eq(len(e1.union(e2)), 0usize);
  assert_eq(len(e1.intersection(e2)), 0usize);
  assert_eq(len(e1.difference(e2)), 0usize);

  let a: Set[i64] = set::new().insert(1).insert(2).insert(3);
  let b: Set[i64] = set::new().insert(3).insert(4).insert(5);
  let c: Set[i64] = set::new().insert(10).insert(20);

  let u = a.union(b);
  let inter_ab = a.intersection(b);
  let inter_ba = b.intersection(a);
  let inter_disj = a.intersection(c);
  let diff_ab = a.difference(b);
  let diff_same = a.difference(a);

  // CoW verified: `a` and `b` remain unmodified
  assert_eq(len(a), 3usize);
  assert_eq(len(b), 3usize);
  assert_eq(len(u), 5usize);
  assert((u.contains(1)) && (u.contains(5)));
  assert_eq(inter_ab.to_vec(), [3]);
  assert_eq(inter_ba.to_vec(), [3]);
  assert_eq(len(inter_disj), 0usize);
  assert_eq(len(diff_ab), 2usize);
  assert((diff_ab.contains(1)) && (diff_ab.contains(2)) && !(diff_ab.contains(3)));
  assert_eq(len(diff_same), 0usize);

  // Asymmetric intersection O(min(|small|, |large|)) with Set[String]
  let big_s: Set[String] = (0..20).map(|i| "s{i}").collect();
  let small_s: Set[String] = set::new().insert("s5").insert("s15").insert("missing");
  let inter_s1 = set::intersection(big_s, small_s);
  let inter_s2 = set::intersection(small_s, big_s);
  assert_eq(len(inter_s1), 2usize);
  assert_eq(len(inter_s2), 2usize);
  assert((inter_s1.contains("s5")) && (inter_s2.contains("s15")));

  Console::println("map-set-ok");
}
"#;
  run_both_targets("map_set", src, "map-set-ok\n");
}

#[test]
fn e2e_priority_queue_max_heap_cow_and_adl_wasi_and_native() {
  let src = r#"
use std::collections::priority_queue::PriorityQueue;
use std::testing::{assert, assert_eq};

fn drain_i64(pq: PriorityQueue[i64]) -> Vec[i64] {
  let init_out: Vec[i64] = [];
  let (_, out) = (0usize..len(pq)).fold((pq, init_out), |(q, acc), _| {
    let (q2, top) = q.pop();
    match top {
      Some(v) -> (q2, vec::push(acc, v)),
      None -> (q2, acc),
    }
  });
  out
}

fn main() with(Console) {
  // 1. Empty queue (both explicit type arg and bidirectional inference)
  let pq0 = PriorityQueue::new[i64]();
  assert_eq(PriorityQueue::len(pq0), 0usize);
  assert(is_empty(pq0));
  assert_eq(pq0.peek(), Option::None);
  let (pq0_after, pop0) = pq0.pop();
  assert_eq(pop0, Option::None);
  assert_eq(len(pq0_after), 0usize);

  // 2. Single element
  let pq1: PriorityQueue[i64] = PriorityQueue::new();
  let pq1b = pq1.push(42);
  assert_eq(pq1b.peek(), Some(42));
  assert_eq(drain_i64(pq1b), [42]);

  // 3. Scrambled + duplicate i64 values -> strict max-heap extraction order
  let nums: Vec[i64] = [7, 1, 9, 3, 9, 5, 2, 8, 1, 6, 4];
  let pq = nums.fold(PriorityQueue::new[i64](), |q, x| q.push(x));
  assert_eq(len(pq), 11usize);
  assert(!is_empty(pq));
  assert_eq(pq.peek(), Some(9));

  // CoW isolation when rc > 1: branching from shared `pq` leaves `pq` untouched
  let pq_branch = pq.push(100);
  assert_eq(pq.peek(), Some(9));
  assert_eq(pq_branch.peek(), Some(100));
  assert_eq(drain_i64(pq), [9, 9, 8, 7, 6, 5, 4, 3, 2, 1, 1]);
  assert_eq(drain_i64(pq_branch), [100, 9, 9, 8, 7, 6, 5, 4, 3, 2, 1, 1]);

  // 4. String max-heap
  let pq_str = PriorityQueue::new[String]()
    .push("banana")
    .push("cherry")
    .push("apple")
    .push("cherry");
  let (pq_s1, s1) = pq_str.pop();
  let (pq_s2, s2) = pq_s1.pop();
  let (pq_s3, s3) = pq_s2.pop();
  let (_, s4) = pq_s3.pop();
  assert_eq(s1, Some("cherry"));
  assert_eq(s2, Some("cherry"));
  assert_eq(s3, Some("banana"));
  assert_eq(s4, Some("apple"));

  // 5. f64 max-heap under unified total order (-Inf < finite < +Inf < NaN)
  let nan = 0.0 / 0.0;
  let pos_inf = 1.0 / 0.0;
  let neg_inf = -1.0 / 0.0;
  let pq_f = PriorityQueue::new[f64]()
    .push(1.5)
    .push(neg_inf)
    .push(nan)
    .push(pos_inf)
    .push(-2.5);
  let (pf1, f1) = pq_f.pop();
  let (pf2, f2) = pf1.pop();
  let (pf3, f3) = pf2.pop();
  let (pf4, f4) = pf3.pop();
  let (_, f5) = pf4.pop();
  assert_eq(f1, Some(nan));
  assert_eq(f2, Some(pos_inf));
  assert_eq(f3, Some(1.5));
  assert_eq(f4, Some(-2.5));
  assert_eq(f5, Some(neg_inf));

  Console::println("pq-ok");
}
"#;
  run_both_targets("priority_queue", src, "pq-ok\n");
}

#[test]
fn e2e_bitset_ops_padding_cow_adl_and_traps_wasi_and_native() {
  let src = r#"
use std::collections::bitset::BitSet;
use std::testing::{assert, assert_eq};

fn main() with(Console) {
  // 1. Non-64-multiple lengths: 0, 1, 63, 64, 65, 130 (unused padding bits always 0)
  let lens: Vec[usize] = [0usize, 1usize, 63usize, 64usize, 65usize, 130usize];
  lens.each(|n| {
    let z = BitSet::new(n);
    assert_eq(BitSet::len(z), n);
    assert_eq(len(z), n);
    assert_eq(is_empty(z), n == 0usize);
    assert_eq(z.count_ones(), 0usize);
    assert_eq(z.count_zeros(), n);
    assert_eq(z.next_set_bit(0usize), Option::None);
    if n == 0usize {
      assert_eq(z.next_clear_bit(0usize), Option::None);
    } else {
      assert_eq(z.next_clear_bit(0usize), Some(0usize));
      assert_eq(z.next_clear_bit(n - 1usize), Some(n - 1usize));
      assert_eq(z.next_clear_bit(n), Option::None);
    };

    let o = BitSet::ones(n);
    assert_eq(len(o), n);
    assert_eq(o.count_ones(), n);
    assert_eq(o.count_zeros(), 0usize);
    assert_eq(o.next_clear_bit(0usize), Option::None);
    if n == 0usize {
      assert_eq(o.next_set_bit(0usize), Option::None);
    } else {
      assert_eq(o.next_set_bit(0usize), Some(0usize));
      assert_eq(o.next_set_bit(n - 1usize), Some(n - 1usize));
      assert_eq(o.next_set_bit(n), Option::None);
    }
  });

  // 2. get / set / clear / toggle / next_set_bit / next_clear_bit across 63 -> 64 word boundary
  let bs = BitSet::new(130usize)
    .set(0usize)
    .set(63usize)
    .set(64usize)
    .set(129usize)
    .toggle(63usize)
    .toggle(63usize)
    .clear(0usize);

  assert(!(bs.get(0usize)));
  assert(bs.get(63usize));
  assert(bs.get(64usize));
  assert(bs.get(129usize));
  assert_eq(bs.count_ones(), 3usize);
  assert_eq(bs.count_zeros(), 127usize);
  assert_eq(bs.next_set_bit(0usize), Some(63usize));
  assert_eq(bs.next_set_bit(63usize), Some(63usize));
  assert_eq(bs.next_set_bit(64usize), Some(64usize));
  assert_eq(bs.next_set_bit(65usize), Some(129usize));
  assert_eq(bs.next_set_bit(130usize), Option::None);

  let almost_all = BitSet::ones(65usize).clear(63usize).clear(64usize);
  assert_eq(almost_all.next_clear_bit(0usize), Some(63usize));
  assert_eq(almost_all.next_clear_bit(64usize), Some(64usize));
  assert_eq(almost_all.next_clear_bit(65usize), Option::None);

  // 3. Bitwise and / or / xor + CoW isolation when rc > 1
  let a = BitSet::new(65usize).set(1usize).set(63usize).set(64usize);
  let b = BitSet::new(65usize).set(2usize).set(63usize).set(64usize);
  let ab_and = a.and(b);
  let ab_or = a.or(b);
  let ab_xor = a.xor(b);

  // Verify `a` and `b` untouched (CoW)
  assert((a.get(1usize)) && !(a.get(2usize)));
  assert((b.get(2usize)) && !(b.get(1usize)));

  assert_eq(ab_and.count_ones(), 2usize);
  assert((ab_and.get(63usize)) && (ab_and.get(64usize)) && !(ab_and.get(1usize)));

  assert_eq(ab_or.count_ones(), 4usize);
  assert((ab_or.get(1usize)) && (ab_or.get(2usize)) && (ab_or.get(63usize)) && (ab_or.get(64usize)));

  assert_eq(ab_xor.count_ones(), 2usize);
  assert((ab_xor.get(1usize)) && (ab_xor.get(2usize)) && !(ab_xor.get(63usize)) && !(ab_xor.get(64usize)));

  Console::println("bitset-ok");
}
"#;
  run_both_targets("bitset_ops", src, "bitset-ok\n");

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
    .args(["run", "--no-cache", "--target", "native", path.to_str().unwrap()])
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
    errs.iter().any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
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
  let errs2 = check_program("bad_set.gob", bad_set_hash, &ast2).expect_err("NoHash must fail T: Hash");
  assert!(
    errs2.iter().any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
    "expected E0303 for set::union[NoHash], got: {}",
    format_diagnostics_json(&errs2)
  );
}

#[test]
fn submodules_disambiguate_new_support_import_forms_override_and_reject_old_path() {
  // 1. Two collection submodules imported together: `bitset.new(len)` and `priority_queue.new[T]()`
  let both_src = r#"
use std::collections::bitset;
use std::collections::bitset::BitSet;
use std::collections::priority_queue;
use std::collections::priority_queue::PriorityQueue;
use std::testing::assert_eq;

fn main() {
  let bs: BitSet = bitset::new(16usize).set(3usize).set(7usize);
  let pq: PriorityQueue[i64] = priority_queue::new[i64]().push(10).push(30).push(20);
  assert_eq(bitset::len(bs), 16usize);
  assert_eq(bs.count_ones(), 2usize);
  assert_eq(pq.peek(), Some(30));
  assert_eq(priority_queue::len(pq), 3usize);
}
"#;
  let dir = fresh_temp_dir("submodules_both");
  let main_path = dir.join("main.gob");
  fs::write(&main_path, both_src).expect("write main.gob");
  let out = Command::new(gob_binary())
    .args(["run", "--target", "wasi"])
    .arg(&main_path)
    .output()
    .expect("run gob wasi");
  assert!(
    out.status.success(),
    "both submodules failed:\nstderr={}",
    String::from_utf8_lossy(&out.stderr)
  );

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
    .args(["run", "--target", "wasi"])
    .arg(&ovr_main_path)
    .output()
    .expect("run gob with GOB_STDLIB_DIR");
  assert!(
    ovr_out.status.success(),
    "GOB_STDLIB_DIR override failed:\nstderr={}",
    String::from_utf8_lossy(&ovr_out.stderr)
  );

  let _ = fs::remove_dir_all(&dir);
  let _ = fs::remove_dir_all(&ovr_dir);
}
