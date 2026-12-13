use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fmt, fs};

use gobln::{check_program, emit_wasm, format_diagnostics_json, lower_program, parse_source};
use wasmtime::{Caller, Engine, Linker, Module, Store};

static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

    manifest_dir.join("target").join("debug").join("gob")
  })
}

fn fresh_temp_dir(name: &str) -> PathBuf {
  let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
  let dir = std::env::temp_dir().join(format!("gobln_vs_{name}_{}_{seq}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).expect("create temp dir");
  dir
}

#[derive(Debug)]
struct ProcExit(i32);

impl fmt::Display for ProcExit {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "proc_exit({})", self.0)
  }
}

impl std::error::Error for ProcExit {}

struct RunStats {
  exit_code: i32,
  alloc_count: i32,
  live_allocs: i32,
}

fn run_wasm_telemetry(source: &str) -> RunStats {
  let owned = source.to_string();
  std::thread::Builder::new()
    .stack_size(8 * 1024 * 1024)
    .spawn(move || run_wasm_telemetry_inner(&owned))
    .expect("spawn telemetry thread")
    .join()
    .expect("telemetry thread panicked")
}

fn run_wasm_telemetry_inner(source: &str) -> RunStats {
  let ast =
    parse_source("vs_tel.gob", source).unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
  let typed = check_program("vs_tel.gob", source, &ast)
    .unwrap_or_else(|diags| panic!("typeck failed:\n{}", format_diagnostics_json(&diags)));
  let ir = lower_program(&typed);
  let wasm_bytes = emit_wasm(&ir);

  wasmparser::Validator::new()
    .validate_all(&wasm_bytes)
    .expect("emitted .wasm binary must pass wasmparser validation");

  let engine = Engine::default();
  let module = Module::new(&engine, &wasm_bytes).expect("wasmtime must load module");
  let mut linker = Linker::new(&engine);
  linker
    .func_wrap(
      "wasi_snapshot_preview1",
      "proc_exit",
      |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> { Err(wasmtime::Error::new(ProcExit(code))) },
    )
    .expect("register proc_exit");
  linker
    .func_wrap(
      "wasi_snapshot_preview1",
      "fd_write",
      |_caller: Caller<'_, ()>, _fd: i32, _iovs: i32, _iovs_len: i32, _nwritten: i32| -> i32 { 0 },
    )
    .expect("register fd_write");

  let mut store = Store::new(&engine, ());
  let instance = linker.instantiate(&mut store, &module).expect("instantiate Wasm module");
  let start = instance.get_typed_func::<(), ()>(&mut store, "_start").expect("_start export");
  let get_alloc_count = instance
    .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
    .expect("__gob_alloc_count export");
  let get_live_allocs = instance
    .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
    .expect("__gob_live_allocs export");

  let exit_code = match start.call(&mut store, ()) {
    Ok(()) => 0,
    Err(err) => err.downcast_ref::<ProcExit>().map(|p| p.0).unwrap_or_else(|| panic!("unexpected trap: {err}")),
  };
  let alloc_count = get_alloc_count.call(&mut store, ()).unwrap();
  let live_allocs = get_live_allocs.call(&mut store, ()).unwrap();
  RunStats {
    exit_code,
    alloc_count,
    live_allocs,
  }
}

fn run_both_targets(name: &str, src: &str, expected_stdout: &str) {
  let bin = gob_binary();
  let dir = fresh_temp_dir(name);
  let file = dir.join(format!("{name}.gob"));
  fs::write(&file, src).expect("write source");

  for target in ["wasi", "native"] {
    let out = Command::new(bin)
      .args(["run", "--no-cache", "--target", target])
      .arg(&file)
      .output()
      .expect("run gob");
    assert!(
      out.status.success(),
      "[{name}][target={target}] failed:\nstdout:\n{}\nstderr:\n{}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&out.stdout),
      expected_stdout,
      "[{name}][target={target}] stdout mismatch"
    );
  }
}

