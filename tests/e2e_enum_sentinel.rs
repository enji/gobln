//! Dual-backend tests for static immortal (`rc = -1`) sentinels on nullary variants of mixed `enum`s.
//!
//! Verifies on BOTH Core Wasm (`__gob_alloc_count`, `__gob_live_allocs`) and Native LLVM
//! (`gob_alloc_telemetry_enabled() == 1`, `gob_get_alloc_count()`, `gob_get_live_allocs()`):
//! 1. Zero heap allocations (`alloc_count` delta `== 0`) and zero leaks for nullary variants
//!    (`Tree::Leaf`, `Option::None`, multiple nullary variants, `Unit`-only payload if supported).
//! 2. Immutability & repeated RC retain/release safety on sentinels (no mutation/crash, `live_allocs == 0`).
//! 3. Container round-trips (`Vec`, `Map`, `Set`, `Deque`, `SortedMap`, `Grid`, `Array`, `Option[Tree]`, nested `enum`s).
//! 4. `match`, derived `Eq`, `Ord`, `Hash`, and `Show` on mixed enums with multiple nullary variants.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::lower_program;
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, optimize_llvm_ir};
use gobln_wasm::emit_wasm;
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug)]
struct ProcExit(i32);
impl std::fmt::Display for ProcExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}
impl std::error::Error for ProcExit {}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_enum_sentinel_{tag}_{}_{id}",
        std::process::id()
    ));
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
            .expect("build gobln-runtime");
        assert!(rt_status.success());
        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gob");
        assert!(cli_status.success());
        manifest_dir.join("target/debug/gob")
    })
}

