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
    let typed =
        check_program("test.gob", src, &ast).unwrap_or_else(|e| panic!("typeck failed: {e:?}"));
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
            |mut caller: Caller<'_, Vec<u8>>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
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
                mem.write(&mut caller, nwritten as usize, &total.to_le_bytes())
                    .unwrap();
                0
            },
        )
        .expect("fd_write");

    let mut store = Store::new(&engine, Vec::new());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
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

fn verify_llvm_and_run_native(
    tag: &str,
    uses: &str,
    body_and_helpers: &str,
    expected_stdout: &str,
) {
    let wasm_src =
        format!("{uses}\n{body_and_helpers}\nfn main() with(Console) {{ run_all(); }}\n");
    let (code, wasm_out, live) = run_wasm_checked(&wasm_src);
    assert_eq!(
        code, 0,
        "`{tag}` wasm exited with {code}, stdout:\n{wasm_out}"
    );
    assert_eq!(wasm_out, expected_stdout, "`{tag}` wasm stdout mismatch");
    assert_eq!(live, 0, "`{tag}` wasm leaked {live} allocations");

    let ir = compile_ir(&wasm_src);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 verifier must pass");

    let native_src = format!(
        r#"{uses}
extern "C" {{
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
}}
{body_and_helpers}
fn main() with(Console, Ffi) {{
  if gob_alloc_telemetry_enabled() != 1i32 {{
    Console::println("TELEMETRY_DISABLED");
  }} else {{
    let before = gob_get_live_allocs();
    run_all();
    let after = gob_get_live_allocs();
    if after != before {{
      Console::println("NATIVE_LEAK={{after - before}}");
    }} else {{
      Console::println("NATIVE_ZERO_LEAK");
    }}
  }}
}}
"#
    );
    let bin = gob_binary();
    let dir = fresh_temp_dir(tag);
    let file = dir.join(format!("{tag}.gob"));
    fs::write(&file, &native_src).expect("write source");
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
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
    assert_eq!(
        stdout, expected_native,
        "`{tag}` native stdout/leak mismatch"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn vec_string_realloc_mixed_pop_cow_set_append_and_lines() {
    let uses = "use std::testing::assert;";
    let src = r#"
fn run_all() with(Console) {
  // 1. 120+ heap-allocated interpolated Strings (multiple reallocations)
  let big = (0..120).fold(vec::new[String](), |xs, i| vec::push(xs, "item_{i}_payload"));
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
    let v0 = vec::with_capacity[String](16usize);
    let v1 = vec::push(v0, "first_{10}");
    let v2 = vec::push(v1, "kept_{42}");
    let (v3, p) = vec::pop(v2);
    assert(len(v3) == 1);
    match p {
      Some(s) -> s,
      None -> "",
    }
  };
  assert(popped == "kept_42");

  // 4. Shared Vec[String] CoW + set overwrite + unique in-place set + swap + reverse
  let base: Vec[String] = ["zero_{0}", "one_{1}", "two_{2}", "three_{3}"];
  let replaced = vec::set(base, 1usize, "ONE_NEW_{99}");
  assert(base[1] == "one_1" && replaced[1] == "ONE_NEW_99");
  let replaced2 = vec::set(replaced, 1usize, "ONE_NEW2_{100}");
  let swapped = vec::swap(replaced2, 0usize, 3usize);
  let revd = vec::reverse(swapped);
  assert(revd[0] == "zero_0" && revd[2] == "ONE_NEW2_100");
  assert(len(base) == 4 && base[3] == "three_3");

  // 5. Append: unique ys (move), shared ys (CoW), and self-append (v, v)
  let a: Vec[String] = ["a_{1}", "a_{2}"];
  let b: Vec[String] = ["b_{3}", "b_{4}"];
  let ab = vec::append(a, b);
  assert(len(ab) == 4 && ab[2] == "b_3");

  let s_src: Vec[String] = ["sh_{1}", "sh_{2}"];
  let s_dst = vec::append(vec::push(vec::new[String](), "hd_{0}"), s_src);
  assert(len(s_dst) == 3 && len(s_src) == 2 && s_src[0] == "sh_1");

  let self_v: Vec[String] = ["dup_{7}", "dup_{8}"];
  let doubled = vec::append(self_v, self_v);
  assert(len(doubled) == 4 && doubled[0] == "dup_7" && doubled[3] == "dup_8");

  // 6. string::lines returns properly tagged Vec[String]
  let lns = string::lines("alpha\nbeta_{5}\ngamma");
  assert(len(lns) == 3 && lns[1] == "beta_5");

  // 7. Slice to Vec preserves tag and RC
  let sl = vec::slice(ab, 1usize, 3usize);
  let detached = slice::to_vec(sl);
  assert(len(detached) == 2 && detached[0] == "a_2" && detached[1] == "b_3");

  Console::println("vec_string_ok");
}
"#;
    verify_llvm_and_run_native("vec_string", uses, src, "vec_string_ok\n");
}

#[test]
fn vec_structs_tuples_enums_nested_vecs_fnptr_and_primitives() {
    let uses = "use std::collections::grid;\nuse std::testing::assert;";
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
  // 1. Boxed non-RC tuple Vec[(usize, usize, i64)] + grid::entries().filter()
  let tuples = (0..20usize).map(|i| (i, i + 1usize, i as i64)).collect();
  assert(len(tuples) == 20);
  let g = grid::new(3, 2, 0).(grid::set)(1, 0, 5).(grid::set)(2, 1, 7);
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
      vec::new[String]()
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
  let r0 = match vec::get(fns, 0usize) { Some(f) -> f(5), None -> 0 };
  let r1 = match vec::get(fns, 1usize) { Some(f) -> f(5), None -> 0 };
  let r2 = match vec::get(fns, 2usize) { Some(f) -> f(5), None -> 0 };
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

  Console::println("vec_all_ok");
}
"#;
    verify_llvm_and_run_native("vec_all", uses, src, "vec_all_ok\n");
}

