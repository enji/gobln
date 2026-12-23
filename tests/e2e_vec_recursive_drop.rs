//! Core Wasm & Native LLVM regression tests for recursive `Vec` element RC drop:
//! - `Vec[String]` (120+ pushes/reallocs, mixed static/heap, empty, `with_capacity`+`pop`, CoW `set`, `append` unique/shared/self, `string.lines`)
//! - `Vec[StructPtr]` / tuples (non-RC `(usize, usize, i64)` + `grid.entries().filter()`, RC-bearing `(String, i64)` and `(String, Vec[i64])`)
//! - `Vec[EnumPtr]` (`Option[String]`, `Result[String, String]`, `Option[i64]`)
//! - `Vec[Vec[String]]` (nested containers including empty inner `Vec`s)
//! - `Vec[FnPtr]` (Tier 2 regression: named `fn` + zero-capture lambda + capturing closures with heap `String` & `Vec[i64]`, called & uncalled)
//! - `Vec[primitive]` (`i64`, `f64`, `bool`, `usize` containing pointer-like numbers)
//! - Pipeline & ownership synergy (`unfold`/`scan` -> `.collect()`, helper return, struct field, Tier 2 closure capture)
//! - Verifies BOTH Core Wasm (`__gob_live_allocs == 0`) AND Native LLVM (`gob_get_live_allocs()` delta == 0).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{IrModule, lower_program};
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
  let dir = std::env::temp_dir().join(format!("gobln_vec_rc_{tag}_{}_{id}", std::process::id()));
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

fn compile_ir(src: &str) -> IrModule {
  let ast = parse_source("test.gob", src).expect("parse ok");
  let typed = check_program("test.gob", src, &ast).unwrap_or_else(|e| panic!("typeck failed: {e:?}"));
  lower_program(&typed)
}

fn run_wasm_checked(src: &str) -> (i32, String, i32) {
  let ir = compile_ir(src);
  let wasm_bytes = emit_wasm(&ir);
  wasmparser::Validator::new()
    .validate_all(&wasm_bytes)
    .expect("emitted .wasm must pass wasmparser validation");

  let engine = Engine::default();
  let module = Module::new(&engine, &wasm_bytes).expect("wasmtime load");
  let mut linker = Linker::new(&engine);
  linker
    .func_wrap(
      "wasi_snapshot_preview1",
      "proc_exit",
      |_caller: Caller<'_, Vec<u8>>, code: i32| -> Result<(), wasmtime::Error> {
        Err(wasmtime::Error::new(ProcExit(code)))
      },
    )
    .expect("proc_exit");
  linker
    .func_wrap(
      "wasi_snapshot_preview1",
      "fd_write",
      |mut caller: Caller<'_, Vec<u8>>, _fd: i32, iovs: i32, iovs_len: i32, nwritten: i32| -> i32 {
        let mem = caller.get_export("memory").and_then(|e| e.into_memory()).unwrap();
        let mut total = 0u32;
        for i in 0..iovs_len {
          let base = (iovs + i * 8) as usize;
          let mut buf = [0u8; 8];
          mem.read(&caller, base, &mut buf).unwrap();
          let ptr = u32::from_le_bytes(buf[0..4].try_into().unwrap()) as usize;
          let len = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
          let mut data = vec![0u8; len];
          mem.read(&caller, ptr, &mut data).unwrap();
          caller.data_mut().extend_from_slice(&data);
          total += len as u32;
        }
        mem.write(&mut caller, nwritten as usize, &total.to_le_bytes()).unwrap();
        0
      },
    )
    .expect("fd_write");

  let mut store = Store::new(&engine, Vec::new());
  let instance = linker.instantiate(&mut store, &module).expect("instantiate");
  let start = instance.get_typed_func::<(), ()>(&mut store, "_start").expect("_start");
  let live_fn = instance
    .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
    .expect("__gob_live_allocs");
  let code = match start.call(&mut store, ()) {
    Ok(()) => 0,
    Err(err) => match err.downcast_ref::<ProcExit>() {
      Some(ProcExit(c)) => *c,
      None => panic!("wasmtime trapped unexpectedly: {err:?}"),
    },
  };
  let live = live_fn.call(&mut store, ()).expect("live_allocs");
  let stdout = String::from_utf8(store.into_data()).expect("utf8 stdout");
  (code, stdout, live)
}

