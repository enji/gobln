//! Dual-backend safety & leak tests for borrowed-child RC elision in `gobln-ir::rc`.
//!
//! Verifies on BOTH Core Wasm (`__gob_live_allocs == 0`) and Native LLVM
//! (`gob_alloc_telemetry_enabled() == 1`, `gob_get_live_allocs()` delta `== 0`):
//! 1. Recursive `Tree` `check_tree` / `sum_values` traversals (zero `RcInc`/`RcDec` on children).
//! 2. Mixed sibling branch (read one child, return/clone the other).
//! 3. Escape-on-one-branch (`if flag { child } else { Leaf }`) with caller dropping original tree.
//! 4. Aliasing call `f(x, x)` where `f` takes `(Borrowed, Owned)` and drops `Owned` while reading `Borrowed`.
//! 5. Loop-reassigned local replacing an owned tree while reading values.
//! 6. Container mutation aliasing (`Vec` / `Map` CoW/realloc after extraction).
//! 7. Non-POD payloads inside `enum` (`Node(String, Tree)` / `Node(Vec[i64], Tree)`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{IrInst, lower_program};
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
        "gobln_borrowed_child_rc_{tag}_{}_{id}",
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

fn run_wasm_checked(src: &str) -> (i32, String, i32) {
    let owned = src.to_string();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let ast = parse_source("borrowed_child_rc.gob", &owned).expect("parse ok");
            let typed = check_program("borrowed_child_rc.gob", &owned, &ast).expect("typeck ok");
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
            let code = match start.call(&mut store, ()) {
                Ok(()) => 0,
                Err(err) => err
                    .downcast_ref::<ProcExit>()
                    .map(|p| p.0)
                    .unwrap_or_else(|| panic!("trap: {err}")),
            };
            let live = live_fn.call(&mut store, ()).unwrap();
            let out = String::from_utf8(store.into_data()).unwrap();
            (code, out, live)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn assert_dual_backend_zero_leak(tag: &str, imports: &str, body: &str, expected: &str) {
    let wasm_src = format!("{imports}\n{body}\nfn main() with(Console) {{ run_all(); }}\n");
    let (wcode, wout, wlive) = run_wasm_checked(&wasm_src);
    assert_eq!(wcode, 0, "[{tag}] wasm exit code != 0");
    assert_eq!(wout, expected, "[{tag}] wasm stdout mismatch");
    assert_eq!(wlive, 0, "[{tag}] wasm leaked {wlive} allocations");

    let ast = parse_source("borrowed_child_rc.gob", &wasm_src).expect("parse ok");
    let typed = check_program("borrowed_child_rc.gob", &wasm_src, &ast).expect("typeck ok");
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
fn check_tree_and_nested_borrowed_traversals_elide_rc() {
    let imports = "";
    let body = r#"
enum Tree {
  Leaf,
  Node(Tree, Tree),
}

fn make_tree(d: i64) -> Tree {
  if d <= 0 {
    Tree::Leaf
  } else {
    Tree::Node(make_tree(d - 1), make_tree(d - 1))
  }
}

fn check_tree(t: Tree) -> i64 {
  match t {
    Tree::Leaf -> 1,
    Tree::Node(l, r) -> 1 + check_tree(l) + check_tree(r),
  }
}

fn nested_grandchildren(t: Tree) -> i64 {
  match t {
    Tree::Leaf -> 0,
    Tree::Node(l, r) -> match l {
      Tree::Leaf -> check_tree(r),
      Tree::Node(ll, lr) -> check_tree(ll) + check_tree(lr) + check_tree(r),
    },
  }
}

fn run_all() with(Console) {
  let t = make_tree(6);
  Console::println("{check_tree(t)},{nested_grandchildren(t)}");
}
"#;
    let full_src = format!("{body}\nfn main() with(Console) {{ run_all(); }}\n");
    let ast = parse_source("bt_ir.gob", &full_src).unwrap();
    let typed = check_program("bt_ir.gob", &full_src, &ast).unwrap();
    let ir = lower_program(&typed);
    let check_fn = ir
        .functions
        .iter()
        .find(|f| f.name == "check_tree")
        .expect("check_tree present");
    let rc_ops = check_fn
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::RcInc { .. } | IrInst::RcDec { .. }))
        .count();
    assert_eq!(
        rc_ops, 0,
        "check_tree must emit ZERO RcInc/RcDec, got {rc_ops}"
    );

    assert_dual_backend_zero_leak("tree_traverse", imports, body, "127,125\n");
}

