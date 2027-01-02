use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fmt, fs};

use gobln::{
  IrModule, OptLevel, check_program, compile_to_llvm_ir, emit_wasm, format_diagnostics_json, lower_program, parse_source,
};
use gobln_ir::IrInst;
use gobln_syntax::diagnostic::{E0109_FORBIDDEN_CONSTRUCT, E0115_REFUTABLE_PARAM_PATTERN, E0208_INVALID_OPERATION};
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
  let dir = std::env::temp_dir().join(format!("gobln_fusion_{name}_{}_{seq}", std::process::id()));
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
  ir: IrModule,
}

fn run_wasm_telemetry(source: &str) -> RunStats {
  let ast =
    parse_source("fusion_tel.gob", source).unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
  let typed = check_program("fusion_tel.gob", source, &ast)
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
    ir,
  }
}

#[test]
fn e2e_fusion_zero_alloc_sum_and_presized_collect_and_scan_telemetry() {
  // 1. (1..1000).filter.map.take(10).sum() -> ZERO heap allocations!
  let src_sum = r#"
use std::testing::assert;

fn main() {
  let ans = (1..1000)
    .filter(|x| x % 3 == 0 || x % 5 == 0)
    .map(|x| x * 2)
    .take(10)
    .sum();
  // First 10 multiples of 3 or 5: 3,5,6,9,10,12,15,18,20,21 -> sum = 119 -> *2 = 238
  assert(ans == 238);
}
"#;
  let st = run_wasm_telemetry(src_sum);
  assert_eq!(st.exit_code, 0, "first 10 doubled multiples of 3 or 5 must sum to 238");
  assert_eq!(st.alloc_count, 0, "fused range.filter.map.take.sum must do ZERO heap allocs");
  assert_eq!(st.live_allocs, 0, "must leave ZERO live heap allocations");

  // 2. (0..100).drop(10).map.take(50).collect() -> exact pre-sized VecWithCapacity!
  //    Allocation count must be EXACTLY 2 (1 Vec header + 1 exact 50-element buffer, ZERO growth reallocations).
  let src_collect = r#"
use std::testing::assert;

fn main() {
  let v = (0..100)
    .drop(10)
    .map(|x| x * 3)
    .take(50)
    .collect();
  assert(vec::len(v) == 50 && sum(v) == 5175);
}
"#;
  let st2 = run_wasm_telemetry(src_collect);
  assert_eq!(st2.exit_code, 0, "pre-sized collect result must have len 50 and sum 5175");
  assert_eq!(
    st2.alloc_count, 2,
    "exact-size collect must allocate ONLY 1 Vec header + 1 exact-capacity buffer (got {})",
    st2.alloc_count
  );
  assert_eq!(st2.live_allocs, 0, "Vec must be deterministically freed at last use");
  let has_presize = st2
    .ir
    .functions
    .iter()
    .flat_map(|f| &f.blocks)
    .flat_map(|b| &b.insts)
    .any(|i| matches!(i, IrInst::VecWithCapacity { .. }));
  assert!(has_presize, "expected VecWithCapacity in Typed IR for exact-size collect");

  // 3. Exact-size `scan` also pre-sizes output Vec with `VecWithCapacity` (ONLY 2 allocs, ZERO reallocs!)
  let src_scan = r#"
use std::testing::assert;

fn main() {
  let scanned = (1..=50).scan(0, |s, x| s + x).collect();
  assert(vec::len(scanned) == 50 && sum(scanned) == 22100);
}
"#;
  let st_scan = run_wasm_telemetry(src_scan);
  assert_eq!(st_scan.exit_code, 0, "pre-sized scan result must have len 50 and sum 22100");
  assert_eq!(
    st_scan.alloc_count, 2,
    "exact-size scan must allocate ONLY 1 Vec header + 1 exact-capacity buffer (got {})",
    st_scan.alloc_count
  );
  assert_eq!(st_scan.live_allocs, 0, "scan Vec must be deterministically freed");

  // 4. RC-managed elements through filter_map + zip_with_index + fold must leave ZERO live allocations!
  let src_rc = r#"
use std::testing::assert;

fn main() {
  let words: Vec[String] = ["a", "bb", "ccc", "dddd"];
  let score = words
    .filter_map(|s| {
      if len(s) >= 2 {
        Some(s)
      } else {
        None
      }
    })
    .zip_with_index()
    .fold(0usize, |acc, (s, idx)| acc + idx * 10 + len(s));
  // ("bb", 0)->2, ("ccc", 1)->13, ("dddd", 2)->24 => sum = 39
  assert(score == 39);
}
"#;
  let st3 = run_wasm_telemetry(src_rc);
  assert_eq!(st3.exit_code, 0, "RC filter_map + zip_with_index + fold must succeed");
  assert_eq!(
    st3.live_allocs, 0,
    "RC filter_map + zip_with_index + fold must leave ZERO leaked allocations (got {})",
    st3.live_allocs
  );
}

#[test]
fn e2e_fusion_all_16_ops_equivalence_wasi_and_native() {
  let dir = fresh_temp_dir("equiv_16_ops");
  let src = r#"
use std::testing::assert;

fn is_even(x: i64) -> bool {
  x % 2 == 0
}

fn double(x: i64) -> i64 {
  x * 2
}

fn add(acc: i64, x: i64) -> i64 {
  acc + x
}

fn half_if_even(x: i64) -> Option[i64] {
  if x % 2 == 0 {
    Some(x / 2)
  } else {
    None
  }
}

fn sum_pairs(xs: Vec[(i64, usize)]) -> i64 {
  fold(xs, 0, |acc, (val, idx)| acc + (idx as i64) * 100 + val)
}

fn main() with(Console) {
  // Verify `each` effectful execution (fused vs standalone)
  let base: Vec[i64] = [1, 2, 3, 4, 5, 6];
  let s1 = filter(base, |x| x % 2 == 0);
  let s2 = map(s1, |x| x * 10);
  each(s2, |x| Console::print("{x},"));
  Console::print("|");
  base
    .filter(|x| x % 2 == 0)
    .map(|x| x * 10)
    .each(|x| Console::print("{x},"));
  Console::println("");
}

test "map, filter, filter_map, zip_with_index, collect, fold, sum, count equivalence" {
  // Standalone step-by-step via let-bindings (non-fused)
  let src: Vec[i64] = collect(0..20);
  let a1 = drop(src, 3);
  let a2 = filter(a1, is_even);
  let a3 = map(a2, double);
  let a4 = take(a3, 5);
  let standalone_sum = sum(a4);
  let standalone_cnt = count(a4);
  let standalone_fold = fold(a4, 10, add);

  // Fused pipeline directly from Range
  let fused_vec = (0..20)
    .drop(3)
    .filter(is_even)
    .map(double)
    .take(5)
    .collect();
  let fused_sum = (0..20)
    .drop(3)
    .filter(is_even)
    .map(double)
    .take(5)
    .sum();
  let fused_cnt = (0..20)
    .drop(3)
    .filter(is_even)
    .map(double)
    .take(5)
    .count();
  let fused_fold = (0..20)
    .drop(3)
    .filter(is_even)
    .map(double)
    .take(5)
    .fold(10, add);

  assert(fused_vec == a4);
  assert(fused_sum == standalone_sum);
  assert(fused_cnt == standalone_cnt);
  assert(fused_fold == standalone_fold);
  // Elements: 4,6,8,10,12 -> doubled: 8,12,16,20,24 -> sum=80, count=5, fold(+10)=90
  assert(fused_sum == 80);
  assert(fused_cnt == 5);
  assert(fused_fold == 90);

  // filter_map + zip_with_index equivalence
  let fm1 = filter_map(src, half_if_even);
  let fm2 = zip_with_index(fm1);
  let fm_standalone = sum_pairs(fm2);
  let fm_fused = (0..20)
    .filter_map(half_if_even)
    .zip_with_index()
    .fold(0, |acc, (val, idx)| acc + (idx as i64) * 100 + val);
  assert(fm_fused == fm_standalone);
  // 10 items: (0,0),(1,1),...,(9,9) -> sum(idx)*100 + sum(val) = 45*100 + 45 = 4545
  assert(fm_fused == 4545);
}

test "take_while, drop_while, any, all, find equivalence and bitwise OR vs logical OR" {
  let src: Vec[i64] = collect(1..=15);

  let dw1 = drop_while(src, |x| x < 5);
  let tw1 = take_while(dw1, |x| x <= 10);
  let standalone_sum = sum(tw1);

  let fused_sum = (1..=15)
    .drop_while(|x| x < 5)
    .take_while(|x| x <= 10)
    .sum();
  assert(fused_sum == standalone_sum);
  // 5+6+7+8+9+10 = 45
  assert(fused_sum == 45);

  // Bitwise OR `|` + logical OR `||` + typed lambda `|x: i64| -> i64 { ... }`
  let bits = 1 | 4;
  assert(bits == 5);
  let typed_res = (1..5).map(|x: i64| -> i64 { x | 1 }).sum();
  // 1|1=1, 2|1=3, 3|1=3, 4|1=5 => 12
  assert(typed_res == 12);

  // any / all / find (both matching and non-matching, early exit)
  let f_any_yes = (1..100).filter(is_even).any(|x| x == 42);
  let s_any_yes = any(filter(collect(1..100), is_even), |x| x == 42);
  assert(f_any_yes == s_any_yes && f_any_yes);

  let f_any_no = (1..20).filter(is_even).any(|x| x > 100);
  let s_any_no = any(filter(collect(1..20), is_even), |x| x > 100);
  assert(f_any_no == s_any_no && !f_any_no);

  let f_all_yes = (1..20).map(double).all(is_even);
  let s_all_yes = all(map(collect(1..20), double), is_even);
  assert(f_all_yes == s_all_yes && f_all_yes);

  let f_all_no = (1..20).drop(2).all(|x| x < 10);
  let s_all_no = all(drop(collect(1..20), 2), |x| x < 10);
  assert(f_all_no == s_all_no && !f_all_no);

  let f_find_some = (1..50).drop(5).map(double).find(|x| x > 25);
  let s_find_some = find(map(drop(collect(1..50), 5), double), |x| x > 25);
  assert(f_find_some == s_find_some && f_find_some == Some(26));

  let f_find_none = (1..10).map(double).find(|x| x > 100);
  let s_find_none = find(map(collect(1..10), double), |x| x > 100);
  assert(f_find_none == s_find_none && f_find_none == None);
}

test "edge cases: empty range, take(0), drop exceeding len, f64 sum, Array source" {
  // Empty range
  assert(((5..5).map(double).sum()) == 0);
  assert(((5..5).filter(is_even).count()) == 0);
  assert(((5..5).collect().(vec::len)()) == 0);
  assert(!((5..5).any(|x| x == 5)));
  assert((5..5).all(|x| x == 5));
  assert(((5..5).find(|x| x == 5)) == None);

  // take(0)
  let t0_fused = (0..50).map(double).take(0).collect();
  let t0_standalone = take(map(collect(0..50), double), 0);
  assert(t0_fused == t0_standalone && vec::len(t0_fused) == 0);
  assert(((0..50).filter(is_even).take(0).sum()) == 0);

  // drop exceeding length
  let d_fused = (0..5).drop(100).map(double).collect();
  let d_standalone = map(drop(collect(0..5), 100), double);
  assert(d_fused == d_standalone && vec::len(d_fused) == 0);
  assert(((0..5).drop(100).count()) == 0);

  // drop_while dropping everything & take_while taking nothing
  assert(((1..10).drop_while(|x| x < 100).count()) == 0);
  assert(((1..10).take_while(|x| x < 0).sum()) == 0);

  // f64 sum (Numeric trait)
  let floats: Vec[f64] = [1.5, 2.5, 3.0, 4.0];
  let fsum_fused = floats.filter(|x| x > 2.0).map(|x| x * 2.0).sum();
  let fsum_standalone = sum(map(filter(floats, |x| x > 2.0), |x| x * 2.0));
  assert(fsum_fused == fsum_standalone && fsum_fused == 19.0);

  // Inline Array[T, N] source
  let arr: Array[i64, 5] = [10, 20, 30, 40, 50];
  let arr_sum = arr.drop(1).take(3).map(|x| x + 1).sum();
  // 21 + 31 + 41 = 93
  assert(arr_sum == 93);

  // collect(xs, |x| { guard ... }) still fuses cleanly
  let guarded = (1..10).collect(|x| {
    guard x % 2 == 1;
    x * x
  }).sum();
  // 1 + 9 + 25 + 49 + 81 = 165
  assert(guarded == 165);
}
"#;
  let path = dir.join("equiv.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let run_out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run");
    assert!(
      run_out.status.success(),
      "gob run --target {target} failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&run_out.stdout),
      String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&run_out.stdout).trim(),
      "20,40,60,|20,40,60,",
      "each fused vs standalone stdout mismatch on --target {target}"
    );

    let test_out = Command::new(gob)
      .args(["test", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob test");
    assert!(
      test_out.status.success(),
      "gob test --target {target} failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&test_out.stdout),
      String::from_utf8_lossy(&test_out.stderr)
    );
  }
}

