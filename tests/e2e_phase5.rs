use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::{OptLevel, compile_to_llvm_ir};
use gobln_ir::{IrInst, Ownership};

static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gobln-runtime");
        assert!(rt_status.success(), "cargo build -p gobln-runtime failed");

        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");

        manifest_dir.join("target").join("debug").join("gob")
    })
}

fn fresh_temp_dir(name: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("gobln_phase5_{name}_{}_{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn list_bin_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("bin"))
        .collect()
}

#[test]
fn e2e_phase5_native_build_run_cache_test_and_dce() {
    let dir = fresh_temp_dir("build_run_test_dce");
    let toml = "[build]\ntarget = \"native\"\n";
    fs::write(dir.join("gob.toml"), toml).unwrap();

    let src = r#"
use std::io::Console;
use std::sys::Sys;
use std::collections::vec::{collect, fold};
use std::testing::assert;

type Pair = (a: i64, b: i64) derive(Eq, Show);

fn unused_dead_helper(n: i64) -> i64 {
  n * 999
}

fn unwrap_singleton(t: (i64,)) -> i64 {
  let (v,) = t;
  v
}

fn compute(n: i64) -> i64 {
  let one: (i64,) = (n,);
  let base = unwrap_singleton(one);
  let xs: Vec[i64] = [base, base + 1, base + 2, base + 3];
  let doubled = collect(xs, |x| {
    guard x > 5;
    x * 2
  });
  fold(doubled, 0, |acc, x| acc + x)
}

fn main() with(Console, Sys) {
  let p: Pair = (10, 32);
  let res = compute(5);
  Console::println("pair={p}, res={res}");
  match narrow[i32](res) {
    Option::Some(code) -> Sys::exit(code),
    Option::None -> Sys::exit(1),
  }
}

test "singleton tuple and fused compute" {
  assert(unwrap_singleton((7,)) == 7);
  assert(compute(5) == 42);
}

test "pair derived eq and show" {
  let a: Pair = (1, 2);
  let b: Pair = (1, 2);
  assert(a == b);
  assert("{a}" == "Pair(a: 1, b: 2)");
}
"#;
    let src_path = dir.join("app.gob");
    fs::write(&src_path, src).unwrap();

    // 1. Verify Reachability DCE in Typed IR + LLVM IR: `test` functions and `unused_dead_helper` must be pruned.
    let (ir, opt_ll) =
        compile_to_llvm_ir("app.gob", src, OptLevel::O2).expect("LLVM compile should succeed");
    assert!(
        ir.functions
            .iter()
            .all(|f| f.name != "unused_dead_helper" && !f.name.starts_with("__gob_test_")),
        "DCE must eliminate dead helper and test blocks in native Typed IR"
    );
    assert!(
        !opt_ll.contains("unused_dead_helper") && !opt_ll.contains("__gob_test_"),
        "dead helper and test blocks must not appear in native LLVM IR"
    );

    // 2. `gob build` picks up `target = "native"` from `gob.toml` automatically.
    let bin_path = dir.join("app_native");
    let build_out = Command::new(gob_binary())
        .args([
            "build",
            src_path.to_str().unwrap(),
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .output()
        .expect("invoke gob build");
    assert!(
        build_out.status.success(),
        "gob build --target native failed:\n{}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    assert!(bin_path.is_file(), "native executable must be emitted");

    let exec_out = Command::new(&bin_path)
        .output()
        .expect("execute native binary");
    assert_eq!(exec_out.status.code(), Some(42));
    assert_eq!(
        String::from_utf8_lossy(&exec_out.stdout).trim(),
        "pair=Pair(a: 10, b: 32), res=42"
    );

    // 3. `gob run` uses source-hash binary cache in `.gob-cache`.
    let cache_dir = dir.join(".gob-cache");
    assert!(list_bin_files(&cache_dir).is_empty());

    let run1 = Command::new(gob_binary())
        .args(["exec", src_path.to_str().unwrap()])
        .output()
        .expect("invoke gob run 1");
    assert_eq!(run1.status.code(), Some(42));
    let cached_bins = list_bin_files(&cache_dir);
    assert_eq!(
        cached_bins.len(),
        1,
        "expected 1 cached native binary in .gob-cache"
    );
    let mtime1 = fs::metadata(&cached_bins[0]).unwrap().modified().unwrap();

    let run2 = Command::new(gob_binary())
        .args(["exec", src_path.to_str().unwrap()])
        .output()
        .expect("invoke gob run 2 (cached)");
    assert_eq!(run2.status.code(), Some(42));
    let mtime2 = fs::metadata(&cached_bins[0]).unwrap().modified().unwrap();
    assert_eq!(
        mtime1, mtime2,
        "second `gob run` must hit native binary cache without rebuilding"
    );

    // 4. `gob test --error-format=json` executes tests natively via `gob.toml` `target = "native"`.
    let test_out = Command::new(gob_binary())
        .args(["test", src_path.to_str().unwrap(), "--error-format=json"])
        .output()
        .expect("invoke gob test");
    assert!(
        test_out.status.success(),
        "gob test native failed:\n{}",
        String::from_utf8_lossy(&test_out.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&test_out.stdout).expect("gob test JSON output must be valid JSON");
    assert_eq!(report["target"], "native");
    assert_eq!(report["passed"], 2);
    assert_eq!(report["failed"], 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase5_native_fbip_rc_and_borrow_inference() {
    let src = r#"
use std::collections::vec::Vec;
use std::collections::bitset::BitSet;
use std::collections::deque::Deque;
use std::collections::grid::{self, Grid};
use std::collections::heap::Heap;
use std::collections::map::Map;
use std::collections::set::Set;
use std::collections::sorted_map::SortedMap;
use std::string::String;
use std::testing::assert;

type Point = (x: i64, y: i64);

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn read_point(p: Point) -> i64 {
  p.x + p.y
}

fn sum_vec_borrowed(xs: Vec[i64]) -> i64 {
  let n = len(xs);
  let a = match vec::get(xs, 0) {
    Some(v) -> v,
    None -> 0,
  };
  let b = match vec::get(xs, n - 1) {
    Some(v) -> v,
    None -> 0,
  };
  a + b
}

fn transient_work() -> i64 {
  // Unique FBIP String building + Vec in-place push + CoW fork
  let s = string::with_capacity(64)
    .(string::append)("hello")
    .(string::push_char)(' ')
    .(string::append)("native");
  let v0: Vec[i64] = vec::new();
  let v1 = v0.(vec::push)(10).(vec::push)(20).(vec::push)(30);
  // Shared reference triggers CoW while v1 remains intact
  let v2 = vec::push(v1, 40);
  let v3 = vec::set(v1, 0, 99);
  let p: Point = (len(v2) as i64, len(v3) as i64);
  let s_len = len(s) as i64;

  // Exercise Map, Set, SortedMap, Deque, Heap, Grid, BitSet natively
  let m0: Map[String, i64] = map::new();
  let m = m0.(map::insert)("k", 7);
  let mv = match map::get(m, "k") {
    Some(v) -> v,
    None -> 0,
  };
  let st0: Set[i64] = set::new();
  let st = st0.(set::insert)(1).(set::insert)(2);
  let sm0: SortedMap[i64, i64] = sorted_map::new();
  let sm = sm0.(sorted_map::insert)(3, 30).(sorted_map::insert)(1, 10);
  let dq0: Deque[i64] = deque::new();
  let dq = dq0.(deque::push_back)(5).(deque::push_front)(2);
  let hp0: Heap[i64] = heap::new();
  let hp = hp0.(heap::push)(9).(heap::push)(4);
  let gr = grid::new(2, 2, 1).(grid::set)(1, 1, 8);
  let bs = BitSet::new(16usize).(BitSet::set)(3usize).(BitSet::set)(7usize);

  let extra_lens = len(st) + len(sm) + len(dq) + len(hp) + BitSet::count_ones(bs);
  read_point(p) + sum_vec_borrowed(v2) + s_len + mv + (extra_lens as i64) + (grid::height(gr) as i64)
}

fn main() with(Ffi) {
  let before = gob_get_live_allocs();
  let ans = transient_work();
  let after = gob_get_live_allocs();
  // `ans` = (4+3) + (10+40) + 12 + 7 + 2 + 2 + 2 + 2 + 2 + 2 = 88
  assert(after == before && ans == 88);
}
"#;

    // 1. Inspect Borrow Inference in Typed IR & LLVM IR attributes (`readonly`, `noalias`).
    // Disable pre-RC inlining so small helper functions remain distinct for signature inspection
    // (the native binary execution step below still runs the full default optimized pipeline).
    let (ir, raw_ll) = {
        let ast = gobln::parse_source("borrow.gob", src).expect("parse");
        let typed = gobln::check_program("borrow.gob", src, &ast).expect("typeck");
        let mut ir = gobln_ir::lower_program_raw(&typed);
        gobln_ir::optimize_pre_rc(
            &mut ir,
            &gobln_ir::OptOptions {
                inline: false,
                ..gobln_ir::OptOptions::default()
            },
        );
        gobln_ir::infer_borrows(&mut ir);
        gobln_ir::insert_reference_counting(&mut ir);
        gobln_ir::eliminate_dead_code(&mut ir, false);
        let raw = gobln::emit_llvm_ir(&ir, gobln::EmitMode::Executable);
        (ir, raw)
    };

    let rp_fn = ir
        .functions
        .iter()
        .find(|f| f.name == "read_point")
        .expect("read_point in IR");
    assert_eq!(
        rp_fn.params[0].2,
        Ownership::Borrowed,
        "read-only Point parameter must be inferred as Borrowed"
    );
    let sv_fn = ir
        .functions
        .iter()
        .find(|f| f.name == "sum_vec_borrowed")
        .expect("sum_vec_borrowed in IR");
    assert_eq!(
        sv_fn.params[0].2,
        Ownership::Borrowed,
        "read-only Vec parameter must be inferred as Borrowed"
    );

    // Callee with borrowed param must emit ZERO RcDec on that parameter.
    let sv_param_local = sv_fn.params[0].0;
    let callee_rc_ops: Vec<_> = sv_fn
    .blocks
    .iter()
    .flat_map(|b| b.insts.iter())
    .filter(|inst| matches!(inst, IrInst::RcInc { ptr, .. } | IrInst::RcDec { ptr, .. } if *ptr == sv_param_local))
    .collect();
    assert!(
        callee_rc_ops.is_empty(),
        "Borrowed parameter must have zero RcInc/RcDec in callee, found: {callee_rc_ops:?}"
    );

    // LLVM IR must carry `noalias` on `@gob_alloc` and `readonly` on borrowed parameters.
    assert!(raw_ll.contains("declare noalias ptr @gob_alloc(i64)"));
    assert!(
        raw_ll.contains("_read_point(ptr readonly %p0)"),
        "expected `readonly` attribute on borrowed `read_point` param:\n{raw_ll}"
    );
    assert!(
        raw_ll.contains("_sum_vec_borrowed(ptr readonly %p0)"),
        "expected `readonly` attribute on borrowed `sum_vec_borrowed` param"
    );

    // 2. Run natively and confirm exact result + zero leaked allocations (`after == before`).
    let dir = fresh_temp_dir("fbip_borrow");
    let src_path = dir.join("borrow.gob");
    fs::write(&src_path, src).unwrap();
    let run_out = Command::new(gob_binary())
        .args([
            "exec",
            "--target",
            "native",
            "--no-cache",
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("run borrow.gob natively");
    assert_eq!(
        run_out.status.code(),
        Some(0),
        "native FBIP RC leak/result check failed:\nstderr: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase5_native_io_and_multithreaded_async() {
    let dir = fresh_temp_dir("native_io_async");
    let tmp_file = dir.join("hello.txt");
    let tmp_file_str = tmp_file.to_str().unwrap().replace('\\', "/");

    let src = format!(
        r#"
use std::io::{{Console, Fs, Clock}};
use std::shell::{{Shell, CmdOutput}};
use std::sys::Sys;
use std::async::Async;
use std::error::{{Error, catch}};

fn task_a() -> i64 with(Clock) {{
  Clock::sleep_ms(60);
  19
}}

fn task_b() -> i64 with(Clock) {{
  Clock::sleep_ms(60);
  23
}}

fn slow_racer() -> i64 with(Clock) {{
  Clock::sleep_ms(300);
  99
}}

fn fast_racer() -> i64 with(Clock) {{
  Clock::sleep_ms(5);
  7
}}

fn heavy_cpu() -> i64 {{
  1000 + 234
}}

fn guarded_div(a: i64, b: i64) -> i64
  requires b != 0
  ensures result * b <= a
{{
  a / b
}}

fn may_fail(flag: bool) -> i64 with(Failed[String]) {{
  if flag {{
    Failed::raise("boom")
  }} else {{
    10
  }}
}}

fn main() with(Console, Fs, Clock, Shell, Sys, Async) {{
  // 1. Fs write_string/exists/read_to_string
  let path = "{tmp_file_str}";
  let wr = Fs::write_string(path, "gobln-native-io");
  let exists = match Fs::exists(path) {{
    Result::Ok(b) -> b,
    Result::Err(_) -> false,
  }};
  let rd = Fs::read_to_string(path);
  let fs_ok = match rd {{
    Result::Ok(s) -> s == "gobln-native-io",
    Result::Err(_) -> false,
  }};

  // 2. Unified Shell::run(program, args) -> Result[CmdOutput, IoError]
  let sh1_ok = match Shell::run("sh", ["-c", "printf ok"]) {{
    Result::Ok(o) -> o.code == Some(0i32) && o.stdout == "ok",
    Result::Err(_) -> false,
  }};
  let sh2_ok = match Shell::run("printf", ["hello"]) {{
    Result::Ok(o) -> o.code == Some(0i32) && o.stdout == "hello",
    Result::Err(_) -> false,
  }};

  // 3. True multi-threaded Async::all: two 60ms tasks must finish in parallel (< 115ms)
  let t0 = Clock::monotonic_ns();
  let (a, b) = Async::all(task_a, task_b);
  let t1 = Clock::monotonic_ns();
  let all_ms = (t1 - t0) / 1000000;

  // 4. Multi-threaded Async::race: 5ms fast_racer beats 300ms slow_racer
  let r0 = Clock::monotonic_ns();
  let winner = Async::race(slow_racer, fast_racer);
  let r1 = Clock::monotonic_ns();
  let race_ms = (r1 - r0) / 1000000;

  // 5. Async::timeout + Async::offload
  let fast_to = Async::timeout(200, || 55);
  let slow_to = Async::timeout(5, || {{
    Clock::sleep_ms(25);
    88
  }});
  let off = Async::offload(heavy_cpu);

  // 6. Contracts & catch
  let q = guarded_div(20, 4);
  let caught = catch(|| may_fail(true));
  let err_ok = match caught {{
    Result::Ok(_) -> false,
    Result::Err(msg) -> msg == "boom",
  }};

  let fast_ok = match fast_to {{
    Option::Some(v) -> v == 55,
    Option::None -> false,
  }};
  let slow_ok = match slow_to {{
    Option::Some(_) -> false,
    Option::None -> true,
  }};
  let wr_ok = match wr {{
    Result::Ok(_) -> true,
    Result::Err(_) -> false,
  }};

  Console::println("all_ms={{all_ms}} race_ms={{race_ms}} winner={{winner}} off={{off}}");
  if wr_ok && exists && fs_ok && sh1_ok && sh2_ok && (a + b) == 42 && all_ms < 115 && winner == 7 && race_ms < 200 && fast_ok && slow_ok && off == 1234 && q == 5 && err_ok {{
  }} else {{
    Sys::exit(1)
  }}
}}
"#
    );

    let src_path = dir.join("io_async.gob");
    fs::write(&src_path, src).unwrap();
    let out = Command::new(gob_binary())
        .args([
            "exec",
            "--target",
            "native",
            "--no-cache",
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("run native io/async");
    assert_eq!(
        out.status.code(),
        Some(0),
        "native IO / multi-threaded Async failed!\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify `main() with(Failed[String])` prints error to stderr and exits with code 1 natively.
    let fail_main_path = dir.join("fail_main.gob");
    fs::write(
        &fail_main_path,
        "fn main() with(Failed[String]) {\n  Failed::raise(\"native-fatal-boom\")\n}\n",
    )
    .unwrap();
    let fail_out = Command::new(gob_binary())
        .args([
            "exec",
            "--target",
            "native",
            "--no-cache",
            fail_main_path.to_str().unwrap(),
        ])
        .output()
        .expect("run failing main natively");
    assert_eq!(
        fail_out.status.code(),
        Some(1),
        "unhandled Failed in main must exit 1 natively"
    );
    assert!(
        String::from_utf8_lossy(&fail_out.stderr).contains("native-fatal-boom"),
        "stderr must contain Failed error message natively, got: {}",
        String::from_utf8_lossy(&fail_out.stderr)
    );

    // Also verify contract violation traps cleanly on native.
    let trap_src = r#"
fn pos(x: i64) -> i64
  requires x > 0
{
  x
}
fn main() {
  let _ = pos(0);
}
"#;
    let trap_path = dir.join("trap.gob");
    fs::write(&trap_path, trap_src).unwrap();
    let trap_out = Command::new(gob_binary())
        .args([
            "exec",
            "--target",
            "native",
            "--no-cache",
            trap_path.to_str().unwrap(),
        ])
        .output()
        .expect("run contract trap natively");
    assert!(
        !trap_out.status.success(),
        "contract violation must trap natively"
    );
    let trap_err = String::from_utf8_lossy(&trap_out.stderr);
    assert!(
        trap_err.contains("contract violation"),
        "expected contract violation message on stderr, got: {trap_err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase5_c_abi_ffi_and_gob_toml_linking() {
    let dir = fresh_temp_dir("c_ffi_linking");
    let native_dir = dir.join("native");
    let libs_dir = dir.join("libs");
    fs::create_dir_all(&native_dir).unwrap();
    fs::create_dir_all(&libs_dir).unwrap();

    // 1. Build a real static archive `libs/libgobext.a` to test `[ffi] search_paths` & `links`.
    let ext_c = libs_dir.join("ext.c");
    fs::write(
        &ext_c,
        "#include <stdint.h>\nint64_t ext_triple(int64_t x) { return x * 3; }\n",
    )
    .unwrap();
    let ext_o = libs_dir.join("ext.o");
    let ext_a = libs_dir.join("libgobext.a");
    assert!(
        Command::new("clang")
            .args(["-c", "-O2", "-fPIC"])
            .arg(&ext_c)
            .arg("-o")
            .arg(&ext_o)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("ar")
            .args(["rcs"])
            .arg(&ext_a)
            .arg(&ext_o)
            .status()
            .unwrap()
            .success()
    );

    // 2. Write a real C source `native/clib.c` compiled automatically via `[ffi] c_sources`.
    let clib_c = native_dir.join("clib.c");
    fs::write(
        &clib_c,
        r#"
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
  int64_t x;
  int64_t y;
} CPoint;

CPoint c_add_points(CPoint a, CPoint b) {
  CPoint r;
  r.x = a.x + b.x;
  r.y = a.y + b.y;
  return r;
}

int64_t c_apply_mode(int32_t mode, int64_t a, int64_t b) {
  if (mode == 0) return a + b;
  if (mode == 1) return a * b;
  return a - b;
}

int64_t c_str_len(const char* s) {
  return (int64_t)strlen(s);
}

int64_t c_sum_i64(const int64_t* ptr, int64_t len) {
  int64_t sum = 0;
  for (int64_t i = 0; i < len; i++) {
    sum += ptr[i];
  }
  return sum;
}

void c_fill_point(int64_t x, int64_t y, CPoint* out) {
  out->x = x;
  out->y = y;
}

static int64_t g_freed_count = 0;

void* c_handle_new(int64_t v) {
  int64_t* p = (int64_t*)malloc(sizeof(int64_t));
  *p = v;
  return (void*)p;
}

int64_t c_handle_read(void* h) {
  return *(int64_t*)h;
}

void c_handle_free(void* h) {
  if (h != NULL) {
    g_freed_count += 1;
    free(h);
  }
}

int64_t c_freed_count(void) {
  return g_freed_count;
}
"#,
    )
    .unwrap();

    // 3. Configure `gob.toml` with `[build]` + `[ffi]`.
    fs::write(
        dir.join("gob.toml"),
        r#"
[build]
target = "native"

[ffi]
c_sources = ["native/clib.c"]
search_paths = ["libs"]
links = ["gobext"]
"#,
    )
    .unwrap();

    // 4. Write Gobln program exercising all C ABI FFI features.
    let gob_src = r#"
use std::ffi::Ffi;
use std::sys::Sys;
use std::collections::vec::Vec;

type CPoint = (x: i64, y: i64) derive(CRepr);

enum CMode {
  Add,
  Mul,
  Sub,
}

extern "C" {
  fn ext_triple(x: i64) -> i64;
  fn c_add_points(a: CPoint, b: CPoint) -> CPoint;
  fn c_apply_mode(mode: CMode, a: i64, b: i64) -> i64;
  fn c_str_len(s: RawPtr) -> i64;
  fn c_sum_i64(ptr: RawPtr, len: i64) -> i64;
  fn c_fill_point(x: i64, y: i64, out: OutBuf[CPoint]);
  fn c_handle_new(v: i64) -> RawPtr;
  fn c_handle_read(h: RawPtr) -> i64;
  fn c_handle_free(h: RawPtr);
  fn c_freed_count() -> i64;
}

fn use_managed_handle() -> i64 with(Ffi) {
  let raw = c_handle_new(77);
  let managed = Ffi::manage(raw, c_handle_free);
  let inner = Ffi::managed_raw(managed);
  if Ffi::ptr_is_null(inner) {
    0
  } else {
    c_handle_read(inner)
  }
}

fn main() with(Ffi, Sys) {
  // 1. Static archive linked via `[ffi] links` & `search_paths`
  let t = ext_triple(14); // 42

  // 2. CRepr struct passed & returned by value
  let p1: CPoint = (10, 20);
  let p2: CPoint = (5, 7);
  let p3 = c_add_points(p1, p2); // (15, 27)

  // 3. Zero-payload enum passed to C
  let m_val = c_apply_mode(CMode::Mul, 6, 7); // 42

  // 4. Ffi::with_c_str
  let slen = Ffi::with_c_str("gobln-c-abi", |ptr| c_str_len(ptr)); // 11

  // 5. Ffi::with_slice
  let nums: Vec[i64] = [10, 20, 30, 40];
  let vsum = Ffi::with_slice(nums, |ptr, len| c_sum_i64(ptr, len)); // 100

  // 6. Ffi::out_ptr + Ffi::read_out for CRepr struct
  let buf = Ffi::out_ptr[CPoint]();
  c_fill_point(11, 22, buf);
  let filled = Ffi::read_out(buf); // (11, 22)

  // 7. Ffi::manage automatic destructor when RC drops to 0
  let before_free = c_freed_count();
  let hval = use_managed_handle();
  let after_free = c_freed_count();

  if t != 42 { Sys::exit(10) }
  else if p3.x != 15 || p3.y != 27 { Sys::exit(11) }
  else if m_val != 42 { Sys::exit(12) }
  else if slen != 11 { Sys::exit(13) }
  else if vsum != 100 { Sys::exit(14) }
  else if filled.x != 11 || filled.y != 22 { Sys::exit(15) }
  else if before_free != 0 { Sys::exit(16) }
  else if hval != 77 { Sys::exit(17) }
  else if after_free != 1 { Sys::exit(18) }
  else { }
}
"#;

    let src_path = dir.join("ffi_app.gob");
    fs::write(&src_path, gob_src).unwrap();

    let out = Command::new(gob_binary())
        .args(["exec", "--no-cache", src_path.to_str().unwrap()])
        .output()
        .expect("run ffi_app.gob via gob.toml");
    assert_eq!(
        out.status.code(),
        Some(0),
        "C ABI FFI test failed!\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase5_llvm_sroa_unboxing_and_fused_pipeline() {
    let src = r#"
use std::collections::array::Array;
use std::sys::Sys;
use std::collections::vec::{collect, fold};

type Vec2 = (x: i64, y: i64);

fn non_escaping_sroa(a: i64, b: i64) -> i64 {
  let v: Vec2 = (a + 1, b + 2);
  let arr: Array[i64, 4] = [v.x, v.y, a * 2, b * 3];
  let opt: Option[i64] = array::get(arr, 0) + array::get(arr, 1) + array::get(arr, 2) + array::get(arr, 3);
  match opt {
    Option::Some(total) -> total,
    Option::None -> 0,
  }
}

fn main() with(Sys) {
  let s = non_escaping_sroa(3, 4); // (4 + 6 + 6 + 12) = 28
  let xs: Vec[i64] = [1, 2, 3, 4, 5, 6];
  let fused = fold(
    collect(xs, |x| {
      guard x % 2 == 0;
      x + 1
    }),
    0,
    |acc, x| acc + x,
  );
  // evens: 2,4,6 -> +1 => 3,5,7 -> sum = 15; 28 + 15 = 43
  match narrow[i32](s + fused) {
    Option::Some(code) -> Sys::exit(code),
    Option::None -> Sys::exit(1),
  }
}
"#;

    let (_ir, opt_ll) =
        compile_to_llvm_ir("sroa.gob", src, OptLevel::O2).expect("compile_to_llvm_ir");

    // Under LLVM O2 + SROA stack promotion, `non_escaping_sroa` (or inlined into `main`)
    // must eliminate all `@gob_alloc` heap allocations for non-escaping Vec2/Array/Option!
    if let Some(idx) = opt_ll.find("_non_escaping_sroa(") {
        let start = opt_ll[..idx].rfind("define ").unwrap_or(idx);
        let end = opt_ll[start..]
            .find("\n}")
            .map(|i| start + i)
            .unwrap_or(opt_ll.len());
        let fn_body = &opt_ll[start..end];
        assert!(
            !fn_body.contains("@gob_alloc"),
            "SROA must eliminate heap `@gob_alloc` for non-escaping struct/array/Option:\n{fn_body}"
        );
    }

    let dir = fresh_temp_dir("sroa_fused");
    let src_path = dir.join("sroa.gob");
    fs::write(&src_path, src).unwrap();
    let out = Command::new(gob_binary())
        .args([
            "exec",
            "--target",
            "native",
            "--no-cache",
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("run sroa.gob natively");
    assert_eq!(
        out.status.code(),
        Some(43),
        "expected exit code 43 from SROA + fused pipeline, stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase5_implicit_prelude_wasi_and_native() {
    // ZERO `use` statements! Exercises every single Standard Prelude item on both `--target wasi` and `--target native`.
    let src = r#"
type BoxedNum = (v: i64) derive(Eq, Ord, Hash, Show);

fn add_generic[T: Numeric](a: T, b: T) -> T {
  a + b
}

fn check_error(flag: bool) -> i64 with(Failed[Error]) {
  if flag {
    let e: Error = (ErrorKind::Other, "prelude-fail", None);
    Failed::raise(e)
  } else {
    10
  }
}

fn main() with(Console, Diverge, Failed[Error]) {
  // 1. Option (Some, None), Result (Ok, Err), Step (Continue, Stop) unqualified & qualified
  let o: Option[i64] = Some(5);
  let ov = match o {
    Some(x) -> x,
    None -> 0,
  };
  let r: Result[i64, String] = Ok(ov + 2);
  let rv = match r {
    Ok(x) -> x,
    Err(_) -> 0,
  };

  // 2. Vec, String, Map, Set + derived Eq/Ord/Hash/Show + Numeric generic bound
  let xs: Vec[i64] = [1, 2, 3];
  let m0: Map[BoxedNum, i64] = map::new();
  let m = m0.(map::insert)((rv,), add_generic(10, 20));
  let mv = match map::get(m, (7,)) {
    Some(v) -> v,
    None -> 0,
  };
  let st0: Set[i64] = set::new();
  let st = st0.(set::insert)(1).(set::insert)(2);

  // 3. Traversal primitives: collect, each, eachb, fold, foldb, scan, scanb, converge, event_loop
  let doubled = collect(xs, |x| x * 2);
  let sum = fold(doubled, 0, |acc, x| acc + x); // 12
  let scanned = scan([1, 2], 0, |acc, x| acc + x).collect();
  let scan_sum = fold(scanned, 0, |acc, x| acc + x); // 1 + 3 = 4
  each(0..2, |_| ());
  let fuv = foldb(1..10, 0, |acc, x| {
    if acc + x >= 6 { Stop(acc + x) } else { Continue(acc + x) }
  });
  let conv = converge(1, 5, |s| {
    if s >= 4 { Stop(s) } else { Continue(s * 2) }
  });
  let conv_v = match conv {
    Some(v) -> v,
    None -> 0,
  };
  let ev = event_loop(0, |s| {
    if s == 3 { Stop(s * 10) } else { Continue(s + 1) }
  });

  // 4. Error & Failed[Error]
  let ok_v = check_error(false);

  // 5. Qualified Console (Console::print / Console::println / Console::read_line)
  let line = Console::read_line();
  Console::print("echo:");
  Console::println("{line}|mv={mv}|sum={sum}|scan={scan_sum}|fu={fuv}|conv={conv_v}|ev={ev}|set={set::len(st)}|ok={ok_v}");
}
"#;

    let dir = fresh_temp_dir("prelude");
    let src_path = dir.join("prelude.gob");
    fs::write(&src_path, src).unwrap();

    for target in ["wasi", "native"] {
        let mut child = Command::new(gob_binary())
            .args([
                "exec",
                "--target",
                target,
                "--no-cache",
                src_path.to_str().unwrap(),
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn gob run");
        {
            use std::io::Write as _;
            let stdin = child.stdin.as_mut().expect("piped stdin");
            stdin.write_all(b"hello-prelude\n").expect("write stdin");
        }
        let out = child.wait_with_output().expect("wait gob run");
        assert_eq!(
            out.status.code(),
            Some(0),
            "prelude program failed on --target {target}!\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "echo:hello-prelude|mv=30|sum=12|scan=4|fu=6|conv=4|ev=30|set=2|ok=10",
            "unexpected output on --target {target}"
        );
    }

    // Verify Prelude `println` works with `with(Console)`, requires `Console` effect, and `read_line` stays qualified
    let prelude_println_ok = "fn main() with(Console) { println(\"ok\") }";
    let ast_ok = gobln::parse_source("ok_print.gob", prelude_println_ok).expect("parse");
    gobln::check_program("ok_print.gob", prelude_println_ok, &ast_ok)
        .expect("prelude println with(Console) must succeed");

    let pure_println = "fn main() { println(\"nope\") }";
    let ast_pure = gobln::parse_source("pure_print.gob", pure_println).expect("parse");
    let errs_pure = gobln::check_program("pure_print.gob", pure_println, &ast_pure)
        .expect_err("pure println must fail");
    assert!(
        errs_pure
            .iter()
            .any(|e| e.error_code == "E0201_EFFECT_MISMATCH")
    );

    let unqualified_read_line = "fn main() with(Console) { let _ = read_line(); }";
    let ast = gobln::parse_source("bad_read_line.gob", unqualified_read_line).expect("parse");
    let errs = gobln::check_program("bad_read_line.gob", unqualified_read_line, &ast)
        .expect_err("unqualified read_line must fail");
    assert!(
        errs.iter()
            .any(|e| e.error_code == "E0203_UNDEFINED_SYMBOL")
    );

    // Verify `event_loop` without `with(Diverge)` is rejected!
    let bad_ev = "fn main() { let _ = event_loop(0, |s| Stop(s)); }";
    let ast2 = gobln::parse_source("bad_ev.gob", bad_ev).expect("parse");
    let errs2 = gobln::check_program("bad_ev.gob", bad_ev, &ast2)
        .expect_err("event_loop without Diverge must fail");
    assert!(
        errs2
            .iter()
            .any(|e| e.error_code == "E0201_EFFECT_MISMATCH")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_fs_api_and_effect_composition_wasi_and_native() {
    let root = fresh_temp_dir("fs_and_effects");

    for target in ["wasi", "native"] {
        let base_dir = root.join(format!("work_{target}"));
        let base_str = base_dir.to_str().unwrap().replace('\\', "/");
        let src_path = root.join(format!("fs_test_{target}.gob"));

        let src = format!(
            r#"
use std::io::{{file_name, file_type, path}};
effect AppIo = Console + Fs;

fn write_and_log(p: String, body: String) -> bool with(Io) {{
  let ok = match Fs::write_string(p, body) {{
    Ok(_) -> true,
    Err(_) -> false,
  }};
  Console::print("wrote:");
  Console::println(body);
  ok
}}

fn check_explicit_pair(p: String) -> bool with(Console, Fs) {{
  // `with(Console, Fs)` can call `with(Io)` and vice versa!
  write_and_log(p, "hello-fs")
}}

fn run_fs_suite() -> i64 with(AppIo) {{
  let root = "{base_str}";
  let sub = "{base_str}/nested/dir";
  let empty_dir = "{base_str}/empty_dir";
  let f1 = "{base_str}/nested/dir/a.txt";
  let f2 = "{base_str}/nested/dir/b.txt";
  let f3 = "{base_str}/nested/dir/c.txt";
  let bin_file = "{base_str}/nested/dir/bytes.bin";
  let missing = "{base_str}/does_not_exist.txt";

  // 1. create_dir_all + create_dir + remove_dir
  let mk1 = match Fs::create_dir_all(sub) {{ Ok(_) -> 1, Err(_) -> 0 }};
  let mk2 = match Fs::create_dir(empty_dir) {{ Ok(_) -> 1, Err(_) -> 0 }};
  let ex_empty_before = match Fs::exists(empty_dir) {{ Ok(b) -> if b {{ 1 }} else {{ 0 }}, Err(_) -> 0 }};
  let rm_empty = match Fs::remove_dir(empty_dir) {{ Ok(_) -> 1, Err(_) -> 0 }};
  let ex_empty_after = match Fs::exists(empty_dir) {{ Ok(b) -> if !b {{ 1 }} else {{ 0 }}, Err(_) -> 0 }};

  // 2. write_string (via Io & Console+Fs interop) + exists + read_to_string
  let w_ok = if check_explicit_pair(f1) {{ 1 }} else {{ 0 }};
  let ex1 = match Fs::exists(f1) {{ Ok(b) -> if b {{ 1 }} else {{ 0 }}, Err(_) -> 0 }};
  let rd1 = match Fs::read_to_string(f1) {{
    Ok(s) -> if s == "hello-fs" {{ 1 }} else {{ 0 }},
    Err(_) -> 0,
  }};

  // 3. copy + rename
  let cp_ok = match Fs::copy(f1, f2) {{
    Ok(n) -> if n == 8u64 {{ 1 }} else {{ 0 }},
    Err(_) -> 0,
  }};
  let rn_ok = match Fs::rename(f2, f3) {{ Ok(_) -> 1, Err(_) -> 0 }};
  let f2_gone = match Fs::exists(f2) {{ Ok(b) -> if !b {{ 1 }} else {{ 0 }}, Err(_) -> 0 }};
  let f3_ok = match Fs::read_to_string(f3) {{
    Ok(s) -> if s == "hello-fs" {{ 1 }} else {{ 0 }},
    Err(_) -> 0,
  }};

  // 4. binary Vec[u8] write + read round-trip
  let raw_bytes: Vec[u8] = [0u8, 1u8, 42u8, 127u8, 255u8];
  let bw_ok = match Fs::write(bin_file, raw_bytes) {{ Ok(_) -> 1, Err(_) -> 0 }};
  let br_ok = match Fs::read(bin_file) {{
    Ok(bs) -> if len(bs) == 5 && bs[0] == 0u8 && bs[2] == 42u8 && bs[4] == 255u8 {{ 1 }} else {{ 0 }},
    Err(_) -> 0,
  }};

  // 5. read_dir + DirEntry (`path`, `file_name`, `file_type`, `DirEntry::file_name`, field access)
  let rd_dir_ok = match Fs::read_dir(sub) {{
    Ok(entries) -> {{
      let cnt_ok = len(entries) == 3;
      let n0 = file_name(entries[0]);
      let n1 = DirEntry::file_name(entries[1]);
      let n2 = entries[2].file_name;
      let p0 = path(entries[0]);
      let t0 = file_type(entries[0]) == FileType::File && entries[0].file_type == FileType::File;
      if cnt_ok && n0 == "a.txt" && n1 == "bytes.bin" && n2 == "c.txt" && p0 == f1 && t0 {{ 1 }} else {{ 0 }}
    }},
    Err(_) -> 0,
  }};

  // 6. nonexistent path must return Err(IoError) with ErrorKind::NotFound
  let err_ok = match Fs::read_to_string(missing) {{
    Ok(_) -> 0,
    Err(e) -> if e.kind == ErrorKind::NotFound && len(e.message) > 0 {{ 1 }} else {{ 0 }},
  }};

  // 7. remove_file + remove_dir_all
  let rmf_ok = match Fs::remove_file(f3) {{ Ok(_) -> 1, Err(_) -> 0 }};
  let f3_gone = match Fs::exists(f3) {{ Ok(b) -> if !b {{ 1 }} else {{ 0 }}, Err(_) -> 0 }};
  let rma_ok = match Fs::remove_dir_all(root) {{ Ok(_) -> 1, Err(_) -> 0 }};
  let root_gone = match Fs::exists(root) {{ Ok(b) -> if !b {{ 1 }} else {{ 0 }}, Err(_) -> 0 }};

  mk1 + mk2 + ex_empty_before + rm_empty + ex_empty_after
    + w_ok + ex1 + rd1 + cp_ok + rn_ok + f2_gone + f3_ok
    + bw_ok + br_ok + rd_dir_ok + err_ok + rmf_ok + f3_gone + rma_ok + root_gone
}}

fn main() with(Io) {{
  let score = run_fs_suite();
  Console::println("score={{score}}");
}}
"#
        );

        fs::write(&src_path, src).unwrap();
        let out = Command::new(gob_binary())
            .args([
                "exec",
                "--target",
                target,
                "--no-cache",
                src_path.to_str().unwrap(),
            ])
            .output()
            .expect("run gob");
        assert_eq!(
            out.status.code(),
            Some(0),
            "Fs & effect alias E2E failed on --target {target}!\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("wrote:hello-fs") && stdout.contains("score=20"),
            "unexpected stdout on --target {target}: {stdout}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn e2e_multiline_and_raw_strings_wasi_and_native() {
    let root = fresh_temp_dir("multiline_strings");
    let src_path = root.join("multiline.gob");

    let src = r####"
fn main() with(Console) {
  let dedented = """
      line 1
        line 2

      line 4
      """;
  let ok_dedent = dedented == "line 1\n  line 2\n\nline 4";

  let continued = """
      alpha \
      beta \
      gamma
      delta
      """;
  let ok_cont = continued == "alpha beta gamma\ndelta";

  let quotes = """
      He said "hi" and ""wow""
      escaped end\"
      """;
  let ok_quotes = quotes == "He said \"hi\" and \"\"wow\"\"\nescaped end\"";

  let post_dedent_escape = """
      top\n  keep_spaces\t{{braces}}
      """;
  let ok_post_escape = post_dedent_escape == "top\n  keep_spaces\t\{braces\}";

  let raw_ml = r"""
      C:\Users\gobln\n
      {not_interpolated} "raw"
      """;
  let ok_raw_ml = raw_ml == "C:\\Users\\gobln\\n\n\{not_interpolated\} \"raw\"";

  let raw_single = r"foo\n{bar}";
  let ok_raw_single = raw_single == "foo\\n\{bar\}";

  let name = "Gobln";
  let a = 19;
  let b = 23;
  // Multi-line interpolated variable must NOT have its own indentation stripped!
  let body = "row0\n  row1\nrow2";
  let interpolated = """
      Title: {name}
      Sum: {
        a + b
      }
      Body:
      {body}
      End
      """;
  let expected_interp = "Title: Gobln\nSum: 42\nBody:\nrow0\n  row1\nrow2\nEnd";
  let ok_interp = interpolated == expected_interp;

  if ok_dedent && ok_cont && ok_quotes && ok_post_escape && ok_raw_ml && ok_raw_single && ok_interp {
    Console::println("multiline-all-ok");
  } else {
    Console::println("FAIL");
  };
}
"####;

    fs::write(&src_path, src).unwrap();

    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args([
                "exec",
                "--target",
                target,
                "--no-cache",
                src_path.to_str().unwrap(),
            ])
            .output()
            .expect("run gob");
        assert_eq!(
            out.status.code(),
            Some(0),
            "multiline string E2E failed on --target {target}!\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "multiline-all-ok",
            "unexpected output on --target {target}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn e2e_try_operator_multi_failed_fusion_and_fbip_wasi_and_native() {
    let root = fresh_temp_dir("try_operator");
    let data_file = root.join("nums.txt");
    fs::write(&data_file, "10\n20\n30\n").unwrap();
    let data_path = data_file.to_str().unwrap().replace('\\', "/");
    let missing_path = root
        .join("missing.txt")
        .to_str()
        .unwrap()
        .replace('\\', "/");
    let src_path = root.join("try_e2e.gob");

    let src = format!(
        r#"
use std::error::catch;
use std::testing::assert;

type NumParseError = (reason: String) derive(Eq, Show);

fn parse_pos(s: String) -> Result[i64, NumParseError] {{
  if s == "10" {{
    Ok(10)
  }} else if s == "20" {{
    Ok(20)
  }} else if s == "30" {{
    Ok(30)
  }} else {{
    Err(("bad:".(string::append)(s),))
  }}
}}

fn ok_val(n: i64) -> Result[i64, NumParseError] {{
  Ok(n)
}}

fn err_val(msg: String) -> Result[i64, NumParseError] {{
  Err((msg,))
}}

// 1. Basic `?`, `a()? + b()?`, `Fs::read_to_string(p)?.(string::lines)()`, `p.(Fs::read_to_string)()?`,
//    `Result::or_fail`, `Option::ok_or`, and multi-Failed union `with(Fs, Failed[IoError], Failed[NumParseError])`.
fn sum_file_and_opt(p: String, opt: Option[i64]) -> i64 with(Fs, Failed[IoError], Failed[NumParseError]) {{
  let lines = Fs::read_to_string(p)?.(string::lines)();
  let raw_again = p.(Fs::read_to_string)()?;
  let raw_or_fail = Fs::read_to_string(p).(Result::or_fail)();
  assert(raw_again == raw_or_fail);
  let pair_sum = parse_pos(lines[0])? + parse_pos(lines[1])?;
  let third = parse_pos(lines[2])?;
  let miss: NumParseError = ("missing-opt",);
  let bonus = opt.(Option::ok_or)(miss)?;
  pair_sum + third + bonus
}}

// 2. Short-circuit verification: subsequent side effect MUST NOT run after `Err(e)?`.
fn short_circuit_check() -> i64 with(Console, Failed[NumParseError]) {{
  let a = ok_val(7)?;
  let b = err_val("early-stop")?;
  Console::println("MUST-NOT-PRINT");
  a + b
}}

// 3. Fused `map.collect` and `map.fold` with `?` failing at 3rd element (4th+ NEVER evaluated!).
fn step_with_log(x: i64) -> Result[String, NumParseError] with(Console) {{
  Console::print("v={{x}};");
  if x == 3 {{
    Err(("fail-3",))
  }} else {{
    let s = string::with_capacity(16).(string::append)("k-");
    Ok(string::append(s, Show::show(x)))
  }}
}}

fn fused_collect_fail() -> Vec[String] with(Console, Failed[NumParseError]) {{
  (1..=5).map(|x| step_with_log(x)?).collect()
}}

fn fused_fold_fail() -> String with(Console, Failed[NumParseError]) {{
  let init = string::with_capacity(32);
  (1..=5)
    .map(|x| step_with_log(x)?)
    .fold(init, |acc, s| string::append(acc, s))
}}

fn main() with(Io) {{
  // Happy path: 10 + 20 + 30 + 5 = 65
  let r_ok = handle {{ sum_file_and_opt("{data_path}", Some(5)) }} {{
    Failed[IoError]::raise(_) -> -1,
    Failed[NumParseError]::raise(_) -> -2,
  }};
  assert(r_ok == 65);

  // Missing file propagates Failed[IoError] with ErrorKind::NotFound
  let r_io_err = handle {{ sum_file_and_opt("{missing_path}", Some(5)) }} {{
    Failed[IoError]::raise(e) -> if e.kind == ErrorKind::NotFound && len(e.message) > 0 {{ 101 }} else {{ 0 }},
    Failed[NumParseError]::raise(_) -> -2,
  }};
  assert(r_io_err == 101);

  // None.(Option::ok_or)(...)? propagates Failed[NumParseError]
  let r_opt_err = handle {{ sum_file_and_opt("{data_path}", None) }} {{
    Failed[IoError]::raise(_) -> -1,
    Failed[NumParseError]::raise(e) -> if e.reason == "missing-opt" {{ 202 }} else {{ 0 }},
  }};
  assert(r_opt_err == 202);

  // Short-circuit check
  let r_sc = catch(|| short_circuit_check());
  let sc_ok = match r_sc {{
    Ok(_) -> false,
    Err(e) -> e.reason == "early-stop",
  }};
  assert(sc_ok);

  // Fused collect + fold early exit at element 3 (elements 4 and 5 must NOT print!)
  let r_fc = catch(|| fused_collect_fail());
  let fc_ok = match r_fc {{
    Ok(_) -> false,
    Err(e) -> e.reason == "fail-3",
  }};
  assert(fc_ok);

  let r_ff = catch(|| fused_fold_fail());
  let ff_ok = match r_ff {{
    Ok(_) -> false,
    Err(e) -> e.reason == "fail-3",
  }};
  assert(ff_ok);

  Console::println("try-e2e-ok");
}}
"#
    );

    fs::write(&src_path, src).unwrap();

    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args([
                "exec",
                "--target",
                target,
                "--no-cache",
                src_path.to_str().unwrap(),
            ])
            .output()
            .expect("run gob");
        assert_eq!(
            out.status.code(),
            Some(0),
            "try operator E2E failed on --target {target}!\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("MUST-NOT-PRINT"),
            "short-circuit failed on --target {target}: {stdout}"
        );
        assert!(
            !stdout.contains("v=4;") && !stdout.contains("v=5;"),
            "fused loop evaluated elements after Err on --target {target}: {stdout}"
        );
        assert_eq!(
            stdout.trim(),
            "v=1;v=2;v=3;v=1;v=2;v=3;try-e2e-ok",
            "unexpected output on --target {target}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}
