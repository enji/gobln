//! Core Wasm & Native LLVM regression tests for Option C:
//! Element `rc_dec` on scope exit for non-escaping stack-allocated `InlineArray[T, N]`,
//! plus `rc_inc` ownership symmetry across `InlineArraySet` and `VecFromInlineArray`.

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
    let dir = std::env::temp_dir().join(format!("gobln_arr_rc_{tag}_{}_{id}", std::process::id()));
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

fn verify_dual_backend(tag: &str, uses: &str, body_and_helpers: &str, expected_stdout: &str) {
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
fn inline_array_structs_containers_and_nested_zero_leak() {
    let uses = "use std::testing::assert;\nuse std::collections::deque::{self, Deque};";
    let src = r#"
type Named = (label: String, nums: Vec[i64]);
type Holder = (inner: Named, tag: String);
type Body = (x: f64, y: f64, z: f64, vx: f64, vy: f64, vz: f64, mass: f64);

fn run_all() with(Console) {
  // 1. StructPtr with String + Vec[i64], plus nested Holder
  let named: Array[Named, 2] = [
    Named(label: "alpha_{1}", nums: [1, 2, 3]),
    Named(label: "beta_{2}", nums: [4, 5]),
  ];
  assert(named[0usize].label == "alpha_1" && len(named[1usize].nums) == 2usize);

  let holders: Array[Holder, 2] = [
    Holder(inner: Named(label: "h1_{10}", nums: [10]), tag: "t_{1}"),
    Holder(inner: Named(label: "h2_{20}", nums: [20, 30]), tag: "t_{2}"),
  ];
  assert(holders[1usize].inner.label == "h2_20" && holders[0usize].tag == "t_1");

  // 2. String, Vec, Option[String], Map[String, String], Deque[String]
  let strs: Array[String, 3] = ["s_{1}", "s_{2}", "s_{3}"];
  assert(strs[2usize] == "s_3");
  let vecs: Array[Vec[i64], 2] = [[1, 2, 3], [4, 5]];
  assert(vecs[0usize][2usize] == 3);
  let opts: Array[Option[String], 2] = [Some("opt_{9}"), None];
  assert(match opts[0usize] { Some(s) -> s == "opt_9", None -> false });
  let m0 = map::insert(map::new[String, String](), "k_{1}", "v_{1}");
  let m1 = map::insert(map::new[String, String](), "k_{2}", "v_{2}");
  let maps: Array[Map[String, String], 2] = [m0, m1];
  assert(match map::get(maps[1usize], "k_2") { Some(v) -> v == "v_2", None -> false });
  let d0 = deque::push_back(deque::new[String](), "d_{1}");
  let d1 = deque::push_back(deque::new[String](), "d_{2}");
  let deqs: Array[Deque[String], 2] = [d0, d1];
  assert(len(deqs[0usize]) == 1usize);

  // 3. Boxed POD Struct inside InlineArray + VecFromInlineArray (zero leak, zero double-free)
  let bodies: Array[Body, 2] = [
    Body(x: 1.0, y: 2.0, z: 3.0, vx: 0.0, vy: 0.0, vz: 0.0, mass: 10.0),
    Body(x: 4.0, y: 5.0, z: 6.0, vx: 0.0, vy: 0.0, vz: 0.0, mass: 20.0),
  ];
  let bv = vec::from_array(bodies);
  assert(len(bv) == 2usize && bv[1usize].mass == 20.0 && bodies[0usize].mass == 10.0);

  // 4. Non-POD VecFromInlineArray must rc_inc copied elements (both survive independently)
  let nv = vec::from_array(named);
  assert(nv[0usize].label == "alpha_1" && named[1usize].label == "beta_2");

  // 5. Nested InlineArray[InlineArray[Named, 2], 2]
  let nested: Array[Array[Named, 2], 2] = [
    [Named(label: "n00_{1}", nums: [1]), Named(label: "n01_{2}", nums: [2])],
    [Named(label: "n10_{3}", nums: [3]), Named(label: "n11_{4}", nums: [4])],
  ];
  assert(nested[1usize][0usize].label == "n10_3" && nested[0usize][1usize].label == "n01_2");

  // 6. Primitive pointer-like integers (must emit zero RC drops, never crash)
  let ints: Array[i64, 4] = [4096, 9223372036854775807, -1, 65536];
  assert(ints[0usize] == 4096 && ints[2usize] == -1);
  Console::println("ok_arr_containers");
}
"#;
    verify_dual_backend("arr_containers", uses, src, "ok_arr_containers\n");
}

#[test]
fn inline_array_escape_read_set_borrow_control_flow_and_large_n() {
    let uses = "use std::testing::assert;\nuse std::collections::array;";
    let src = r#"
type Named = (label: String, score: i64);

fn sum_scores(a: Array[Named, 2]) -> i64 {
  a[0usize].score + a[1usize].score
}

fn first_label(a: Array[Named, 2]) -> String {
  a[0usize].label
}

fn early_return_test(flag: bool) -> i64 {
  let arr: Array[Named, 2] = [Named(label: "er_{1}", score: 11), Named(label: "er_{2}", score: 22)];
  if flag {
    return 99;
  }
  arr[0usize].score + arr[1usize].score
}

fn run_all() with(Console) {
  // 1. Escaping read past InlineArray scope exit
  let esc_label = {
    let inner: Array[Named, 2] = [Named(label: "esc_{1}", score: 7), Named(label: "esc_{2}", score: 8)];
    inner[1usize].label
  };
  assert(esc_label == "esc_2");

  // 2. array::set overwrite & self-overwrite (no UAF, no double-free, no leak)
  let a0: Array[Named, 2] = [Named(label: "orig_{0}", score: 1), Named(label: "orig_{1}", score: 2)];
  let a1 = array::set(a0, 0usize, Named(label: "new_{9}", score: 9));
  let a2 = array::set(a1, 1usize, a1[1usize]);
  assert(a0[0usize].label == "orig_0" && a1[0usize].label == "new_9" && a2[1usize].label == "orig_1");

  // 3. Borrowed call argument (called multiple times, scalar & String returns)
  let borrowed: Array[Named, 2] = [Named(label: "call_{1}", score: 30), Named(label: "call_{2}", score: 12)];
  assert(sum_scores(borrowed) == 42);
  assert(first_label(borrowed) == "call_1");

  // 4. Control-flow exits: early return, if branch, match arm, foldb Stop
  assert(early_return_test(true) == 99);
  assert(early_return_test(false) == 33);
  let m_val = match 1 {
    0 -> {
      let tmp0: Array[Named, 2] = [Named(label: "m0_{0}", score: 1), Named(label: "m0_{1}", score: 2)];
      tmp0[0usize].score
    },
    _ -> {
      let tmp1: Array[Named, 2] = [Named(label: "m1_{0}", score: 5), Named(label: "m1_{1}", score: 6)];
      tmp1[1usize].score
    },
  };
  assert(m_val == 6);
  let stop_val = (0..5).foldb(0, |acc, i| {
    let local: Array[Named, 2] = [Named(label: "lp_{i}_a", score: i), Named(label: "lp_{i}_b", score: 1)];
    if i == 2 {
      Stop(acc + local[0usize].score)
    } else {
      Continue(acc + local[1usize].score)
    }
  });
  assert(stop_val == 4);

  // 5. Larger N (> 8 exercises loop drop & loop rc_inc in array::set)
  let big0: Array[String, 16] = [
    "b_{0}", "b_{1}", "b_{2}", "b_{3}", "b_{4}", "b_{5}", "b_{6}", "b_{7}",
    "b_{8}", "b_{9}", "b_{10}", "b_{11}", "b_{12}", "b_{13}", "b_{14}", "b_{15}",
  ];
  let big1 = array::set(big0, 10usize, "updated_{10}");
  assert(big0[10usize] == "b_10" && big1[10usize] == "updated_10" && big1[15usize] == "b_15");
  Console::println("ok_arr_ctrl");
}
"#;
    verify_dual_backend("arr_ctrl_large", uses, src, "ok_arr_ctrl\n");
}

#[test]
fn option_b1_escaping_returns_structs_enums_containers_and_closures() {
    let uses = "use std::testing::assert;\nuse std::collections::array;\nuse std::collections::deque::{self, Deque};";
    let src = r#"
type Point = (x: f64, y: f64, z: f64) derive(Eq);
type Named = (label: String, nums: Vec[i64]);

type BoxI64 = (a: Array[i64, 4]);
type BoxPoint = (a: Array[Point, 2]);
type BoxNamed = (a: Array[Named, 2]);

enum WrapI64 {
  Has(Array[i64, 4]),
  Empty,
}

enum WrapNamed {
  Has(Array[Named, 2]),
  Empty,
}

fn clobber(seed: i64) -> i64 {
  let tmp: Array[i64, 8] = [seed, seed + 1, seed + 2, seed + 3, seed + 4, seed + 5, seed + 6, seed + 7];
  tmp[0usize] + tmp[3usize] + tmp[7usize]
}

fn make_big_i64(base: i64) -> Array[i64, 4] {
  [base + 1, base + 2, base + 3, base + 4]
}

fn make_f64_arr(x: f64) -> Array[f64, 2] {
  [x, x * 2.5]
}

fn make_u8_arr(b: u8) -> Array[u8, 4] {
  [b, 2u8, 3u8, 4u8]
}

fn make_named_arr(tag: String) -> Array[Named, 2] {
  [Named(label: "a_{tag}", nums: [1, 2]), Named(label: "b_{tag}", nums: [3])]
}

fn make_point_arr(x: f64) -> Array[Point, 2] {
  [Point(x: x, y: 2.0, z: 3.0), Point(x: 4.0, y: x + 5.0, z: 6.0)]
}

fn make_nested_i64(k: i64) -> Array[Array[i64, 2], 2] {
  [[k, k + 1], [k + 2, k + 3]]
}

fn make_nested_named(tag: String) -> Array[Array[Named, 2], 2] {
  [
    [Named(label: "r0c0_{tag}", nums: [1]), Named(label: "r0c1_{tag}", nums: [2])],
    [Named(label: "r1c0_{tag}", nums: [3]), Named(label: "r1c1_{tag}", nums: [4])],
  ]
}

fn pick_arr(flag: bool) -> Array[Named, 2] {
  let a: Array[Named, 2] = [Named(label: "t0_{1}", nums: [10]), Named(label: "t1_{2}", nums: [20])];
  let b: Array[Named, 2] = [Named(label: "f0_{3}", nums: [30]), Named(label: "f1_{4}", nums: [40])];
  if flag { a } else { b }
}

fn match_ret(k: i64) -> Array[i64, 4] {
  match k {
    0 -> make_big_i64(10),
    _ -> {
      let x: Array[i64, 4] = [21, 22, 23, 24];
      x
    },
  }
}

fn shared_set_ret() -> (Array[Named, 2], Array[Named, 2]) {
  let a: Array[Named, 2] = [Named(label: "sh0_{1}", nums: [1]), Named(label: "sh1_{2}", nums: [2])];
  let b = array::set(a, 0usize, Named(label: "sh0_new_{9}", nums: [9]));
  (a, b)
}

fn make_str_arr(tag: String) -> Array[String, 2] {
  ["x_{tag}", "y_{tag}"]
}

fn make_vec_arr(k: i64) -> Array[Vec[i64], 2] {
  [[k, k + 1], [k + 2]]
}

fn make_opt_arr(tag: String) -> Array[Option[String], 2] {
  [Some("o_{tag}"), None]
}

fn make_box_named(tag: String) -> BoxNamed {
  BoxNamed(a: make_named_arr(tag))
}

fn make_wrap_named(flag: bool, tag: String) -> WrapNamed {
  if flag { WrapNamed::Has(make_named_arr(tag)) } else { WrapNamed::Empty }
}

fn make_closure_capturing_arr(tag: String) -> fn(usize) -> String {
  let captured: Array[Named, 2] = make_named_arr(tag);
  |i| captured[i].label
}

fn run_all() with(Console) {
  // 1. Non-inlined returns + intervening stack clobber
  let a = make_big_i64(10);
  let _ = clobber(777);
  assert(a[0usize] == 11 && a[1usize] == 12 && a[2usize] == 13 && a[3usize] == 14);
  let af = make_f64_arr(3.0);
  let au = make_u8_arr(9u8);
  let _ = clobber(555);
  assert(af[0usize] == 3.0 && af[1usize] == 7.5 && au[0usize] == 9u8 && au[3usize] == 4u8);

  // 2. Named, Point, String, Vec, Option, and nested arrays returned by value
  let an = make_named_arr("ret");
  let ap = make_point_arr(1.5);
  let astr = make_str_arr("st");
  let av = make_vec_arr(50);
  let ao = make_opt_arr("op");
  assert(an[0usize].label == "a_ret" && len(an[1usize].nums) == 1usize);
  assert(ap[0usize].x == 1.5 && ap[1usize].y == 6.5);
  assert(astr[1usize] == "y_st" && av[0usize][1usize] == 51);
  assert(match ao[0usize] { Some(s) -> s == "o_op", None -> false });

  let ni = make_nested_i64(10);
  assert(ni[0usize][0usize] == 10 && ni[1usize][1usize] == 13);
  let nn = make_nested_named("nest");
  let _ = clobber(123);
  assert(nn[1usize][0usize].label == "r1c0_nest" && nn[0usize][1usize].label == "r0c1_nest");

  // 3. Struct & enum fields + extract-past-parent-drop
  let bi = BoxI64(a: make_big_i64(20));
  let bp = BoxPoint(a: make_point_arr(2.0));
  let bn = make_box_named("bx");
  assert(bi.a[3usize] == 24 && bp.a[1usize].y == 7.0 && bn.a[0usize].label == "a_bx");
  let esc_from_box = {
    let tmp_b = make_box_named("esc");
    tmp_b.a
  };
  assert(esc_from_box[1usize].label == "b_esc");

  let wi = WrapI64::Has(make_big_i64(30));
  let wn = make_wrap_named(true, "wr");
  let _ = make_wrap_named(false, "no");
  assert(match wi { WrapI64::Has(arr) -> arr[2usize] == 33, WrapI64::Empty -> false });
  assert(match wn { WrapNamed::Has(arr) -> arr[1usize].label == "b_wr", WrapNamed::Empty -> false });

  // 4. Vec[BoxArr], Vec[Option[Array[T, N]]], Map, SortedMap, Deque
  let vb: Vec[BoxNamed] = [make_box_named("v0"), make_box_named("v1")];
  assert(vb[1usize].a[0usize].label == "a_v1");
  let vo: Vec[Option[Array[Named, 2]]] = [Some(make_named_arr("vo0")), None, Some(make_named_arr("vo2"))];
  assert(match vo[2usize] { Some(x) -> x[1usize].label == "b_vo2", None -> false });

  let m0 = map::insert(map::new[String, Array[Named, 2]](), "k1_{1}", make_named_arr("m1"));
  let m1 = map::insert(m0, "k1_{1}", make_named_arr("m2"));
  assert(match map::get(m1, "k1_1") { Some(x) -> x[0usize].label == "a_m2", None -> false });

  let sm0 = sorted_map::insert(sorted_map::new[String, Array[i64, 4]](), "z_{1}", make_big_i64(100));
  assert(match sorted_map::get(sm0, "z_1") { Some(x) -> x[0usize] == 101, None -> false });

  let d0 = deque::push_back(deque::new[Array[Named, 2]](), make_named_arr("d0"));
  let d1 = deque::push_front(d0, make_named_arr("d1"));
  assert(len(d1) == 2usize);

  // 5. Conditional / match returns, copy alias, shared array::set, closure capture
  let p_true = pick_arr(true);
  let p_alias = p_true;
  assert(p_true[0usize].label == "t0_1" && p_alias[1usize].label == "t1_2");
  let mr = match_ret(1);
  assert(mr[0usize] == 21 && mr[3usize] == 24);
  let (sa, sb) = shared_set_ret();
  assert(sa[0usize].label == "sh0_1" && sb[0usize].label == "sh0_new_9" && sb[1usize].label == "sh1_2");

  let cl = make_closure_capturing_arr("cl");
  assert(cl(0usize) == "a_cl" && cl(1usize) == "b_cl");

  // 6. array::from_vec Some/None for i64, Point, Named
  let fv_i_some = array::from_vec[4]([1, 2, 3, 4]);
  let fv_i_none = array::from_vec[4]([1, 2]);
  assert(match fv_i_some { Some(x) -> x[3usize] == 4, None -> false });
  assert(match fv_i_none { None -> true, Some(_) -> false });
  let fv_p_some = array::from_vec[2]([Point(x: 1.0, y: 2.0, z: 3.0), Point(x: 4.0, y: 5.0, z: 6.0)]);
  assert(match fv_p_some { Some(x) -> x[1usize].z == 6.0, None -> false });
  let fv_n_some = array::from_vec[2]([Named(label: "fn0_{1}", nums: [7]), Named(label: "fn1_{2}", nums: [8])]);
  assert(match fv_n_some { Some(x) -> x[0usize].label == "fn0_1" && x[1usize].nums[0usize] == 8, None -> false });

  Console::println("ok_b1_all");
}
"#;
    verify_dual_backend("arr_b1_all", uses, src, "ok_b1_all\n");
}

#[test]
fn option_b1_loop_stress_no_leak_and_no_shadow_stack_trap() {
    // 5000 iterations of `array.from_vec[4]` (> 160 KB if leaked to 64 KB Wasm shadow stack)
    // plus 5000 iterations of non-inlined `make_big_i64` must stay strictly leak-free and trap-free.
    let uses = "use std::testing::assert;\nuse std::collections::array;";
    let src = r#"
fn make_big_i64(k: i64) -> Array[i64, 4] {
  [k, k + 1, k + 2, k + 3]
}

fn run_all() with(Console) {
  let acc1 = (0..5000).fold(0, |acc, i| {
    let v: Vec[i64] = [i, i + 1, i + 2, i + 3];
    let opt = array::from_vec[4](v);
    let hit = match opt {
      Some(a) -> a[3usize],
      None -> -1,
    };
    let short_v: Vec[i64] = [i, i + 1];
    let miss = match array::from_vec[4](short_v) {
      Some(_) -> 1,
      None -> 0,
    };
    acc + hit + miss
  });
  let acc2 = (0..5000).fold(0, |acc, i| {
    let a = make_big_i64(i);
    acc + a[0usize] + a[3usize]
  });
  assert(acc1 == 12512500 && acc2 == 25010000);
  Console::println("ok_b1_loop");
}
"#;
    verify_dual_backend("arr_b1_loop", uses, src, "ok_b1_loop\n");
}