#[test]
fn e2e_project_euler_problem_1_wasi_and_native() {
  let dir = fresh_temp_dir("euler_1");
  let src = r#"
use std::testing::assert;

fn euler1() -> i64 {
  (1..1000)
    .filter(|x| x % 3 == 0 || x % 5 == 0)
    .sum()
}

fn main() with(Console) {
  let ans = euler1();
  Console::println("{ans}");
}

test "Project Euler Problem 1 equals 233168" {
  assert(euler1() == 233168);
}
"#;
  let path = dir.join("euler1.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let run_out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run euler1");
    assert!(
      run_out.status.success(),
      "gob run --target {target} euler1 failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&run_out.stdout),
      String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&run_out.stdout).trim(),
      "233168",
      "Project Euler #1 must output 233168 on --target {target}"
    );

    let test_out = Command::new(gob)
      .args(["test", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob test euler1");
    assert!(
      test_out.status.success(),
      "gob test --target {target} euler1 failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&test_out.stdout),
      String::from_utf8_lossy(&test_out.stderr)
    );
  }
}

#[test]
fn e2e_param_tuple_destructuring_and_refutable_pattern_errors() {
  // 1. Valid destructuring in top-level `fn` and Rust-style lambdas (flat, nested, 1-element tuple, wildcard, typed)
  let dir = fresh_temp_dir("param_destructure");
  let src = r#"
use std::testing::assert;

fn dot((x1, y1): (f64, f64), (x2, y2): (f64, f64)) -> f64 {
  x1 * x2 + y1 * y2
}

fn nested_sum(((a, b), c): ((i64, i64), i64), _: bool) -> i64 {
  a * 100 + b * 10 + c
}

fn unwrap_singleton((only,): (i64,)) -> i64 {
  only
}

fn main() with(Console) {
  let d = dot((2.0, 3.0), (4.0, 5.0));
  let n = nested_sum(((1, 2), 3), true);
  let u = unwrap_singleton((42,));
  Console::println("{d}|{n}|{u}");
}

test "top-level fn tuple destructuring: flat, nested, singleton, wildcard" {
  assert(dot((1.0, 2.0), (3.0, 4.0)) == 11.0);
  assert(nested_sum(((4, 5), 6), false) == 456);
  assert(unwrap_singleton((99,)) == 99);
}

test "lambda parameter tuple destructuring with zip_with_index, nested tuples, singleton, and type annotations" {
  // |(val, idx)| ...
  let enum_score = (10..15)
    .zip_with_index()
    .map(|(val, idx)| (idx as i64) * 100 + val)
    .sum();
  // (10,0)->10, (11,1)->111, (12,2)->212, (13,3)->313, (14,4)->414 => 1060
  assert(enum_score == 1060);

  // Nested tuple in lambda parameter: |((a, b), c)| ...
  let nested_xs: Vec[((i64, i64), i64)] = [((1, 2), 3), ((4, 5), 6)];
  let nsum = nested_xs.map(|((a, b), c)| a + b + c).sum();
  assert(nsum == 21);

  // 1-element tuple in lambda parameter: |(x,)| ...
  let singletons: Vec[(i64,)] = [(10,), (20,), (30,)];
  let ssum = singletons.map(|(x,)| x * 2).sum();
  assert(ssum == 120);

  // Wildcard + tuple + explicit type annotations in fold lambda: |(acc, step): (i64, i64), _| -> (i64, i64) { ... }
  let (total, steps) = (0..5).fold((0, 0), |(acc, step): (i64, i64), _| -> (i64, i64) {
    (acc + step + 1, step + 1)
  });
  assert(total == 15 && steps == 5);
}
"#;
  let path = dir.join("destructure.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let run_out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run destructure");
    assert!(
      run_out.status.success(),
      "gob run --target {target} destructure failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&run_out.stdout),
      String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "23.0|123|42");

    let test_out = Command::new(gob)
      .args(["test", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob test destructure");
    assert!(
      test_out.status.success(),
      "gob test --target {target} destructure failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&test_out.stdout),
      String::from_utf8_lossy(&test_out.stderr)
    );
  }

  // 2. Reject refutable enum patterns in fn and lambda parameters (guide user to `match`)
  let bad_cases = [
    "fn bad(Option::Some(x): Option[i64]) -> i64 { x }\nfn main() {}",
    "fn bad(Some(x): Option[i64]) -> i64 { x }\nfn main() {}",
    "fn bad((Option::Some(x), y): (Option[i64], i64)) -> i64 { x + y }\nfn main() {}",
    "fn main() { let xs: Vec[Option[i64]] = [Some(1)]; let _ = xs.map(|Option::Some(x)| x); }",
    "fn main() { let xs: Vec[Option[i64]] = [Some(1)]; let _ = xs.map(|Some(x)| x); }",
  ];
  for bad in bad_cases {
    let diags = parse_source("bad_param.gob", bad).expect_err(&format!("must reject refutable param: {bad}"));
    assert!(
      diags.iter().any(|d| d.error_code == E0115_REFUTABLE_PARAM_PATTERN),
      "expected E0115_REFUTABLE_PARAM_PATTERN for `{bad}`, got {diags:?}"
    );
    assert!(
      diags.iter().any(|d| d.hint.as_deref().unwrap_or("").contains("match")),
      "expected hint guiding user to `match` for `{bad}`, got {diags:?}"
    );
  }

  // 3. Reject per-element type annotations inside tuple parameter pattern: `(x1: f64, y1: f64)`
  let bad_per_elem = "fn dot((x1: f64, y1: f64)) -> f64 { x1 + y1 }\nfn main() {}";
  let diags = parse_source("bad_annot.gob", bad_per_elem).expect_err("must reject per-element tuple type annotation");
  assert!(
    diags.iter().any(|d| d.error_code == E0109_FORBIDDEN_CONSTRUCT),
    "expected E0109_FORBIDDEN_CONSTRUCT for per-element tuple annotation, got {diags:?}"
  );
}

#[test]
fn e2e_six_iter_ops_and_range_from_rules_wasi_and_native() {
  // 1. Verify unbounded `RangeFrom` (`0..`) is REJECTED on full-scan ops (`each`, `fold`, `scan`, `sum`, `count`, `collect`)
  //    even after unboundedness-preserving transformers like `filter` / `map`!
  let bad_unbounded = [
    "fn main() { (0..).each(|x| { let _ = x; }); }",
    "fn main() { let _ = (0..).fold(0, |acc, x| acc + x); }",
    "fn main() { let _ = (0..).scan(0, |acc, x| acc + x).collect(); }",
    "fn main() { let _ = (0..).filter(|x| x % 2 == 0).fold(0, |acc, x| acc + x); }",
    "fn main() { let _ = (0..).map(|x| x * 2).scan(0, |s, x| s + x).sum(); }",
    "fn main() { let _ = (0..).sum(); }",
    "fn main() { let _ = (0..).count(); }",
    "fn main() { let _ = (0..).collect(); }",
  ];
  for bad in bad_unbounded {
    let ast = parse_source("bad_unbounded.gob", bad).expect("syntax should parse");
    let errs =
      check_program("bad_unbounded.gob", bad, &ast).expect_err(&format!("unbounded RangeFrom must be rejected for `{bad}`"));
    assert!(
      errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION),
      "expected E0208_INVALID_OPERATION for `{bad}`, got {errs:?}"
    );
  }

  // 2. Verify all 6 iteration ops (`each`, `eachb`, `fold`, `foldb`, `scan`, `scanb`),
  //    empty collections, early `Stop`, `0..` RangeFrom (with breakable ops & bounded via `take`),
  //    and fused vs standalone equivalence on BOTH `--target wasi` and `--target native`!
  let dir = fresh_temp_dir("six_iter_ops");
  let src = r#"
use std::testing::assert;

fn step_add_cap(acc: i64, x: i64) -> Step[i64] {
  if acc + x > 20 {
    Step::Stop(acc)
  } else {
    Step::Continue(acc + x)
  }
}

fn main() with(Console) {
  // eachb on unbounded `0..`: stops immediately after printing 0,1,2,3!
  (0..).eachb(|x| {
    Console::print("{x},");
    if x == 3 {
      Step::Stop(())
    } else {
      Step::Continue(())
    }
  });
  Console::print("|");

  // foldb early stop side-effect check: stops at x == 3 without visiting 4..9!
  let res = (1..10).foldb(0, |acc, x| {
    Console::print("{x},");
    if x == 3 {
      Step::Stop(acc + x)
    } else {
      Step::Continue(acc + x)
    }
  });
  Console::println("={res}");
}

test "Step[T] derives Eq and Show" {
  let c1: Step[i64] = Step::Continue(10);
  let c2: Step[i64] = Continue(10);
  let s1: Step[i64] = Step::Stop(10);
  assert(c1 == c2);
  assert(c1 != s1);
  assert("{c1}" == "Step::Continue(10)");
  assert("{s1}" == "Step::Stop(10)");
}

test "foldb: early Stop, full Continue, empty, filter/map pipeline, named fn, RangeFrom 0.., fused vs standalone" {
  let base: Vec[i64] = collect(1..20);
  let standalone_stop = foldb(base, 0, |acc, x| {
    if acc + x > 20 { Step::Stop(acc) } else { Step::Continue(acc + x) }
  });
  let fused_stop = (1..20).foldb(0, |acc, x| {
    if acc + x > 20 { Step::Stop(acc) } else { Step::Continue(acc + x) }
  });
  let named_stop = (1..20).foldb(0, step_add_cap);
  // 1+2+3+4+5 = 15 (next +6=21 > 20 -> Stop(15))
  assert(standalone_stop == 15);
  assert(fused_stop == standalone_stop);
  assert(named_stop == standalone_stop);

  // Unbounded `0..` piped directly into `filter` + `foldb`
  let inf_foldb = (1..).filter(|x| x % 2 == 1).foldb(0, |acc, x| {
    if x > 9 { Step::Stop(acc) } else { Step::Continue(acc + x) }
  });
  // 1 + 3 + 5 + 7 + 9 = 25
  assert(inf_foldb == 25);

  // Unbounded `0..` bounded with `take(5)` then consumed by `fold` / `scan`
  let bounded_fold = (1..).filter(|x| x % 2 == 0).take(5).fold(0, |acc, x| acc + x);
  // 2 + 4 + 6 + 8 + 10 = 30
  assert(bounded_fold == 30);

  // Full Continue to end (never stops -> returns final acc)
  let standalone_full = foldb(collect(1..=5), 0, |acc, x| Step::Continue(acc + x));
  let fused_full = (1..=5).foldb(0, |acc, x| Step::Continue(acc + x));
  assert(standalone_full == 15 && fused_full == standalone_full);

  // Empty collection / empty range -> returns init unchanged
  let empty_vec: Vec[i64] = [];
  assert(foldb(empty_vec, 77, |acc, x| Step::Stop(acc + x)) == 77);
  assert(((5..5).foldb(88, |acc, x| Step::Stop(acc + x))) == 88);

  // Pipeline with filter + map + foldb (fused vs standalone)
  let s1 = filter(base, |x| x % 2 == 0);
  let s2 = map(s1, |x| x * 3);
  let standalone_pipe = foldb(s2, (0, 0), |(sum_acc, cnt), x| {
    if cnt >= 4 {
      Step::Stop((sum_acc, cnt))
    } else {
      Step::Continue((sum_acc + x, cnt + 1))
    }
  });
  let fused_pipe = (1..20)
    .filter(|x| x % 2 == 0)
    .map(|x| x * 3)
    .foldb((0, 0), |(sum_acc, cnt), x| {
      if cnt >= 4 {
        Step::Stop((sum_acc, cnt))
      } else {
        Step::Continue((sum_acc + x, cnt + 1))
      }
    });
  assert(standalone_pipe == (60, 4));
  assert(fused_pipe == standalone_pipe);

  // Inline Array[T, N] source with foldb
  let arr: Array[i64, 5] = [5, 10, 15, 20, 25];
  let arr_res = arr.foldb(0, |acc, x| {
    if x >= 20 { Step::Stop(acc) } else { Step::Continue(acc + x) }
  });
  assert(arr_res == 30);
}

test "scan and scanb: standalone vs fused equivalence, empty, Stop includes last_state, RangeFrom 0.." {
  let base: Vec[i64] = [1, 2, 3, 4, 5];
  let expected_scan: Vec[i64] = [1, 3, 6, 10, 15];

  // scan: standalone vs fused from Range
  let scan_standalone = scan(base, 0, |s, x| s + x).collect();
  let scan_fused = (1..=5).scan(0, |s, x| s + x).collect();
  assert(scan_standalone == expected_scan);
  assert(scan_fused == scan_standalone);

  // scan on empty collection -> []
  let empty: Vec[i64] = [];
  assert(vec::len(scan(empty, 10, |s, x| s + x).collect()) == 0);
  assert(vec::len((5..5).scan(10, |s, x| s + x).collect()) == 0);

  // scanb: Stop(last_state) MUST append `last_state` and break immediately!
  let scanb_standalone = scanb(base, 0, |s, x| {
    let ns = s + x;
    if ns >= 6 { Step::Stop(ns) } else { Step::Continue(ns) }
  }).collect();
  let scanb_fused = (1..=5).scanb(0, |s, x| {
    let ns = s + x;
    if ns >= 6 { Step::Stop(ns) } else { Step::Continue(ns) }
  }).collect();
  let scanb_inf = (1..).scanb(0, |s, x| {
    let ns = s + x;
    if ns >= 6 { Step::Stop(ns) } else { Step::Continue(ns) }
  }).collect();
  let expected_scanb: Vec[i64] = [1, 3, 6];
  assert(scanb_standalone == expected_scanb);
  assert(scanb_fused == expected_scanb);
  assert(scanb_inf == expected_scanb);

  // scanb full Continue (never stops) matches scan
  let scanb_full = (1..=5).scanb(0, |s, x| Step::Continue(s + x)).collect();
  assert(scanb_full == expected_scan);

  // scanb on empty collection -> []
  assert(vec::len(scanb(empty, 0, |s, x| Step::Stop(s + x)).collect()) == 0);
  assert(vec::len((5..5).scanb(0, |s, x| Step::Stop(s + x)).collect()) == 0);

  // scanb with upstream filter + map on `0..`
  let scanb_pipe = (1..)
    .filter(|x| x % 2 == 0)
    .map(|x| x * 10)
    .scanb(0, |s, x| {
      let ns = s + x;
      if ns >= 60 { Step::Stop(ns) } else { Step::Continue(ns) }
    })
    .collect();
  // evens: 2->20, 4->40 => prefix sums: [20, 60] (stops after appending 60)
  let expected_pipe: Vec[i64] = [20, 60];
  assert(scanb_pipe == expected_pipe);

  // eachb on empty & full completion
  eachb(empty, |_| Step::Stop(()));
  eachb(1..4, |_| Step::Continue(()));
}
"#;
  let path = dir.join("six_iter_ops.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let run_out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run six_iter_ops");
    assert!(
      run_out.status.success(),
      "gob run --target {target} six_iter_ops failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&run_out.stdout),
      String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "0,1,2,3,|1,2,3,=6");

    let test_out = Command::new(gob)
      .args(["test", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob test six_iter_ops");
    assert!(
      test_out.status.success(),
      "gob test --target {target} six_iter_ops failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&test_out.stdout),
      String::from_utf8_lossy(&test_out.stderr)
    );
  }
}

#[test]
fn e2e_project_euler_problem_2_wasi_native_and_llvm_sroa() {
  // 1. Verify LLVM SROA promotes the `(acc, a, b)` state tuple into registers with ZERO `@gob_alloc`!
  let sroa_src = r#"
fn euler2() -> i64 {
  let (total, _, _) = (0..)
    .foldb((0, 1, 2), |(acc, a, b), _| {
      if b > 4000000 {
        Step::Stop((acc, a, b))
      } else {
        let next_acc = if b % 2 == 0 { acc + b } else { acc };
        Step::Continue((next_acc, b, a + b))
      }
    });
  total
}

fn main() {
  let _ = euler2();
}
"#;
  let (_ir, opt_ll) = compile_to_llvm_ir("euler2_sroa.gob", sroa_src, OptLevel::O2).expect("compile_to_llvm_ir");
  assert!(
    !opt_ll.contains("call ptr @gob_alloc"),
    "LLVM O2 + SROA must eliminate ALL `@gob_alloc` for Step and `(acc, a, b)` state tuple in euler2:\n{opt_ll}"
  );

  // 2. Verify Wasm telemetry: ZERO heap allocations inside the loop (only 1 post-loop tuple freed immediately)
  let tel_src = r#"
use std::testing::assert;

fn main() {
  let (total, _, _) = (0..)
    .foldb((0, 1, 2), |(acc, a, b), _| {
      if b > 4000000 {
        Step::Stop((acc, a, b))
      } else {
        let next_acc = if b % 2 == 0 { acc + b } else { acc };
        Step::Continue((next_acc, b, a + b))
      }
    });
  assert(total == 4613732);
}
"#;
  let st = run_wasm_telemetry(tel_src);
  assert_eq!(st.exit_code, 0, "Project Euler #2 must equal 4613732");
  assert!(
    st.alloc_count <= 1,
    "Project Euler #2 loop must do ZERO heap allocations per iteration (got total alloc_count={})",
    st.alloc_count
  );
  assert_eq!(st.live_allocs, 0, "Project Euler #2 must leave ZERO leaked allocations");

  // 3. Project Euler #2 executed via `gob run` and `gob test` on BOTH `--target wasi` and `--target native`
  let dir = fresh_temp_dir("euler_2");
  let src = r#"
use std::testing::assert;

fn euler2() -> i64 {
  let (total, _, _) = (0..)
    .foldb((0, 1, 2), |(acc, a, b), _| {
      if b > 4000000 {
        Step::Stop((acc, a, b))
      } else {
        let next_acc = if b % 2 == 0 { acc + b } else { acc };
        Step::Continue((next_acc, b, a + b))
      }
    });
  total
}

fn main() with(Console) {
  let total = euler2();
  Console::println("{total}");
}

test "Project Euler Problem 2 equals 4613732" {
  assert(euler2() == 4613732);
}
"#;
  let path = dir.join("euler2.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let run_out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run euler2");
    assert!(
      run_out.status.success(),
      "gob run --target {target} euler2 failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&run_out.stdout),
      String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&run_out.stdout).trim(),
      "4613732",
      "Project Euler #2 must output 4613732 on --target {target}"
    );

    let test_out = Command::new(gob)
      .args(["test", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob test euler2");
    assert!(
      test_out.status.success(),
      "gob test --target {target} euler2 failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&test_out.stdout),
      String::from_utf8_lossy(&test_out.stderr)
    );
  }
}

#[test]
fn e2e_rev_fusion_fbip_and_edge_cases_wasi_and_native() {
  // 1. Wasm telemetry proof: `(0..100).rev().map(...).sum()` and `[...].rev().fold(...)`
  //    must execute with ZERO heap allocations (`alloc_count == 0`, `live_allocs == 0`)!
  let zero_alloc_src = r#"
use std::testing::assert;

fn main() {
  let s1 = (0..100).rev().map(|x| x * 2).sum();
  let s2 = [1, 2, 3, 4].rev().fold(0, |a, x| a * 10 + x);
  assert(s1 == 9900 && s2 == 4321);
}
"#;
  let zstats = run_wasm_telemetry(zero_alloc_src);
  assert_eq!(zstats.exit_code, 0);
  assert_eq!(
    zstats.alloc_count, 0,
    "direct-source `rev()` fusion must allocate 0 heap objects"
  );
  assert_eq!(zstats.live_allocs, 0);

  // 2. Wasm telemetry proof: standalone `rev(v)` on a unique `Vec` reverses IN-PLACE via FBIP
  //    (only the initial 2 allocations for `[1, 2, 3, 4]` header + buffer; 0 extra allocs for `rev`!).
  let fbip_unique_src = r#"
use std::testing::assert;

fn main() {
  let v: Vec[i64] = [1, 2, 3, 4];
  let r = rev(v);
  let sig = fold(r, 0, |a, x| a * 10 + x);
  assert(sig == 4321);
}
"#;
  let fbip_stats = run_wasm_telemetry(fbip_unique_src);
  assert_eq!(fbip_stats.exit_code, 0);
  assert_eq!(
    fbip_stats.alloc_count, 2,
    "unique `rev(v)` must reverse in-place with 0 extra allocations (only 2 total allocs for initial Vec)"
  );
  assert_eq!(fbip_stats.live_allocs, 0);

  // 3. Shared `rev(v)` must trigger CoW leaving original `v` untouched and free everything cleanly!
  let fbip_shared_src = r#"
use std::testing::assert;

fn main() {
  let v: Vec[i64] = [1, 2, 3, 4];
  let r = rev(v);
  let orig_sig = fold(v, 0, |a, x| a * 10 + x);
  let rev_sig = fold(r, 0, |a, x| a * 10 + x);
  assert(orig_sig == 1234 && rev_sig == 4321);
}
"#;
  let cow_stats = run_wasm_telemetry(fbip_shared_src);
  assert_eq!(cow_stats.exit_code, 0);
  assert_eq!(cow_stats.live_allocs, 0);

  // 4. Post-filter `rev()` (`filter -> rev -> map -> fold`) must leak 0 blocks!
  let post_filter_src = r#"
use std::testing::assert;

fn main() {
  let res = (1..=10)
    .filter(|x| x % 2 == 0)
    .rev()
    .map(|x| x / 2)
    .fold(0, |a, x| a * 10 + x);
  // evens: [2,4,6,8,10] -> rev: [10,8,6,4,2] -> /2: [5,4,3,2,1] -> 54321
  assert(res == 54321);
}
"#;
  let pf_stats = run_wasm_telemetry(post_filter_src);
  assert_eq!(pf_stats.exit_code, 0);
  assert_eq!(pf_stats.live_allocs, 0);

  // 5. Exhaustive WASI + Native CLI test covering ranges, unsigned u64 underflow safety,
  //    empty collections, dynamic Range vars, post-filter rev, bounded RangeFrom, double rev, and standalone rev!
  let dir = fresh_temp_dir("rev_all");
  let src = r#"
use std::testing::assert;

fn main() with(Console) {
  let r_half = (0..5).rev().fold(0, |a, x| a * 10 + x);
  let r_inc = (1..=5).rev().fold(0, |a, x| a * 10 + x);

  // Empty & inverted ranges (both signed i64 and unsigned u64 -> NO underflow!)
  let e1 = (0..0).rev().count();
  let e2 = (5..2).rev().count();
  let e3 = (5..=2).rev().count();
  let u_empty = (0u64..0u64).rev().count();
  let u_inv = (5u64..2u64).rev().count();
  let u_one = (0u64..1u64).rev().fold(0u64, |a, x| a + x + 1u64);
  let u_zero_inc = (0u64..=0u64).rev().fold(0u64, |a, x| a + x + 7u64);
  let u_half = (0u64..5u64).rev().fold(0u64, |a, x| a * 10u64 + x);
  let u_inc = (1u64..=4u64).rev().fold(0u64, |a, x| a * 10u64 + x);

  // Dynamic Range variables
  let dr1 = 2..5;
  let dr2 = 2..=5;
  let d1 = dr1.rev().fold(0, |a, x| a * 10 + x);
  let d2 = dr2.rev().fold(0, |a, x| a * 10 + x);

  // Inline Array, empty Vec, unique & shared Vec, post-filter rev, bounded RangeFrom, double rev
  let arr_r = [1, 2, 3, 4].rev().fold(0, |a, x| a * 10 + x);
  let empty_v: Vec[i64] = vec::new();
  let ev_cnt = empty_v.rev().count();
  let empty_v2: Vec[i64] = vec::new();
  let ev_standalone = vec::len(rev(empty_v2));

  let base: Vec[i64] = [1, 2, 3, 4];
  let base_rev = rev(base);
  let orig_sig = fold(base, 0, |a, x| a * 10 + x);
  let cow_sig = fold(base_rev, 0, |a, x| a * 10 + x);

  let uniq_v: Vec[i64] = [7, 8, 9];
  let uniq_rev = rev(uniq_v);
  let uniq_sig = fold(uniq_rev, 0, |a, x| a * 10 + x);

  let filt_rev = (1..=8).filter(|x| x % 2 == 0).rev().map(|x| x / 2).fold(0, |a, x| a * 10 + x);
  let bounded_inf = (0..).take(5).rev().fold(0, |a, x| a * 10 + x);
  let dbl_rev = (1..=4).rev().rev().fold(0, |a, x| a * 10 + x);

  assert(r_half == 43210);
  assert(r_inc == 54321);
  assert(e1 == 0 && e2 == 0 && e3 == 0 && u_empty == 0 && u_inv == 0);
  assert(u_one == 1u64 && u_zero_inc == 7u64 && u_half == 43210u64 && u_inc == 4321u64);
  assert(d1 == 432 && d2 == 5432);
  assert(arr_r == 4321 && ev_cnt == 0 && ev_standalone == 0);
  assert(orig_sig == 1234 && cow_sig == 4321 && uniq_sig == 987);
  assert(filt_rev == 4321 && bounded_inf == 43210 && dbl_rev == 1234);
  Console::println("rev-ok");
}
"#;
  let path = dir.join("rev_all.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let run_out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run rev_all");
    assert!(
      run_out.status.success(),
      "gob run --target {target} rev_all failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&run_out.stdout),
      String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "rev-ok");
  }
}