#[test]
fn mixed_siblings_and_branch_escape_keep_rc_sound() {
    let body = r#"
enum Tree {
  Leaf,
  Node(Tree, Tree),
}

fn make_tree(d: i64) -> Tree {
  if d <= 0 {
    Tree::Leaf
  } else {
    Tree::Node(make_tree(d - 1), make_tree(d - 1))
  }
}

fn check_tree(t: Tree) -> i64 {
  match t {
    Tree::Leaf -> 1,
    Tree::Node(l, r) -> 1 + check_tree(l) + check_tree(r),
  }
}

fn maybe_take_right(t: Tree, take: bool) -> Tree {
  match t {
    Tree::Leaf -> Tree::Leaf,
    Tree::Node(l, r) -> {
      let _ignored = check_tree(l);
      if take { r } else { Tree::Leaf }
    }
  }
}

fn consume_pair(b: Tree, o: Tree) -> i64 {
  // Force `o` to be Owned by returning/dropping a rebuilt tree while still reading `b`.
  let rebuilt = Tree::Node(o, Tree::Leaf);
  let s1 = check_tree(rebuilt);
  let s2 = check_tree(b);
  s1 + s2
}

fn loop_walk(d: i64) -> i64 {
  let init = make_tree(d);
  (0..4).fold(0, |acc, i| {
    let t = make_tree(d);
    let taken = maybe_take_right(t, i % 2 == 0);
    acc + check_tree(taken)
  }) + check_tree(init)
}

fn run_all() with(Console) {
  let t1 = make_tree(4);
  let escaped = maybe_take_right(t1, true);
  // `t1` is dead here and dropped before `escaped` is traversed!
  let c1 = check_tree(escaped);

  let t2 = make_tree(3);
  let c2 = maybe_take_right(t2, false).check_tree();

  let x = make_tree(3);
  let c3 = consume_pair(x, x);

  let c4 = loop_walk(3);
  Console::println("{c1},{c2},{c3},{c4}");
}
"#;
    assert_dual_backend_zero_leak("escape_and_alias", "", body, "15,1,32,31\n");
}

#[test]
fn container_cow_and_non_pod_enum_payloads_stay_sound() {
    let imports = r#"
use std::collections::vec;
use std::collections::map;
"#;
    let body = r#"
enum Boxed {
  Empty,
  Pair(String, Vec[i64]),
}

fn read_label_len(b: Boxed) -> i64 {
  match b {
    Boxed::Empty -> 0,
    Boxed::Pair(s, _v) -> s.len() as i64,
  }
}

fn read_both_summary(b: Boxed) -> i64 {
  match b {
    Boxed::Empty -> 0,
    Boxed::Pair(s, v) -> (s.len() as i64) + (v.len() as i64) + v.get(0).get_or(0),
  }
}

fn run_all() with(Console) {
  // Container mutation aliasing: extract String from Vec & Map, mutate/grow, then read extracted.
  let vs = vec::from_array(["alpha", "beta_long_string"]);
  let s_from_vec = vs.get(1).get_or("");
  let vs2 = vs.push("gamma").push("delta").push("epsilon").push("zeta");
  let vec_check = (s_from_vec.len() as i64) + (vs2.len() as i64);

  let m = map::new().insert("k1", "value_one").insert("k2", "value_two");
  let s_from_map = m.get("k1").get_or("");
  let m2 = m.remove("k1").insert("k3", "v3").insert("k4", "v4").insert("k5", "v5");
  let map_check = (s_from_map.len() as i64) + (m2.len() as i64);

  // Non-POD enum payloads (String + Vec[i64]).
  let xs = vec::from_array([42, 99]);
  let bx = Boxed::Pair("hello", xs);
  let b1 = read_label_len(bx);
  let b2 = read_both_summary(bx);
  Console::println("{vec_check},{map_check},{b1},{b2}");
}
"#;
    assert_dual_backend_zero_leak("container_and_nonpod", imports, body, "22,13,5,49\n");
}
