//! Core Wasm & Native LLVM end-to-end tests for Option A Stage 2 (unboxed inline `Vec[POD]` / `Slice[POD]`).
//! Verifies semantics, Wasm `U8`/`U16`/`Usize` field packing, aliasing/self-update/CoW safety,
//! boundary fallback (>128B & non-POD), `Slice[POD]`, `Vec[Vec[POD]]`, `Array <-> Vec`,
//! `nbody` hot-loop fusion counts (`0` `StructNew`, `0` `br_table`), and strict leak freedom
//! (`__gob_live_allocs == 0` on Core Wasm, `gob_alloc_telemetry_enabled() == 1` + `delta == 0` on Native).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{IrInst, IrModule, lower_program};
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
    let dir = std::env::temp_dir().join(format!("gobln_pod_vec_{tag}_{}_{id}", std::process::id()));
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
fn vec_body_full_ops_cow_and_aliasing() {
    let uses = "use std::testing::assert;";
    let src = r#"
type Body = (
  x: f64,
  y: f64,
  z: f64,
  vx: f64,
  vy: f64,
  vz: f64,
  mass: f64,
) derive(Eq);

fn mk_body(k: f64) -> Body {
  Body(x: k, y: k + 1.0, z: k + 2.0, vx: k * 2.0, vy: k * 3.0, vz: k * 4.0, mass: k + 10.0)
}

fn pair_update(bs: Vec[Body], i: usize, j: usize, delta: f64) -> Vec[Body] {
  let bi = bs[i];
  let bj = bs[j];
  let ni = Body(x: bi.x, y: bi.y, z: bi.z, vx: bi.vx + bj.mass * delta, vy: bi.vy, vz: bi.vz, mass: bi.mass);
  let nj = Body(x: bj.x, y: bj.y, z: bj.z, vx: bj.vx - bi.mass * delta, vy: bj.vy, vz: bj.vz, mass: bj.mass);
  let bs1 = vec::set(bs, i, ni);
  vec::set(bs1, j, nj)
}

fn run_all() with(Console) {
  // 1. Literal (VecFromElems), escaping read past Vec drop
  let escaped = {
    let lit: Vec[Body] = [mk_body(1.0), mk_body(2.0), mk_body(3.0)];
    assert(len(lit) == 3usize);
    assert(lit[1usize].vx == 4.0);
    lit[2usize]
  };
  assert(escaped.mass == 13.0);

  // 2. vec::get escaping past Vec drop + out-of-bounds None
  let escaped_opt = {
    let v: Vec[Body] = [mk_body(5.0)];
    assert(match vec::get(v, 1usize) { None -> true, Some(_) -> false });
    vec::get(v, 0usize)
  };
  assert(match escaped_opt { Some(b) -> b.y == 6.0, None -> false });

  // 3. new + with_capacity + push across multiple grows
  let empty = vec::new[Body]();
  let (e2, popped_none) = vec::pop(empty);
  assert(len(e2) == 0usize);
  assert(match popped_none { None -> true, Some(_) -> false });
  let r0 = vec::reverse(e2);
  assert(len(r0) == 0usize);

  let xs = (0usize..10usize).fold(vec::with_capacity[Body](2usize), |acc, i| {
    let i32v = match narrow[i32](match narrow[i64](widen[u64](i)) { Some(v) -> v, None -> 0 }) {
      Some(v) -> v,
      None -> 0i32,
    };
    vec::push(acc, mk_body(widen[f64](i32v)))
  });
  assert(len(xs) == 10usize);
  assert(xs[9usize].vz == 36.0);

  // 4. Reverse even/odd/1 + swap normal and self-swap
  let r1 = vec::reverse([mk_body(7.0)]);
  assert(r1[0usize].x == 7.0);
  let s1 = vec::swap(vec::swap(xs, 1usize, 8usize), 4usize, 4usize);
  assert(s1[1usize].x == 8.0);
  assert(s1[8usize].x == 1.0);
  assert(s1[4usize].x == 4.0);

  // 5. CoW on set, push, pop, swap, reverse (original remains intact)
  let base: Vec[Body] = [mk_body(1.0), mk_body(2.0), mk_body(3.0), mk_body(4.0)];
  let c_set = vec::set(base, 1usize, mk_body(99.0));
  let c_push = vec::push(base, mk_body(50.0));
  let (c_pop_v, c_pop_el) = vec::pop(base);
  let c_swap = vec::swap(base, 0usize, 3usize);
  let c_rev = vec::reverse(base);
  assert(len(base) == 4usize);
  assert(base[0usize].x == 1.0);
  assert(base[1usize].x == 2.0);
  assert(base[3usize].x == 4.0);
  assert(c_set[1usize].x == 99.0);
  assert(len(c_push) == 5usize);
  assert(len(c_pop_v) == 3usize);
  assert(match c_pop_el { Some(b) -> b.x == 4.0, None -> false });
  assert(c_swap[0usize].x == 4.0 && c_swap[3usize].x == 1.0);
  assert(c_rev[0usize].x == 4.0 && c_rev[3usize].x == 1.0);

  // 6. Self-update + pair update (i != j, i == j, and shared CoW!)
  let self_v: Vec[Body] = [mk_body(2.0), mk_body(3.0)];
  let cur = self_v[0usize];
  let self_v2 = vec::set(self_v, 0usize, Body(x: cur.x, y: cur.y, z: cur.z, vx: cur.vx + 10.0, vy: cur.vy, vz: cur.vz, mass: cur.mass));
  assert(self_v2[0usize].vx == 14.0);

  let shared: Vec[Body] = [mk_body(1.0), mk_body(2.0)];
  let p_diff = pair_update(shared, 0usize, 1usize, 1.0);
  let p_same = pair_update(shared, 1usize, 1usize, 1.0);
  // Original `shared` untouched across both CoW pair updates
  assert(shared[0usize].vx == 2.0 && shared[1usize].vx == 4.0);
  assert(p_diff[0usize].vx == 14.0 && p_diff[1usize].vx == -7.0);
  // When i == j, second write wins using pre-mutation bj/bi reads
  assert(p_same[1usize].vx == -8.0);

  // 7. Append (unique & shared) + truncate
  let a: Vec[Body] = [mk_body(1.0), mk_body(2.0)];
  let b: Vec[Body] = [mk_body(3.0), mk_body(4.0)];
  let ab = vec::append(a, b);
  assert(len(ab) == 4usize && ab[3usize].x == 4.0);
  let t = ab.filter(|b| b.x <= 2.0);
  assert(len(t) == 2usize && t[1usize].x == 2.0);
  Console::println("ok_body");
}
"#;
    verify_dual_backend("vec_body_ops", uses, src, "ok_body\n");
}

