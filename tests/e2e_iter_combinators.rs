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
    let dir = std::env::temp_dir().join(format!("gobln_iter_{name}_{}_{seq}", std::process::id()));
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
    let ast = parse_source("iter_tel.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("iter_tel.gob", source, &ast)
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
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("register proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |_caller: Caller<'_, ()>,
             _fd: i32,
             _iovs: i32,
             _iovs_len: i32,
             _nwritten: i32|
             -> i32 { 0 },
        )
        .expect("register fd_write");

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate Wasm module");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start export");
    let get_alloc_count = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .expect("__gob_alloc_count export");
    let get_live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs export");

    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => err
            .downcast_ref::<ProcExit>()
            .map(|p| p.0)
            .unwrap_or_else(|| panic!("unexpected trap: {err}")),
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
            .args(["exec", "--no-cache", "--target", target])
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
            .args(["exec", "--no-cache", "--target", target])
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
fn e2e_short_circuit_consumers_find_map_position_nth_wasi_and_native() {
    let src = r#"
use std::testing::{assert, assert_eq};

effect Trace {
  fn visit(x: i64);
}

fn find_first_even_doubled(xs: Vec[i64]) -> Option[i64] with(Trace) {
  xs.find_map(|x| {
    Trace::visit(x);
    if x % 2 == 0 { Option::Some(x * 2) } else { Option::None }
  })
}

fn find_pos_with_trace(xs: Vec[i64], target: i64) -> Option[usize] with(Trace) {
  xs.position(|x| {
    Trace::visit(x);
    x == target
  })
}

fn main() with(Console) {
  // 1. find_map on bounded inputs: finds first Some, stops early without visiting remaining elements
  let mut_visits_log = handle {
    let found = find_first_even_doubled([1, 3, 4, 6, 8]);
    assert_eq(found, Option::Some(8));
    let none = find_first_even_doubled([1, 3, 5]);
    assert_eq(none, Option::None);
    "done"
  } {
    Trace::visit(x) -> {
      Console::println("v:{x}");
      resume(())
    }
  };
  assert_eq(mut_visits_log, "done");

  // 2. find_map on unbounded RangeFrom `0..`
  let first_sq_over_20 = (0..).find_map(|n| {
    if n * n > 20 { Option::Some(n * n) } else { Option::None }
  });
  assert_eq(first_sq_over_20, Option::Some(25));

  // 3. find_map returning heap-allocated String
  let found_str = ["a", "bb", "ccc", "dddd"].find_map(|s| {
    if len(s) == 3usize { Option::Some("hit:{s}") } else { Option::None }
  });
  assert_eq(found_str, Option::Some("hit:ccc"));

  // 4. position on bounded inputs and `0..` + effect propagation & early exit
  let _ = handle {
    let p1 = find_pos_with_trace([10, 20, 30, 40], 30);
    assert_eq(p1, Option::Some(2usize));
    let p2 = find_pos_with_trace([10, 20], 99);
    assert_eq(p2, Option::None);
  } {
    Trace::visit(x) -> {
      Console::println("p:{x}");
      resume(())
    }
  };
  let p_inf = (0..).position(|x| x == 7);
  assert_eq(p_inf, Option::Some(7usize));
  let p_filtered = (10..).filter(|x| x % 3 == 0).position(|x| x == 21);
  // 12 (0), 15 (1), 18 (2), 21 (3)
  assert_eq(p_filtered, Option::Some(3usize));

  // 5. nth on bounded inputs and `0..`
  let n0 = [100, 200, 300].nth(0usize);
  let n2 = [100, 200, 300].nth(2usize);
  let n3 = [100, 200, 300].nth(3usize);
  assert_eq(n0, Option::Some(100));
  assert_eq(n2, Option::Some(300));
  assert_eq(n3, Option::None);

  let n_inf = (0..).nth(10usize);
  assert_eq(n_inf, Option::Some(10));
  let n_pipe = (0..).filter(|x| x % 2 == 1).nth(4usize);
  // 1, 3, 5, 7, 9
  assert_eq(n_pipe, Option::Some(9));

  Console::println("short-circuit-ok");
}
"#;
    let expected = "v:1\nv:3\nv:4\nv:1\nv:3\nv:5\np:10\np:20\np:30\np:10\np:20\nshort-circuit-ok\n";
    run_both_targets("short_circuit", src, expected);

    // Verify O(1) / zero per-step heap allocations for `(0..).nth(n)` on Wasm telemetry:
    // `nth(5)` and `nth(1000)` perform the exact same allocation count (just 1 for the returned `Some`).
    let nth_small_src = r#"
use std::testing::assert;

fn main() {
  let x = (0..).nth(5usize).get_or(-1);
  assert(x == 5);
}
"#;
    let nth_large_src = r#"
use std::testing::assert;

fn main() {
  let x = (0..).nth(1000usize).get_or(-1);
  let p = (0..).position(|v| v == 700).get_or(0usize);
  assert(x == 1000 && p == 700usize);
}
"#;
    let stats_small = run_wasm_telemetry(nth_small_src);
    assert_eq!(stats_small.exit_code, 0);
    assert_eq!(stats_small.live_allocs, 0);
    assert_eq!(
        stats_small.alloc_count, 0,
        "(0..).nth(5) should perform 0 heap allocations with pre-RC SROA (got {})",
        stats_small.alloc_count
    );
    let stats_large = run_wasm_telemetry(nth_large_src);
    assert_eq!(stats_large.exit_code, 0);
    assert_eq!(stats_large.live_allocs, 0);
    assert_eq!(
        stats_large.alloc_count, 0,
        "(0..).nth(1000) + position(700) should perform 0 heap allocations with pre-RC SROA (got {})",
        stats_large.alloc_count
    );
}