fn assert_traps_on_both_targets(name: &str, src: &str) {
  let bin = gob_binary();
  let dir = fresh_temp_dir(name);
  let file = dir.join(format!("{name}.gob"));
  fs::write(&file, src).expect("write source");

  for target in ["wasi", "native"] {
    let out = Command::new(bin)
      .args(["run", "--no-cache", "--target", target])
      .arg(&file)
      .output()
      .expect("run gob");
    assert!(
      !out.status.success(),
      "[{name}][target={target}] expected runtime trap, but exited cleanly with stdout: {}",
      String::from_utf8_lossy(&out.stdout)
    );
  }
}

#[test]
fn e2e_std_slice_module_subslicing_cow_and_to_vec_wasi_and_native() {
  let src = r#"
use std.slice.{Slice, slice_sum_i64};
use std.testing.{assert, assert_eq};

fn main() with(Console) {
  let nums: Vec[i64] = [10, 20, 30, 40, 50];
  let s: Slice[i64] = Vec.slice(nums, 1usize, 5usize); // [20, 30, 40, 50]
  assert_eq(Slice.len(s), 4usize);
  assert(!Slice.is_empty(s));
  assert_eq(Slice.get(s, 0usize), Option.Some(20));
  assert_eq(Slice.get(s, 4usize), Option.None);
  assert_eq(slice_sum_i64(s), 140);

  let sub = Slice.slice(s, 1usize, 3usize); // [30, 40]
  assert_eq(Slice.len(sub), 2usize);
  assert_eq(sub[0], 30);
  assert_eq(sub[1], 40);

  let empty_sub = Slice.slice(s, 2usize, 2usize);
  assert(Slice.is_empty(empty_sub));
  assert_eq(Slice.to_vec(empty_sub), []);

  // CoW isolation when mutating original Vec while Slice is live
  let nums_mut = Vec.set(nums, 2usize, 999);
  assert_eq(nums_mut[2], 999);
  assert_eq(sub[0], 30);
  assert_eq(Slice.to_vec(sub), [30, 40]);

  // Slice.to_vec with heap-allocated String elements
  let words: Vec[String] = ["alpha", "beta", "gamma", "delta"];
  let w_slice = Vec.slice(words, 1usize, 3usize);
  let w_vec = Slice.to_vec(w_slice);
  assert_eq(w_vec, ["beta", "gamma"]);

  Console.println("slice-ok");
}
"#;
  run_both_targets("std_slice", src, "slice-ok\n");

  // Bounds traps on Slice.slice (`start > end` and `end > len`)
  assert_traps_on_both_targets(
    "slice_slice_start_gt_end",
    r#"
fn main() {
  let xs: Vec[i64] = [1, 2, 3, 4];
  let s = Vec.slice(xs, 0usize, 4usize);
  let _ = Slice.slice(s, 3usize, 1usize);
}
"#,
  );
  assert_traps_on_both_targets(
    "slice_slice_end_gt_len",
    r#"
fn main() {
  let xs: Vec[i64] = [1, 2, 3, 4];
  let s = Vec.slice(xs, 1usize, 3usize);
  let _ = Slice.slice(s, 0usize, 3usize);
}
"#,
  );
}