#[test]
fn vec_thunk_cow_append_slice_and_effect_dict_recursive_drop() {
    let uses = "use std::testing::assert;";
    let src = r#"
type Holder = (name: String, nums: Vec[i64]);

effect Ask {
  fn get() -> i64;
}

fn make_holder(tag: String, k: i64) -> Holder {
  Holder(name: tag, nums: [k, k + 1, k + 2])
}

fn run_effect_dict_rc(i: i64) -> i64 {
  let s = "eff_{i}_payload";
  let v = [i, i + 10, i + 20];
  let nested = (s, v);
  handle {
    let a = Ask::get();
    a + (len(nested.0) as i64) + nested.1[1]
  } {
    Ask::get() -> resume((len(nested.0) as i64) + nested.1[0] + nested.1[2])
  }
}

fn run_all() with(Console) {
  // 1. Thunk-tagged Vec[StructPtr] CoW set, shared append, self-append, slice::to_vec
  let hbase: Vec[Holder] = [make_holder("a_{1}", 1), make_holder("b_{2}", 2), make_holder("c_{3}", 3)];
  let hrep = vec::set(hbase, 1usize, make_holder("B_NEW_{9}", 9));
  assert(hbase[1].name == "b_2" && hrep[1].name == "B_NEW_9");
  let hrep2 = vec::set(hrep, 2usize, make_holder("C_NEW_{8}", 8));
  let hshared = vec::append(vec::push(vec::new[Holder](), make_holder("hd_{0}", 0)), hbase);
  assert(len(hshared) == 4 && hbase[0].name == "a_1");
  let hself_src: Vec[Holder] = [make_holder("d_{4}", 4), make_holder("e_{5}", 5)];
  let hself = vec::append(hself_src, hself_src);
  assert(len(hself) == 4 && hself[0].name == "d_4" && hself[3].name == "e_5");
  let hslice = vec::slice(hrep2, 0usize, 2usize);
  let hdet = slice::to_vec(hslice);
  assert(len(hdet) == 2 && hdet[1].name == "B_NEW_9");

  // 2. Thunk-tagged Vec[EnumPtr] CoW set (Some <-> None), shared append, self-append, slice::to_vec
  let ebase: Vec[Option[String]] = [Some("oa_{1}"), None, Some("oc_{3}")];
  let erep1 = vec::set(ebase, 0usize, None);
  let erep2 = vec::set(erep1, 1usize, Some("ob_new_{2}"));
  assert(match ebase[0] { Some(s) -> s, None -> "" } == "oa_1");
  assert(match erep2[0] { Some(s) -> s, None -> "none" } == "none");
  assert(match erep2[1] { Some(s) -> s, None -> "" } == "ob_new_2");
  let eshared = vec::append([Some("ehd_{0}")], ebase);
  assert(len(eshared) == 4);
  let eself_src: Vec[Option[String]] = [Some("es_{1}"), None];
  let eself = vec::append(eself_src, eself_src);
  assert(len(eself) == 4);
  let eslice = vec::slice(erep2, 1usize, 3usize);
  let edet = slice::to_vec(eslice);
  let ed0 = match edet[0] { Some(s) -> s, None -> "" };
  let ed1 = match edet[1] { Some(s) -> s, None -> "" };
  assert(len(edet) == 2 && ed0 == "ob_new_2" && ed1 == "oc_3");

  // 3. EffectDict RC capture: 1 call vs 5 calls (must leak 0 on both targets!)
  let e1 = run_effect_dict_rc(1);
  let e5 = (0..5).fold(0, |acc, i| acc + run_effect_dict_rc(i));
  assert(e1 > 0 && e5 > e1);

  Console::println("vec_thunk_eff_ok");
}
"#;
    verify_llvm_and_run_native("vec_thunk_eff", uses, src, "vec_thunk_eff_ok\n");
}