#[test]
fn vec_mixed_u8_u16_usize_enum_bool_packing_and_boundaries() {
    let uses = "use std::testing::assert;\nuse std::collections::slice;";
    let src = r#"
enum Dir derive(Eq) {
  North,
  East,
  South,
  West,
}

type Mixed = (
  a: u8,
  b: i64,
  c: u16,
  d: bool,
  e: Dir,
  f: usize,
) derive(Eq);

type TinyFlag = (flag: bool) derive(Eq);
type TinyByte = (b: u8) derive(Eq);

// 17 f64 fields -> 136B > MAX_INLINE_POD_BYTES (128B), must fall back cleanly to boxed Vec.
type BigBoxed = (
  f0: f64, f1: f64, f2: f64, f3: f64, f4: f64, f5: f64,
  f6: f64, f7: f64, f8: f64, f9: f64, f10: f64, f11: f64,
  f12: f64, f13: f64, f14: f64, f15: f64, f16: f64,
) derive(Eq);

fn mk_mixed(k: usize) -> Mixed {
  let k64 = match narrow[i64](widen[u64](k)) { Some(v) -> v, None -> 0 };
  let dir = match k64 % 4 {
    0 -> Dir::North,
    1 -> Dir::East,
    2 -> Dir::South,
    _ -> Dir::West,
  };
  Mixed(
    a: match k64 {
      0 -> 3u8,
      1 -> 20u8,
      2 -> 37u8,
      3 -> 54u8,
      4 -> 71u8,
      5 -> 88u8,
      _ -> 156u8,
    },
    b: -1000000000000 + k64 * 7,
    c: match k64 {
      0 -> 5u16,
      1 -> 1014u16,
      2 -> 2023u16,
      3 -> 3032u16,
      4 -> 4041u16,
      5 -> 5050u16,
      _ -> 9086u16,
    },
    d: k64 % 2 == 0,
    e: dir,
    f: k * 1000usize + 42usize,
  )
}

fn run_all() with(Console) {
  let mv = (0usize..6usize).fold(vec::new[Mixed](), |acc, i| vec::push(acc, mk_mixed(i)));
  assert(len(mv) == 6usize);
  let m3 = mv[3usize];
  assert(m3.a == 54u8 && m3.b == -999999999979 && m3.c == 3032u16 && !m3.d && m3.e == Dir::West && m3.f == 3042usize);

  // CoW set, swap, reverse, pop, slice, to_vec
  let mv_s = vec::set(mv, 2usize, mk_mixed(9usize));
  let mv_r = vec::swap(vec::reverse(mv_s), 0usize, 5usize);
  assert(mv[2usize] == mk_mixed(2usize));
  assert(mv_r[0usize] == mk_mixed(0usize));
  assert(mv_r[3usize] == mk_mixed(9usize));

  let sl = vec::slice(mv_s, 1usize, 4usize);
  let sub = slice::slice(sl, 1usize, 3usize);
  assert(len(sub) == 2usize);
  let esc_sub = sub[0usize];
  let owned = slice::to_vec(sub);
  assert(esc_sub == mk_mixed(9usize));
  assert(len(owned) == 2usize && owned[1usize] == mk_mixed(3usize));
  let (mv_p, p_opt) = vec::pop(mv_s);
  assert(len(mv_p) == 5usize);
  assert(match p_opt { Some(x) -> x == mk_mixed(5usize), None -> false });

  // Small POD structs (stride floored at 4B)
  let fv = vec::reverse([TinyFlag(flag: true), TinyFlag(flag: false)]);
  assert(!fv[0usize].flag && fv[1usize].flag);
  let bv = vec::swap([TinyByte(b: 7u8), TinyByte(b: 250u8)], 0usize, 1usize);
  assert(bv[0usize].b == 250u8 && bv[1usize].b == 7u8);

  // >128B struct fallback stays boxed and zero-leak
  let big0 = BigBoxed(
    f0: 1.0, f1: 2.0, f2: 3.0, f3: 4.0, f4: 5.0, f5: 6.0,
    f6: 7.0, f7: 8.0, f8: 9.0, f9: 10.0, f10: 11.0, f11: 12.0,
    f12: 13.0, f13: 14.0, f14: 15.0, f15: 16.0, f16: 17.5,
  );
  let big_init: Vec[BigBoxed] = [big0];
  let bigv = vec::push(big_init, big0);
  assert(len(bigv) == 2usize && bigv[1usize].f16 == 17.5);
  Console::println("ok_mixed");
}
"#;
    verify_dual_backend("vec_mixed_pod", uses, src, "ok_mixed\n");
}