#[test]
fn e2e_vec_alloc_update_swap_append_reverse_fbip_and_cow_wasi_and_native() {
  let src = r#"
use std.testing.{assert, assert_eq};

effect Audit {
  fn log(v: i64);
}

fn inc_logged(x: i64) -> i64 with(Audit) {
  Audit.log(x);
  x + 100
}

fn main() with(Console) {
  // 1. Vec.with_capacity (cap == 0 and cap > 0)
  let e0: Vec[i64] = Vec.with_capacity(0usize);
  assert_eq(len(e0), 0usize);
  let e1 = Vec.push(e0, 42);
  assert_eq(e1, [42]);

  let cap_v = Vec.with_capacity[i64](8usize) |> Vec.push(1) |> Vec.push(2) |> Vec.push(3);
  assert_eq(cap_v, [1, 2, 3]);

  // 2. Vec.repeat (count == 0, scalar, and String)
  let rep0 = Vec.repeat("unused", 0usize);
  assert_eq(len(rep0), 0usize);
  let rep_n = Vec.repeat(7, 4usize);
  assert_eq(rep_n, [7, 7, 7, 7]);
  let rep_s = Vec.repeat("hi", 3usize);
  assert_eq(rep_s, ["hi", "hi", "hi"]);

  // 3. Vec.from_array (N == 0 and N > 0)
  let arr0: Array[i64, 0] = [];
  let v_from0 = Vec.from_array(arr0);
  assert_eq(len(v_from0), 0usize);
  let arr3 = [10, 20, 30];
  let v_from3 = Vec.from_array(arr3);
  assert_eq(v_from3, [10, 20, 30]);

  // 4. Vec.update: unique (rc == 1), shared CoW (rc > 1), and effect propagation
  let orig: Vec[i64] = [1, 2, 3];
  let updated = handle {
    Vec.update(orig, 1usize, |x| inc_logged(x))
  } {
    Audit.log(v) -> {
      Console.println("upd:{v}");
      resume(())
    }
  };
  // `orig` is still live below -> CoW must have preserved `orig`!
  assert_eq(orig, [1, 2, 3]);
  assert_eq(updated, [1, 102, 3]);

  // Unique `rc == 1` in-place update chain
  let u1 = [5, 6, 7] |> Vec.update(0usize, |x| x * 2) |> Vec.update(2usize, |x| x + 1);
  assert_eq(u1, [10, 6, 8]);

  // 5. Vec.swap: unique (rc == 1), shared CoW (rc > 1), and i == j no-op
  let s_orig: Vec[String] = ["a", "b", "c", "d"];
  let s_swapped = Vec.swap(s_orig, 0usize, 3usize);
  assert_eq(s_orig, ["a", "b", "c", "d"]);
  assert_eq(s_swapped, ["d", "b", "c", "a"]);
  let s_noop = Vec.swap(s_swapped, 2usize, 2usize);
  assert_eq(s_noop, ["d", "b", "c", "a"]);

  // 6. Vec.append: unique + unique, shared + shared, empty, and self-append `Vec.append(v, v)`
  let a1: Vec[String] = ["x", "y"];
  let a2: Vec[String] = ["z"];
  let a12 = Vec.append(a1, a2);
  assert_eq(a1, ["x", "y"]); // shared CoW preserved a1
  assert_eq(a2, ["z"]);      // shared preserved a2
  assert_eq(a12, ["x", "y", "z"]);

  let self_app = Vec.append(["m", "n"], ["m", "n"]);
  assert_eq(self_app, ["m", "n", "m", "n"]);
  let v_self: Vec[i64] = [1, 2];
  let doubled = Vec.append(v_self, v_self);
  assert_eq(doubled, [1, 2, 1, 2]);
  assert_eq(Vec.append([1, 2], []), [1, 2]);
  let empty_i: Vec[i64] = [];
  assert_eq(Vec.append(empty_i, [3, 4]), [3, 4]);

  // 7. Vec.reverse: unique and shared CoW
  let r_orig: Vec[String] = ["one", "two", "three"];
  let r_rev = Vec.reverse(r_orig);
  assert_eq(r_orig, ["one", "two", "three"]);
  assert_eq(r_rev, ["three", "two", "one"]);
  let r_uniq = Vec.reverse([1, 2, 3, 4]);
  assert_eq(r_uniq, [4, 3, 2, 1]);

  Console.println("vec-ops-ok");
}
"#;
  run_both_targets("vec_fbip_ops", src, "upd:2\nvec-ops-ok\n");

  // Verify FBIP in-place (`rc == 1`) performs ZERO extra allocations for `Vec.update`, `Vec.swap`, `Vec.reverse`, `Vec.with_capacity(0)`!
  let fbip_tel_src = r#"
use std.testing.assert;

fn main() {
  // 1 alloc for Vec header (cap == 0 => 0 data buffer alloc)
  let e0: Vec[i64] = Vec.with_capacity(0usize);
  assert(len(e0) == 0usize);

  // Build unique Vec[i64] of capacity 4 (2 allocs: header + data)
  let v = Vec.with_capacity[i64](4usize)
    |> Vec.push(10)
    |> Vec.push(20)
    |> Vec.push(30)
    |> Vec.push(40);
  // All three mutations are at last-use (`rc == 1`) => 0 extra heap allocations!
  let v2 = Vec.update(v, 1usize, |x| x + 5);
  let v3 = Vec.swap(v2, 0usize, 3usize);
  let v4 = Vec.reverse(v3);
  assert(v4[0] == 10 && v4[1] == 30 && v4[2] == 25 && v4[3] == 40);
}
"#;
  let stats = run_wasm_telemetry(fbip_tel_src);
  assert_eq!(stats.exit_code, 0);
  assert_eq!(stats.live_allocs, 0);
  // e0 = 1 alloc (header only, cap == 0 => 0 data alloc); v = 2 allocs (header + data); update/swap/reverse = 0 extra allocs!
  assert_eq!(
    stats.alloc_count, 3,
    "expected exactly 3 allocs (1 for cap=0 header + 2 for v, 0 for in-place update/swap/reverse), got {}",
    stats.alloc_count
  );

  // Out-of-bounds traps on Vec.update and Vec.swap
  assert_traps_on_both_targets(
    "vec_update_oob",
    "fn main() { let xs: Vec[i64] = [1, 2]; let _ = Vec.update(xs, 2usize, |x| x + 1); }",
  );
  assert_traps_on_both_targets(
    "vec_swap_oob_i",
    "fn main() { let xs: Vec[i64] = [1, 2]; let _ = Vec.swap(xs, 2usize, 0usize); }",
  );
  assert_traps_on_both_targets(
    "vec_swap_oob_j",
    "fn main() { let xs: Vec[i64] = [1, 2]; let _ = Vec.swap(xs, 0usize, 5usize); }",
  );
}