#[test]
fn e2e_fused_transformers_flat_map_flatten_step_by_chain_zip_wasi_and_native() {
    let src = r#"
use std::testing::{assert, assert_eq};

effect Logger {
  fn log(n: i64);
}

fn expand_logged(n: i64) -> Vec[i64] with(Logger) {
  Logger::log(n);
  [n, n * 10]
}

fn main() with(Console) {
  // 1. flat_map with nested ranges ((0..4).flat_map(|n| 0..n)) -> [0, 0, 1, 0, 1, 2]
  let fm_ranges = (0..4).flat_map(|n| 0..n);
  assert_eq(fm_ranges, [0, 0, 1, 0, 1, 2]);
  let fm_sum = (0..4).flat_map(|n| 0..n).sum();
  assert_eq(fm_sum, 4);
  let fm_take = (1..=5).flat_map(|n| 0..n).take(5usize);
  // 0 | 0, 1 | 0, 1, 2 -> first 5: [0, 0, 1, 0, 1]
  assert_eq(fm_take, [0, 0, 1, 0, 1]);

  // 2. flat_map on unbounded RangeFrom with take & nth
  let fm_inf = (1..).flat_map(|n| 0..n).take(6usize);
  assert_eq(fm_inf, [0, 0, 1, 0, 1, 2]);
  let fm_inf_nth = (1..).flat_map(|n| 0..n).nth(5usize);
  assert_eq(fm_inf_nth, Option::Some(2));

  // 3. flat_map with Vec-returning closure & effect propagation
  let fm_eff = handle {
    [1, 2, 3].flat_map(|n| expand_logged(n)).take(4usize)
  } {
    Logger::log(n) -> {
      Console::println("fm:{n}");
      resume(())
    }
  };
  assert_eq(fm_eff, [1, 10, 2, 20]);

  // 4. flatten standalone and mid-pipeline
  let nested: Vec[Vec[i64]] = [[1, 2], [], [3, 4, 5]];
  let flat1 = nested.flatten();
  assert_eq(flat1, [1, 2, 3, 4, 5]);
  let flat_sum = nested.flatten().filter(|x| x % 2 == 1).sum();
  assert_eq(flat_sum, 9);
  let flat_take = nested.flatten().take(3usize);
  assert_eq(flat_take, [1, 2, 3]);

  // 5. step_by bounded, unbounded + take, and mid-pipeline
  let sb1 = (0..10).step_by(3usize);
  assert_eq(sb1, [0, 3, 6, 9]);
  let sb2 = (0..).step_by(4usize).take(3usize);
  assert_eq(sb2, [0, 4, 8]);
  let sb_sum = (1..=10).step_by(2usize).sum();
  // 1 + 3 + 5 + 7 + 9 = 25
  assert_eq(sb_sum, 25);

  // 6. chain standalone, fused sum, unbounded + take, and nested take
  let ch1 = chain([1, 2], [3, 4]);
  assert_eq(ch1, [1, 2, 3, 4]);
  let ch2 = chain(0..3, 10..12).sum();
  // 0+1+2 + 10+11 = 24
  assert_eq(ch2, 24);
  let ch3 = chain(0.., [99, 100]).take(4usize);
  assert_eq(ch3, [0, 1, 2, 3]);
  let ch4 = chain((0..5).take(2usize), [10, 20]);
  assert_eq(ch4, [0, 1, 10, 20]);

  // 7. zip: unequal lengths, RangeFrom paired with bounded on either side, and unbounded flat_map zipped with bounded
  let z1 = zip([1, 2, 3, 4], [10, 20]);
  assert_eq(len(z1), 2usize);
  assert_eq(z1[0].0, 1);
  assert_eq(z1[0].1, 10);
  assert_eq(z1[1].0, 2);
  assert_eq(z1[1].1, 20);

  let z_inf_l = zip(0.., ["a", "b", "c"]);
  assert_eq(len(z_inf_l), 3usize);
  assert_eq(z_inf_l[0].0, 0);
  assert_eq(z_inf_l[0].1, "a");
  assert_eq(z_inf_l[2].0, 2);
  assert_eq(z_inf_l[2].1, "c");

  let z_inf_r = zip(["x", "y"], 10..);
  assert_eq(len(z_inf_r), 2usize);
  assert_eq(z_inf_r[1].0, "y");
  assert_eq(z_inf_r[1].1, 11);

  let z_both_inf = zip(0.., 100..).take(3usize).map(|p| p.0 + p.1).sum();
  // (0+100) + (1+101) + (2+102) = 306
  assert_eq(z_both_inf, 306);

  let z_fm_inf = zip((0..).flat_map(|x| [x, x]), ["a", "b", "c", "d", "e"]);
  assert_eq(len(z_fm_inf), 5usize);
  assert_eq(z_fm_inf[0].0, 0);
  assert_eq(z_fm_inf[1].0, 0);
  assert_eq(z_fm_inf[2].0, 1);
  assert_eq(z_fm_inf[4].0, 2);
  assert_eq(z_fm_inf[4].1, "e");

  // 8. zip_with_index on bounded and unbounded RangeFrom
  let zwi = (10..).zip_with_index().take(3usize);
  assert_eq(len(zwi), 3usize);
  assert_eq(zwi[2].0, 12);
  assert_eq(zwi[2].1, 2usize);

  Console::println("transformers-ok");
}
"#;
    // Note: `expand_logged(1)` yields 1, 10 (2 elems), `expand_logged(2)` yields 2, 20 (4 elems),
    // then `take(4)` stops on the 5th element after `expand_logged(3)` is entered OR before?
    // Wait: `take(4)` checks `cur < 4` when an element arrives; on 5th element (first elem of `expand_logged(3)`),
    // `expand_logged(3)` IS called to produce the 5th element, then `take(4)` stops!
    let expected = "fm:1\nfm:2\nfm:3\ntransformers-ok\n";
    run_both_targets("transformers", src, expected);

    // Verify nested `flat_map(|n| 0..n).sum()` performs ZERO heap allocations (fused inner range loop!).
    let fused_flat_map_src = r#"
use std::testing::assert;

fn main() {
  let s1 = (0..10).flat_map(|n| 0..n).sum();
  // chain(0..5, 10..15) = [0,1,2,3,4,10,11,12,13,14] -> step_by(2) = [0,2,4,11,13] -> sum = 30
  let s2 = chain(0..5, 10..15).step_by(2usize).sum();
  let s3 = (0..).step_by(3usize).take(5usize).sum();
  assert(s1 == 120 && s2 == 30 && s3 == 30);
}
"#;
    let stats = run_wasm_telemetry(fused_flat_map_src);
    assert_eq!(stats.exit_code, 0);
    assert_eq!(stats.live_allocs, 0);
    assert_eq!(
        stats.alloc_count, 0,
        "fused flat_map(range), chain(range), and step_by pipelines must perform 0 heap allocations, got {}",
        stats.alloc_count
    );
}