fn verify_llvm_and_run_native(tag: &str, uses: &str, body_and_helpers: &str, expected_stdout: &str) {
  let wasm_src = format!("{uses}\n{body_and_helpers}\nfn main() with(Console) {{ run_all(); }}\n");
  let (code, wasm_out, live) = run_wasm_checked(&wasm_src);
  assert_eq!(code, 0, "`{tag}` wasm exited with {code}, stdout:\n{wasm_out}");
  assert_eq!(wasm_out, expected_stdout, "`{tag}` wasm stdout mismatch");
  assert_eq!(live, 0, "`{tag}` wasm leaked {live} allocations");

  let ir = compile_ir(&wasm_src);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 verifier must pass");

  let native_src = format!(
    r#"{uses}
extern "C" {{
  fn gob_get_live_allocs() -> i64;
}}
{body_and_helpers}
fn main() with(Console, Ffi) {{
  let before = gob_get_live_allocs();
  run_all();
  let after = gob_get_live_allocs();
  if after != before {{
    Console.println("NATIVE_LEAK={{after - before}}");
  }} else {{
    Console.println("NATIVE_ZERO_LEAK");
  }}
}}
"#
  );
  let bin = gob_binary();
  let dir = fresh_temp_dir(tag);
  let file = dir.join(format!("{tag}.gob"));
  fs::write(&file, &native_src).expect("write source");
  let out = Command::new(bin)
    .args(["run", "--no-cache", "--target", "native"])
    .arg(&file)
    .output()
    .expect("run gob native");
  let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
  let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
  assert!(
    out.status.success(),
    "native `{tag}` failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
  );
  let expected_native = format!("{expected_stdout}NATIVE_ZERO_LEAK\n");
  assert_eq!(stdout, expected_native, "`{tag}` native stdout/leak mismatch");
  let _ = fs::remove_dir_all(&dir);
}

#[test]
fn vec_string_realloc_mixed_pop_cow_set_append_and_lines() {
  let uses = "use std.testing.assert;";
  let src = r#"
fn run_all() with(Console) {
  // 1. 120+ heap-allocated interpolated Strings (multiple reallocations)
  let big = (0..120).fold(vec.new[String](), |xs, i| vec.push(xs, "item_{i}_payload"));
  assert(len(big) == 120);
  assert(big[0] == "item_0_payload");
  assert(big[119] == "item_119_payload");

  // 2. Mixed static/immortal literals and heap Strings
  let mixed: Vec[String] = ["static_a", "heap_{1}", "static_b", "heap_{2}"];
  assert(len(mixed) == 4 && mixed[0] == "static_a" && mixed[3] == "heap_2");

  // 3. Empty + with_capacity (len < cap) + pop retaining popped String past Vec drop
  let empty_s: Vec[String] = [];
  assert(len(empty_s) == 0);
  let popped = {
    let v0 = vec.with_capacity[String](16usize);
    let v1 = vec.push(v0, "first_{10}");
    let v2 = vec.push(v1, "kept_{42}");
    let (v3, p) = vec.pop(v2);
    assert(len(v3) == 1);
    match p {
      Some(s) -> s,
      None -> "",
    }
  };
  assert(popped == "kept_42");

  // 4. Shared Vec[String] CoW + set overwrite + unique in-place set + swap + reverse
  let base: Vec[String] = ["zero_{0}", "one_{1}", "two_{2}", "three_{3}"];
  let replaced = vec.set(base, 1usize, "ONE_NEW_{99}");
  assert(base[1] == "one_1" && replaced[1] == "ONE_NEW_99");
  let replaced2 = vec.set(replaced, 1usize, "ONE_NEW2_{100}");
  let swapped = vec.swap(replaced2, 0usize, 3usize);
  let revd = vec.reverse(swapped);
  assert(revd[0] == "zero_0" && revd[2] == "ONE_NEW2_100");
  assert(len(base) == 4 && base[3] == "three_3");

  // 5. Append: unique ys (move), shared ys (CoW), and self-append (v, v)
  let a: Vec[String] = ["a_{1}", "a_{2}"];
  let b: Vec[String] = ["b_{3}", "b_{4}"];
  let ab = vec.append(a, b);
  assert(len(ab) == 4 && ab[2] == "b_3");

  let s_src: Vec[String] = ["sh_{1}", "sh_{2}"];
  let s_dst = vec.append(vec.push(vec.new[String](), "hd_{0}"), s_src);
  assert(len(s_dst) == 3 && len(s_src) == 2 && s_src[0] == "sh_1");

  let self_v: Vec[String] = ["dup_{7}", "dup_{8}"];
  let doubled = vec.append(self_v, self_v);
  assert(len(doubled) == 4 && doubled[0] == "dup_7" && doubled[3] == "dup_8");

  // 6. string.lines returns properly tagged Vec[String]
  let lns = string.lines("alpha\nbeta_{5}\ngamma");
  assert(len(lns) == 3 && lns[1] == "beta_5");

  // 7. Slice to Vec preserves tag and RC
  let sl = vec.slice(ab, 1usize, 3usize);
  let detached = slice.to_vec(sl);
  assert(len(detached) == 2 && detached[0] == "a_2" && detached[1] == "b_3");

  Console.println("vec_string_ok");
}
"#;
  verify_llvm_and_run_native("vec_string", uses, src, "vec_string_ok\n");
}