#[test]
fn map_and_sorted_map_keys_vals_no_uaf_after_drop() {
    let uses = "use std::collections::sorted_map;\nuse std::testing::assert;";
    let src = r#"
type Boxed = (label: String, nums: Vec[i64]);

fn make_boxed(tag: String, k: i64) -> Boxed {
  Boxed(label: tag, nums: [k, k + 1])
}

fn check_map_keys_vals() -> i64 {
  let m0 = map::new[String, String]();
  let m1 = map::insert(m0, "k_{1}", "v_{1}");
  let m2 = map::insert(m1, "k_{2}", "v_{2}");
  let ks = map::keys(m2);
  let vs = map::values(m2);
  let kl = len(ks) + len(vs);
  // Force ks/vs to drop while m2 stays live (verifies RcInc prevents UAF on m2 reads!)
  let got1 = match map::get(m2, "k_1") { Some(v) -> v, None -> "" };
  let got2 = match map::get(m2, "k_2") { Some(v) -> v, None -> "" };
  assert(got1 == "v_1" && got2 == "v_2");

  // RC-bearing StructPtr values in Map
  let bm0 = map::new[String, Boxed]();
  let bm1 = map::insert(bm0, "b_{1}", make_boxed("lbl_{1}", 10));
  let bm2 = map::insert(bm1, "b_{2}", make_boxed("lbl_{2}", 20));
  let bvs = map::values(bm2);
  assert(len(bvs) == 2 && bvs[0].label == "lbl_1");
  let bg = match map::get(bm2, "b_2") { Some(b) -> b.label, None -> "" };
  assert(bg == "lbl_2");

  // RC-bearing EnumPtr values in Map
  let em0 = map::new[String, Option[String]]();
  let em1 = map::insert(em0, "e_{1}", Some("ev_{1}"));
  let em2 = map::insert(em1, "e_{2}", None);
  let evs = map::values(em2);
  assert(len(evs) == 2);
  let eg = match map::get(bm2, "b_1") { Some(b) -> b.nums[1], None -> 0 };
  let e1 = match map::get(em2, "e_1") {
    Some(opt) -> match opt { Some(s) -> s, None -> "" },
    None -> "",
  };
  assert(e1 == "ev_1");

  // SortedMap[String, i64].keys() dropped while sm stays live (no UAF!)
  let sm0 = sorted_map::new[String, i64]();
  let sm1 = sorted_map::insert(sm0, "beta_{2}", 20);
  let sm2 = sorted_map::insert(sm1, "alpha_{1}", 10);
  let sks = sorted_map::keys(sm2);
  assert(len(sks) == 2 && sks[0] == "alpha_1" && sks[1] == "beta_2");
  let sv = match sorted_map::get(sm2, "alpha_1") { Some(v) -> v, None -> 0 };
  assert(sv == 10);
  (kl as i64) + eg + sv
}

fn run_all() with(Console) {
  let r = check_map_keys_vals();
  assert(r == 25);
  Console::println("map_smap_uaf_ok");
}
"#;
    verify_llvm_and_run_native("map_smap_uaf", uses, src, "map_smap_uaf_ok\n");
}

