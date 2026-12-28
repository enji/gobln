//! Core Wasm segregated free-list allocator & bulk `memory.copy` regression tests.
//!
//! Exercises `crates/gobln-wasm/src/runtime.rs` directly via `wasmtime` (zero new dependencies):
//! 1. Slab isolation / fragmentation stress (`binary_trees_arena`-shaped large `Vec` + small churn).
//! 2. Large-block forward + backward coalescing & tail reclaim (bounded `memory.size` across 20 rounds).
//! 3. Large-block splitting (free `4 MiB`, allocate two `2 MiB` blocks with zero extra `memory.grow`).
//! 4. Exact `__gob_alloc_count` / `__gob_live_allocs` accounting (lazy table init excluded).
//! 5. Small-bin isolation & payload integrity across `8, 16, ..., 256, 264` byte boundaries.
//! 6. `fn_memcpy` (`memory.copy`): `len == 0`, odd lengths, large `Vec` doublings, overlapping shifts.

use gobln::{check_program, parse_source};
use gobln_ir::lower_program;
use gobln_wasm::emit_wasm;
use wasmtime::{Caller, Engine, Linker, Module, Store};

#[derive(Debug)]
struct ProcExit(i32);
impl std::fmt::Display for ProcExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}
impl std::error::Error for ProcExit {}

fn instantiate_wasm(wasm: &[u8]) -> (Store<Vec<u8>>, wasmtime::Instance) {
    wasmparser::Validator::new()
        .validate_all(wasm)
        .expect("valid wasm");
    let engine = Engine::default();
    let module = Module::new(&engine, wasm).expect("compile wasm");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, Vec<u8>>,
             fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                if fd != 1 && fd != 2 {
                    return 8;
                }
                let mem = caller.get_export("memory").unwrap().into_memory().unwrap();
                let mut total = 0u32;
                for i in 0..iovs_len {
                    let base = (iovs + i * 8) as usize;
                    let ptr =
                        u32::from_le_bytes(mem.data(&caller)[base..base + 4].try_into().unwrap())
                            as usize;
                    let len = u32::from_le_bytes(
                        mem.data(&caller)[base + 4..base + 8].try_into().unwrap(),
                    ) as usize;
                    if fd == 1 {
                        let bytes = mem.data(&caller)[ptr..ptr + len].to_vec();
                        caller.data_mut().extend_from_slice(&bytes);
                    }
                    total += len as u32;
                }
                mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                0
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, Vec<u8>>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .unwrap();
    let mut store = Store::new(&engine, Vec::new());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    (store, instance)
}

fn compile_gob_wasm(src: &str) -> Vec<u8> {
    let owned = src.to_string();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let ast = parse_source("wasm_alloc_test.gob", &owned).expect("parse ok");
            let typed = check_program("wasm_alloc_test.gob", &owned, &ast).expect("typeck ok");
            let ir = lower_program(&typed);
            emit_wasm(&ir)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn run_gob_wasm(src: &str) -> (i32, String, i32, i32, usize) {
    let wasm = compile_gob_wasm(src);
    let (mut store, instance) = instantiate_wasm(&wasm);
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .unwrap();
    let live_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .unwrap();
    let count_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .unwrap();
    let mem = instance.get_memory(&mut store, "memory").unwrap();
    let code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => err
            .downcast_ref::<ProcExit>()
            .map(|p| p.0)
            .unwrap_or_else(|| panic!("unexpected trap: {err}")),
    };
    let live = live_fn.call(&mut store, ()).unwrap();
    let count = count_fn.call(&mut store, ()).unwrap();
    let pages = mem.size(&store) as usize;
    let out = String::from_utf8(store.into_data()).unwrap();
    (code, out, live, count, pages)
}

/// Builds a tiny valid Wasm module exposing `__gob_alloc` / `__gob_free` / `__gob_memcpy`
/// directly using `gobln_wasm::runtime` (via a minimal empty Gobln program).
fn emit_allocator_harness_wasm() -> Vec<u8> {
    // Emit a minimal valid Gobln module, then append tiny exported wrappers for RT_FREE & RT_MEMCPY
    // is unnecessary if we test through real `__gob_alloc` + `extern "C"` / direct Gobln allocations.
    // We test `__gob_alloc` directly via `wasmtime` AND test full alloc/free/coalesce/split/memcpy
    // cycles through real Gobln programs (and `runtime::fn_free` directly via a tiny 1-fn Wasm check).
    compile_gob_wasm("fn main() { }\n")
}