#[test]
fn e2e_chunks_and_windows_vec_slice_cow_and_stack_view_wasi_and_native() {
    let src = r#"
use std::collections::vec::Vec;
use std::testing::{assert, assert_eq};

fn main() with(Console) {
  // 1. chunks([1, 2, 3, 4, 5], 2) -> [[1, 2], [3, 4], [5]]
  let xs: Vec[i64] = [1, 2, 3, 4, 5];
  let cs = xs.chunks(2usize);
  assert_eq(len(cs), 3usize);
  assert_eq(len(cs[0]), 2usize);
  assert_eq(cs[0][0], 1);
  assert_eq(cs[0][1], 2);
  assert_eq(len(cs[1]), 2usize);
  assert_eq(cs[1][0], 3);
  assert_eq(cs[1][1], 4);
  assert_eq(len(cs[2]), 1usize);
  assert_eq(cs[2][0], 5);

  // 2. Exact multiple length and empty input
  let exact = [10, 20, 30, 40].chunks(2usize);
  assert_eq(len(exact), 2usize);
  assert_eq(len(exact[1]), 2usize);
  let empty: Vec[i64] = [];
  let empty_chunks = empty.chunks(3usize);
  assert_eq(len(empty_chunks), 0usize);
  let empty_wins = empty.windows(3usize);
  assert_eq(len(empty_wins), 0usize);
  let short_wins = [1, 2].windows(3usize);
  assert_eq(len(short_wins), 0usize);

  // 3. Slice[T] inputs to both `windows` and `chunks` (type-directed static dispatch)
  let sl: Slice[i64] = vec::slice(xs, 1usize, 5usize); // [2, 3, 4, 5]
  let sl_chunk_sums = sl.chunks(3usize).map(|c| c.sum());
  assert_eq(sl_chunk_sums, [9, 5]);
  let sl_win_sums = sl.windows(2usize).map(|w| w[0] + w[1]);
  assert_eq(sl_win_sums, [5, 7, 9]);

  // 4. `chunks.flatten()` round-trips elements
  let flat = xs.chunks(2usize).flatten();
  assert_eq(flat, [1, 2, 3, 4, 5]);

  // 5. `chunks.rev()` reverses chunk order
  let rev_lens = xs.chunks(2usize).rev().map(|c| len(c));
  assert_eq(rev_lens, [1usize, 2usize, 2usize]);

  // 6. CoW safety when mutating original Vec while `chunks` slices are live
  let xs_pushed = vec::push(xs, 99);
  assert_eq(len(xs_pushed), 6usize);
  assert_eq(xs_pushed[5], 99);
  // Live slices in `cs` still see the immutable pre-mutation elements.
  assert_eq(len(cs[2]), 1usize);
  assert_eq(cs[2][0], 5);
  assert_eq(cs[0][0], 1);

  Console::println("chunks-ok");
}
"#;
    run_both_targets("chunks_windows", src, "chunks-ok\n");

    // Verify stack-view elision for non-escaping fused `chunks` consumer (0 Slice header heap allocs!).
    let stack_view_src = r#"
use std::testing::assert;

fn main() {
  let xs: Vec[i64] = [1, 2, 3, 4, 5, 6, 7];
  // 1 allocation for `xs` Vec; 0 allocations for the 3 stack-reused chunk Slice views!
  let total = xs.chunks(3usize).map(|c| c.sum()).sum();
  let n_chunks = xs.chunks(2usize).count();
  assert(total == 28 && n_chunks == 4usize);
}
"#;
    let stats = run_wasm_telemetry(stack_view_src);
    assert_eq!(stats.exit_code, 0);
    assert_eq!(stats.live_allocs, 0);
    // Only the single Vec allocation (`xs`), zero Slice header allocations for `chunks`!
    assert!(
        stats.alloc_count <= 2,
        "non-escaping chunks pipeline should reuse stack SliceView (expected <= 2 allocs, got {})",
        stats.alloc_count
    );
}