#[test]
fn map_lifecycle_rc_drop_overwrite_remove_cow_and_nesting() {
    let uses = "use std::testing::assert;";
    let src = r#"
type Holder = (name: String, nums: Vec[i64]);

fn make_holder(tag: String, k: i64) -> Holder {
  Holder(name: tag, nums: [k, k + 1, k + 2])
}

fn run_all() with(Console) {
  // 1. 105+ entries forcing multiple rehashes & grows (mixed static/heap literals)
  let m0 = map::insert(map::new[String, String](), "static_k", "static_v");
  let big = (0..105).fold(m0, |m, i| map::insert(m, "mk_{i}", "mv_{i}_payload"));
  assert(len(big) == 106);

  // 2. Distinct equal heap key overwrite, distinct heap val overwrite, and self-overwrite
  let k_dup = "mk_{42}";
  let ov1 = map::insert(big, k_dup, "OVERWRITTEN_{42}");
  assert(len(ov1) == 106);
  let same_v = "self_val_{7}";
  let ov2 = map::insert(ov1, "mk_{7}", same_v);
  let ov3 = map::insert(ov2, "mk_{7}", same_v);
  assert(same_v == "self_val_7");
  assert(match map::get(ov3, "mk_42") { Some(v) -> v, None -> "" } == "OVERWRITTEN_42");
  assert(match map::get(ov3, "mk_7") { Some(v) -> v, None -> "" } == "self_val_7");

  // 3. Remove present keys (tombstones), remove missing key, remove all & reinsert
  let rm1 = map::remove(ov3, "mk_10");
  let rm2 = map::remove(rm1, "mk_11");
  let rm3 = map::remove(rm2, "missing_key_{999}");
  assert(len(rm3) == 104);
  assert(match map::get(rm3, "mk_10") { Some(_) -> false, None -> true });

  let small0 = map::insert(map::insert(map::new[String, String](), "a_{1}", "va_{1}"), "b_{2}", "vb_{2}");
  let emptied = map::remove(map::remove(small0, "a_1"), "b_2");
  assert(len(emptied) == 0);
  let refilled = map::insert(emptied, "c_{3}", "vc_{3}");
  assert(len(refilled) == 1 && match map::get(refilled, "c_3") { Some(v) -> v, None -> "" } == "vc_3");

  // 4. CoW branch (rc > 1) on insert and remove — original stays intact!
  let base = map::insert(map::insert(map::new[String, String](), "x_{1}", "vx_{1}"), "y_{2}", "vy_{2}");
  let br_ins = map::insert(base, "x_{1}", "vx_new_{9}");
  let br_rm = map::remove(base, "y_2");
  assert(match map::get(base, "x_1") { Some(v) -> v, None -> "" } == "vx_1");
  assert(match map::get(base, "y_2") { Some(v) -> v, None -> "" } == "vy_2");
  assert(match map::get(br_ins, "x_1") { Some(v) -> v, None -> "" } == "vx_new_9");
  assert(len(br_rm) == 1);

  // 5. RC value varieties: Vec[i64], Holder (StructPtr), Option[String] (EnumPtr)
  let mv = (0..25).fold(map::new[String, Vec[i64]](), |m, i| map::insert(m, "vk_{i}", [i, i + 1]));
  let mh = (0..25).fold(map::new[String, Holder](), |m, i| map::insert(m, "hk_{i}", make_holder("h_{i}", i)));
  let me = (0..25).fold(map::new[String, Option[String]](), |m, i| {
    let v: Option[String] = if i % 2 == 0 { Some("ev_{i}") } else { None };
    map::insert(m, "ek_{i}", v)
  });
  let mh2 = map::insert(mh, "hk_{5}", make_holder("h_new_{5}", 55));
  let me2 = map::insert(me, "ek_{4}", None);
  assert(len(mv) == 25 && len(mh2) == 25 && len(me2) == 25);

  // 6. Nested Map[String, Map[String, String]] and Vec[Map[String, String]]
  let outer = (0..10).fold(map::new[String, Map[String, String]](), |m, i| {
    let inner = map::insert(map::insert(map::new[String, String](), "ik_{i}_a", "iv_{i}_a"), "ik_{i}_b", "iv_{i}_b");
    map::insert(m, "ok_{i}", inner)
  });
  let outer2 = map::remove(outer, "ok_3");
  assert(len(outer2) == 9);
  let vmaps: Vec[Map[String, String]] = (0..8).map(|i| {
    map::insert(map::new[String, String](), "vm_{i}", "vv_{i}")
  }).collect();
  assert(len(vmaps) == 8);

  // 7. keys()/values() dropped after Map drops
  let (dks, dvs) = {
    let tmp = map::insert(map::insert(map::new[String, String](), "tk_{1}", "tv_{1}"), "tk_{2}", "tv_{2}");
    (map::keys(tmp), map::values(tmp))
  };
  assert(len(dks) == 2 && len(dvs) == 2 && dks[0] == "tk_1" && dvs[1] == "tv_2");

  // 8. Primitive Map[i64, i64] with pointer-like integers (tag == 0, never rc_dec'd)
  let pm = map::insert(map::insert(map::insert(map::new[i64, i64](), 16, 1024), -1, 4096), 0, 2048);
  let pm2 = map::remove(pm, 16);
  assert(len(pm2) == 2);

  Console::println("map_lifecycle_ok");
}
"#;
    verify_llvm_and_run_native("map_lifecycle", uses, src, "map_lifecycle_ok\n");
}