#[test]
fn vec_structs_tuples_enums_nested_vecs_fnptr_and_primitives() {
  let uses = "use std.collections.grid;\nuse std.testing.assert;";
  let src = r#"
type Holder = (name: String, nums: Vec[i64]);

fn add_one(x: i64) -> i64 {
  x + 1
}

fn make_holder(tag: String) -> Holder {
  let xs = (0..5).map(|k| k * 2).collect();
  Holder(name: tag, nums: xs)
}

fn make_strings(n: i64) -> Vec[String] {
  (0..n).map(|i| "ret_{i}").collect()
}

fn run_all() with(Console) {
  // 1. Boxed non-RC tuple Vec[(usize, usize, i64)] + grid.entries().filter()
  let tuples = (0..20usize).map(|i| (i, i + 1usize, i as i64)).collect();
  assert(len(tuples) == 20);
  let g = grid.new(3, 2, 0).(grid.set)(1, 0, 5).(grid.set)(2, 1, 7);
  let ge = g.entries().filter(|(_, _, v)| v > 0);
  assert(len(ge) == 2);

  // 2. RC-bearing tuple Vec[(String, i64)] and Vec[(String, Vec[i64])] (100+ items)
  let pairs = (0..105).map(|i| ("p_{i}", i)).collect();
  assert(len(pairs) == 105);
  let nested_pairs = (0..105).map(|i| ("np_{i}", [i, i + 1, i + 2])).collect();
  assert(len(nested_pairs) == 105);
  let holders = (0..30).map(|i| make_holder("h_{i}")).collect();
  assert(len(holders) == 30);

  // 3. Vec[EnumPtr]: Option[String], Result[String, String], Option[i64]
  let opts: Vec[Option[String]] = (0..40).map(|i| {
    if i % 2 == 0 { Some("opt_{i}") } else { None }
  }).collect();
  assert(len(opts) == 40);
  let ress: Vec[Result[String, String]] = (0..40).map(|i| {
    if i % 2 == 0 { Ok("ok_{i}") } else { Err("err_{i}") }
  }).collect();
  assert(len(ress) == 40);
  let opt_i64: Vec[Option[i64]] = [Some(16), None, Some(1024), Some(-1)];
  assert(len(opt_i64) == 4);

  // 4. Nested Vec[Vec[String]] including empty inner Vecs
  let matrix: Vec[Vec[String]] = (0..25).map(|i| {
    if i % 5 == 0 {
      vec.new[String]()
    } else {
      ["r{i}_a", "r{i}_b", "r{i}_c"]
    }
  }).collect();
  assert(len(matrix) == 25);

  // 5. Tier 2 regression: Vec[FnPtr] mixing named fn, zero-capture lambda, and capturing closures
  let prefix = "pfx_{9}";
  let cap_vec = [10, 20, 30];
  let fns: Vec[fn(i64) -> i64] = [
    add_one,
    |x| x * 2,
    |x| x + (len(prefix) as i64) + cap_vec[1],
    |x| x + (len(prefix) as i64),
  ];
  let r0 = match vec.get(fns, 0usize) { Some(f) -> f(5), None -> 0 };
  let r1 = match vec.get(fns, 1usize) { Some(f) -> f(5), None -> 0 };
  let r2 = match vec.get(fns, 2usize) { Some(f) -> f(5), None -> 0 };
  assert(r0 == 6 && r1 == 10 && r2 == 5 + (len(prefix) as i64) + 20);
  // Dropped uncalled Vec[FnPtr]
  let uncalled: Vec[fn(i64) -> i64] = [
    add_one,
    |x| x + (len("cap_{123}") as i64) + ([1, 2, 3])[0],
  ];
  assert(len(uncalled) == 2);

  // 6. Primitive Vecs with pointer-like numbers (never passed to rc_dec)
  let pi64: Vec[i64] = [0, 16, 1024, -1, 4096];
  let pf64: Vec[f64] = [0.0, 16.0, -1.0, 4096.5];
  let pbool: Vec[bool] = [true, false, true, true];
  let pusize: Vec[usize] = [0usize, 16usize, 1024usize, 4096usize];
  assert(len(pi64) == 5 && len(pf64) == 4 && len(pbool) == 4 && len(pusize) == 4);

  // 7. Helper return + struct field + Tier 2 closure capture + unfold/scan `.collect()`
  let ret_v = make_strings(15);
  assert(len(ret_v) == 15);
  let captured_cb: fn(usize) -> usize = |idx| len(ret_v[idx]);
  assert(captured_cb(3usize) == 5);
  let scanned = (1..=10).scan("s".to_string(), |acc, k| "{acc}{k}").collect();
  let unfolded = unfold(0, |n| if n >= 10 { None } else { Some(("u_{n}", n + 1)) }).collect();
  assert(len(scanned) == 10 && len(unfolded) == 10);

  Console.println("vec_all_ok");
}
"#;
  verify_llvm_and_run_native("vec_all", uses, src, "vec_all_ok\n");
}