#[test]
fn e2e_vec_sort_by_key_dedup_binary_search_wasi_and_native() {
  let src = r#"
use std.testing.{assert, assert_eq};

type Item = (id: i64, tag: String, score: f64) derive(Eq, Show);

effect KeyTrace {
  fn eval(id: i64);
}

fn main() with(Console) {
  // 1. Vec.sort_by_key stability + effect propagation + String keys
  let items: Vec[Item] = [
    Item(1, "b", 2.0),
    Item(2, "a", 1.0),
    Item(3, "b", 3.0),
    Item(4, "a", 0.5),
  ];
  let by_tag = handle {
    Vec.sort_by_key(items, |it| {
      KeyTrace.eval(it.id);
      it.tag
    })
  } {
    KeyTrace.eval(id) -> {
      Console.println("k:{id}");
      resume(())
    }
  };
  // Original `items` preserved via CoW
  assert_eq(items[0].id, 1);
  // Sorted stably by tag: ("a": id 2 then id 4), ("b": id 1 then id 3)
  assert_eq(by_tag[0].id, 2);
  assert_eq(by_tag[1].id, 4);
  assert_eq(by_tag[2].id, 1);
  assert_eq(by_tag[3].id, 3);

  // 2. Vec.sort_by_key with f64 keys under unified total order (-Inf < finite < +Inf < NaN)
  let nan_v: f64 = 0.0 / 0.0;
  let pos_inf: f64 = 1.0 / 0.0;
  let neg_inf: f64 = -1.0 / 0.0;
  let floats: Vec[f64] = [3.5, nan_v, -1.0, pos_inf, neg_inf, 0.0];
  let sorted_f = Vec.sort_by_key(floats, |x| x);
  assert_eq(sorted_f[0], neg_inf);
  assert_eq(sorted_f[1], -1.0);
  assert_eq(sorted_f[2], 0.0);
  assert_eq(sorted_f[3], 3.5);
  assert_eq(sorted_f[4], pos_inf);
  assert_eq(sorted_f[5], nan_v);

  // 3. Vec.dedup (removes consecutive duplicates only; CoW when shared)
  let d_orig: Vec[i64] = [1, 1, 2, 2, 2, 1, 1, 3];
  let d_res = Vec.dedup(d_orig);
  assert_eq(d_orig, [1, 1, 2, 2, 2, 1, 1, 3]);
  assert_eq(d_res, [1, 2, 1, 3]);
  let d_str = Vec.dedup(["a", "a", "b", "a", "a"]);
  assert_eq(d_str, ["a", "b", "a"]);
  let d_empty: Vec[i64] = [];
  assert_eq(Vec.dedup(d_empty), []);

  // 4. Vec.binary_search on empty, single, multi-element, and String vectors
  let bs_empty: Vec[i64] = [];
  assert_eq(Vec.binary_search(bs_empty, 10), Result.Err(0usize));
  assert_eq(Vec.binary_search([10], 5), Result.Err(0usize));
  assert_eq(Vec.binary_search([10], 10), Result.Ok(0usize));
  assert_eq(Vec.binary_search([10], 15), Result.Err(1usize));

  let sorted: Vec[i64] = [10, 20, 30, 40, 50];
  assert_eq(Vec.binary_search(sorted, 10), Result.Ok(0usize));
  assert_eq(Vec.binary_search(sorted, 30), Result.Ok(2usize));
  assert_eq(Vec.binary_search(sorted, 50), Result.Ok(4usize));
  assert_eq(Vec.binary_search(sorted, 5), Result.Err(0usize));
  assert_eq(Vec.binary_search(sorted, 25), Result.Err(2usize));
  assert_eq(Vec.binary_search(sorted, 99), Result.Err(5usize));

  let s_words: Vec[String] = ["ant", "bee", "cat", "dog"];
  assert_eq(Vec.binary_search(s_words, "cat"), Result.Ok(2usize));
  assert_eq(Vec.binary_search(s_words, "bat"), Result.Err(1usize));

  Console.println("sort-dedup-bs-ok");
}
"#;
  run_both_targets("sort_dedup_bs", src, "k:1\nk:2\nk:3\nk:4\nsort-dedup-bs-ok\n");
}