fn run_wasm_checked(src: &str) -> (i32, String, i32, i32) {
    let owned = src.to_string();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let ast = parse_source("enum_sentinel.gob", &owned).expect("parse ok");
            let typed = check_program("enum_sentinel.gob", &owned, &ast).expect("typeck ok");
            let ir = lower_program(&typed);
            let wasm = emit_wasm(&ir);
            wasmparser::Validator::new()
                .validate_all(&wasm)
                .expect("valid wasm");

            let engine = Engine::default();
            let module = Module::new(&engine, &wasm).expect("load wasm");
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
                            let ptr = u32::from_le_bytes(
                                mem.data(&caller)[base..base + 4].try_into().unwrap(),
                            ) as usize;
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
                    .unwrap_or_else(|| panic!("trap: {err}")),
            };
            let live = live_fn.call(&mut store, ()).unwrap();
            let count = count_fn.call(&mut store, ()).unwrap();
            let out = String::from_utf8(store.into_data()).unwrap();
            (code, out, live, count)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn assert_dual_backend_zero_leak(tag: &str, imports: &str, body: &str, expected: &str) {
    let wasm_src = format!("{imports}\n{body}\nfn main() with(Console) {{ run_all(); }}\n");
    let (wcode, wout, wlive, _) = run_wasm_checked(&wasm_src);
    assert_eq!(wcode, 0, "[{tag}] wasm exit code != 0");
    assert_eq!(wout, expected, "[{tag}] wasm stdout mismatch");
    assert_eq!(wlive, 0, "[{tag}] wasm leaked {wlive} allocations");

    let ast = parse_source("enum_sentinel.gob", &wasm_src).expect("parse ok");
    let typed = check_program("enum_sentinel.gob", &wasm_src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 must pass");

    let native_src = format!(
        r#"{imports}
extern "C" {{
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
}}
{body}
fn main() with(Console, Ffi) {{
  assert(gob_alloc_telemetry_enabled() == 1i32);
  let before = gob_get_live_allocs();
  run_all();
  let after = gob_get_live_allocs();
  assert(after == before);
}}
"#
    );
    let bin = gob_binary();
    let dir = fresh_temp_dir(tag);
    let file = dir.join(format!("{tag}.gob"));
    fs::write(&file, native_src).unwrap();
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "[{tag}] native failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "[{tag}] native stdout mismatch"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn nullary_variants_allocate_zero_heap_objects() {
    // Pure nullary construction, match, return, pass, and loop must trigger ZERO allocations.
    let pure_src = r#"
enum Tree {
  Leaf,
  Node(Tree, Tree),
}

enum E {
  A,
  B,
  C(i64),
}

fn tag_tree(t: Tree) -> i64 {
  match t {
    Tree::Leaf -> 1,
    Tree::Node(_, _) -> 2,
  }
}

fn bounce_e(e: E) -> E {
  match e {
    E::A -> E::B,
    E::B -> E::A,
    E::C(x) -> E::C(x + 1),
  }
}

fn bounce_opt(o: Option[i64]) -> Option[i64] {
  match o {
    Option::None -> Option::None,
    Option::Some(v) -> Option::Some(v + 1),
  }
}

fn work() -> i64 {
  let acc = (0..100).fold(0, |s, i| {
    let lf = Tree::Leaf;
    let t1 = tag_tree(lf);
    let e = if i % 2 == 0 { E::A } else { E::B };
    let e2 = bounce_e(e);
    let e_val = match e2 {
      E::A -> 3,
      E::B -> 5,
      E::C(x) -> x,
    };
    let o = bounce_opt(Option::None);
    let o_val = match o {
      Option::None -> 7,
      Option::Some(x) -> x,
    };
    s + t1 + e_val + o_val
  });
  acc
}

fn main() {
  assert(work() == 1200);
}
"#;
    // Core Wasm: total alloc_count for the entire program (no Console/EffectDict alloc!) — check == 0.
    let (wcode, wout, wlive, wcount) = run_wasm_checked(pure_src);
    assert_eq!(wcode, 0);
    assert_eq!(wout, "");
    assert_eq!(wlive, 0);
    assert_eq!(
        wcount, 0,
        "wasm must allocate 0 objects for nullary variants, got {wcount}"
    );

    // Check emitted LLVM IR contains .gob_enum_sentinel globals and NO @gob_alloc in work().
    let ast = parse_source("nullary_zero.gob", pure_src).unwrap();
    let typed = check_program("nullary_zero.gob", pure_src, &ast).unwrap();
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let opt_ll = optimize_llvm_ir(&raw_ll, OptLevel::O2).unwrap();
    assert!(
        raw_ll.contains("private unnamed_addr constant { i64, i64 } { i64 -1, i64 0 }, align 16"),
        "expected align 16 .rodata sentinel in emitted LLVM IR:\n{raw_ll}"
    );
    assert!(
        !raw_ll.contains("call noalias ptr @gob_alloc_uninit")
            && !raw_ll.contains("call ptr @gob_alloc("),
        "nullary-only program must not emit any @gob_alloc call in raw LLVM IR:\n{raw_ll}"
    );
    assert!(
        !opt_ll.contains("call noalias ptr @gob_alloc_uninit")
            && !opt_ll.contains("call ptr @gob_alloc("),
        "optimized nullary-only module must not call @gob_alloc:\n{opt_ll}"
    );

    // Native: assert exact gob_get_alloc_count() delta == 0 around work().
    let native_src = r#"
extern "C" {
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_alloc_count() -> i64;
  fn gob_get_live_allocs() -> i64;
}

enum Tree {
  Leaf,
  Node(Tree, Tree),
}

enum E {
  A,
  B,
  C(i64),
}

fn tag_tree(t: Tree) -> i64 {
  match t {
    Tree::Leaf -> 1,
    Tree::Node(_, _) -> 2,
  }
}

fn bounce_e(e: E) -> E {
  match e {
    E::A -> E::B,
    E::B -> E::A,
    E::C(x) -> E::C(x + 1),
  }
}

fn bounce_opt(o: Option[i64]) -> Option[i64] {
  match o {
    Option::None -> Option::None,
    Option::Some(v) -> Option::Some(v + 1),
  }
}

fn work() -> i64 {
  (0..100).fold(0, |s, i| {
    let t1 = tag_tree(Tree::Leaf);
    let e = if i % 2 == 0 { E::A } else { E::B };
    let e_val = match bounce_e(e) {
      E::A -> 3,
      E::B -> 5,
      E::C(x) -> x,
    };
    let o_val = match bounce_opt(Option::None) {
      Option::None -> 7,
      Option::Some(x) -> x,
    };
    s + t1 + e_val + o_val
  })
}

fn main() with(Ffi) {
  assert(gob_alloc_telemetry_enabled() == 1i32);
  let c0 = gob_get_alloc_count();
  let l0 = gob_get_live_allocs();
  let r = work();
  let c1 = gob_get_alloc_count();
  let l1 = gob_get_live_allocs();
  assert(r == 1200);
  assert(c1 == c0);
  assert(l1 == l0);
}
"#;
    let bin = gob_binary();
    let dir = fresh_temp_dir("zero_alloc");
    let file = dir.join("zero_alloc.gob");
    fs::write(&file, native_src).unwrap();
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "native zero_alloc failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sentinels_in_containers_and_derived_traits_stay_sound() {
    let imports = r#"
use std::collections::vec;
use std::collections::map;
use std::collections::set;
use std::collections::deque;
use std::collections::sorted_map;
use std::collections::grid;
"#;
    let body = r#"
enum Tree {
  Leaf,
  Node(Tree, Tree),
}

enum E derive(Eq, Ord, Hash, Show) {
  A,
  B,
  C(i64),
}

enum Msg {
  Empty,
  Text(String),
  Nums(Vec[i64]),
}

fn tree_sum(t: Tree) -> i64 {
  match t {
    Tree::Leaf -> 1,
    Tree::Node(l, r) -> 1 + tree_sum(l) + tree_sum(r),
  }
}

fn run_all() with(Console) {
  // Nested enum + Option[Tree]
  let t = Tree::Node(Tree::Leaf, Tree::Node(Tree::Leaf, Tree::Leaf));
  let opt_none: Option[Tree] = Option::None;
  let opt_some: Option[Tree] = Option::Some(Tree::Leaf);
  let n_check = tree_sum(t) + match opt_none { Option::None -> 0, Option::Some(x) -> tree_sum(x) } + match opt_some { Option::None -> 0, Option::Some(x) -> tree_sum(x) };

  // Vec, Deque, Grid, Array holding nullary & payload variants
  let vt = vec::from_array([Tree::Leaf, t, Tree::Leaf]);
  let vt2 = vt.push(Tree::Leaf).set(1, Tree::Leaf);
  let dq = deque::new().push_back(Tree::Leaf).push_front(Tree::Node(Tree::Leaf, Tree::Leaf)).push_back(Tree::Leaf);
  let (_, dq_pop) = dq.pop_front();
  let gr = grid::new(2, 2, Tree::Leaf).set(1, 0, Tree::Node(Tree::Leaf, Tree::Leaf));
  let arr: Array[Tree, 2] = [Tree::Leaf, Tree::Node(Tree::Leaf, Tree::Leaf)];
  let c_check = (vt2.len() as i64) + tree_sum(dq_pop.get_or(Tree::Leaf)) + tree_sum(gr.get(0, 0).get_or(Tree::Leaf)) + tree_sum(arr[0]);

  // Derived Eq, Ord, Hash, Show in Map, Set, SortedMap
  let eq_ab = E::A == E::B;
  let eq_aa = E::A == E::A;
  let lt_ab = E::A < E::B;
  let lt_bc = E::B < E::C(0);
  let m = map::new().insert(E::A, 10).insert(E::B, 20).insert(E::C(5), 30).insert(E::A, 11);
  let s = set::new().insert(E::A).insert(E::B).insert(E::A).insert(E::C(1));
  let sm = sorted_map::new().insert(E::C(2), "c").insert(E::A, "a").insert(E::B, "b");
  let ms = vec::from_array([Msg::Empty, Msg::Text("hi"), Msg::Nums(vec::from_array([1, 2]))]);
  let ms_len = ms.len() as i64;
  let d_check = m.get(E::A).get_or(0) + m.get(E::B).get_or(0) + (s.len() as i64) + (sm.len() as i64) + ms_len;

  Console::println("{n_check},{c_check},{eq_ab},{eq_aa},{lt_ab},{lt_bc},{d_check}|{E::A}|{E::B}|{E::C(7)}");
}
"#;
    assert_dual_backend_zero_leak(
        "containers_traits",
        imports,
        body,
        "6,9,false,true,true,true,40|E::A|E::B|E::C(7)\n",
    );
}