#[test]
fn e2e_native_zero_leak_rc_across_all_new_combinators() {
    let src = r#"
use std::collections::vec::Vec;
use std::testing::assert;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn make_pair_vec(n: i64) -> Vec[i64] {
  let v0: Vec[i64] = [];
  let v1 = vec::push(v0, n);
  vec::push(v1, n * 10)
}

fn work() -> i64 {
  let words: Vec[String] = ["alpha", "beta", "gamma", "delta", "epsilon"];
  let nums: Vec[i64] = [1, 2, 3, 4, 5];

  // 1. find_map with early exit on dynamic String Option
  let fm = words.find_map(|w| if len(w) == 5usize { Option::Some("ok:{w}") } else { Option::None });
  let fm_len = match fm {
    Option::Some(s) -> len(s),
    Option::None -> 0usize,
  };

  // 2. position & nth on String Vec
  let pos = words.position(|w| w == "delta").get_or(0usize);
  let third = words.nth(2usize).get_or("");
  let third_len = len(third);

  // 3. flat_map returning heap-allocated Vecs with early take (drops remaining inner Vecs cleanly)
  let fm_sum = nums.flat_map(|n| make_pair_vec(n)).take(5usize).sum();

  // 4. flatten on chunks (fused nested slices)
  let flat_sum = nums.chunks(2usize).flatten().sum();

  // 5. step_by + chain + zip (unequal lengths in both directions + RangeFrom + unbounded flat_map!)
  let stepped = words.step_by(2usize);
  let chained = chain(stepped, ["zeta", "eta"]);
  let za = zip(chained, ["1", "2"]).map(|p| len(p.0) + len(p.1)).sum();
  let zb = zip(["x", "y"], words).map(|p| len(p.0) + len(p.1)).sum();
  let zinf = zip(0.., words).map(|p| (p.0 as usize) + len(p.1)).sum();
  let zfm = zip((1..).flat_map(|n| make_pair_vec(n)), ["a", "b", "c"]).map(|p| p.0 + (len(p.1) as i64)).sum();

  // 6. zip_with_index + windows + chunks (both non-escaping stack view and escaping Slice + CoW!)
  let zwi_sum = (10..).zip_with_index().take(3usize).map(|p| p.0 + (p.1 as i64)).sum();
  let win_sum = nums.windows(2usize).map(|w| w[0] + w[1]).sum();
  let chunk_sum = nums.chunks(2usize).map(|c| c.sum()).sum();
  let c0 = nums.chunks(2usize).nth(0usize);
  let nums2 = vec::push(nums, 99);
  let c0_val = match c0 {
    Option::Some(s) -> s[0],
    Option::None -> 0,
  };

  ((fm_len + pos + third_len + za + zb + zinf) as i64) + fm_sum + flat_sum + zfm + zwi_sum + win_sum + chunk_sum + c0_val + nums2[5]
}

fn main() with(Ffi, Console) {
  let before = gob_get_live_allocs();
  let res = work();
  let after = gob_get_live_allocs();
  assert(after == before);
  Console::println("leak-free:{res}");
}
"#;
    let bin = gob_binary();
    let dir = fresh_temp_dir("native_zero_leak");
    let file = dir.join("native_zero_leak.gob");
    fs::write(&file, src).expect("write source");

    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .expect("run gob native");
    assert!(
        out.status.success(),
        "native zero-leak test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // fm_len=8 + pos=3 + third_len=5 + za=(5+1)+(5+1)=12 + zb=(1+5)+(1+4)=11 + zinf=(0+5)+(1+4)+(2+5)+(3+5)+(4+7)=36 => 75
    // fm_sum=1+10+2+20+3=36, flat_sum=15, zfm=(1+1)+(10+1)+(2+1)=16, zwi_sum=10+12+14=36, win_sum=3+5+7+9=24, chunk_sum=15, c0_val=1, nums2[5]=99
    // 75 + 36 + 15 + 16 + 36 + 24 + 15 + 1 + 99 = 317
    assert_eq!(String::from_utf8_lossy(&out.stdout), "leak-free:317\n");
}

#[test]
fn e2e_zero_step_and_zero_size_traps_on_both_targets() {
    assert_traps_on_both_targets(
        "step_by_zero",
        r#"
fn main() {
  let _ = (0..5).step_by(0usize);
}
"#,
    );

    assert_traps_on_both_targets(
        "step_by_zero_empty",
        r#"
fn main() {
  let empty: Vec[i64] = [];
  let _ = empty.step_by(0usize);
}
"#,
    );

    assert_traps_on_both_targets(
        "step_by_zero_empty_range",
        r#"
fn main() {
  let _ = (5..5).step_by(0usize);
}
"#,
    );

    assert_traps_on_both_targets(
        "step_by_chained_zero",
        r#"
fn main() {
  let _ = (0..10).step_by(2usize).step_by(0usize);
}
"#,
    );

    assert_traps_on_both_targets(
        "chunks_zero",
        r#"
fn main() {
  let xs: Vec[i64] = [1, 2, 3];
  let _ = xs.chunks(0usize);
}
"#,
    );

    assert_traps_on_both_targets(
        "chunks_zero_empty",
        r#"
fn main() {
  let empty: Vec[i64] = [];
  let _ = empty.chunks(0usize);
}
"#,
    );
}

#[test]
fn ir_step_by_true_stride_for_ranges_and_countdown_fallback() {
    use gobln_ir::{IrBinOp, IrInst, IrType};

    let lower_dump = |name: &str, src: &str| {
        let ast = parse_source(name, src).expect("parse ok");
        let typed = check_program(name, src, &ast).expect("typecheck ok");
        lower_program(&typed)
    };

    fn find_fn<'a>(ir: &'a gobln_ir::IrModule, name: &str) -> &'a gobln_ir::IrFunction {
        ir.functions
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("missing function {name}"))
    }
    let fn_has_usize_sub = |f: &gobln_ir::IrFunction| {
        f.blocks.iter().any(|bb| {
            bb.insts.iter().any(|inst| {
                matches!(
                    inst,
                    IrInst::BinOp {
                        op: IrBinOp::Sub,
                        operand_ty: IrType::Usize,
                        ..
                    }
                )
            })
        })
    };
    let fn_has_unsigned_step_cmp = |f: &gobln_ir::IrFunction, expected_op: IrBinOp| {
        f.blocks.iter().any(|bb| {
            bb.insts.iter().any(|inst| {
                matches!(
                    inst,
                    IrInst::BinOp {
                        op,
                        operand_ty: IrType::Usize,
                        ..
                    } if *op == expected_op
                )
            })
        })
    };
    let fn_has_usize_eq_zero_check = |f: &gobln_ir::IrFunction| {
        f.blocks.iter().any(|bb| {
            bb.insts.iter().any(|inst| {
                matches!(
                    inst,
                    IrInst::BinOp {
                        op: IrBinOp::Eq,
                        operand_ty: IrType::Usize,
                        ..
                    }
                )
            })
        })
    };

    // Eligible literal exclusive range: true stride (`Ule` check, no countdown `Sub Usize`).
    let excl = lower_dump(
        "sb_excl.gob",
        "fn run(p: usize) -> i64 { (0..100).step_by(p).sum() }",
    );
    let excl_f = find_fn(&excl, "run");
    assert!(fn_has_usize_eq_zero_check(excl_f), "must check step == 0 in Usize");
    assert!(
        fn_has_unsigned_step_cmp(excl_f, IrBinOp::Ule),
        "exclusive range step_by must use unsigned Ule displacement check"
    );
    assert!(
        !fn_has_usize_sub(excl_f),
        "eligible exclusive range step_by must not emit countdown Sub Usize"
    );

    // Eligible literal inclusive range: true stride (`Ult` check, no countdown `Sub Usize`).
    let incl = lower_dump(
        "sb_incl.gob",
        "fn run(p: usize) -> i64 { (0..=100).step_by(p).sum() }",
    );
    let incl_f = find_fn(&incl, "run");
    assert!(
        fn_has_unsigned_step_cmp(incl_f, IrBinOp::Ult),
        "inclusive range step_by must use unsigned Ult displacement check"
    );
    assert!(
        !fn_has_usize_sub(incl_f),
        "eligible inclusive range step_by must not emit countdown Sub Usize"
    );

    // Eligible dynamic `sieve.gob` inner loop: true stride (`Ult` check, no countdown `Sub Usize`).
    let sieve_src = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("bench")
            .join("gob")
            .join("sieve.gob"),
    )
    .expect("read sieve.gob");
    let sieve_ir = lower_dump("sieve.gob", &sieve_src);
    let sieve_f = find_fn(&sieve_ir, "main");
    assert!(
        fn_has_unsigned_step_cmp(sieve_f, IrBinOp::Ult),
        "sieve.gob step_by must lower to unsigned Ult displacement check"
    );
    assert!(
        !fn_has_usize_sub(sieve_f),
        "sieve.gob step_by must not emit countdown Sub Usize"
    );

    // Negative soundness test: `filter` before `step_by` MUST keep countdown (`Sub Usize`).
    let filtered = lower_dump(
        "sb_filtered.gob",
        "fn run(p: usize) -> i64 { (0..100).filter(|x| x % 2 == 0).step_by(p).sum() }",
    );
    let filtered_f = find_fn(&filtered, "run");
    assert!(
        fn_has_usize_sub(filtered_f),
        "filtered.step_by must retain countdown Sub Usize"
    );
}