#[test]
fn e2e_vec_combinatorics_permutations_combinations_next_permutation_wasi_and_native() {
  let src = r#"
use std.testing.{assert, assert_eq};

fn main() with(Console) {
  // 1. Vec.permutations: [] -> [[]], [1, 2, 3] -> 6 lexicographic permutations, Vec[String]
  let empty: Vec[i64] = [];
  let p0 = Vec.permutations(empty);
  assert_eq(len(p0), 1usize);
  assert_eq(len(p0[0]), 0usize);

  let p3 = Vec.permutations([1, 2, 3]);
  assert_eq(len(p3), 6usize);
  assert_eq(p3[0], [1, 2, 3]);
  assert_eq(p3[1], [1, 3, 2]);
  assert_eq(p3[2], [2, 1, 3]);
  assert_eq(p3[3], [2, 3, 1]);
  assert_eq(p3[4], [3, 1, 2]);
  assert_eq(p3[5], [3, 2, 1]);

  let ps = Vec.permutations(["a", "b"]);
  assert_eq(len(ps), 2usize);
  assert_eq(ps[0], ["a", "b"]);
  assert_eq(ps[1], ["b", "a"]);

  // 2. Vec.combinations: k == 0 -> [[]], k == 2, k > len -> []
  let c0 = Vec.combinations([1, 2, 3], 0usize);
  assert_eq(len(c0), 1usize);
  assert_eq(len(c0[0]), 0usize);

  let c_gt = Vec.combinations([1, 2], 3usize);
  assert_eq(len(c_gt), 0usize);

  let c2 = Vec.combinations([1, 2, 3, 4], 2usize);
  assert_eq(len(c2), 6usize);
  assert_eq(c2[0], [1, 2]);
  assert_eq(c2[1], [1, 3]);
  assert_eq(c2[2], [1, 4]);
  assert_eq(c2[3], [2, 3]);
  assert_eq(c2[4], [2, 4]);
  assert_eq(c2[5], [3, 4]);

  let cs = Vec.combinations(["x", "y", "z"], 2usize);
  assert_eq(len(cs), 3usize);
  assert_eq(cs[2], ["y", "z"]);

  // 3. Vec.next_permutation stepping through all 6 permutations until None
  let start_perm: Vec[i64] = [1, 2, 3];
  let step_count = (0..) |> foldb((0, start_perm), |(cnt, cur), _| {
    let cnt2 = cnt + 1;
    match Vec.next_permutation(cur) {
      Option.Some(nxt) -> Continue((cnt2, nxt)),
      Option.None -> {
        let done_v: Vec[i64] = [];
        Stop((cnt2, done_v))
      }
    }
  });
  assert_eq(step_count.0, 6);

  // Duplicates in next_permutation: [1, 1, 2] -> [1, 2, 1] -> [2, 1, 1] -> None
  let np1 = Vec.next_permutation([1, 1, 2]);
  assert_eq(np1, Option.Some([1, 2, 1]));
  let np2 = Vec.next_permutation([1, 2, 1]);
  assert_eq(np2, Option.Some([2, 1, 1]));
  let np3 = Vec.next_permutation([2, 1, 1]);
  assert_eq(np3, Option.None);

  // Edge cases: empty and single element
  let e_np: Vec[i64] = [];
  assert_eq(Vec.next_permutation(e_np), Option.None);
  assert_eq(Vec.next_permutation([42]), Option.None);

  Console.println("combinatorics-ok");
}
"#;
  run_both_targets("combinatorics", src, "combinatorics-ok\n");
}

