use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fmt, fs};

use gobln::{check_program, emit_wasm, format_diagnostics_json, lower_program, parse_source};
use wasmtime::{Caller, Engine, Linker, Module, Store};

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
    let dir = std::env::temp_dir().join(format!("gobln_vs_{name}_{}_{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[derive(Debug)]
struct ProcExit(i32);

impl fmt::Display for ProcExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

struct RunStats {
    exit_code: i32,
    alloc_count: i32,
    live_allocs: i32,
}

fn run_wasm_telemetry(source: &str) -> RunStats {
    let owned = source.to_string();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || run_wasm_telemetry_inner(&owned))
        .expect("spawn telemetry thread")
        .join()
        .expect("telemetry thread panicked")
}

fn run_wasm_telemetry_inner(source: &str) -> RunStats {
    let ast = parse_source("vs_tel.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("vs_tel.gob", source, &ast)
        .unwrap_or_else(|diags| panic!("typeck failed:\n{}", format_diagnostics_json(&diags)));
    let ir = lower_program(&typed);
    let wasm_bytes = emit_wasm(&ir);

    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("emitted .wasm binary must pass wasmparser validation");

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("wasmtime must load module");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("register proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |_caller: Caller<'_, ()>,
             _fd: i32,
             _iovs: i32,
             _iovs_len: i32,
             _nwritten: i32|
             -> i32 { 0 },
        )
        .expect("register fd_write");

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate Wasm module");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start export");
    let get_alloc_count = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .expect("__gob_alloc_count export");
    let get_live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs export");

    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => err
            .downcast_ref::<ProcExit>()
            .map(|p| p.0)
            .unwrap_or_else(|| panic!("unexpected trap: {err}")),
    };
    let alloc_count = get_alloc_count.call(&mut store, ()).unwrap();
    let live_allocs = get_live_allocs.call(&mut store, ()).unwrap();
    RunStats {
        exit_code,
        alloc_count,
        live_allocs,
    }
}

fn run_both_targets(name: &str, src: &str, expected_stdout: &str) {
    let bin = gob_binary();
    let dir = fresh_temp_dir(name);
    let file = dir.join(format!("{name}.gob"));
    fs::write(&file, src).expect("write source");

    for target in ["wasi", "native"] {
        let out = Command::new(bin)
            .args(["exec", "--no-cache", "--target", target])
            .arg(&file)
            .output()
            .expect("run gob");
        assert!(
            out.status.success(),
            "[{name}][target={target}] failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected_stdout,
            "[{name}][target={target}] stdout mismatch"
        );
    }
}