#[test]
fn sorted_map_lifecycle_rc_drop_overwrite_cow_nesting_and_withdata12() {
    let uses = "use std::collections::sorted_map;\nuse std::collections::bitset;\nuse std::testing::assert;";
    let src = r#"
type Holder = (name: String, nums: Vec[i64]);

fn make_holder(tag: String, k: i64) -> Holder {
  Holder(name: tag, nums: [k, k + 1, k + 2])
}

fn run_all() with(Console) {
  // 1. 105+ entries forcing grows and shifts (mixed static/heap literals)
  let sm0 = sorted_map::insert(sorted_map::new[String, String](), "static_k", "static_v");
  let big = (0..105).fold(sm0, |m, i| sorted_map::insert(m, "sk_{i}", "sv_{i}_payload"));
  assert(len(big) == 106);

  // 2. Distinct equal heap key overwrite, distinct heap val overwrite, and self-overwrite
  let ov1 = sorted_map::insert(big, "sk_{42}", "OVERWRITTEN_{42}");
  let same_v = "sm_self_{7}";
  let ov2 = sorted_map::insert(ov1, "sk_{7}", same_v);
  let ov3 = sorted_map::insert(ov2, "sk_{7}", same_v);
  assert(len(ov3) == 106 && same_v == "sm_self_7");
  assert(match sorted_map::get(ov3, "sk_42") { Some(v) -> v, None -> "" } == "OVERWRITTEN_42");
  assert(match sorted_map::get(ov3, "sk_7") { Some(v) -> v, None -> "" } == "sm_self_7");

  // 3. CoW branch (rc > 1) — original stays intact!
  let base = sorted_map::insert(sorted_map::insert(sorted_map::new[String, String](), "a_{1}", "va_{1}"), "b_{2}", "vb_{2}");
  let br = sorted_map::insert(base, "a_{1}", "va_new_{9}");
  assert(match sorted_map::get(base, "a_1") { Some(v) -> v, None -> "" } == "va_1");
  assert(match sorted_map::get(br, "a_1") { Some(v) -> v, None -> "" } == "va_new_9");

  // 4. RC value varieties: Vec[i64], Holder (StructPtr), Option[String] (EnumPtr)
  let smv = (0..20).fold(sorted_map::new[String, Vec[i64]](), |m, i| sorted_map::insert(m, "vk_{i}", [i, i + 1]));
  let smh = (0..20).fold(sorted_map::new[String, Holder](), |m, i| sorted_map::insert(m, "hk_{i}", make_holder("h_{i}", i)));
  let sme = (0..20).fold(sorted_map::new[String, Option[String]](), |m, i| {
    let v: Option[String] = if i % 2 == 0 { Some("ev_{i}") } else { None };
    sorted_map::insert(m, "ek_{i}", v)
  });
  let smh2 = sorted_map::insert(smh, "hk_{5}", make_holder("h_new_{5}", 55));
  let sme2 = sorted_map::insert(sme, "ek_{4}", None);
  assert(len(smv) == 20 && len(smh2) == 20 && len(sme2) == 20);

  // 5. Nested SortedMap, Vec[SortedMap], and Map[String, SortedMap]
  let outer = (0..8).fold(sorted_map::new[String, sorted_map::SortedMap[String, String]](), |m, i| {
    let inner = sorted_map::insert(sorted_map::new[String, String](), "ik_{i}", "iv_{i}");
    sorted_map::insert(m, "ok_{i}", inner)
  });
  assert(len(outer) == 8);
  let vsmaps: Vec[sorted_map::SortedMap[String, String]] = (0..6).map(|i| {
    sorted_map::insert(sorted_map::new[String, String](), "vs_{i}", "vv_{i}")
  }).collect();
  assert(len(vsmaps) == 6);
  let msmap = (0..6).fold(map::new[String, sorted_map::SortedMap[String, String]](), |m, i| {
    let inner = sorted_map::insert(sorted_map::new[String, String](), "mi_{i}", "mv_{i}");
    map::insert(m, "mk_{i}", inner)
  });
  assert(len(msmap) == 6);

  // 6. keys() and min_key() retained past SortedMap drop
  let (dks, dmk) = {
    let tmp = sorted_map::insert(sorted_map::insert(sorted_map::new[String, String](), "z_{2}", "vz_{2}"), "a_{1}", "va_{1}");
    (sorted_map::keys(tmp), sorted_map::min_key(tmp))
  };
  assert(len(dks) == 2 && dks[0] == "a_1");
  assert(match dmk { Some(k) -> k, None -> "" } == "a_1");

  // 7. Primitive SortedMap[i64, i64] with pointer-like integers
  let psm = sorted_map::insert(sorted_map::insert(sorted_map::new[i64, i64](), 16, 1024), -1, 4096);
  assert(len(psm) == 2);

  // 8. Heavy interleaved String / BitSet / SortedMap alloc-free cycles (WithDataAt12 isolation)
  let total = (0..60).fold(0usize, |acc, i| {
    let s = "cycle_str_{i}_padding";
    let bs = bitset::new(32usize).set((i % 32) as usize);
    let sm = sorted_map::insert(sorted_map::new[String, String](), "ck_{i}", s);
    let ok = if bs.get((i % 32) as usize) { 1usize } else { 0usize };
    acc + len(sm) + ok
  });
  assert(total == 120usize);

  Console::println("smap_lifecycle_ok");
}
"#;
    verify_llvm_and_run_native("smap_lifecycle", uses, src, "smap_lifecycle_ok\n");
}

#[test]
fn map_and_sorted_map_reject_fn_values() {
    let cases = [
        (
            "map_new_fn_val",
            "fn main() { let _m = map::new[String, fn(i64) -> i64](); }",
            gobln_syntax::diagnostic::E0208_INVALID_OPERATION,
        ),
        (
            "smap_new_fn_val",
            "use std::collections::sorted_map;\nfn main() { let _m = sorted_map::new[String, fn(i64) -> i64](); }",
            gobln_syntax::diagnostic::E0208_INVALID_OPERATION,
        ),
        (
            "map_insert_fn_val",
            "fn f(x: i64) -> i64 { x + 1 }\nfn main() { let m = map::new(); let _m2 = map::insert(m, \"k\", f); }",
            gobln_syntax::diagnostic::E0208_INVALID_OPERATION,
        ),
        (
            "smap_insert_fn_val",
            "use std::collections::sorted_map;\nfn f(x: i64) -> i64 { x + 1 }\nfn main() { let m = sorted_map::new(); let _m2 = sorted_map::insert(m, \"k\", f); }",
            gobln_syntax::diagnostic::E0208_INVALID_OPERATION,
        ),
    ];
    for (name, src, expected_code) in cases {
        let ast = parse_source("neg_map_fn.gob", src).expect("parse ok");
        let errs = check_program("neg_map_fn.gob", src, &ast)
            .expect_err(&format!("case `{name}` must fail"));
        assert!(
            errs.iter().any(|d| d.error_code == expected_code),
            "case `{name}` expected {expected_code}, got {errs:?}"
        );
    }
}