#[test]
fn e2e_bitwise_operators_all_int_types_wasi_and_native() {
  let dir = fresh_temp_dir("bitwise_all");
  let src = r#"
use std::testing::assert;

fn main() with(Console) {
  // i32 bitwise ops (arithmetic right shift on negative!)
  let a32: i32 = 0b1010i32 & 0b1100i32; // 0b1000 = 8
  let o32: i32 = 0b1010i32 | 0b1100i32; // 0b1110 = 14
  let x32: i32 = 0b1010i32 ^ 0b1100i32; // 0b0110 = 6
  let l32: i32 = 1i32 << 5i32;          // 32
  let r32_pos: i32 = 32i32 >> 2i32;     // 8
  let r32_neg: i32 = -16i32 >> 2i32;    // -4 (arithmetic shift)
  let n32: i32 = ~5i32;                 // -6
  assert(a32 == 8i32 && o32 == 14i32 && x32 == 6i32);
  assert(l32 == 32i32 && r32_pos == 8i32 && r32_neg == -4i32 && n32 == -6i32);

  // i64 bitwise ops (arithmetic right shift on negative!)
  let a64 = 0xFF & 0x0F;         // 15
  let o64 = 0xF0 | 0x05;         // 245
  let x64 = 0xAA ^ 0xFF;         // 85
  let l64 = 1 << 10;             // 1024
  let r64_pos = 1024 >> 3;       // 128
  let r64_neg = -32 >> 3;        // -4 (arithmetic shift)
  let n64 = ~0;                  // -1
  let n64_2 = ~(-1);             // 0
  assert(a64 == 15 && o64 == 245 && x64 == 85);
  assert(l64 == 1024 && r64_pos == 128 && r64_neg == -4 && n64 == -1 && n64_2 == 0);

  // u64 bitwise ops (logical right shift on high bit!)
  let hi: u64 = 1u64 << 63u64;
  let lshr_hi: u64 = hi >> 63u64; // 1u64 (logical, NOT -1!)
  let all_ones: u64 = ~0u64;
  let half_max: u64 = all_ones >> 1u64;
  let u_ops: u64 = ((0xF0u64 | 0x0Fu64) & 0x3Cu64) ^ 0x0Cu64; // 0x30 = 48
  assert(lshr_hi == 1u64);
  assert(half_max == 0x7FFF_FFFF_FFFF_FFFFu64);
  assert(u_ops == 48u64);

  // Operator precedence: . > ~ > * > + > << >> > & > ^ > | > == < > && > ||
  assert(6 & 1 == 0);
  assert(7 & 1 == 1);
  assert((1 | 2 ^ 3 & 6) == 1);     // 3&6=2, 2^2=0, 1|0=1
  assert((1 << 2 + 1) == 8);        // 1 << (2 + 1) = 8
  assert((~0 & 0xFF) == 255);       // (~0) & 255 = 255

  // Disambiguation: prefix `|` lambda, `||` 0-arg lambda, infix `|`, `||`
  let piped = (0..4).map(|x| x | 4).filter(|x| x & 1 == 1).fold(0, |a, x| a ^ x);
  // 0|4=4, 1|4=5 (odd), 2|4=6, 3|4=7 (odd) -> 5 ^ 7 = 2
  assert(piped == 2);

  let zero_arg_or = (0..1).map(|_| 3 | 4).sum();
  assert(zero_arg_or == 7);

  Console::println("bitwise-ok");
}
"#;
  let path = dir.join("bitwise_all.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let run_out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run bitwise_all");
    assert!(
      run_out.status.success(),
      "gob run --target {target} bitwise_all failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&run_out.stdout),
      String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "bitwise-ok");
  }
}