fn assert_traps_on_both_targets(name: &str, src: &str) {
    let bin = gob_binary();
    let dir = fresh_temp_dir(name);
    let file = dir.join(format!("{name}.gob"));
    fs::write(&file, src).expect("write source");

    for target in ["wasi", "native"] {
        let out = Command::new(bin)
            .args(["exec", "--no-cache", "--target", target])
            .arg(&file)
            .output()
            .expect("run gob");
        assert!(
            !out.status.success(),
            "[{name}][target={target}] expected runtime trap, but exited cleanly with stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

#[test]
fn e2e_std_slice_module_subslicing_cow_and_to_vec_wasi_and_native() {
    // Pure `slice::*`, CoW, and `to_vec` assertions live in `tests/gob/vec_and_slice.gob`.
    // Bounds traps on slice.slice (`start > end` and `end > len`)
    assert_traps_on_both_targets(
        "slice_slice_start_gt_end",
        r#"
fn main() {
  let xs: Vec[i64] = [1, 2, 3, 4];
  let s = vec::slice(xs, 0usize, 4usize);
  let _ = slice::slice(s, 3usize, 1usize);
}
"#,
    );
    assert_traps_on_both_targets(
        "slice_slice_end_gt_len",
        r#"
fn main() {
  let xs: Vec[i64] = [1, 2, 3, 4];
  let s = vec::slice(xs, 1usize, 3usize);
  let _ = slice::slice(s, 0usize, 3usize);
}
"#,
    );
}

#[test]
fn e2e_vec_alloc_update_swap_append_reverse_fbip_and_cow_wasi_and_native() {
    // Pure `Vec` alloc/update/swap/append/reverse/CoW assertions live in `tests/gob/vec_and_slice.gob`.
    // Keep stdout callback trace check (`upd:2`), exact Wasm telemetry, and OOB traps in Rust.
    let audit_src = r#"
effect Audit {
  fn log(v: i64);
}

fn inc_logged(x: i64) -> i64 with(Audit) {
  Audit::log(x);
  x + 100
}

fn main() with(Console) {
  let orig: Vec[i64] = [1, 2, 3];
  let _updated = handle {
    vec::update(orig, 1, |x| inc_logged(x))
  } {
    Audit::log(v) -> {
      Console::println("upd:{v}");
      resume(())
    }
  };
}
"#;
    run_both_targets("vec_update_audit_stdout", audit_src, "upd:2\n");

    // Verify FBIP in-place (`rc == 1`) performs ZERO extra allocations for `vec.update`, `vec.swap`, `vec.reverse`, `vec.with_capacity(0)`!
    let fbip_tel_src = r#"
use std::testing::assert;

fn main() {
  // 1 alloc for Vec header (cap == 0 => 0 data buffer alloc)
  let e0: Vec[i64] = vec::with_capacity(0usize);
  assert(len(e0) == 0usize);

  // Build unique Vec[i64] of capacity 4 (2 allocs: header + data)
  let v = vec::with_capacity[i64](4usize)
    .(vec::push)(10)
    .(vec::push)(20)
    .(vec::push)(30)
    .(vec::push)(40);
  // All three mutations are at last-use (`rc == 1`) => 0 extra heap allocations!
  let v2 = vec::update(v, 1usize, |x| x + 5);
  let v3 = vec::swap(v2, 0usize, 3usize);
  let v4 = vec::reverse(v3);
  assert(v4[0] == 10 && v4[1] == 30 && v4[2] == 25 && v4[3] == 40);
}
"#;
    let stats = run_wasm_telemetry(fbip_tel_src);
    assert_eq!(stats.exit_code, 0);
    assert_eq!(stats.live_allocs, 0);
    // e0 = 1 alloc (header only, cap == 0 => 0 data alloc); v = 2 allocs (header + data); update/swap/reverse = 0 extra allocs!
    assert_eq!(
        stats.alloc_count, 3,
        "expected exactly 3 allocs (1 for cap=0 header + 2 for v, 0 for in-place update/swap/reverse), got {}",
        stats.alloc_count
    );

    // Out-of-bounds traps on vec.update and vec.swap
    assert_traps_on_both_targets(
        "vec_update_oob",
        "fn main() { let xs: Vec[i64] = [1, 2]; let _ = vec::update(xs, 2usize, |x| x + 1); }",
    );
    assert_traps_on_both_targets(
        "vec_swap_oob_i",
        "fn main() { let xs: Vec[i64] = [1, 2]; let _ = vec::swap(xs, 2usize, 0usize); }",
    );
    assert_traps_on_both_targets(
        "vec_swap_oob_j",
        "fn main() { let xs: Vec[i64] = [1, 2]; let _ = vec::swap(xs, 0usize, 5usize); }",
    );
}

#[test]
fn e2e_vec_sort_by_key_dedup_binary_search_wasi_and_native() {
    // Pure stability, f64 total order, dedup, and binary_search assertions live in `tests/gob/vec_and_slice.gob`.
    // Keep exact `KeyTrace` stdout evaluation-order check in Rust.
    let src = r#"
type Item = (id: i64, tag: String, score: f64) derive(Eq, Show);

effect KeyTrace {
  fn eval(id: i64);
}

fn main() with(Console) {
  let items: Vec[Item] = [
    Item(1, "b", 2.0),
    Item(2, "a", 1.0),
    Item(3, "b", 3.0),
    Item(4, "a", 0.5),
  ];
  let _by_tag = handle {
    vec::sort_by_key(items, |it| {
      KeyTrace::eval(it.id);
      it.tag
    })
  } {
    KeyTrace::eval(id) -> {
      Console::println("k:{id}");
      resume(())
    }
  };
}
"#;
    run_both_targets("sort_key_trace", src, "k:1\nk:2\nk:3\nk:4\n");
}

#[test]
fn e2e_native_zero_leak_vec_and_slice_operations() {
    let src = r#"
use std::collections::slice::Slice;
use std::testing::assert;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn work() -> i64 {
  // 1. slice::slice + slice::to_vec + CoW
  let base: Vec[i64] = [10, 20, 30, 40, 50];
  let sl = vec::slice(base, 1usize, 5usize);
  let sub = slice::slice(sl, 1usize, 3usize);
  let copied = slice::to_vec(sub);
  let base2 = vec::set(base, 0usize, 99);
  let s1 = sub.sum() + copied.sum() + base2[0];

  // 2. with_capacity + repeat (count == 0 dropping dynamic String!) + from_array
  let w0: Vec[i64] = vec::with_capacity(0usize);
  let w1 = vec::with_capacity[i64](4usize).(vec::push)(1).(vec::push)(2);
  let rep0 = vec::repeat("drop:{s1}", 0usize);
  let rep3 = vec::repeat(5, 3usize);
  let fa = vec::from_array([7, 8, 9]);
  let s2 = (len(w0) as i64) + w1.sum() + (len(rep0) as i64) + rep3.sum() + fa.sum();

  // 3. update + swap + append (unique + shared + self) + reverse
  let u = [3, 1, 2].(vec::update)(0usize, |x| x + 10).(vec::swap)(0usize, 2usize).(vec::reverse)();
  let app = vec::append(u, [9, 8]);
  let s3 = app.sum();

  // 4. sort_by_key with DYNAMIC heap-allocated String keys (verifies zero key leaks!)
  let nums: Vec[i64] = [30, 10, 20, 5, 15];
  let sorted = vec::sort_by_key(nums, |n| "key-{n}");
  let s4 = sorted[0] + sorted[4];

  // 5. dedup + binary_search + next_permutation (including None drop!)
  let dd = vec::dedup([1, 1, 2, 2, 3, 3]);
  let bs_idx = match vec::binary_search(dd, 2) {
    Result::Ok(i) -> i as i64,
    Result::Err(i) -> i as i64,
  };
  let np_some = match vec::next_permutation([1, 2, 3]) {
    Option::Some(v) -> v[1],
    Option::None -> 0,
  };
  let np_none = match vec::next_permutation([3, 2, 1]) {
    Option::Some(v) -> v[0],
    Option::None -> 7,
  };

  s1 + s2 + s3 + s4 + (len(dd) as i64) + bs_idx + np_some + np_none
}

fn main() with(Ffi, Console) {
  let before = gob_get_live_allocs();
  let res = work();
  let after = gob_get_live_allocs();
  assert(after == before);
  Console::println("vec-slice-leak-free:{res}");
}
"#;
    let bin = gob_binary();
    let dir = fresh_temp_dir("native_zero_leak");
    let file = dir.join("native_zero_leak.gob");
    fs::write(&file, src).expect("write source");

    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .expect("run gob native");
    assert!(
        out.status.success(),
        "native zero-leak test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // s1 = 70 + 70 + 99 = 239
    // s2 = 0 + 3 + 0 + 15 + 24 = 42
    // s3 = (13+1+2) + (9+8) = 33
    // sorted by string key: "key-10","key-15","key-20","key-30","key-5" => sorted[0]=10, sorted[4]=5 => s4 = 15
    // len(dd)=3, bs_idx=1, np_some=3 ([1,3,2][1]), np_none=7 => 14
    // total = 239 + 42 + 33 + 15 + 14 = 343
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "vec-slice-leak-free:343\n"
    );
}

#[test]
fn typeck_checks_std_slice_split_and_trait_bounds_for_vec_ops() {
    // 1. `use std.collections.slice.Slice;` and `use std.slice;` succeed; `use std.collections.vec.Slice;` is rejected.
    let ok_slice =
        "use std::collections::slice::Slice;\nfn f(s: Slice[i64]) -> usize { slice::len(s) }\n";
    let ast_ok = parse_source("ok_slice.gob", ok_slice).expect("parse ok");
    check_program("ok_slice.gob", ok_slice, &ast_ok)
        .expect("std::collections::slice::Slice must resolve");
    let old_slice = "use std::slice::Slice;\nfn f(s: Slice[i64]) -> usize { slice::len(s) }\n";
    let ast_old = parse_source("old_slice.gob", old_slice).expect("parse ok");
    check_program("old_slice.gob", old_slice, &ast_old)
        .expect_err("std::slice::Slice must be rejected after moving to std::collections::slice");

    let old_vec_slice = "use std::collections::vec::Slice;\nfn f() {}\n";
    let ast_old = parse_source("old_vec_slice.gob", old_vec_slice).expect("parse ok");
    let errs_old = check_program("old_vec_slice.gob", old_vec_slice, &ast_old)
        .expect_err("std::collections::vec::Slice must be rejected after extracting std::slice");
    assert!(
        errs_old
            .iter()
            .any(|d| d.error_code == "E0203_UNDEFINED_SYMBOL"),
        "expected E0203_UNDEFINED_SYMBOL, got {errs_old:?}"
    );

    // 1b. Zero-use Prelude Plan 1 (`Array`, `Vec`, `array`, `vec`), explicit imports, local shadowing,
    //     no flat namespace pollution (`new()`), and clean rejection of legacy `use std.vec;` / `use std.array;`.
    let prelude_ok = r#"
fn zero_use_demo() -> Vec[i64] {
  let a: Array[i64, 3] = [10, 20, 30];
  let _n = array::len(a);
  let _x = a.get(1usize);
  let xs: Vec[i64] = vec::new();
  xs.push(1).push(2)
}

fn shadow_params(vec: i64, array: i64) -> i64 {
  vec + array
}

fn shadow_locals() -> i64 {
  let vec = 7;
  let array = 3;
  vec + array
}
"#;
    let ast_p = parse_source("prelude_plan1.gob", prelude_ok).expect("parse ok");
    check_program("prelude_plan1.gob", prelude_ok, &ast_p)
        .expect("Prelude Plan 1 must typecheck cleanly");

    let explicit_ok = r#"
use std::collections::vec;
use std::collections::vec::Vec;
use std::collections::array;
use std::collections::array::Array;

fn explicit_demo(a: Array[i64, 2]) -> Vec[i64] {
  let xs: Vec[i64] = vec::new().push(array::get(a, 0usize));
  xs
}
"#;
    let ast_e = parse_source("explicit_coll.gob", explicit_ok).expect("parse ok");
    check_program("explicit_coll.gob", explicit_ok, &ast_e)
        .expect("explicit imports alongside Prelude must succeed");

    for bad in [
        "use std::vec;\nfn f() {}\n",
        "use std::array;\nfn f() {}\n",
        "use std::vec::Vec;\nfn f() {}\n",
        "use std::array::Array;\nfn f() {}\n",
        "fn f() -> Vec[i64] { new() }\n",
    ] {
        let ast_b = parse_source("bad_legacy.gob", bad).expect("parse ok");
        let errs_b =
            check_program("bad_legacy.gob", bad, &ast_b).expect_err(&format!("must fail: {bad}"));
        assert!(
            errs_b
                .iter()
                .any(|d| d.error_code == "E0203_UNDEFINED_SYMBOL"),
            "expected E0203_UNDEFINED_SYMBOL for `{bad}`, got {errs_b:?}"
        );
    }

    // 2. Trait bounds enforced for `sort_by_key` (`K: Ord`), `dedup` (`T: Eq`), `binary_search` (`T: Ord`), `next_permutation` (`T: Ord`).
    let bad_bounds = [
        (
            "sort_by_key_no_ord",
            "type NoOrd = (x: i64);\nfn f(xs: Vec[NoOrd]) -> Vec[NoOrd] { vec::sort_by_key(xs, |v| v) }\n",
        ),
        (
            "dedup_no_eq",
            "type NoEq = (x: i64);\nfn f(xs: Vec[NoEq]) -> Vec[NoEq] { vec::dedup(xs) }\n",
        ),
        (
            "binary_search_no_ord",
            "type NoOrd = (x: i64);\nfn f(xs: Vec[NoOrd], t: NoOrd) -> Result[usize, usize] { vec::binary_search(xs, t) }\n",
        ),
        (
            "next_permutation_no_ord",
            "type NoOrd = (x: i64);\nfn f(xs: Vec[NoOrd]) -> Option[Vec[NoOrd]] { vec::next_permutation(xs) }\n",
        ),
    ];
    for (name, src) in bad_bounds {
        let ast = parse_source(&format!("{name}.gob"), src).expect("parse ok");
        let errs = check_program(&format!("{name}.gob"), src, &ast)
            .expect_err(&format!("{name} must fail trait bound check"));
        assert!(
            errs.iter()
                .any(|d| d.error_code == "E0303_UNSATISFIED_TRAIT_BOUND"),
            "[{name}] expected E0303_UNSATISFIED_TRAIT_BOUND, got {errs:?}"
        );
    }

    // 3. Unconstrained `[T]` (no `Clone` / `Eq` / `Ord` required!) works for `vec.repeat`, `vec.permutations`, `vec.combinations`.
    let unconstrained_ok = r#"
type Opaque = (x: i64);
fn f(o: Opaque) -> usize {
  let r = vec::repeat(o, 2usize);
  let p = vec::permutations(r);
  let c = vec::combinations(r, 1usize);
  len(p) + len(c)
}
"#;
    let ast_u = parse_source("unconstrained.gob", unconstrained_ok).expect("parse ok");
    check_program("unconstrained.gob", unconstrained_ok, &ast_u)
        .expect("vec::repeat / permutations / combinations must accept unconstrained [T]");
}
