//! Dual-backend leak and lifetime tests for `std.collections.arena` (`Arena[T]`, `Id[T]`)
//! holding RC-managed elements (`String`, `Named`, `Option[String]`, `Array[Named, 2]`).
//!
//! Verifies Core Wasm (`__gob_live_allocs == 0`) and Native LLVM
//! (`gob_alloc_telemetry_enabled() == 1`, `delta == 0`).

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
    let dir =
        std::env::temp_dir().join(format!("gobln_arena_rc_{tag}_{}_{id}", std::process::id()));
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
            let ast = parse_source("arena_rc.gob", &owned).expect("parse ok");
            let typed = check_program("arena_rc.gob", &owned, &ast).expect("typeck ok");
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

#[test]
fn arena_rc_lifecycle_cow_escaping_get_and_empty_drop_dual_backend() {
    let uses = "use std::collections::arena::{self, Arena, Id};";
    let body = r#"
type Named = (label: String, xs: Vec[i64]);

fn escape_arena_get(i: i64) -> String {
  let a0: Arena[String] = arena::new();
  let (a1, id0) = a0.alloc("esc-{i}");
  let (a2, _) = a1.alloc("other-{i}");
  a2.get(id0)
}

fn run_all() with(Console) {
  // 1. Empty arena drop.
  let empty_s: Arena[String] = arena::new();
  let empty_n: Arena[Named] = arena::new();
  let e_ok = empty_s.is_empty() && empty_n.is_empty();

  // 2. Arena[String]: alloc, get, set overwrite, self-overwrite, CoW shared alias.
  let a0: Arena[String] = arena::new();
  let (a1, id0) = a0.alloc("s0-{1}");
  let (a2, id1) = a1.alloc("s1-{2}");
  let alias = a2;
  let a3 = a2.set(id0, "s0-new-{3}");
  let self_v = a3.get(id1);
  let a4 = a3.set(id1, self_v);
  let s_alias = alias.get(id0);
  let s_new = a4.get(id0);
  let s_self = a4.get(id1);

  // 3. Escaping arena::get held past arena drop.
  let esc = escape_arena_get(77);

  // 4. Arena[Named] (String + Vec[i64]) with overwrite & CoW.
  let n0: Arena[Named] = arena::new();
  let (n1, nid0) = n0.alloc(Named(label: "n0-{1}", xs: vec::from_array([1, 2])));
  let (n2, nid1) = n1.alloc(Named(label: "n1-{2}", xs: vec::from_array([3, 4])));
  let n_alias = n2;
  let n3 = n2.set(nid0, Named(label: "n0-upd-{3}", xs: vec::from_array([5, 6, 7])));
  let n_a = n_alias.get(nid0).label;
  let n_b = n3.get(nid0).label;
  let n_len = n3.get(nid1).xs.len();

  // 5. Arena[Option[String]].
  let o0: Arena[Option[String]] = arena::new();
  let (o1, oid0) = o0.alloc(Option::Some("opt-{1}"));
  let (o2, _) = o1.alloc(Option::None);
  let o3 = o2.set(oid0, Option::Some("opt-{2}"));
  let o_s = match o3.get(oid0) {
    Option::Some(s) -> s,
    Option::None -> "bad",
  };

  // 6. Arena[Array[Named, 2]] (heap RC-promoted escaping InlineArray).
  let p0: Array[Named, 2] = [
    Named(label: "a0-{1}", xs: vec::from_array([1])),
    Named(label: "a1-{2}", xs: vec::from_array([2])),
  ];
  let p1: Array[Named, 2] = [
    Named(label: "b0-{3}", xs: vec::from_array([3])),
    Named(label: "b1-{4}", xs: vec::from_array([4])),
  ];
  let arr0: Arena[Array[Named, 2]] = arena::new();
  let (arr1, aid0) = arr0.alloc(p0);
  let arr2 = arr1.set(aid0, p1);
  let arr_l = arr2.len();

  Console::println("{e_ok}|{s_alias}|{s_new}|{s_self}|{esc}|{n_a}|{n_b}|{n_len}|{o_s}|{arr_l}");
}
"#;
    let expected = "true|s0-1|s0-new-3|s1-2|esc-77|n0-1|n0-upd-3|2|opt-2|1\n";
    let wasm_src = format!("{uses}\n{body}\nfn main() with(Console) {{ run_all(); }}\n");
    let (wcode, wout, wlive) = run_wasm_checked(&wasm_src);
    assert_eq!(wcode, 0, "wasm exited {wcode}, out={wout}");
    assert_eq!(wout, expected, "wasm stdout mismatch");
    assert_eq!(wlive, 0, "wasm leaked {wlive} allocations");

    let ast = parse_source("arena_rc.gob", &wasm_src).expect("parse ok");
    let typed = check_program("arena_rc.gob", &wasm_src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 must pass");

    let native_src = format!(
        r#"{uses}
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
  if after != before {{
    Console::println("NATIVE_LEAK={{after - before}}");
  }} else {{
    Console::println("NATIVE_ZERO_LEAK");
  }}
}}
"#
    );
    let bin = gob_binary();
    let dir = fresh_temp_dir("lifecycle");
    let file = dir.join("lifecycle.gob");
    fs::write(&file, native_src).unwrap();
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "native failed:\nstdout={stdout}\nstderr={stderr}"
    );
    assert_eq!(stdout, format!("{expected}NATIVE_ZERO_LEAK\n"));
    let _ = fs::remove_dir_all(&dir);
}