#[test]
fn e2e_arithmetic_termination_and_euler_4_5_wasi_and_native() {
  let dir = fresh_temp_dir("arith_term_euler45");
  let src = r#"
use std::testing::assert;

// 1. Constant division shrinking (`n / 10` guarded by `n == 0 -> else`)
fn reverse_num(n: i64, acc: i64) -> i64 {
  if n == 0 {
    acc
  } else {
    reverse_num(n / 10, acc * 10 + n % 10)
  }
}

fn is_palindrome(n: i64) -> bool {
  n == reverse_num(n, 0)
}

// 2. Modulo / Euclidean shrinking (`a % b` guarded by `b == 0 -> else`)
fn gcd(a: i64, b: i64) -> i64 {
  if b == 0 {
    a
  } else {
    gcd(b, a % b)
  }
}

fn lcm(a: i64, b: i64) -> i64 {
  (a / gcd(a, b)) * b
}

// 3. Unsigned & signed right-shift shrinking
fn popcount_u64(n: u64) -> u64 {
  if n != 0u64 {
    (n & 1u64) + popcount_u64(n >> 1u64)
  } else {
    0u64
  }
}

fn bitlen_pos_i64(n: i64) -> i64 {
  if n > 0 {
    1 + bitlen_pos_i64(n >> 1)
  } else {
    0
  }
}

// 4. Constant subtraction shrinking (`n - 3` guarded by `n > 0`)
fn countdown3(n: i64) -> i64 {
  if n > 0 {
    n + countdown3(n - 3)
  } else {
    0
  }
}

// Project Euler Problem 4: largest palindrome made from the product of two 3-digit numbers (906609)
fn euler4() -> i64 {
  (100..=999)
    .rev()
    .fold(0, |best, i| {
      if i * 999 <= best {
        best
      } else {
        (i..=999)
          .rev()
          .foldb(best, |cur_best, j| {
            let prod = i * j;
            if prod <= cur_best {
              Step::Stop(cur_best)
            } else if is_palindrome(prod) {
              Step::Stop(prod)
            } else {
              Step::Continue(cur_best)
            }
          })
      }
    })
}

// Project Euler Problem 5: smallest positive number evenly divisible by 1..=20 (232792560)
fn euler5() -> i64 {
  (1..=20).fold(1, |acc, x| lcm(acc, x))
}

fn main() with(Console) {
  assert(reverse_num(12345, 0) == 54321);
  assert(reverse_num(-123, 0) == -321);
  assert(gcd(48, 18) == 6);
  assert(gcd(1071, 462) == 21);
  assert(popcount_u64(0b101101u64) == 4u64);
  assert(popcount_u64(0u64) == 0u64);
  assert(bitlen_pos_i64(1024) == 11);
  assert(bitlen_pos_i64(-5) == 0);
  // countdown3(10) = 10 + 7 + 4 + 1 = 22
  assert(countdown3(10) == 22);
  assert(countdown3(-4) == 0);

  let e4 = euler4();
  let e5 = euler5();
  Console::println("{e4},{e5}");
}

test "Project Euler 4 and 5 without Diverge" {
  assert(euler4() == 906609);
  assert(euler5() == 232792560);
}
"#;
  let path = dir.join("euler45.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let run_out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run euler45");
    assert!(
      run_out.status.success(),
      "gob run --target {target} euler45 failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&run_out.stdout),
      String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&run_out.stdout).trim(),
      "906609,232792560",
      "Euler #4 & #5 must output 906609,232792560 on --target {target}"
    );

    let test_out = Command::new(gob)
      .args(["test", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob test euler45");
    assert!(
      test_out.status.success(),
      "gob test --target {target} euler45 failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&test_out.stdout),
      String::from_utf8_lossy(&test_out.stderr)
    );
  }
}