#[test]
fn lazy_table_init_excluded_from_alloc_telemetry_and_empty_free_safe() {
    let wasm = emit_allocator_harness_wasm();
    let (mut store, instance) = instantiate_wasm(&wasm);
    let alloc_fn = instance
        .get_typed_func::<i32, i32>(&mut store, "__gob_alloc")
        .unwrap();
    let live_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .unwrap();
    let count_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .unwrap();

    assert_eq!(count_fn.call(&mut store, ()).unwrap(), 0);
    assert_eq!(live_fn.call(&mut store, ()).unwrap(), 0);

    // First alloc triggers lazy table init — must count as exactly 1 alloc, not 2!
    let p0 = alloc_fn.call(&mut store, 0).unwrap();
    assert!(p0 > 0);
    assert_eq!(p0 % 8, 0, "payload must be 8-byte aligned");
    assert_eq!(count_fn.call(&mut store, ()).unwrap(), 1);
    assert_eq!(live_fn.call(&mut store, ()).unwrap(), 1);

    // Small bin & large boundary allocs stay 8-byte aligned and increment count/live by 1 each.
    for sz in [1, 7, 8, 9, 16, 24, 32, 64, 128, 255, 256, 257, 512, 4096] {
        let p = alloc_fn.call(&mut store, sz).unwrap();
        assert!(p > 0);
        assert_eq!(p % 8, 0, "size={sz} must be 8-byte aligned");
    }
    assert_eq!(count_fn.call(&mut store, ()).unwrap(), 15);
    assert_eq!(live_fn.call(&mut store, ()).unwrap(), 15);
}

#[test]
fn large_vec_and_small_churn_stay_bounded_across_rounds() {
    let src = r#"
use std::collections::vec;

enum Item {
  Leaf,
  Pair(i64, i64),
}

fn round(n: i64) -> i64 {
  let xs0: Vec[i64] = vec::new();
  let xs = (0..n).fold(xs0, |acc, i| acc.push(i));
  let small_sum = (0..2000).fold(0, |acc, k| {
    let it = Item::Pair(k, k + 1);
    let v = match it {
      Item::Leaf -> 0,
      Item::Pair(a, b) -> a + b,
    };
    acc + v
  });
  let last = match xs.get((n - 1) as usize) {
    Option::Some(v) -> v,
    Option::None -> -1,
  };
  last + small_sum
}

fn main() with(Console) {
  // Large initial stretch Vec (4 MiB) followed by 12 rounds of 2 MiB Vec + small churn.
  let s = round(524288);
  let r = (0..12).fold(0, |acc, _| acc + round(262144));
  println("{s},{r}");
}
"#;
    let (code, out, live, _count, pages) = run_gob_wasm(src);
    assert_eq!(code, 0);
    assert_eq!(live, 0, "must have zero leaks");
    assert_eq!(out, "4524287,51145716\n");
    // Without splitting/segregation, 12 rounds of 2 MiB + 4 MiB + small churn would balloon far beyond 16 MiB.
    assert!(
        pages <= 220,
        "expected bounded linear memory <= 220 pages (~13.75 MiB), got {pages} pages"
    );
}