#[test]
fn deque_lifecycle_wraparound_cow_nested_and_primitives() {
    let uses = "use std::collections::deque;\nuse std::testing::assert;";
    let src = r#"
type Holder = (name: String, nums: Vec[i64]);

fn make_holder(tag: String, k: i64) -> Holder {
  Holder(name: tag, nums: [k, k + 1, k + 2])
}

fn run_all() with(Console) {
  // 1. Empty & single-element edge cases
  let empty_d = deque::new[String]();
  assert(len(empty_d) == 0usize);
  let (empty_after, popped_none) = deque::pop_front(empty_d);
  assert(len(empty_after) == 0usize && match popped_none { Some(_) -> false, None -> true });
  let one = deque::push_back(deque::new[String](), "only_{1}");
  let (one_empty, one_val) = deque::pop_back(one);
  assert(len(one_empty) == 0usize);
  assert(match one_val { Some(s) -> s, None -> "" } == "only_1");

  // 2. Forward wraparound stress: alternating push_back / pop_front forcing wrapped head & grows
  let dq0 = deque::push_back(deque::new[String](), "seed_static");
  let dq1 = (0..40).fold(dq0, |d, i| {
    let pushed = deque::push_back(d, "wb_{i}_payload");
    let (popped, _) = deque::pop_front(pushed);
    popped
  });
  // Now wrapped with head > 0; push 60 more to force linearization grow across wraparound
  let dq_grown = (0..60).fold(dq1, |d, i| deque::push_back(d, "grow_b_{i}"));
  assert(len(dq_grown) == 61usize);
  // Pop 10 more to leave wrapped/non-zero head before dropping
  let (dq_drop_wrapped, kept_front) = (0..10).fold((dq_grown, ""), |(d, _), _| {
    let (d2, o) = deque::pop_front(d);
    let s = match o { Some(v) -> v, None -> "" };
    (d2, s)
  });
  assert(len(dq_drop_wrapped) == 51usize && kept_front == "grow_b_8");

  // 3. Reverse wraparound stress: alternating push_front / pop_back + wrapped grow
  let rf0 = deque::push_front(deque::new[String](), "rf_seed");
  let rf1 = (0..40).fold(rf0, |d, i| {
    let pushed = deque::push_front(d, "wf_{i}_payload");
    let (popped, _) = deque::pop_back(pushed);
    popped
  });
  let rf_grown = (0..50).fold(rf1, |d, i| deque::push_front(d, "grow_f_{i}"));
  assert(len(rf_grown) == 51usize);
  let rf_first = match rf_grown.front() { Some(s) -> s, None -> "" };
  let rf_last = match rf_grown.back() { Some(s) -> s, None -> "" };
  assert(rf_first == "grow_f_49" && rf_last == "wf_39_payload");

  // 4. Popped String & read front()/back()/get() retained AFTER Deque drops
  let (pop_kept, read_front, read_mid, read_back) = {
    let t = deque::push_back(deque::push_back(deque::push_back(deque::new[String](), "f_{1}"), "m_{2}"), "b_{3}");
    let rf = match t.front() { Some(s) -> s, None -> "" };
    let rm = match t.get(1usize) { Some(s) -> s, None -> "" };
    let rb = match t.back() { Some(s) -> s, None -> "" };
    let (_, p) = deque::pop_front(t);
    (match p { Some(s) -> s, None -> "" }, rf, rm, rb)
  };
  assert(pop_kept == "f_1" && read_front == "f_1" && read_mid == "m_2" && read_back == "b_3");

  // 5. CoW branch (rc > 1) on push_front, push_back, pop_front, pop_back
  let base = deque::push_back(deque::push_back(deque::push_front(deque::new[String](), "c_{1}"), "c_{2}"), "c_{3}");
  let b_pf = deque::push_front(base, "pf_{0}");
  let b_pb = deque::push_back(base, "pb_{4}");
  let (b_popf, pf_val) = deque::pop_front(base);
  let (b_popb, pb_val) = deque::pop_back(base);
  assert(len(base) == 3usize);
  assert(match base.front() { Some(s) -> s, None -> "" } == "c_1");
  assert(match base.back() { Some(s) -> s, None -> "" } == "c_3");
  assert(match b_pf.front() { Some(s) -> s, None -> "" } == "pf_0");
  assert(match b_pb.back() { Some(s) -> s, None -> "" } == "pb_4");
  assert(len(b_popf) == 2usize && match pf_val { Some(s) -> s, None -> "" } == "c_1");
  assert(len(b_popb) == 2usize && match pb_val { Some(s) -> s, None -> "" } == "c_3");

  // 6. Recursive RC element classes across wraparound + CoW + pop-then-drop
  let dv = (0..20).fold(deque::new[Vec[i64]](), |d, i| deque::push_back(d, [i, i + 1, i + 2]));
  let (dv2, _) = deque::pop_front(dv);
  assert(len(dv2) == 19usize);

  let dh0 = (0..20).fold(deque::new[Holder](), |d, i| {
    if i % 2 == 0 { deque::push_back(d, make_holder("hb_{i}", i)) } else { deque::push_front(d, make_holder("hf_{i}", i)) }
  });
  let dh_cow = deque::push_back(dh0, make_holder("hcow_{99}", 99));
  let (dh_after, h_pop) = deque::pop_front(dh0);
  assert(len(dh_cow) == 21usize && len(dh_after) == 19usize);
  assert(match h_pop { Some(h) -> len(h.nums), None -> 0usize } == 3usize);

  let de = (0..20).fold(deque::new[Option[String]](), |d, i| {
    let v: Option[String] = if i % 2 == 0 { Some("opt_{i}") } else { None };
    deque::push_back(d, v)
  });
  let (de2, e_pop) = deque::pop_front(de);
  assert(len(de2) == 19usize);
  assert(match e_pop { Some(o) -> match o { Some(s) -> s, None -> "" }, None -> "" } == "opt_0");

  // 7. Nested containers: Deque[Deque[String]], Vec[Deque[String]], Map[String, Deque[String]]
  let dd = (0..6).fold(deque::new[deque::Deque[String]](), |outer, i| {
    let inner = deque::push_front(deque::push_back(deque::new[String](), "ib_{i}"), "if_{i}");
    deque::push_back(outer, inner)
  });
  assert(len(dd) == 6usize);
  let vdq: Vec[deque::Deque[String]] = (0..6).map(|i| {
    deque::push_back(deque::new[String](), "vd_{i}")
  }).collect();
  assert(len(vdq) == 6usize);
  let mdq = (0..6).fold(map::new[String, deque::Deque[String]](), |m, i| {
    let d = deque::push_back(deque::new[String](), "md_{i}");
    map::insert(m, "mk_{i}", d)
  });
  assert(len(mdq) == 6usize);

  // 8. Primitive Deques with pointer-like integers (tag == 0, never rc_dec'd)
  let di64 = (0..20).fold(deque::new[i64](), |d, i| deque::push_back(d, if i % 4 == 0 { 16 } else if i % 4 == 1 { 1024 } else if i % 4 == 2 { -1 } else { 4096 }));
  let dusize = deque::push_back(deque::push_front(deque::new[usize](), 16usize), 4096usize);
  let dbool = deque::push_back(deque::push_front(deque::new[bool](), true), false);
  let df64 = deque::push_back(deque::push_front(deque::new[f64](), 16.0), -1.0);
  let di64_cow = deque::push_front(di64, 0);
  assert(len(di64) == 20usize && len(di64_cow) == 21usize && len(dusize) == 2usize && len(dbool) == 2usize && len(df64) == 2usize);

  Console::println("deque_lifecycle_ok");
}
"#;
    verify_llvm_and_run_native("deque_lifecycle", uses, src, "deque_lifecycle_ok\n");
}