#[test]
fn e2e_bidirectional_empty_array_and_explicit_type_args_wasi_and_native() {
  // 1. Wasm telemetry check: `foldb((2, []), ...)` and `vec.new[T]()` with ZERO leaks!
  let tel_src = r#"
use std::testing::assert;

fn main() {
  let (last, primes) = (2..)
    .foldb((2, []), |(last, primes), p| {
      let is_p = primes.foldb(true, |_, d| {
        if d * d > p {
          Step::Stop(true)
        } else if p % d == 0 {
          Step::Stop(false)
        } else {
          Step::Continue(true)
        }
      });
      if is_p {
        let next = vec::push(primes, p);
        if vec::len(next) == 10 {
          Step::Stop((p, next))
        } else {
          Step::Continue((p, next))
        }
      } else {
        Step::Continue((last, primes))
      }
    });
  let v = vec::new[i64]().(vec::push)(10).(vec::push)(20);
  // 10th prime is 29, len(primes)=10, sum(v)=30
  assert(last == 29 && vec::len(primes) == 10 && sum(v) == 30);
}
"#;
  let stats = run_wasm_telemetry(tel_src);
  assert_eq!(stats.exit_code, 0);
  assert_eq!(
    stats.live_allocs, 0,
    "empty `[]` / `vec::new[T]()` must free deterministically"
  );

  // 2. Full WASI + Native CLI test: prime finder (`foldb((2, []), ...)` with zero annotation on `[]`),
  //    `fold`/`scan`/`scanb` with `[]`, `vec.new[T]()`, `deque.new[T]()`, `deque.new()`, and `func[T](args)`.
  let dir = fresh_temp_dir("bidir_empty_targs");
  let src = r#"
use std::collections::deque::Deque;
use std::testing::assert;

fn id[T](x: T) -> T {
  x
}

fn is_prime(n: i64, primes: Vec[i64]) -> bool {
  primes.foldb(true, |_, p| {
    if p * p > n {
      Stop(true)
    } else if n % p == 0 {
      Stop(false)
    } else {
      Continue(true)
    }
  })
}

fn nth_prime(target: usize) -> i64 {
  let (last, _) = (2..)
    .foldb((2, []), |(last, primes), p| {
      if is_prime(p, primes) {
        let next = vec::push(primes, p);
        if len(next) == target {
          Stop((p, next))
        } else {
          Continue((p, next))
        }
      } else {
        Continue((last, primes))
      }
    });
  last
}

fn main() with(Console) {
  let p25 = nth_prime(25);   // 97
  let p100 = nth_prime(100); // 541

  // `fold` / `scan` / `scanb` inferring `[]` from closure push without annotation
  let evens = (1..=6).filter(|x| x % 2 == 0).fold([], |acc, x| vec::push(acc, x));
  let prefixes = (1..=3).scan([], |acc, x| vec::push(acc, x)).collect();
  let prefix_stop = (1..=5).scanb([], |acc, x| {
    let next = vec::push(acc, x);
    if x == 2 { Stop(next) } else { Continue(next) }
  }).collect();

  // Explicit type args `vec::new[T]()`, `deque::new[T]()`, `id[T](x)` + inferred `deque::new()`
  let v_exp = vec::new[i64]().(vec::push)(1).(vec::push)(2).(vec::push)(3);
  let d_exp = deque::new[u64]().(deque::push_back)(10u64).(deque::push_front)(5u64);
  let d_inf = deque::new().(deque::push_back)(42);
  let (_, d_pop) = deque::pop_front(d_inf);
  let d_val = match d_pop {
    Some(x) -> x,
    None -> 0,
  };
  let via_id = id[i64](sum(v_exp));

  assert(p25 == 97 && p100 == 541);
  assert(sum(evens) == 12 && len(prefixes) == 3 && len(prefix_stop) == 2);
  assert(via_id == 6 && len(d_exp) == 2 && d_val == 42);
  Console::println("{p25},{p100},{via_id}");
}

test "bidirectional empty array and explicit type args" {
  assert(nth_prime(10) == 29);
  assert(nth_prime(100) == 541);
  let empty_i64 = vec::new[i64]();
  assert(is_empty(empty_i64));
}
"#;
  let path = dir.join("bidir_targs.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let run_out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run bidir_targs");
    assert!(
      run_out.status.success(),
      "gob run --target {target} bidir_targs failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&run_out.stdout),
      String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "97,541,6");

    let test_out = Command::new(gob)
      .args(["test", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob test bidir_targs");
    assert!(
      test_out.status.success(),
      "gob test --target {target} bidir_targs failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&test_out.stdout),
      String::from_utf8_lossy(&test_out.stderr)
    );
  }
}

/// E2E 11: Unsigned types (`u8`, `u16`, `u32`, `u64`, `usize`) arithmetic, logical right shift,
/// shift bitwidth masking, unsigned comparisons, `as` casts, `saturating_sub`, `0u8..=255u8`,
/// and checked underflow/overflow traps on BOTH `--target wasi` and `--target native`.
#[test]
fn e2e_unsigned_types_ops_saturating_sub_and_traps_wasi_and_native() {
  let dir = fresh_temp_dir("unsigned_ops");
  let src = r#"
use std::testing::assert;

fn main() with(Console) {
  // 1. Unsigned arithmetic across u8, u16, u32, u64, usize
  let a8: u8 = 200u8;
  let b8: u8 = 55;
  assert(a8 + b8 == 255u8);
  assert(a8 - b8 == 145u8);
  assert(15u8 * 17u8 == 255u8);
  assert(255u8 / 10u8 == 25u8);
  assert(255u8 % 10u8 == 5u8);

  // 2. Logical right shift (zero-extending) & shift-width masking (`rhs & (W - 1)`)
  assert((255u8 >> 1) == 127u8);
  assert((255u8 >> 9) == 127u8); // 9 & 7 == 1
  assert((1u8 << 8) == 1u8);     // 8 & 7 == 0
  assert((65535u16 >> 1) == 32767u16);
  assert((65535u16 >> 17) == 32767u16); // 17 & 15 == 1
  assert((0x8000_0000u32 >> 1) == 0x4000_0000u32);
  assert((0x8000_0000_0000_0000u64 >> 1) == 0x4000_0000_0000_0000u64);
  assert((~0u8) == 255u8);
  assert((~0u16) == 65535u16);

  // 3. Unsigned comparisons (high bit set must compare > smaller values, NOT negative!)
  assert(200u8 > 100u8);
  assert(255u8 >= 200u8 && 100u8 < 200u8 && 0u8 <= 255u8);
  assert(60000u16 > 30000u16);
  assert(4000000000u32 > 100u32);
  assert(0xFFFF_FFFF_FFFF_FFFFu64 > 1u64);
  assert(0xFFFF_FFFF_FFFF_FFFFu64 / 2u64 == 0x7FFF_FFFF_FFFF_FFFFu64);

  // 4. Explicit `as` casts
  let widened: u64 = (200u8 as u64) + (60000u16 as u64) + (100000u32 as u64);
  assert(widened == 160200u64);
  assert((300u16 as u8) == 44u8);
  assert((-5i64 as u8) == 251u8);

  // 5. `saturating_sub` on unsigned & signed integer types
  assert((0usize.saturating_sub(1)) == 0);
  assert((5u8.saturating_sub(10)) == 0u8);
  assert((10u8.saturating_sub(3)) == 7u8);
  assert(saturating_sub(100u32, 250u32) == 0u32);
  assert(saturating_sub(100u32, 40u32) == 60u32);

  // 6. Full inclusive u8 range `0u8..=255u8` must iterate all 256 values without overflowing!
  let u8_cnt = (0u8..=255u8).count();
  let u8_sum = (0u8..=255u8).fold(0usize, |acc, x| acc + (x as usize));
  assert(u8_cnt == 256 && u8_sum == 32640);

  Console::println("ok:{widened}:{u8_sum}");
}
"#;
  let path = dir.join("unsigned_ops.gob");
  fs::write(&path, src).unwrap();

  let trap_underflow_src = r#"
fn main() {
  let x: usize = 0;
  let _ = x - 1;
}
"#;
  let underflow_path = dir.join("trap_underflow.gob");
  fs::write(&underflow_path, trap_underflow_src).unwrap();

  let trap_overflow_src = r#"
fn main() {
  let x: u8 = 255u8;
  let _ = x + 1u8;
}
"#;
  let overflow_path = dir.join("trap_overflow.gob");
  fs::write(&overflow_path, trap_overflow_src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run unsigned_ops");
    assert!(
      out.status.success(),
      "gob run --target {target} unsigned_ops failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok:160200:32640");

    // Checked underflow (`0usize - 1`) MUST trap (non-zero exit) on both WASI and Native.
    let uf = Command::new(gob)
      .args(["exec", "--target", target, underflow_path.to_str().unwrap()])
      .output()
      .expect("gob run trap_underflow");
    assert!(!uf.status.success(), "0usize - 1 must trap on --target {target}");

    // Checked overflow (`255u8 + 1u8`) MUST trap (non-zero exit) on both WASI and Native.
    let ov = Command::new(gob)
      .args(["exec", "--target", target, overflow_path.to_str().unwrap()])
      .output()
      .expect("gob run trap_overflow");
    assert!(!ov.status.success(), "255u8 + 1u8 must trap on --target {target}");
  }
}

/// E2E 12: Type-directed prelude `len`/`is_empty` (built-in collections + IR inlining)
/// and unqualified prelude variants (`Some`/`None`, `Ok`/`Err`, `Continue`/`Stop`) on WASI & Native.
#[test]
fn e2e_static_len_and_prelude_variants_wasi_and_native() {
  let dir = fresh_temp_dir("len_variants");
  let src = r#"
use std::collections::deque::Deque;
use std::collections::grid::{self, Grid};
use std::collections::map::Map;
use std::collections::set::Set;
use std::testing::assert;

type CustomBuf = (count: usize, tag: i64);

fn buf_len(b: CustomBuf) -> usize {
  b.count
}

fn parse_even(n: i64) -> Result[i64, String] {
  if n % 2 == 0 {
    Ok(n / 2)
  } else {
    Err("odd")
  }
}

fn main() with(Console) {
  let v: Vec[i64] = [10, 20, 30];
  let arr = [1, 2, 3, 4];
  let dq = deque::new[i64]().(deque::push_back)(1).(deque::push_front)(2);
  let m = map::new[String, i64]().(map::insert)("a", 1).(map::insert)("b", 2);
  let st = set::new[i64]().(set::insert)(9);
  let g = grid::new[i64](3, 2, 0);
  let s = "hello";
  let empty_v = vec::new[i64]();
  let cb1: CustomBuf = (5, 1);
  let cb2: CustomBuf = (0, 2);

  assert(len(v) == 3 && (v.len()) == 3 && !is_empty(v));
  assert(len(arr) == 4 && (arr.len()) == 4 && !is_empty(arr));
  assert(len(dq) == 2 && (dq.len()) == 2 && !is_empty(dq));
  assert(len(m) == 2 && (m.len()) == 2 && !is_empty(m));
  assert(len(st) == 1 && (st.len()) == 1 && !is_empty(st));
  assert(len(g) == 6 && (g.len()) == 6 && !is_empty(g));
  assert(len(s) == 5 && (s.len()) == 5 && !is_empty(s));
  assert(len(empty_v) == 0 && is_empty(empty_v));
  assert(buf_len(cb1) == 5 && (cb1.buf_len()) == 5);
  assert(buf_len(cb2) == 0);
  assert(buf_len(cb1) + buf_len(cb2) == 5);
  assert(len(v) + len(empty_v) == 3);

  // Unqualified + qualified Option, Result, Step variants
  let o1: Option[i64] = Some(42);
  let o2: Option[i64] = None;
  let ov = match o1 { Some(x) -> x, None -> 0 } + match o2 { Option::Some(x) -> x, Option::None -> 8 };
  assert(ov == 50);

  let r1 = match parse_even(10) { Ok(v) -> v, Err(_) -> 0 };
  let r2 = match parse_even(7) { Result::Ok(v) -> v, Result::Err(_) -> 99 };
  assert(r1 == 5 && r2 == 99);

  let step_sum = (1..100).foldb(0, |acc, x| {
    if acc + x >= 15 {
      Stop(acc + x)
    } else {
      Continue(acc + x)
    }
  });
  assert(step_sum == 15);

  Console::println("len_ok:{ov}:{step_sum}");
}
"#;
  let path = dir.join("len_variants.gob");
  fs::write(&path, src).unwrap();

  // Verify `len(v)` inlines directly to `IrInst::VecLen` with zero helper call overhead.
  let inline_src = r#"
    use std::testing::assert;
    fn main() {
      let v: Vec[i64] = [1, 2, 3, 4];
      let s = (0..len(v)).fold(0, |acc, i| acc + v[i]);
      assert(s == 10);
    }
  "#;
  let st = run_wasm_telemetry(inline_src);
  assert_eq!(st.exit_code, 0);
  assert_eq!(st.live_allocs, 0);
  let has_vec_len = st
    .ir
    .functions
    .iter()
    .flat_map(|f| &f.blocks)
    .flat_map(|b| &b.insts)
    .any(|i| matches!(i, IrInst::VecLen { .. }));
  assert!(has_vec_len, "`len(v)` on Vec must lower directly to IrInst::VecLen");

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run len_variants");
    assert!(
      out.status.success(),
      "gob run --target {target} len_variants failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "len_ok:50:15");
  }
}

/// E2E 13: Integration test — BFS shortest paths (using `usize` indexing, `Deque[usize]`, `len`,
/// `is_empty`, `Some`/`None`, `Continue`/`Stop`) and Project Euler 7 (`nth_prime(10001) == 104743`)
/// compiled and executed identically on BOTH `--target wasi` and `--target native`.
#[test]
fn e2e_bfs_and_euler7_usize_len_variants_wasi_and_native() {
  let dir = fresh_temp_dir("bfs_euler7");
  let src = r#"
use std::collections::deque::Deque;
use std::testing::assert;

fn bfs_distances(adj: Vec[Vec[usize]], start: usize) -> Vec[Option[usize]] {
  let n = len(adj);
  let init_dist: Vec[Option[usize]] = (0..n)
    .map(|i| if i == start { Some(0) } else { None })
    .collect();
  let init_q = deque::new[usize]().(deque::push_back)(start);

  let (final_dist, _) = (0usize..)
    .foldb((init_dist, init_q), |(dist, q), _| {
      if is_empty(q) {
        Stop((dist, q))
      } else {
        let (q1, popped) = deque::pop_front(q);
        match popped {
          None -> Stop((dist, q1)),
          Some(u) -> {
            let du = match dist[u] {
              Some(d) -> d,
              None -> 0,
            };
            let neighbors = adj[u];
            let (dist2, q2) = (0..len(neighbors))
              .fold((dist, q1), |(d_acc, q_acc), idx| {
                let v = neighbors[idx];
                match d_acc[v] {
                  Some(_) -> (d_acc, q_acc),
                  None -> (vec::set(d_acc, v, Some(du + 1)), deque::push_back(q_acc, v)),
                }
              });
            Continue((dist2, q2))
          },
        }
      }
    });
  final_dist
}

fn is_prime(n: usize, primes: Vec[usize]) -> bool {
  primes.foldb(true, |_, p| {
    if p * p > n {
      Stop(true)
    } else if n % p == 0 {
      Stop(false)
    } else {
      Continue(true)
    }
  })
}

fn nth_prime(target: usize) -> usize {
  let (last, _) = (2usize..)
    .foldb((2usize, []), |(last, primes), p| {
      if is_prime(p, primes) {
        let next = vec::push(primes, p);
        if len(next) == target {
          Stop((p, next))
        } else {
          Continue((p, next))
        }
      } else {
        Continue((last, primes))
      }
    });
  last
}

fn main() with(Console) {
  // Undirected 6-node graph (node 5 disconnected):
  //   0 -- 1 -- 3 -- 4
  //   |         |
  //   2 --------+
  let adj: Vec[Vec[usize]] = [
    [1, 2],
    [0, 3],
    [0, 3],
    [1, 2, 4],
    [3],
    vec::new[usize](),
  ];
  let dist = bfs_distances(adj, 0);
  assert(len(dist) == 6);
  assert(dist[0] == Some(0));
  assert(dist[1] == Some(1));
  assert(dist[2] == Some(1));
  assert(dist[3] == Some(2));
  assert(dist[4] == Some(3));
  assert(dist[5] == None);

  // Project Euler Problem 7: 10001st prime is 104743
  let p6 = nth_prime(6);
  let p10001 = nth_prime(10001);
  assert(p6 == 13);
  assert(p10001 == 104743);

  Console::println("bfs_ok:{p6}:{p10001}");
}
"#;
  let path = dir.join("bfs_euler7.gob");
  fs::write(&path, src).unwrap();

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["exec", "--target", target, path.to_str().unwrap()])
      .output()
      .expect("gob run bfs_euler7");
    assert!(
      out.status.success(),
      "gob run --target {target} bfs_euler7 failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "bfs_ok:13:104743");
  }
}