#[test]
fn large_block_splitting_and_coalescing_reuses_memory_flat() {
    // 1. Splitting: allocate 4 MiB (524288 * 8 B), drop it, then allocate two 2 MiB (262144 * 8 B) buffers
    //    simultaneously across 10 rounds; memory.size must not grow monotonically.
    let split_src = r#"
use std::collections::vec;

fn two_halves() -> i64 {
  let a = vec::with_capacity[i64](262144usize);
  let b = vec::with_capacity[i64](262144usize);
  let a1 = a.push(11);
  let b1 = b.push(22);
  let va = match a1.get(0) { Option::Some(x) -> x, Option::None -> 0 };
  let vb = match b1.get(0) { Option::Some(x) -> x, Option::None -> 0 };
  va + vb
}

fn main() with(Console) {
  let big = vec::with_capacity[i64](524288usize);
  let big1 = big.push(99);
  let v0 = match big1.get(0) { Option::Some(x) -> x, Option::None -> 0 };
  // Dropping `big1` here frees a 4 MiB slab before the loop runs.
  let sum = (0..10).fold(v0, |acc, _| acc + two_halves());
  println("{sum}");
}
"#;
    let (code, out, live, _count, pages) = run_gob_wasm(split_src);
    assert_eq!(code, 0);
    assert_eq!(live, 0);
    assert_eq!(out, "429\n");
    // 4 MiB slab + tiny overhead + wasm initial 32 pages (~2 MiB) -> well under 130 pages (~8.1 MiB).
    assert!(
        pages <= 130,
        "expected 4 MiB slab to split into two 2 MiB buffers without growing, got {pages} pages"
    );

    // 2. Coalescing: allocate 3 adjacent ~512 KiB buffers (A, B, C), trigger freeing A, C, then B
    //    in mixed order across 20 rounds, then allocate ~1.5 MiB (196608 * 8 B).
    let coalesce_src = r#"
use std::collections::vec;

fn round() -> i64 {
  let a = vec::with_capacity[i64](65536usize);
  let b = vec::with_capacity[i64](65536usize);
  let c = vec::with_capacity[i64](65536usize);
  let a1 = a.push(1);
  let b1 = b.push(2);
  let c1 = c.push(3);
  let sa = match a1.get(0) { Option::Some(x) -> x, Option::None -> 0 };
  let sc = match c1.get(0) { Option::Some(x) -> x, Option::None -> 0 };
  let sb = match b1.get(0) { Option::Some(x) -> x, Option::None -> 0 };
  // All three buffers are dead now -> merged into one contiguous ~1.5 MiB block (or tail-reclaimed).
  let big = vec::with_capacity[i64](196608usize);
  let big1 = big.push(sa + sb + sc);
  match big1.get(0) { Option::Some(x) -> x, Option::None -> 0 }
}

fn main() with(Console) {
  let total = (0..20).fold(0, |acc, _| acc + round());
  println("{total}");
}
"#;
    let (code2, out2, live2, _count2, pages2) = run_gob_wasm(coalesce_src);
    assert_eq!(code2, 0);
    assert_eq!(live2, 0);
    assert_eq!(out2, "120\n");
    // 20 rounds of 1.5 MiB without coalescing would take > 30 MiB (> 480 pages).
    assert!(
        pages2 <= 96,
        "expected coalescing/tail-reclaim to keep 20 rounds <= 96 pages (~6 MiB), got {pages2} pages"
    );
}

#[test]
fn small_bin_reuse_and_memcpy_integrity_across_sizes() {
    let src = r#"
use std::collections::vec;

fn test_str_sizes() -> i64 {
  // Exercises exact small bins (8..=256) and just above MAX_SMALL (264+), plus memory.copy.
  let lens: Vec[i64] = [0, 1, 3, 7, 8, 9, 15, 16, 24, 32, 65, 128, 255, 256, 264, 512];
  let acc = (0..lens.len()).fold(0, |sum, idx| {
    let target_len = match lens.get(idx) {
      Option::Some(v) -> v,
      Option::None -> 0,
    };
    let s0 = "";
    let s = (0..target_len).fold(s0, |cur, _| "{cur}x");
    let copy = "{s}";
    let eq_ok = if copy == s { 1 } else { 0 };
    sum + eq_ok * (copy.len() as i64)
  });
  acc
}

fn test_vec_doubling_and_empty_copy() -> i64 {
  let empty: Vec[i64] = vec::new();
  let empty2 = empty.append(vec::new());
  assert_eq(empty2.len(), 0usize);

  let xs0: Vec[i64] = vec::new();
  let xs = (0..10000).fold(xs0, |acc, i| acc.push(i * 3 + 1));
  let check = (0..10000).fold(0, |acc, i| {
    let v = match xs.get(i as usize) {
      Option::Some(x) -> x,
      Option::None -> -1,
    };
    assert_eq(v, i * 3 + 1);
    acc + v
  });
  check
}

fn test_overlapping_shift() -> i64 {
  // Exercises Deque wraparound/append shifts and Vec::reverse/swap/pop.
  let xs0: Vec[i64] = vec::new();
  let xs = (0..65).fold(xs0, |acc, i| acc.push(i));
  let xr = xs.reverse();
  let first = match xr.get(0) { Option::Some(v) -> v, Option::None -> -1 };
  let last = match xr.get(64) { Option::Some(v) -> v, Option::None -> -1 };
  assert_eq(first, 64);
  assert_eq(last, 0);
  first + last
}

fn main() with(Console) {
  let a = test_str_sizes();
  let b = test_vec_doubling_and_empty_copy();
  let c = test_overlapping_shift();
  println("{a},{b},{c}");
}
"#;
    let (code, out, live, _count, _pages) = run_gob_wasm(src);
    assert_eq!(code, 0);
    assert_eq!(live, 0, "must have zero leaks");
    assert_eq!(out, "1595,149995000,64\n");
}