#[test]
fn deque_rejects_fn_values() {
    let cases = [
        (
            "deque_new_fn_val",
            "use std::collections::deque;\nfn main() { let _d = deque::new[fn(i64) -> i64](); }",
            gobln_syntax::diagnostic::E0208_INVALID_OPERATION,
        ),
        (
            "deque_push_back_fn_val",
            "use std::collections::deque;\nfn f(x: i64) -> i64 { x + 1 }\nfn main() { let d = deque::new(); let _d2 = deque::push_back(d, f); }",
            gobln_syntax::diagnostic::E0208_INVALID_OPERATION,
        ),
        (
            "deque_push_front_fn_val",
            "use std::collections::deque;\nfn f(x: i64) -> i64 { x + 1 }\nfn main() { let d = deque::new(); let _d2 = deque::push_front(d, f); }",
            gobln_syntax::diagnostic::E0208_INVALID_OPERATION,
        ),
    ];
    for (name, src, expected_code) in cases {
        let ast = parse_source("neg_deque_fn.gob", src).expect("parse ok");
        let errs = check_program("neg_deque_fn.gob", src, &ast)
            .expect_err(&format!("case `{name}` must fail"));
        assert!(
            errs.iter().any(|d| d.error_code == expected_code),
            "case `{name}` expected {expected_code}, got {errs:?}"
        );
    }
}

#[test]
fn non_telemetry_release_runtime_returns_disabled_sentinel() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let build_rt = Command::new("cargo")
        .args(["build", "--offline", "--release", "-p", "gobln-runtime"])
        .current_dir(&manifest_dir)
        .status()
        .expect("build release gobln-runtime");
    assert!(build_rt.success());
    let rt_lib = manifest_dir.join("target/release/libgobln_runtime.a");
    assert!(rt_lib.is_file());

    let src = r#"
extern "C" {
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
  fn gob_get_alloc_count() -> i64;
}

type Pair = (a: i64, b: i64);