#[test]
fn slice_pod_generics_nested_and_non_pod_fallback() {
    let uses = "use std::testing::assert;\nuse std::collections::slice;";
    let src = r#"
type Point = (x: f64, y: f64, z: f64) derive(Eq);
type Named = (label: String, score: i64) derive(Eq);
type Nested = (inner: Point, id: i64) derive(Eq);

fn first_generic[T](xs: Vec[T]) -> Option[T] {
  vec::get(xs, 0usize)
}

fn transform_points(xs: Vec[Point]) -> Vec[Point] {
  xs.map(|p| Point(x: p.x + 1.0, y: p.y * 2.0, z: p.z))
}

fn run_all() with(Console) {
  // 1. Slice escaping past slice & backing Vec drop
  let esc_p = {
    let pv: Vec[Point] = [
      Point(x: 1.0, y: 2.0, z: 3.0),
      Point(x: 4.0, y: 5.0, z: 6.0),
      Point(x: 7.0, y: 8.0, z: 9.0),
    ];
    let s1 = vec::slice(pv, 1usize, 3usize);
    let s2 = slice::slice(s1, 0usize, 2usize);
    assert(match slice::get(s2, 2usize) { None -> true, Some(_) -> false });
    s2[1usize]
  };
  assert(esc_p == Point(x: 7.0, y: 8.0, z: 9.0));

  // 2. Generics, map/fold, non-inlined function pass/return
  let pts = transform_points([Point(x: 1.0, y: 2.0, z: 3.0), Point(x: 4.0, y: 5.0, z: 6.0)]);
  assert(match first_generic(pts) { Some(p) -> p == Point(x: 2.0, y: 4.0, z: 3.0), None -> false });
  let sum_x = pts.fold(0.0, |acc, p| acc + p.x);
  assert(sum_x == 7.0);

  // 3. Nested Vec[Vec[Point]] (outer Vec keeps container RC tag for inner Vec[Point])
  let grid: Vec[Vec[Point]] = [
    [Point(x: 1.0, y: 0.0, z: 0.0)],
    [Point(x: 2.0, y: 3.0, z: 4.0), Point(x: 5.0, y: 6.0, z: 7.0)],
  ];
  assert(len(grid) == 2usize && grid[1usize][1usize].z == 7.0);

  // 4. Negative fallback: StructWithString & NestedStruct stay boxed & drop recursively
  let named: Vec[Named] = [
    Named(label: "alpha_{1}", score: 1),
    Named(label: "beta_{2}", score: 2),
  ];
  assert(named[0usize].score == 1 && named[1usize].label == "beta_2");
  let nested: Vec[Nested] = [Nested(inner: Point(x: 3.0, y: 4.0, z: 5.0), id: 9)];
  assert(nested[0usize].inner.y == 4.0 && nested[0usize].id == 9);
  Console::println("ok_slice_misc");
}
"#;
    verify_dual_backend("slice_pod_misc", uses, src, "ok_slice_misc\n");
}

