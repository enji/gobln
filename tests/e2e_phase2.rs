use std::fmt;

use gobln::{
    IrModule, check_program, emit_wasm, format_diagnostics_json, lower_program, parse_source,
};
use gobln_ir::IrInst;
use gobln_syntax::diagnostic::{
    E0106_INVALID_GUARD_CONTEXT, E0109_FORBIDDEN_CONSTRUCT, E0111_NON_CANONICAL_UNIT_PARAM,
    E0203_UNDEFINED_SYMBOL, E0205_NON_EXHAUSTIVE_MATCH, E0208_INVALID_OPERATION,
};
use wasmtime::{Caller, Engine, Linker, Module, Store};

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
    #[allow(dead_code)]
    wasm_bytes: Vec<u8>,
}

fn compile_and_run_with_telemetry(source: &str) -> RunStats {
    let ast = parse_source("phase2.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("phase2.gob", source, &ast)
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
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => *code,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };

    let alloc_count = get_alloc_count
        .call(&mut store, ())
        .expect("read alloc_count");
    let live_allocs = get_live_allocs
        .call(&mut store, ())
        .expect("read live_allocs");

    RunStats {
        exit_code,
        alloc_count,
        live_allocs,
        ir,
        wasm_bytes,
    }
}

#[test]
fn e2e_embedded_stdlib_and_reachability_dce() {
    let tmp = std::env::temp_dir().join(format!("gobln_phase2_dce_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create temp dir");
    let fixture_path = tmp.join("dce_fixture.gob");
    let main_path = tmp.join("main.gob");
    std::fs::write(
        &fixture_path,
        r#"
fn fixture_used(rows: usize, cols: usize) -> usize {
  rows * cols
}

fn fixture_unused_imported(rows: i64, cols: i64) -> i64 {
  rows * cols
}

fn fixture_unused_internal(x: i64) -> i64 {
  x * x + 1
}
"#,
    )
    .expect("write fixture");
    let src = r#"#!/usr/bin/env -S gob run
    use std::math::{gcd};
    use std::collections::grid::{self, Grid};
    use std::string::{trim};
    use dce_fixture::{fixture_used, fixture_unused_imported};
    use std::testing::assert;

    fn dead_local_helper(x: i64) -> i64 {
      x * 999
    }

    fn main() {
      let s1 = gcd(48u64, 18u64) as i64;
      let g = grid::new[u32](4, 3, 0);
      let s2 = if grid::in_bounds(g, 1usize, 1usize) { 10 } else { 0 };
      let s3 = if trim("  gobln  ") == "gobln" { 5 } else { 0 };
      let area = fixture_used(3, 4);
      assert(len(g) == area);
      // 6 + 10 + 5 = 21
      assert(s1 + s2 + s3 == 21);
    }
  "#;
    std::fs::write(&main_path, src).expect("write main");

    let ast = gobln_syntax::parse_source(main_path.to_str().unwrap(), src).expect("parse ok");
    let typed =
        gobln_typeck::check_program(main_path.to_str().unwrap(), src, &ast).expect("typeck ok");
    let ir = gobln_ir::lower_program(&typed);
    let wasm_bytes = gobln_wasm::emit_wasm(&ir);
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("valid Wasm module");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(ProcExit(code).into())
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
    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => *code,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(exit_code, 0);

    // Verify reachability DCE directly (with pre-RC inlining disabled so tiny called helpers stay distinct)
    // AND verify the full optimized pipeline (where those tiny helpers may be inlined into `main`).
    let mut ir_no_inline = gobln_ir::lower_program_raw(&typed);
    gobln_ir::optimize_pre_rc(
        &mut ir_no_inline,
        &gobln_ir::OptOptions {
            inline: false,
            ..gobln_ir::OptOptions::default()
        },
    );
    gobln_ir::infer_borrows(&mut ir_no_inline);
    gobln_ir::insert_reference_counting(&mut ir_no_inline);
    gobln_ir::eliminate_dead_code(&mut ir_no_inline, false);
    let no_inline_names: Vec<&str> = ir_no_inline
        .functions
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    assert!(no_inline_names.contains(&"main"));
    assert!(no_inline_names.contains(&"gcd"));
    assert!(
        no_inline_names.iter().any(|n| n.contains("in_bounds")),
        "expected grid::in_bounds to survive no-inline DCE, got: {no_inline_names:?}"
    );
    assert!(no_inline_names.contains(&"trim"));
    assert!(no_inline_names.contains(&"fixture_used"));
    assert!(
        !no_inline_names.contains(&"dead_local_helper"),
        "dead local fn must be pruned"
    );
    assert!(
        !no_inline_names.contains(&"unused_stdlib_helper"),
        "unused stdlib fn must be pruned"
    );
    assert!(
        !no_inline_names
            .iter()
            .any(|n| n.contains("fixture_unused_imported")),
        "unused imported fn must be pruned"
    );
    assert!(
        !no_inline_names
            .iter()
            .any(|n| n.contains("fixture_unused_internal")),
        "unused internal module fn must be pruned"
    );

    // Reachability DCE MUST also prune unused stdlib/imported/local functions in the full optimized pipeline.
    let fn_names: Vec<&str> = ir.functions.iter().map(|f| f.name.as_str()).collect();
    assert!(fn_names.contains(&"main"));
    assert!(
        !fn_names.contains(&"dead_local_helper"),
        "dead local fn must be pruned"
    );
    assert!(
        !fn_names.contains(&"unused_stdlib_helper"),
        "unused stdlib fn must be pruned"
    );
    assert!(
        !fn_names
            .iter()
            .any(|n| n.contains("fixture_unused_imported")),
        "unused imported fn must be pruned"
    );
    assert!(
        !fn_names
            .iter()
            .any(|n| n.contains("fixture_unused_internal")),
        "unused internal module fn must be pruned"
    );
    assert!(!wasm_bytes.is_empty());
}

#[test]
fn e2e_inline_array_zero_heap_allocations_and_conversions() {
    // Pure inline Array[i64, 4] operations MUST perform ZERO heap allocations!
    let zero_heap_src = r#"
    use std::testing::assert;

    fn dot4(a: Array[i64, 4], b: Array[i64, 4]) -> i64 {
      let a2 = array::set(a, 1, 10);
      let s = array::get(a2, 0) * array::get(b, 0)
        + array::get(a2, 1) * array::get(b, 1)
        + array::get(a2, 2) * array::get(b, 2)
        + array::get(a2, 3) * array::get(b, 3);
      s + (len(a2) as i64)
    }

    fn main() {
      let a = [1, 2, 3, 4];
      let b = [2, 3, 4, 5];
      let idx: usize = 2;
      // dot4: 1*2 + 10*3 + 3*4 + 4*5 + 4 = 2 + 30 + 12 + 20 + 4 = 68
      // dynamic get a[idx] = 3 -> total 71
      assert(dot4(a, b) + array::get(a, idx) == 71);
    }
  "#;
    let zero_stats = compile_and_run_with_telemetry(zero_heap_src);
    assert_eq!(zero_stats.exit_code, 0);
    assert_eq!(
        zero_stats.alloc_count, 0,
        "inline Array[T, N] must perform ZERO heap allocations"
    );
    assert_eq!(zero_stats.live_allocs, 0);

    // Bidirectional vec.from_array and checked array.from_vec[N] -> Option[Array[T, N]]
    let conv_src = r#"
    use std::testing::assert;

    fn main() {
      let arr = [5, 10, 15];
      let v = vec::from_array(arr);
      let ok = match array::from_vec[3](v) {
        Option::Some(a) -> array::get(a, 0) + array::get(a, 1) + array::get(a, 2),
        Option::None -> 0,
      };
      let mismatch = match array::from_vec[4](v) {
        Option::Some(_) -> 99,
        Option::None -> 7,
      };
      // 30 + 7 = 37
      assert(ok + mismatch == 37);
    }
  "#;
    let conv_stats = compile_and_run_with_telemetry(conv_src);
    assert_eq!(conv_stats.exit_code, 0);
}

#[test]
fn e2e_fbip_vec_in_place_reuse_vs_cow_and_deterministic_free() {
    // 1. Unique chain: [1, 2, 3].(vec.push)(4).(vec.push)(5).(vec.set)(0, 10)
    // Must execute in-place with NO RcInc and free deterministically (live_allocs == 0)!
    let unique_src = r#"
    use std::testing::assert;

    fn main() {
      let v: Vec[i64] = [1, 2, 3]
        .(vec::push)(4)
        .(vec::push)(5)
        .(vec::set)(0, 10);
      let (v2, popped) = vec::pop(v);
      let p = match popped {
        Some(x) -> x,
        None -> 0,
      };
      let head = match vec::get(v2, 0) {
        Some(x) -> x,
        None -> 0,
      };
      let oob = match vec::get(v2, 99) {
        Some(_) -> 100,
        None -> 1,
      };
      // head(10) + p(5) + len(4) + oob(1) = 20
      assert(head + p + (len(v2) as i64) + oob == 20);
    }
  "#;
    let ustats = compile_and_run_with_telemetry(unique_src);
    assert_eq!(ustats.exit_code, 0);
    assert_eq!(
        ustats.live_allocs, 0,
        "all heap allocations must be deterministically freed before main exits"
    );

    // 2. Shared Vec CoW: mutating v1 into v2 while v1 is still live MUST preserve v1 untouched!
    let cow_src = r#"
    use std::testing::assert;

    fn main() {
      let v1: Vec[i64] = [10, 20, 30];
      let v2 = vec::push(v1, 40);
      let v3 = vec::set(v2, 0, 99);
      let a = match vec::get(v1, 0) {
        Some(x) -> x,
        None -> 0,
      };
      let b = match vec::get(v3, 0) {
        Some(x) -> x,
        None -> 0,
      };
      // v1 unchanged: a=10, len(v1)=3; v3 mutated: b=99, len(v3)=4 -> 10 + 3 + 99 + 4 = 116
      assert(a + (len(v1) as i64) + b + (len(v3) as i64) == 116);
    }
  "#;
    let cow_stats = compile_and_run_with_telemetry(cow_src);
    assert_eq!(cow_stats.exit_code, 0);
    assert_eq!(cow_stats.live_allocs, 0);

    // 3. Direct proof of FBIP in-place reuse: 5 consecutive `vec.set` updates on a unique `Vec`
    //    MUST perform ONLY the initial 2 allocations (header + data buffer) with ZERO CoW copies!
    let inplace_set_src = r#"
    use std::testing::assert;

    fn main() {
      let v: Vec[i64] = [1, 2, 3, 4]
        .(vec::set)(0, 10)
        .(vec::set)(1, 20)
        .(vec::set)(2, 30)
        .(vec::set)(3, 40)
        .(vec::set)(0, 11);
      assert(fold(v, 0, |acc, x| acc + x) == 101);
    }
  "#;
    let ip_stats = compile_and_run_with_telemetry(inplace_set_src);
    assert_eq!(ip_stats.exit_code, 0);
    assert_eq!(
        ip_stats.alloc_count, 2,
        "5 unique vec::set mutations must reuse the exact same header + data buffer (only 2 total allocs)"
    );
    assert_eq!(ip_stats.live_allocs, 0);
}

#[test]
fn e2e_deterministic_fixed_seed_map_set_and_string_keys() {
    let src = r#"
    use std::collections::map::Map;
    use std::collections::set::Set;
    use std::testing::assert;

    fn main() {
      // Deterministic insertion-order Map[String, i64] with overwrite preserving order & FBIP CoW
      let m1: Map[String, i64] = map::new()
        .(map::insert)("beta", 20)
        .(map::insert)("alpha", 10)
        .(map::insert)("gamma", 30)
        .(map::insert)("alpha", 15);
      // Shared alias CoW test: removing "beta" from m2 must NOT affect m1!
      let m2 = map::remove(m1, "beta");

      let m1_beta = match map::get(m1, "beta") {
        Option::Some(v) -> v,
        Option::None -> 0,
      };
      let m2_beta = match map::get(m2, "beta") {
        Option::Some(v) -> v,
        Option::None -> 1,
      };

      // Verify deterministic insertion order of values in m1: [20, 15, 30]
      let vals = map::values(m1);
      let v0 = match vec::get(vals, 0) { Option::Some(x) -> x, Option::None -> 0 };
      let v1 = match vec::get(vals, 1) { Option::Some(x) -> x, Option::None -> 0 };
      let v2 = match vec::get(vals, 2) { Option::Some(x) -> x, Option::None -> 0 };
      // Weighted order check: v0*1 + v1*2 + v2*3 = 20 + 30 + 90 = 140
      let order_sig = v0 + v1 * 2 + v2 * 3;

      // String concat + equality
      let joined = string::concat("gob", "ln");
      let str_ok = if joined == "gobln" { len(joined) as i64 } else { 0 };

      // Deterministic insertion-order Set[i64]
      let s: Set[i64] = set::new()
        .(set::insert)(7)
        .(set::insert)(3)
        .(set::insert)(7)
        .(set::insert)(9)
        .(set::remove)(3);
      let s_vec = set::to_vec(s);
      let s0 = match vec::get(s_vec, 0) { Some(x) -> x, None -> 0 };
      let s1 = match vec::get(s_vec, 1) { Some(x) -> x, None -> 0 };
      let has9 = if set::contains(s, 9) { 1 } else { 0 };
      let has3 = if set::contains(s, 3) { 100 } else { 0 };

      // m1_beta(20) + m2_beta(1) + order_sig(140) + str_ok(5) + s0(7) + s1(9) + has9(1) + has3(0) + len(s)(2)
      // = 20 + 1 + 140 + 5 + 7 + 9 + 1 + 0 + 2 = 185
      assert(m1_beta + m2_beta + order_sig + str_ok + s0 + s1 + has9 + has3 + (len(s) as i64) == 185);
    }
  "#;
    let stats = compile_and_run_with_telemetry(src);
    assert_eq!(stats.exit_code, 0);
}

#[test]
fn e2e_deque_sorted_map_and_min_heap() {
    let src = r#"
    use std::collections::deque::Deque;
    use std::collections::heap::Heap;
    use std::collections::sorted_map::SortedMap;
    use std::testing::assert;

    fn main() {
      // Deque ring-buffer wraparound (push_front + push_back + pop_front + pop_back)
      let d: Deque[i64] = deque::new()
        .(deque::push_back)(20)
        .(deque::push_front)(10)
        .(deque::push_back)(30)
        .(deque::push_front)(5);
      // Logical order: [5, 10, 20, 30]
      let (d2, front_v) = deque::pop_front(d);
      let (d3, back_v) = deque::pop_back(d2);
      let fv = match front_v { Option::Some(x) -> x, Option::None -> 0 };
      let bv = match back_v { Option::Some(x) -> x, Option::None -> 0 };
      let mid = match deque::get(d3, 0) { Option::Some(x) -> x, Option::None -> 0 };
      // fv(5) + bv(30) + mid(10) + len(2) = 47

      // SortedMap O(log N) lookup + sorted key order + min_key
      let sm: SortedMap[i64, i64] = sorted_map::new()
        .(sorted_map::insert)(30, 3)
        .(sorted_map::insert)(10, 1)
        .(sorted_map::insert)(20, 2)
        .(sorted_map::insert)(10, 11);
      let sm_min = match sorted_map::min_key(sm) { Option::Some(k) -> k, Option::None -> 0 };
      let sm_10 = match sorted_map::get(sm, 10) { Option::Some(v) -> v, Option::None -> 0 };
      let sm_keys = sorted_map::keys(sm);
      let k1 = match vec::get(sm_keys, 1) { Option::Some(k) -> k, Option::None -> 0 };
      // sm_min(10) + sm_10(11) + k1(20) = 41

      // Binary min-heap Heap[i64]
      let h: Heap[i64] = heap::new()
        .(heap::push)(40)
        .(heap::push)(12)
        .(heap::push)(25)
        .(heap::push)(7);
      let pk = match heap::peek(h) { Option::Some(x) -> x, Option::None -> 0 };
      let (h2, m1) = heap::pop(h);
      let (h3, m2) = heap::pop(h2);
      let p1 = match m1 { Option::Some(x) -> x, Option::None -> 0 };
      let p2 = match m2 { Option::Some(x) -> x, Option::None -> 0 };
      // pk(7) + p1(7) + p2(12) + heap::len(h3)(2) = 28

      // 47 + 41 + 28 = 116
      assert(fv + bv + mid + (len(d3) as i64) + sm_min + sm_10 + k1 + pk + p1 + p2 + (len(h3) as i64) == 116);
    }
  "#;
    let stats = compile_and_run_with_telemetry(src);
    assert_eq!(stats.exit_code, 0);
}

#[test]
fn e2e_arena_cyclic_graph_grid_nonempty_and_bitset() {
    let src = r#"
    use std::collections::arena::{Arena, Id};
    use std::collections::bitset::BitSet;
    use std::collections::grid::{self, Grid};
    use std::collections::nonempty::NonEmpty;
    use std::testing::assert;

    // Cyclic graph nodes stored without GC via Arena[Node] + typed index Id[Node]!
    type Node = (weight: i64, next: Option[Id[Node]]);

    fn main() {
      // 1. Arena + Id cyclic 2-node graph (a <-> b)
      let a0: Arena[Node] = arena::new();
      let (a1, id0) = arena::alloc(a0, (10, Option::None));
      let (a2, id1) = arena::alloc(a1, (25, id0));
      let a3 = arena::set(a2, id0, (10, id1));
      // Follow id0 -> next (id1) -> weight (25), and id1 -> next (id0) -> weight (10)
      let n0 = arena::get(a3, id0);
      let w_cycle = match n0.next {
        Option::Some(next_id) -> {
          let n1 = arena::get(a3, next_id);
          let back_w = match n1.next {
            Option::Some(back_id) -> arena::get(a3, back_id).weight,
            Option::None -> 0,
          };
          n1.weight + back_w
        },
        Option::None -> 0,
      };
      // w_cycle = 25 + 10 = 35, arena::len = 2

      // 2. Grid[i64] 2D flat array (width=4, height=3, row-major)
      let g = grid::new(4, 3, 1)
        .(grid::set)(2, 1, 17);
      let g_hit = match grid::get(g, 2, 1) { Option::Some(x) -> x, Option::None -> 0 };
      let g_oob = match grid::get(g, 0, 5) { Option::Some(_) -> 100, Option::None -> 1 };
      let g_dims = (grid::width(g) + grid::height(g)) as i64;
      // 17 + 1 + 7 = 25

      // 3. NonEmpty[i64]
      let ne_sum = match nonempty::from_vec([8, 9]) {
        Some(ne) -> {
          let ne2 = nonempty::push(ne, 10);
          nonempty::head(ne2) + (len(ne2) as i64)
        },
        None -> 0,
      };
      let empty_v: Vec[i64] = vec::new();
      let ne_none = match nonempty::from_vec(empty_v) {
        Some(_) -> 100,
        None -> 2,
      };
      // 8 + 3 + 2 = 13

      // 4. BitSet (including bit > 128 across multiple u64 words)
      let bs = BitSet::new(256usize)
        .(BitSet::set)(3usize)
        .(BitSet::set)(65usize)
        .(BitSet::set)(200usize)
        .(BitSet::set)(200usize)
        .(BitSet::clear)(65usize);
      let has200 = if BitSet::get(bs, 200usize) { 10 } else { 0 };
      let has65 = if BitSet::get(bs, 65usize) { 100 } else { 0 };
      // has200(10) + has65(0) + count_ones(bs)(2) = 12

      // 35 + 2 + 25 + 13 + 12 = 87
      assert(w_cycle + (len(a3) as i64) + g_hit + g_oob + g_dims + ne_sum + ne_none + has200 + has65 + (BitSet::count_ones(bs) as i64) == 87);
    }
  "#;
    let stats = compile_and_run_with_telemetry(src);
    assert_eq!(stats.exit_code, 0);
}

#[test]
fn e2e_bounded_traversals_guard_converge_and_zero_alloc_loop_fusion() {
    // 1. 4-stage fused pipeline over Range: ZERO heap allocations (`alloc_count == 0`)!
    let fused_src = r#"
    use std::testing::assert;

    fn main() {
      let total = (1..100)
        .collect(|x| {
          guard x % 2 == 0;
          x * 3
        })
        .skip_while(|x| x < 12)
        .take_while(|x| x <= 30)
        .fold(0, |acc, x| acc + x);
      // Even x in 1..100: 2->6, 4->12, 6->18, 8->24, 10->30, 12->36(stop)
      // Sum = 12 + 18 + 24 + 30 = 84
      assert(total == 84);
    }
  "#;
    let fused_stats = compile_and_run_with_telemetry(fused_src);
    assert_eq!(fused_stats.exit_code, 0);
    assert_eq!(
        fused_stats.alloc_count, 0,
        "4-stage fused Range pipeline MUST allocate ZERO heap objects (no intermediate Vecs)"
    );
    // Also verify IR has zero VecNew / VecPush instructions.
    let main_fn = fused_stats
        .ir
        .functions
        .iter()
        .find(|f| f.name == "main")
        .unwrap();
    for bb in &main_fn.blocks {
        for inst in &bb.insts {
            assert!(
                !matches!(inst, IrInst::VecNew { .. } | IrInst::VecPush { .. }),
                "fused pipeline IR must not contain intermediate Vec allocation: {inst:?}"
            );
        }
    }

    // 2. Full traversal suite: scan, each, foldb, take, drop, find, any, all, converge,
    //    plus traversing Array[T, N], Map[K, V], and SortedMap[K, V].
    let all_trav_src = r#"
    use std::collections::map::Map;
    use std::collections::sorted_map::SortedMap;
    use std::testing::assert;

    fn main() {
      // scan + drop + take fused into Vec
      let scanned = [1, 2, 3, 4, 5]
        .scan(0, |acc, x| acc + x)
        .drop(1)
        .take(3);
      // prefix sums: [1, 3, 6, 10, 15] -> drop(1) [3, 6, 10, 15] -> take(3) [3, 6, 10] -> sum = 19
      let s_sum = fold(scanned, 0, |acc, x| acc + x);

      // foldb with Step::Continue / Step::Stop (returns Acc directly)
      let early = foldb(1..20, 0, |acc, x| {
        if acc + x > 15 {
          Step::Stop(acc)
        } else {
          Step::Continue(acc + x)
        }
      });
      // 1+2+3+4+5 = 15 (next +6=21 > 15 -> Stop(15))

      // find / any / all
      let found = match find(1..10, |x| x * x > 20) {
        Option::Some(x) -> x,
        Option::None -> 0,
      };
      // found = 5
      let has_big = if any([1, 4, 9], |x| x > 8) { 1 } else { 0 };
      let all_pos = if all([2, 4, 6], |x| x > 0) { 2 } else { 0 };

      // each (pure unit traversal)
      each(0..3, |_| ());

      // Bounded converge: halve 64 until <= 5 -> 64 -> 32 -> 16 -> 8 -> 4
      let conv_opt = converge(64, 10, |x| {
        if x <= 5 {
          Step::Stop(x)
        } else {
          Step::Continue(x / 2)
        }
      });
      let conv = match conv_opt {
        Option::Some(x) -> x,
        Option::None -> 0,
      };

      // Traverse Map[i64, i64] and SortedMap[i64, i64] directly in fold
      let m: Map[i64, i64] = map::new()
        .(map::insert)(1, 10)
        .(map::insert)(2, 20);
      let m_sum = fold(m, 0, |acc, kv| acc + kv.0 + kv.1);
      // 1+10+2+20 = 33

      let sm: SortedMap[i64, i64] = sorted_map::new()
        .(sorted_map::insert)(5, 5)
        .(sorted_map::insert)(2, 3);
      let sm_sum = fold(sm, 0, |acc, kv| acc + kv.0 + kv.1);
      // 2+3+5+5 = 15

      // 19 + 15 + 5 + 1 + 2 + 4 + 33 + 15 = 94
      assert(s_sum + early + found + has_big + all_pos + conv + m_sum + sm_sum == 94);
    }
  "#;
    let all_stats = compile_and_run_with_telemetry(all_trav_src);
    assert_eq!(all_stats.exit_code, 0);
}

#[test]
fn e2e_phase2_json_diagnostics() {
    // 1. Static Array[T, N] out-of-bounds error
    let oob_src = "fn f() -> i64 { let a = [1, 2, 3]; array::get(a, 5) }";
    let ast = parse_source("oob.gob", oob_src).unwrap();
    let diags = check_program("oob.gob", oob_src, &ast).unwrap_err();
    assert_eq!(diags[0].error_code, E0208_INVALID_OPERATION);
    let json = format_diagnostics_json(&diags);
    assert!(json.contains("out of bounds"));

    // 2. `guard` outside traversal
    let guard_src = "fn f() -> i64 { guard true; 1 }";
    let ast = parse_source("guard.gob", guard_src).unwrap();
    let diags = check_program("guard.gob", guard_src, &ast).unwrap_err();
    assert_eq!(diags[0].error_code, E0106_INVALID_GUARD_CONTEXT);

    // 3. Removed legacy `{ a, x -> ... }` arrow lambda syntax
    let legacy_lambda = "fn f() -> i64 { fold(0..5, 0, { a, x -> a + x }) }";
    let diags = parse_source("legacy.gob", legacy_lambda).unwrap_err();
    assert_eq!(diags[0].error_code, E0109_FORBIDDEN_CONSTRUCT);

    // 4. Non-canonical `|()| ...` lambda
    let unit_lambda = "fn f() -> i64 { converge(1, 3, |()| Step::Stop(1)) }";
    let diags = parse_source("unit.gob", unit_lambda).unwrap_err();
    assert_eq!(diags[0].error_code, E0111_NON_CANONICAL_UNIT_PARAM);

    // 5. Unresolved embedded stdlib symbol
    let bad_use = "use std::collections::vec::{does_not_exist}; fn main() { }";
    let ast = parse_source("bad_use.gob", bad_use).unwrap();
    let diags = check_program("bad_use.gob", bad_use, &ast).unwrap_err();
    assert_eq!(diags[0].error_code, E0203_UNDEFINED_SYMBOL);

    // 6. Non-exhaustive `Step` match
    let bad_step = r#"
    fn f(s: Step[i64]) -> i64 {
      match s {
        Step::Continue(x) -> x,
      }
    }
    fn main() { let _ = f(Step::Continue(1)); }
  "#;
    let ast = parse_source("step.gob", bad_step).unwrap();
    let diags = check_program("step.gob", bad_step, &ast).unwrap_err();
    assert_eq!(diags[0].error_code, E0205_NON_EXHAUSTIVE_MATCH);
}