fn main() with(Console, Ffi) {
  let p = Pair(a: 20i64, b: 22i64);
  let sum = p.a + p.b;
  let en = gob_alloc_telemetry_enabled();
  let live = gob_get_live_allocs();
  let cnt = gob_get_alloc_count();
  Console::println("{sum}|{en}|{live}|{cnt}");
}
"#;
    let bin = gob_binary();
    let dir = fresh_temp_dir("non_telemetry_release");
    let file = dir.join("check.gob");
    fs::write(&file, src).expect("write source");
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .env("GOBLN_RUNTIME_LIB", &rt_lib)
        .output()
        .expect("run native non-telemetry");
    assert!(
        out.status.success(),
        "non-telemetry run failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim(), "42|0|-1|-1");
}

#[test]
fn direct_deep_struct_alternating_and_recursive_enum_zero_leak() {
    let body = r#"
type S1 = (tag: String, xs: Vec[i64]);
type S2 = (next: S1);
type S3 = (next: S2);
type S4 = (next: S3);
type S5 = (next: S4);

enum AltE1 {
  Leaf(String),
  Empty,
}
type AltS2 = (e: AltE1, tag: String);
enum AltE3 {
  Wrap(AltS2),
  None,
}
type AltS4 = (e: AltE3, nums: Vec[i64]);

enum ListNode {
  Cons(i64, String, ListNode),
  Nil,
}

fn build_s4(i: i64, flag: bool) -> S4 {
  if flag {
    S4(next: S3(next: S2(next: S1(tag: "s4-a-{i}", xs: vec::from_array([i, i + 1])))))
  } else {
    S4(next: S3(next: S2(next: S1(tag: "s4-b-{i}", xs: vec::from_array([i + 2, i + 3])))))
  }
}

fn build_s5(i: i64, flag: bool) -> S5 {
  S5(next: build_s4(i, flag))
}

fn build_alt(i: i64, flag: bool) -> AltS4 {
  let inner = if flag {
    AltE1::Leaf("leaf-{i}")
  } else {
    AltE1::Empty
  };
  let e3 = if flag {
    AltE3::Wrap(AltS2(e: inner, tag: "alt-{i}"))
  } else {
    AltE3::None
  };
  AltS4(e: e3, nums: vec::from_array([i, 99]))
}

fn drop_s4_only(x: S4, keep: bool) -> i64 {
  if keep {
    (x.next.next.next.tag.len() as i64) + x.next.next.next.xs.fold(0, |a, v| a + v)
  } else {
    0
  }
}

fn drop_s5_only(x: S5, keep: bool) -> i64 {
  if keep {
    (x.next.next.next.next.tag.len() as i64) + x.next.next.next.next.xs.fold(0, |a, v| a + v)
  } else {
    0
  }
}

fn drop_alt_only(x: AltS4, keep: bool) -> i64 {
  if keep {
    let inner_len = match x.e {
      AltE3::Wrap(s2) -> {
        let leaf_len = match s2.e {
          AltE1::Leaf(s) -> s.len() as i64,
          AltE1::Empty -> 0,
        };
        leaf_len + (s2.tag.len() as i64)
      },
      AltE3::None -> 0,
    };
    inner_len + x.nums.fold(0, |a, v| a + v)
  } else {
    0
  }
}

fn build_list_5(i: i64) -> ListNode {
  let n0 = ListNode::Nil;
  let n1 = ListNode::Cons(1, "n1-{i}", n0);
  let n2 = ListNode::Cons(2, "n2-{i}", n1);
  let n3 = ListNode::Cons(3, "n3-{i}", n2);
  let n4 = ListNode::Cons(4, "n4-{i}", n3);
  ListNode::Cons(5, "n5-{i}", n4)
}

fn drop_list_only(node: ListNode, keep: bool) -> i64 {
  if keep {
    match node {
      ListNode::Cons(v, s, _) -> v + (s.len() as i64),
      ListNode::Nil -> 0,
    }
  } else {
    0
  }
}

fn run_all() with(Console) {
  // 1. Direct drop of 4-level and 5-level StructPtr chains (not wrapped in Vec/Option).
  let s4_dropped = drop_s4_only(build_s4(10, true), false);
  let s5_dropped = drop_s5_only(build_s5(20, false), false);

  // 2. Shared rc == 2 alias surviving after first drop.
  let shared = build_s5(7, true);
  let alias = shared;
  let _ = drop_s5_only(alias, false);
  let survived = drop_s5_only(shared, true);

  // 3. Alternating 4-level StructPtr -> EnumPtr -> StructPtr -> EnumPtr -> String.
  let alt_drop = drop_alt_only(build_alt(3, true), false);
  let alt_keep = drop_alt_only(build_alt(3, true), true);

  // 4. Depth-5 recursive EnumPtr dropped directly.
  let lst_drop = drop_list_only(build_list_5(4), false);
  let lst_keep = drop_list_only(build_list_5(4), true);

  Console::println("{s4_dropped},{s5_dropped},{survived},{alt_drop},{alt_keep},{lst_drop},{lst_keep}");
}
"#;
    verify_llvm_and_run_native(
        "direct_deep_struct_alt_rec_enum",
        "",
        body,
        "0,0,21,0,113,0,9\n",
    );
}
