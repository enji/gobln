//! Dual-backend safety & leak tests for `VecGetRaw(EnumPtr)` borrowed-child RC elision in `gobln-ir::rc`.
//!
//! Verifies on BOTH Core Wasm (`__gob_live_allocs == 0`) and Native LLVM
//! (`gob_alloc_telemetry_enabled() == 1`, `gob_get_live_allocs()` delta `== 0`):
//! 1. `Arena[Node]` recursive read-only traversal (`check_tree` shape) with zero `RcInc`/`RcDec` in IR.
//! 2. Branch-escape & mixed sibling reads (caller drops original `Arena` before inspecting returned elem).
//! 3. Aliasing + CoW mutation (`f(v, v)` with `(Borrowed, Owned)` and `(Borrowed, Borrowed)`).
//! 4. Transitive helper mutation (`outer(v)` extracts `e`, calls mutating `inner(v)`, reads `e`).
//! 5. Mutated `Vec` inside same function (loop push/set while reading `VecGetRaw`).
//! 6. Non-POD payloads inside `enum` stored in `Arena` (`Node(String, Vec[i64])`).
//! 7. Heavy mixed sentinel `Leaf` + `Branch` traversal.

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
        "gobln_vec_borrowed_rc_{tag}_{}_{id}",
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
            let ast = parse_source("vec_borrowed_rc.gob", &owned).expect("parse ok");
            let typed = check_program("vec_borrowed_rc.gob", &owned, &ast).expect("typeck ok");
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
    let wasm_src =
        format!("{imports}\n{body}\nfn main() with(Console, Diverge) {{ run_all(); }}\n");
    let (wcode, wout, wlive) = run_wasm_checked(&wasm_src);
    assert_eq!(wcode, 0, "[{tag}] wasm exit code != 0");
    assert_eq!(wout, expected, "[{tag}] wasm stdout mismatch");
    assert_eq!(wlive, 0, "[{tag}] wasm leaked {wlive} allocations");

    let ast = parse_source("vec_borrowed_rc.gob", &wasm_src).expect("parse ok");
    let typed = check_program("vec_borrowed_rc.gob", &wasm_src, &ast).expect("typeck ok");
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
fn main() with(Console, Diverge, Ffi) {{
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
fn arena_check_tree_elides_all_rc_and_sentinel_mix_zero_leak() {
    let imports = "use std::collections::arena::{self, Arena, Id};\n";
    let body = r#"
enum Node {
  Leaf,
  Branch(Id[Node], Id[Node]),
}

fn make_tree(a: Arena[Node], d: i64) -> (Arena[Node], Id[Node]) {
  if d <= 0 {
    a.alloc(Node::Leaf)
  } else {
    let (a1, l) = make_tree(a, d - 1);
    let (a2, r) = make_tree(a1, d - 1);
    a2.alloc(Node::Branch(l, r))
  }
}

fn check_tree(a: Arena[Node], id: Id[Node]) -> i64 with(Diverge) {
  match a.get(id) {
    Node::Leaf -> 1,
    Node::Branch(l, r) -> 1 + check_tree(a, l) + check_tree(a, r),
  }
}

fn run_all() with(Console, Diverge) {
  let a0: Arena[Node] = arena::new();
  let (a1, root) = make_tree(a0, 8);
  let c1 = check_tree(a1, root);
  let c2 = check_tree(a1, root);
  println("{c1},{c2}");
}
"#;
    assert_dual_backend_zero_leak("arena_check_tree", imports, body, "511,511\n");

    let src = format!("{imports}\n{body}\nfn main() with(Console, Diverge) {{ run_all(); }}\n");
    let ast = parse_source("arena_check_tree.gob", &src).expect("parse ok");
    let typed = check_program("arena_check_tree.gob", &src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let check_fn = ir
        .functions
        .iter()
        .find(|f| f.name == "check_tree")
        .expect("check_tree");
    for bb in &check_fn.blocks {
        for inst in &bb.insts {
            assert!(
                !matches!(inst, IrInst::RcInc { .. } | IrInst::RcDec { .. }),
                "check_tree must have zero RcInc/RcDec, found {inst:?}"
            );
        }
    }
}

#[test]
fn branch_escape_and_mixed_sibling_reads() {
    let imports = "use std::collections::arena::{self, Arena, Id};\n";
    let body = r#"
enum Entry {
  Empty,
  Data(String, i64),
}

fn pick_or_read(a: Arena[Entry], id: Id[Entry], take: bool) -> Entry {
  if take {
    a.get(id)
  } else {
    match a.get(id) {
      Entry::Empty -> Entry::Empty,
      Entry::Data(_, n) -> Entry::Data("copy", n * 2),
    }
  }
}

fn make_and_escape(take: bool) -> Entry {
  let a0: Arena[Entry] = arena::new();
  let (a1, id) = a0.alloc(Entry::Data("survivor", 21));
  pick_or_read(a1, id, take)
}

fn run_all() with(Console, Diverge) {
  let e1 = make_and_escape(true);
  let e2 = make_and_escape(false);
  let s1 = match e1 { Entry::Data(s, n) -> "{s}:{n}", Entry::Empty -> "empty" };
  let s2 = match e2 { Entry::Data(s, n) -> "{s}:{n}", Entry::Empty -> "empty" };
  println("{s1},{s2}");
}
"#;
    assert_dual_backend_zero_leak("branch_escape", imports, body, "survivor:21,copy:42\n");
}

#[test]
fn aliasing_cow_mutation_borrowed_owned_and_helper_mutation() {
    let imports = "use std::collections::arena::{self, Arena, Id};\nuse std::collections::vec;\n";
    let body = r#"
enum Item {
  None,
  Rich(String, Vec[i64]),
}

fn read_then_mutate_owned(a_ro: Arena[Item], a_mut: Arena[Item], id: Id[Item]) -> String {
  let before = match a_ro.get(id) {
    Item::None -> "none",
    Item::Rich(s, xs) -> {
      let n = vec::len(xs);
      "{s}:{n}"
    },
  };
  let (a1, _) = a_mut.alloc(Item::Rich("extra", [9, 8, 7]));
  let (a2, _) = a1.set(id, Item::None).alloc(Item::None);
  let after_len = match a_ro.get(id) {
    Item::None -> -1,
    Item::Rich(_, xs) -> vec::len(xs) as i64,
  };
  let mlen = a2.len() as i64;
  "{before}/{after_len}/{mlen}"
}

fn inner_mut(a: Arena[Item], id: Id[Item]) -> Arena[Item] {
  let (a1, _) = a.alloc(Item::Rich("inner", [1, 2]));
  a1.set(id, Item::None)
}

fn outer_reads_across_helper_mut(a: Arena[Item], id: Id[Item]) -> String {
  let e = a.get(id);
  let a_new = inner_mut(a, id);
  let s = match e {
    Item::None -> "none",
    Item::Rich(lbl, xs) -> {
      let n = vec::len(xs);
      "{lbl}:{n}"
    },
  };
  let still = match a_new.get(id) {
    Item::None -> "cleared",
    Item::Rich(_, _) -> "kept",
  };
  "{s}/{still}"
}

fn loop_mut_and_read() -> i64 {
  let a0: Arena[Item] = arena::new();
  let (a1, id0) = a0.alloc(Item::Rich("init", [10, 20]));
  let a_final = (0..16).fold(a1, |cur, i| {
    let cur_len = match cur.get(id0) {
      Item::None -> 0,
      Item::Rich(_, xs) -> vec::len(xs) as i64,
    };
    let (nxt, _) = cur.alloc(Item::Rich("row-{i}", [i, cur_len]));
    nxt
  });
  let total = (0..(a_final.len() as i64)).fold(0, |acc, idx| {
    acc + match a_final.get(id0) {
      Item::None -> 0,
      Item::Rich(_, xs) -> vec::len(xs) as i64,
    } + (if idx >= 0 { 1 } else { 0 })
  });
  total
}

fn run_all() with(Console, Diverge) {
  let a0: Arena[Item] = arena::new();
  let (a1, id) = a0.alloc(Item::Rich("hello", [1, 2, 3]));
  let r1 = read_then_mutate_owned(a1, a1, id);
  let r2 = outer_reads_across_helper_mut(a1, id);
  let r3 = loop_mut_and_read();
  println("{r1}|{r2}|{r3}");
}
"#;
    assert_dual_backend_zero_leak(
        "aliasing_cow_mut",
        imports,
        body,
        "hello:3/3/3|hello:3/cleared|51\n",
    );
}