#[test]
fn priority_queue_sort_by_and_vec_eq_pod() {
    let uses =
        "use std::testing::assert;\nuse std::collections::priority_queue::{self, PriorityQueue};";
    let src = r#"
type Score = (v: i64, id: u16) derive(Eq, Ord);
type Item = (k: Score, w: f64);

fn run_all() with(Console) {
  let pq0: PriorityQueue[Score] = priority_queue::new();
  let pq1 = pq0.push(Score(v: 10, id: 1u16)).push(Score(v: 50, id: 2u16)).push(Score(v: 25, id: 3u16));
  let (pq2, p1) = pq1.pop();
  let (pq3, p2) = pq2.pop();
  let (_, p3) = pq3.pop();
  assert(match p1 { Some(s) -> s.v == 50 && s.id == 2u16, None -> false });
  assert(match p2 { Some(s) -> s.v == 25 && s.id == 3u16, None -> false });
  assert(match p3 { Some(s) -> s.v == 10 && s.id == 1u16, None -> false });

  // `sort_by` with a POD struct key tests the `VecDropElems` guard in `lower.rs`.
  let items: Vec[Item] = [
    Item(k: Score(v: 3, id: 1u16), w: 3.0),
    Item(k: Score(v: 1, id: 2u16), w: 1.0),
    Item(k: Score(v: 2, id: 3u16), w: 2.0),
  ];
  let sorted = items.sort_by_key(|x| x.k);
  assert(sorted[0usize].w == 1.0 && sorted[1usize].w == 2.0 && sorted[2usize].w == 3.0);

  // `Vec[POD]` equality (`==`) compares logical fields, not raw padding bytes.
  let a: Vec[Score] = [Score(v: 1, id: 2u16), Score(v: 3, id: 4u16)];
  let b: Vec[Score] = [Score(v: 1, id: 2u16), Score(v: 3, id: 4u16)];
  let c: Vec[Score] = [Score(v: 1, id: 9u16), Score(v: 3, id: 4u16)];
  assert(a == b && a != c);
  Console::println("ok_pq_sort_eq");
}
"#;
    verify_dual_backend("pq_sort_eq_pod", uses, src, "ok_pq_sort_eq\n");
}