#[test]
fn e2e_step_by_true_stride_boundaries_dyn_range_and_adapters_wasi_and_native() {
    let src = r#"
use std::collections::vec::Vec;
use std::testing::assert_eq;

fn make_range(start: i64, end: i64, inclusive: bool) -> Range[i64] {
  if inclusive { start..=end } else { start..end }
}

fn dyn_step(start: i64, end: i64, inclusive: bool, step: usize) -> Vec[i64] {
  let r = make_range(start, end, inclusive);
  r.step_by(step)
}

fn step_excl_dyn(start: i64, end: i64, p: usize) -> Vec[i64] {
  (start..end).step_by(p)
}

fn step_incl_dyn(start: i64, end: i64, p: usize) -> Vec[i64] {
  (start..=end).step_by(p)
}

fn trace_val(tag: String, v: i64) -> i64 with(Console) {
  Console::println("{tag}:{v}");
  v
}

fn trace_step(tag: String, v: usize) -> usize with(Console) {
  Console::println("{tag}:{v}");
  v
}

fn main() with(Console) {
  // 1. Exclusive / inclusive with const and dynamic steps
  assert_eq((0..9).step_by(3usize), [0, 3, 6]);
  assert_eq((0..10).step_by(3usize), [0, 3, 6, 9]);
  assert_eq((0..=9).step_by(3usize), [0, 3, 6, 9]);
  assert_eq((0..=10).step_by(3usize), [0, 3, 6, 9]);
  assert_eq(step_excl_dyn(0, 5, 1usize), [0, 1, 2, 3, 4]);
  assert_eq(step_incl_dyn(0, 5, 1usize), [0, 1, 2, 3, 4, 5]);
  assert_eq(step_excl_dyn(0, 5, 10usize), [0]);
  assert_eq(step_incl_dyn(0, 5, 10usize), [0]);

  // Empty & single-element ranges
  let empty_i64: Vec[i64] = [];
  assert_eq(step_excl_dyn(5, 5, 1usize), empty_i64);
  assert_eq(step_excl_dyn(5, 3, 2usize), empty_i64);
  assert_eq(step_incl_dyn(5, 3, 2usize), empty_i64);
  assert_eq(step_incl_dyn(5, 5, 1usize), [5]);
  assert_eq(step_incl_dyn(5, 5, 10usize), [5]);

  // 2. Dynamic Range (`dyn_range_inc`) both exclusive & inclusive
  assert_eq(dyn_step(0, 10, false, 3usize), [0, 3, 6, 9]);
  assert_eq(dyn_step(0, 9, true, 3usize), [0, 3, 6, 9]);
  assert_eq(dyn_step(5, 5, false, 1usize), empty_i64);
  assert_eq(dyn_step(5, 5, true, 1usize), [5]);
  assert_eq(dyn_step(5, 5, true, 10usize), [5]);
  assert_eq(dyn_step(2, 10, false, 100usize), [2]);
  assert_eq(dyn_step(2, 10, true, 100usize), [2]);
  assert_eq(dyn_step(10, 2, true, 1usize), empty_i64);

  // 3. Adapter chains
  assert_eq((0..10).step_by(3usize).map(|x| x * 10), [0, 30, 60, 90]);
  assert_eq((0..10).step_by(2usize).filter(|x| x % 4 == 0), [0, 4, 8]);
  let zwi = (10..20).step_by(4usize).zip_with_index();
  assert_eq(len(zwi), 3usize);
  assert_eq(zwi[0].0, 10);
  assert_eq(zwi[2].0, 18);
  assert_eq(zwi[2].1, 2usize);
  assert_eq((0..100).step_by(5usize).take(3usize), [0, 5, 10]);
  let fb = (0..100).step_by(4usize).foldb(0, |acc, x| if x >= 12 { Stop(acc) } else { Continue(acc + x) });
  assert_eq(fb, 12); // 0 + 4 + 8
  assert_eq((0..10).drop(2usize).step_by(3usize), [2, 5, 8]);
  assert_eq((0..20).step_by(2usize).step_by(3usize), [0, 6, 12, 18]);
  assert_eq((0..10).rev().step_by(4usize), [9, 5, 1]);
  assert_eq((0..10).step_by(4usize).rev(), [8, 4, 0]);
  let zp = zip((0..10).step_by(2usize), [100, 200, 300]).map(|p| p.0 + p.1);
  assert_eq(zp, [100, 202, 304]);

  // 4. Evaluation order & single evaluation (step, then start, then end)
  let ev = (trace_val("start", 1)..=trace_val("end", 7)).step_by(trace_step("step", 3usize));
  assert_eq(ev, [1, 4, 7]);

  // 5. Sub-64-bit signed (i32) & unsigned (u8, u16, u32) boundaries
  let i32_min = (0i32 - 2147483647i32) - 1i32;
  let i32_max = 2147483647i32;
  assert_eq((i32_min..=i32_max).step_by(4294967295usize), [i32_min, i32_max]);
  assert_eq((i32_min..i32_max).step_by(4294967295usize), [i32_min]);
  assert_eq((-10i32..=10i32).step_by(7usize), [-10i32, -3i32, 4i32]);
  assert_eq((250u8..=255u8).step_by(10usize), [250u8]);
  assert_eq((0u8..255u8).step_by(200usize), [0u8, 200u8]);
  assert_eq((65530u16..=65535u16).step_by(4usize), [65530u16, 65534u16]);
  assert_eq((4294967290u32..=4294967295u32).step_by(4usize), [4294967290u32, 4294967294u32]);

  // 6. 64-bit boundaries: step >= 2^63, usize::MAX, i64::MIN..=i64::MAX
  let big_step = (1usize << 63) + 1usize;
  assert_eq((0usize..=10usize).step_by(big_step), [0usize]);
  assert_eq((0..10).filter(|x| x >= 0).step_by(big_step), [0]);
  let usize_max = 18446744073709551615usize;
  assert_eq(((usize_max - 5usize)..=usize_max).step_by(4usize), [usize_max - 5usize, usize_max - 1usize]);
  let i64_min = (0i64 - 9223372036854775807i64) - 1i64;
  let i64_max = 9223372036854775807i64;
  assert_eq((i64_min..=i64_max).step_by(usize_max), [i64_min, i64_max]);
  assert_eq((i64_min..i64_max).step_by(usize_max), [i64_min]);

  Console::println("step-by-ok");
}
"#;
    run_both_targets("step_by_true_stride", src, "step:3\nstart:1\nend:7\nstep-by-ok\n");

    // Verify fused true-stride range step_by pipelines perform 0 heap allocations.
    let telem_src = r#"
use std::testing::assert;

fn run_dyn(n: usize, p: usize) -> usize {
  (0..=n).step_by(p).fold(0usize, |acc, x| acc + x)
}

fn main() {
  let s1 = (0..100).step_by(3usize).sum();
  let s2 = run_dyn(100usize, 4usize);
  let s3 = (0..).step_by(5usize).take(4usize).sum();
  assert(s1 == 1683 && s2 == 1300usize && s3 == 30);
}
"#;
    let stats = run_wasm_telemetry(telem_src);
    assert_eq!(stats.exit_code, 0);
    assert_eq!(stats.live_allocs, 0);
    assert_eq!(
        stats.alloc_count, 0,
        "fused true-stride step_by pipelines must perform 0 heap allocations, got {}",
        stats.alloc_count
    );
}