/// E2E 14: Postfix `?` inside fused `map.collect` and `map.fold` chains must abort
/// immediately at element 3 (never evaluating element 4+) and deterministically free ALL heap
/// objects (`String` / `Vec`) allocated on iterations 1..2 (`live_allocs == 0`).
#[test]
fn e2e_try_in_fused_pipeline_short_circuits_with_zero_leaks() {
  let src = r#"
use std::error::catch;
use std::testing::assert;

fn make_item(x: i64) -> Result[String, String] {
  if x == 3 {
    Err("stop-at-3")
  } else {
    let s = string::with_capacity(16).(string::append)("item-");
    Ok(string::append(s, Show::show(x)))
  }
}

fn collect_until_err() -> Vec[String] with(Failed[String]) {
  (1..=5).map(|x| make_item(x)?).collect()
}

fn fold_until_err() -> String with(Failed[String]) {
  let init = string::with_capacity(32);
  (1..=5)
    .map(|x| make_item(x)?)
    .fold(init, |acc, s| string::append(acc, s))
}

fn main() {
  let r1 = catch(|| collect_until_err());
  let ok1 = match r1 {
    Ok(_) -> false,
    Err(e) -> e == "stop-at-3",
  };
  let r2 = catch(|| fold_until_err());
  let ok2 = match r2 {
    Ok(_) -> false,
    Err(e) -> e == "stop-at-3",
  };
  assert(ok1 && ok2);
}
"#;

  let st = run_wasm_telemetry(src);
  assert_eq!(st.exit_code, 0, "fused try short-circuit program must exit 0");
  assert_eq!(
    st.live_allocs, 0,
    "early `?` exit inside fused `map::collect` / `map::fold` MUST NOT leak heap Strings or Vecs (live_allocs={})",
    st.live_allocs
  );
}