#[test]
fn e2e_native_zero_leak_vec_and_slice_operations() {
  let src = r#"
use std.slice.{Slice, slice_sum_i64};
use std.testing.assert;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn work() -> i64 {
  // 1. Slice.slice + Slice.to_vec + CoW
  let base: Vec[i64] = [10, 20, 30, 40, 50];
  let sl = Vec.slice(base, 1usize, 5usize);
  let sub = Slice.slice(sl, 1usize, 3usize);
  let copied = Slice.to_vec(sub);
  let base2 = Vec.set(base, 0usize, 99);
  let s1 = slice_sum_i64(sub) + (copied |> sum()) + base2[0];

  // 2. with_capacity + repeat (count == 0 dropping dynamic String!) + from_array
  let w0: Vec[i64] = Vec.with_capacity(0usize);
  let w1 = Vec.with_capacity[i64](4usize) |> Vec.push(1) |> Vec.push(2);
  let rep0 = Vec.repeat("drop:{s1}", 0usize);
  let rep3 = Vec.repeat(5, 3usize);
  let fa = Vec.from_array([7, 8, 9]);
  let s2 = (len(w0) as i64) + (w1 |> sum()) + (len(rep0) as i64) + (rep3 |> sum()) + (fa |> sum());

  // 3. update + swap + append (unique + shared + self) + reverse
  let u = [3, 1, 2] |> Vec.update(0usize, |x| x + 10) |> Vec.swap(0usize, 2usize) |> Vec.reverse();
  let app = Vec.append(u, [9, 8]);
  let s3 = app |> sum();

  // 4. sort_by_key with DYNAMIC heap-allocated String keys (verifies zero key leaks!)
  let nums: Vec[i64] = [30, 10, 20, 5, 15];
  let sorted = Vec.sort_by_key(nums, |n| "key-{n}");
  let s4 = sorted[0] + sorted[4];

  // 5. dedup + binary_search + next_permutation (including None drop!)
  let dd = Vec.dedup([1, 1, 2, 2, 3, 3]);
  let bs_idx = match Vec.binary_search(dd, 2) {
    Result.Ok(i) -> i as i64,
    Result.Err(i) -> i as i64,
  };
  let np_some = match Vec.next_permutation([1, 2, 3]) {
    Option.Some(v) -> v[1],
    Option.None -> 0,
  };
  let np_none = match Vec.next_permutation([3, 2, 1]) {
    Option.Some(v) -> v[0],
    Option.None -> 7,
  };

  s1 + s2 + s3 + s4 + (len(dd) as i64) + bs_idx + np_some + np_none
}

fn main() with(Ffi, Console) {
  let before = gob_get_live_allocs();
  let res = work();
  let after = gob_get_live_allocs();
  assert(after == before);
  Console.println("vec-slice-leak-free:{res}");
}
"#;
  let bin = gob_binary();
  let dir = fresh_temp_dir("native_zero_leak");
  let file = dir.join("native_zero_leak.gob");
  fs::write(&file, src).expect("write source");

  let out = Command::new(bin)
    .args(["run", "--no-cache", "--target", "native"])
    .arg(&file)
    .output()
    .expect("run gob native");
  assert!(
    out.status.success(),
    "native zero-leak test failed:\nstdout:\n{}\nstderr:\n{}",
    String::from_utf8_lossy(&out.stdout),
    String::from_utf8_lossy(&out.stderr)
  );
  // s1 = 70 + 70 + 99 = 239
  // s2 = 0 + 3 + 0 + 15 + 24 = 42
  // s3 = (13+1+2) + (9+8) = 33
  // sorted by string key: "key-10","key-15","key-20","key-30","key-5" => sorted[0]=10, sorted[4]=5 => s4 = 15
  // len(dd)=3, bs_idx=1, np_some=3 ([1,3,2][1]), np_none=7 => 14
  // total = 239 + 42 + 33 + 15 + 14 = 343
  assert_eq!(String::from_utf8_lossy(&out.stdout), "vec-slice-leak-free:343\n");
}

