//! Core Wasm hot-path optimization regression tests:
//! 1. Inline `elem != 0 && rc > 0` guard in `emit_drop_vec_elem_at_data` (skips sentinel `Leaf` calls).
//! 2. Dominance-safe `EnumTag` deduplication (positive `check_tree` case + loop/merge/drop negatives).
//! 3. Unused `GLOBAL_STACK_PTR` save/restore elision (caller without `RT_STACK_ALLOC` calling stack-using callee).
//! 4. Fixed `ALLOC_TABLE_ADDR` (`0x0008..0x0090`) isolation from static strings, sentinels, and stdout.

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

fn compile_gob_wasm(src: &str) -> Vec<u8> {
    let owned = src.to_string();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let ast = parse_source("wasm_opt_test.gob", &owned).expect("parse ok");
            let typed = check_program("wasm_opt_test.gob", &owned, &ast).expect("typeck ok");
            let ir = lower_program(&typed);
            emit_wasm(&ir)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn run_wasm_checked(wasm: &[u8]) -> (i32, String, i32, i32) {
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
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .unwrap();
    let live_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .unwrap();
    let count_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .unwrap();
    let code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => err
            .downcast_ref::<ProcExit>()
            .map(|p| p.0)
            .unwrap_or_else(|| panic!("unexpected trap: {err}")),
    };
    let live = live_fn.call(&mut store, ()).unwrap();
    let count = count_fn.call(&mut store, ()).unwrap();
    let out = String::from_utf8(store.into_data()).unwrap();
    (code, out, live, count)
}

#[test]
fn vec_drop_mixed_sentinels_unique_shared_and_non_pod_zero_leak() {
    let src = r#"
use std::collections::vec;

enum Node {
  Leaf,
  Branch(i64, i64),
  Rich(String, Vec[i64]),
}

fn describe(n: Node) -> String {
  match n {
    Node::Leaf -> "leaf",
    Node::Branch(a, b) -> "b:{a},{b}",
    Node::Rich(s, xs) -> {
      let l = vec::len(xs);
      "r:{s}:{l}"
    },
  }
}

fn main() with(Console) {
  let shared = Node::Rich("keep-alive", [10, 20, 30]);
  let mut_v0: Vec[Node] = vec::new();
  let v1 = mut_v0.push(Node::Leaf);
  let v2 = v1.push(Node::Branch(3, 4));
  let v3 = v2.push(shared);
  let v4 = v3.push(Node::Leaf);
  let v5 = v4.push(shared);
  let s_len = vec::len(v5);
  // Drop `v5` by letting it go out of scope inside a helper.
  let kept = {
    let _ = v5;
    describe(shared)
  };
  println("{s_len}|{kept}");
}
"#;
    let wasm = compile_gob_wasm(src);
    let (code, out, live, count) = run_wasm_checked(&wasm);
    assert_eq!(code, 0);
    assert_eq!(out, "5|r:keep-alive:3\n");
    assert_eq!(live, 0, "must have zero leaks");
    assert!(count > 0);
}

#[test]
fn enum_tag_dedup_negative_cases_loop_reassign_and_merge() {
    let src = r#"
enum State {
  A,
  B,
  C(i64),
}

fn tag_of(s: State) -> i64 {
  match s {
    State::A -> 1,
    State::B -> 2,
    State::C(x) -> 10 + x,
  }
}

fn merge_tag(flag: bool) -> i64 {
  let s = if flag { State::A } else { State::C(42) };
  tag_of(s)
}

fn main() with(Console) {
  // Loop reassigning variant across iterations must never see a stale cached tag.
  let (final_s, acc) = (0..12).fold((State::A, 0), |(cur, sum), i| {
    let cur_val = match cur {
      State::A -> 1,
      State::B -> 2,
      State::C(x) -> x,
    };
    let nxt = match i % 3 {
      0 -> State::B,
      1 -> State::C(i + 5),
      _ -> State::A,
    };
    (nxt, sum + cur_val)
  });
  let f = tag_of(final_s);
  let m1 = merge_tag(true);
  let m2 = merge_tag(false);
  println("{acc},{f},{m1},{m2}");
}
"#;
    let wasm = compile_gob_wasm(src);
    let (code, out, live, _count) = run_wasm_checked(&wasm);
    assert_eq!(code, 0);
    assert_eq!(out, "54,1,1,52\n");
    assert_eq!(live, 0, "must have zero leaks");
}

#[test]
fn shadow_stack_elision_caller_with_stack_alloc_callee_loop_no_overflow() {
    let src = r#"
fn uses_stack_array(n: i64) -> i64 {
  let arr: Array[i64, 8] = [n, n + 1, n + 2, n + 3, n + 4, n + 5, n + 6, n + 7];
  arr[0] + arr[7]
}

// Caller itself performs ZERO RT_STACK_ALLOC calls; callee must clean up its own shadow stack.
fn no_stack_caller(n: i64) -> i64 {
  uses_stack_array(n) + 1
}

fn main() with(Console) {
  // 2000 iterations * 80B > 64KB shadow stack: would overflow if callee failed to restore sp.
  let total = (0..2000).fold(0, |acc, i| acc + no_stack_caller(i));
  println("{total}");
}
"#;
    let wasm = compile_gob_wasm(src);
    let (code, out, live, _count) = run_wasm_checked(&wasm);
    assert_eq!(code, 0);
    assert_eq!(out, "4014000\n");
    assert_eq!(live, 0, "must have zero leaks");
}

#[test]
fn fixed_alloc_table_does_not_corrupt_static_data_sentinels_or_stdout() {
    let src = r#"
use std::collections::vec;

enum Tag {
  Zero,
  One,
  Val(i64, i64),
}

fn main() with(Console) {
  let msg = "static-integrity-check-0123456789";
  let sum = (0..5000).fold(0, |acc, i| {
    let t = if i % 3 == 0 {
      Tag::Zero
    } else if i % 3 == 1 {
      Tag::One
    } else {
      Tag::Val(i, i + 1)
    };
    let v = match t {
      Tag::Zero -> 0,
      Tag::One -> 1,
      Tag::Val(a, b) -> a + b,
    };
    acc + v
  });
  let big = vec::with_capacity[i64](131072usize);
  let big1 = big.push(sum);
  let last = match big1.get(0) {
    Option::Some(x) -> x,
    Option::None -> -1,
  };
  println("{msg}:{last}");
}
"#;
    let wasm = compile_gob_wasm(src);
    let (code, out, live, _count) = run_wasm_checked(&wasm);
    assert_eq!(code, 0);
    assert_eq!(out, "static-integrity-check-0123456789:8331667\n");
    assert_eq!(live, 0, "must have zero leaks");
}