fn run_native_write_cols(tag: &str, src: &str) -> String {
  use std::sync::atomic::{AtomicU64, Ordering};
  static COUNTER: AtomicU64 = AtomicU64::new(0);
  let id = COUNTER.fetch_add(1, Ordering::Relaxed);
  let dir = std::env::temp_dir().join(format!("gobln_write_cols_{tag}_{}_{id}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).expect("create temp dir");
  let file = dir.join("prog.gob");
  std::fs::write(&file, src).expect("write source");
  let gob = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob");
  let out = std::process::Command::new(&gob)
    .args(["exec", "--target", "native", file.to_str().unwrap()])
    .output()
    .expect("run gob exec");
  let _ = std::fs::remove_dir_all(&dir);
  assert!(
    out.status.success(),
    "gob exec failed:\n{}",
    String::from_utf8_lossy(&out.stderr)
  );
  String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn extract_fused_fn<'a>(ll: &'a str, prefix: &str) -> &'a str {
  let start = ll
    .lines()
    .scan(0usize, |off, line| {
      let s = *off;
      *off += line.len() + 1;
      Some((s, line))
    })
    .find(|(_, line)| line.starts_with("define ") && line.contains(prefix))
    .map(|(s, _)| s)
    .unwrap_or_else(|| panic!("expected `{prefix}` in IR:\n{ll}"));
  let end = start + ll[start..].find("\n}\n").expect("fn end");
  &ll[start..end]
}

#[test]
fn soa_write_cols_2_and_4_cols_single_fused_loop_zero_tuple_alloc() {
  let src = r#"
type Body = (x: f32, y: f32, vx: f32, vy: f32);

fn integrate_pos(s: SoaVec[Body], dt: f32) -> SoaVec[Body] {
  s.x.zip(s.y).zip(s.vx).zip(s.vy)
    .map(|x, y, vx, vy| (x + vx * dt, y + vy * dt))
    .write_cols(s, s.x, s.y)
}

fn step_all_4(s: SoaVec[Body], dt: f32) -> SoaVec[Body] {
  s.x.zip(s.y).zip(s.vx).zip(s.vy)
    .map(|x, y, vx, vy| (x + vx * dt, y + vy * dt, vx + 1.0f32, vy - 1.0f32))
    .write_cols(s, s.x, s.y, s.vx, s.vy)
}

fn main() with(Console) {
  let s0: SoaVec[Body] = soa::with_capacity[Body](3usize);
  let s1 = s0.push(Body(1.0f32, 2.0f32, 10.0f32, -4.0f32));
  let s2 = s1.push(Body(3.0f32, 5.0f32, 2.0f32, 6.0f32));
  let p = integrate_pos(s2, 0.5f32);
  let q = step_all_4(p, 0.5f32);
  println("{q.x[0]} {q.y[0]} {q.vx[0]} {q.vy[0]} | {q.x[1]} {q.y[1]} {q.vx[1]} {q.vy[1]}");
}
"#;
  let ast = gobln::parse_source("write_cols.gob", src).expect("parse ok");
  let typed = gobln::check_program("write_cols.gob", src, &ast).expect("typeck ok");
  let ir = gobln::lower_program(&typed);
  let raw_ll = gobln::emit_llvm_ir(&ir, gobln::EmitMode::Executable);

  // Both helpers inline into `main`: expect exactly 2 `gob_soa_ensure_unique` and 2 fused kernel calls total (1 per `write_cols`).
  let f_main = extract_fused_fn(&raw_ll, "@__gob_fn_0_main(");
  assert_eq!(f_main.matches("call ptr @gob_soa_ensure_unique(").count(), 2, "{f_main}");
  assert_eq!(f_main.matches("___gob_soa_fused_").count(), 2, "{f_main}");
  let fused_sigs: Vec<&str> = raw_ll
    .lines()
    .filter(|l| l.starts_with("define internal fastcc void @") && l.contains("__gob_soa_fused_"))
    .collect();
  assert_eq!(fused_sigs.len(), 2, "expected exactly 2 fused kernels:\n{fused_sigs:#?}");
  assert_eq!(
    fused_sigs[0].matches("ptr noalias align 32").count(),
    2,
    "2 writable cols:\n{}",
    fused_sigs[0]
  );
  assert_eq!(
    fused_sigs[0].matches("ptr noalias readonly align 32").count(),
    2,
    "2 readonly cols:\n{}",
    fused_sigs[0]
  );
  assert_eq!(
    fused_sigs[1].matches("ptr noalias align 32").count(),
    4,
    "4 writable cols:\n{}",
    fused_sigs[1]
  );
  assert_eq!(
    fused_sigs[1].matches("readonly").count(),
    0,
    "all 4 cols read-modify-write:\n{}",
    fused_sigs[1]
  );
  for sig_name in ["__gob_soa_fused_61", "__gob_soa_fused_62"] {
    if raw_ll.contains(sig_name) {
      let body = extract_fused_fn(&raw_ll, sig_name);
      assert!(
        !body.contains("gob_alloc"),
        "tuple must be unpacked with zero heap alloc:\n{body}"
      );
    }
  }

  // Body 0: (1,2,10,-4) -> +(5,-2) = (6,0,10,-4) -> +(5,-2), (11,-5) = (11,-2,11,-5)
  // Body 1: (3,5,2,6)   -> +(1,3)  = (4,8,2,6)   -> +(1,3),  (3,5)  = (5,11,3,5)
  assert_eq!(
    run_native_write_cols("2_and_4", src),
    "11.0 -2.0 11.0 -5.0 | 5.0 11.0 3.0 5.0"
  );
}

#[test]
fn soa_write_cols_empty_and_cow_shared_header() {
  let src = r#"
type Pair = (a: i64, b: i64);

fn bump_both(s: SoaVec[Pair]) -> SoaVec[Pair] {
  s.a.zip(s.b).map(|a, b| (a + 10i64, b + 20i64)).write_cols(s, s.a, s.b)
}

fn main() with(Console) {
  let empty: SoaVec[Pair] = soa::new[Pair]();
  let empty_after = bump_both(empty);
  let s0: SoaVec[Pair] = soa::with_capacity[Pair](2usize);
  let orig = s0.push(Pair(1i64, 2i64)).push(Pair(3i64, 4i64));
  let updated = bump_both(orig);
  println("{empty_after.len()} | {orig.a[0]} {orig.b[0]} {orig.a[1]} {orig.b[1]} | {updated.a[0]} {updated.b[0]} {updated.a[1]} {updated.b[1]}");
}
"#;
  assert_eq!(run_native_write_cols("empty_cow", src), "0 | 1 2 3 4 | 11 22 13 24");
}

#[test]
fn soa_write_cols_rejects_invalid_destinations_and_types() {
  let cases = [
    (
      "duplicate_col",
      r#"
type P = (x: f32, y: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.zip(s.y).map(|x, y| (x, y)).write_cols(s, s.x, s.x);
}
"#,
    ),
    (
      "tuple_arity_mismatch",
      r#"
type P = (x: f32, y: f32, z: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.zip(s.y).map(|x, y| (x, y)).write_cols(s, s.x, s.y, s.z);
}
"#,
    ),
    (
      "tuple_type_mismatch",
      r#"
type P = (x: f32, y: i64);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.zip(s.y).map(|x, y| (x, x)).write_cols(s, s.x, s.y);
}
"#,
    ),
    (
      "filter_before_write_cols",
      r#"
type P = (x: f32, y: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.zip(s.y).filter(|x, _y| x > 0.0f32).map(|x, y| (x, y)).write_cols(s, s.x, s.y);
}
"#,
    ),
    (
      "different_dst_vec",
      r#"
type P = (x: f32, y: f32);
fn main() {
  let a: SoaVec[P] = soa::new[P]();
  let b: SoaVec[P] = soa::new[P]();
  let _r = a.x.zip(a.y).map(|x, y| (x, y)).write_cols(a, a.x, b.y);
}
"#,
    ),
    (
      "too_few_cols",
      r#"
type P = (x: f32, y: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.map(|x| x).write_cols(s, s.x);
}
"#,
    ),
    (
      "effectful_closure",
      r#"
type P = (x: f32, y: f32);
fn main() with(Console) {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.zip(s.y).map(|x, y| { println("{x}"); (x, y) }).write_cols(s, s.x, s.y);
}
"#,
    ),
  ];
  for (name, src) in cases {
    let ast = gobln::parse_source("neg_write_cols.gob", src).expect("parse ok");
    let errs = gobln::check_program("neg_write_cols.gob", src, &ast).expect_err(&format!("case `{name}` must fail typeck"));
    assert!(!errs.is_empty(), "case `{name}` must emit at least one diagnostic");
  }
}