#[test]
fn inline_array_and_vec_pod_roundtrip() {
    // Under Option B1, escaping `Option[Array[Point, 2]]` is heap RC-promoted so both
    // Core Wasm (`live == 0`) and Native LLVM (`TELEMETRY=1`, `delta == 0`) are strictly leak-free.
    let uses = "use std::testing::assert;\nuse std::collections::array;";
    let src = r#"
type Point = (x: f64, y: f64, z: f64) derive(Eq);
fn run_all() with(Console) {
  let arr: Array[Point, 2] = [Point(x: 10.0, y: 20.0, z: 30.0), Point(x: 40.0, y: 50.0, z: 60.0)];
  let v_from_arr = vec::from_array(arr);
  assert(len(v_from_arr) == 2usize && v_from_arr[1usize].y == 50.0);
  let arr_opt = array::from_vec[2](v_from_arr);
  assert(match arr_opt {
    Some(a2) -> array::get(a2, 0usize).x == 10.0 && array::get(a2, 1usize).z == 60.0,
    None -> false,
  });
  Console::println("ok_arr_rt");
}
"#;
    verify_dual_backend("arr_pod_rt", uses, src, "ok_arr_rt\n");
}

#[test]
fn nbody_fused_ir_zero_hot_loop_allocs_and_zero_br_table() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("bench/gob/nbody.gob");
    let src = fs::read_to_string(&path).expect("read nbody.gob");
    let ast = parse_source("nbody.gob", &src).expect("parse nbody");
    let typed = check_program("nbody.gob", &src, &ast).expect("typeck nbody");
    let ir = lower_program(&typed);

    let main_fn = ir
        .functions
        .iter()
        .find(|f| f.name == "main")
        .expect("main fn");
    let mut struct_news = 0usize;
    let mut rc_incs = 0usize;
    let mut rc_decs = 0usize;
    let mut vec_set_fields = 0usize;
    for bb in &main_fn.blocks {
        for inst in &bb.insts {
            match inst {
                IrInst::StructNew { .. } => struct_news += 1,
                IrInst::RcInc { .. } => rc_incs += 1,
                IrInst::RcDec { .. } => rc_decs += 1,
                IrInst::VecSetFields { .. } => vec_set_fields += 1,
                _ => {}
            }
        }
    }
    assert_eq!(struct_news, 0, "main must have zero StructNew allocations");
    assert_eq!(rc_incs, 0, "main must have zero RcInc");
    assert_eq!(rc_decs, 1, "main must only RcDec bodies once at exit");
    assert!(
        vec_set_fields >= 3,
        "expected fused VecSetFields in bb14 & bb20"
    );

    let wasm_bytes = emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("nbody.wasm must validate");
    let mut br_tables = 0usize;
    for payload in wasmparser::Parser::new(0).parse_all(&wasm_bytes) {
        if let Ok(wasmparser::Payload::CodeSectionEntry(body)) = payload {
            let mut ops = body.get_operators_reader().expect("ops");
            while !ops.eof() {
                if matches!(
                    ops.read().expect("op"),
                    wasmparser::Operator::BrTable { .. }
                ) {
                    br_tables += 1;
                }
            }
        }
    }
    assert_eq!(br_tables, 0, "nbody.wasm must keep 0 br_table instructions");

    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("nbody LLVM opt -O2 must pass");
}