#[test]
fn typeck_checks_std_slice_split_and_trait_bounds_for_vec_ops() {
  // 1. `use std.slice.Slice;` and `use std.slice;` succeed; `use std.vec.Slice;` is rejected.
  let ok_slice = "use std.slice.Slice;\nfn f(s: Slice[i64]) -> usize { Slice.len(s) }\n";
  let ast_ok = parse_source("ok_slice.gob", ok_slice).expect("parse ok");
  check_program("ok_slice.gob", ok_slice, &ast_ok).expect("std.slice.Slice must resolve");

  let old_vec_slice = "use std.vec.Slice;\nfn f() {}\n";
  let ast_old = parse_source("old_vec_slice.gob", old_vec_slice).expect("parse ok");
  let errs_old = check_program("old_vec_slice.gob", old_vec_slice, &ast_old)
    .expect_err("std.vec.Slice must be rejected after extracting std.slice");
  assert!(
    errs_old.iter().any(|d| d.error_code == "E0203_UNDEFINED_SYMBOL"),
    "expected E0203_UNDEFINED_SYMBOL, got {errs_old:?}"
  );

  // 2. Trait bounds enforced for `sort_by_key` (`K: Ord`), `dedup` (`T: Eq`), `binary_search` (`T: Ord`), `next_permutation` (`T: Ord`).
  let bad_bounds = [
    (
      "sort_by_key_no_ord",
      "type NoOrd = (x: i64);\nfn f(xs: Vec[NoOrd]) -> Vec[NoOrd] { Vec.sort_by_key(xs, |v| v) }\n",
    ),
    (
      "dedup_no_eq",
      "type NoEq = (x: i64);\nfn f(xs: Vec[NoEq]) -> Vec[NoEq] { Vec.dedup(xs) }\n",
    ),
    (
      "binary_search_no_ord",
      "type NoOrd = (x: i64);\nfn f(xs: Vec[NoOrd], t: NoOrd) -> Result[usize, usize] { Vec.binary_search(xs, t) }\n",
    ),
    (
      "next_permutation_no_ord",
      "type NoOrd = (x: i64);\nfn f(xs: Vec[NoOrd]) -> Option[Vec[NoOrd]] { Vec.next_permutation(xs) }\n",
    ),
  ];
  for (name, src) in bad_bounds {
    let ast = parse_source(&format!("{name}.gob"), src).expect("parse ok");
    let errs = check_program(&format!("{name}.gob"), src, &ast)
      .expect_err(&format!("{name} must fail trait bound check"));
    assert!(
      errs.iter().any(|d| d.error_code == "E0303_UNSATISFIED_TRAIT_BOUND"),
      "[{name}] expected E0303_UNSATISFIED_TRAIT_BOUND, got {errs:?}"
    );
  }

  // 3. Unconstrained `[T]` (no `Clone` / `Eq` / `Ord` required!) works for `Vec.repeat`, `Vec.permutations`, `Vec.combinations`.
  let unconstrained_ok = r#"
type Opaque = (x: i64);
fn f(o: Opaque) -> usize {
  let r = Vec.repeat(o, 2usize);
  let p = Vec.permutations(r);
  let c = Vec.combinations(r, 1usize);
  len(p) + len(c)
}
"#;
  let ast_u = parse_source("unconstrained.gob", unconstrained_ok).expect("parse ok");
  check_program("unconstrained.gob", unconstrained_ok, &ast_u)
    .expect("Vec.repeat / permutations / combinations must accept unconstrained [T]");
}