#[test]
fn typeck_rejects_unbounded_materializations_and_invalid_chunks_sources() {
    let bad_cases = [
        // Unbounded RangeFrom materialized without bounding
        (
            "step_by_unbounded_let",
            "fn f() { let _ = (0..).step_by(3usize); }",
        ),
        (
            "step_by_unbounded_collect",
            "fn f() { let _ = (0..).step_by(3usize).collect(); }",
        ),
        (
            "flat_map_unbounded_let",
            "fn f() { let _ = (0..).flat_map(|n| 0..n); }",
        ),
        (
            "flat_map_unbounded_collect",
            "fn f() { let _ = (0..).flat_map(|n| 0..n).collect(); }",
        ),
        (
            "flat_map_inner_unbounded",
            "fn f() { let _ = (0..3).flat_map(|n| n..); }",
        ),
        (
            "chain_lhs_unbounded",
            "fn f() { let _ = chain(0.., [1, 2]); }",
        ),
        (
            "chain_rhs_unbounded",
            "fn f() { let _ = chain([1, 2], 0..); }",
        ),
        (
            "zip_both_unbounded_let",
            "fn f() { let _ = zip(0.., 1..); }",
        ),
        (
            "zip_both_unbounded_collect",
            "fn f() { let _ = zip(0.., 1..).collect(); }",
        ),
        // chunks requires Vec[T] or Slice[T] (rejects lazy Range)
        ("chunks_range", "fn f() { let _ = (0..5).chunks(2usize); }"),
    ];

    for (name, src) in bad_cases {
        let ast = parse_source(&format!("{name}.gob"), src).expect("parse ok");
        let errs = check_program(&format!("{name}.gob"), src, &ast)
            .expect_err(&format!("{name} must fail typechecking"));
        assert!(
            errs.iter()
                .any(|d| d.error_code == "E0208_INVALID_OPERATION"),
            "[{name}] expected E0208_INVALID_OPERATION, got {errs:?}"
        );
    }
}
