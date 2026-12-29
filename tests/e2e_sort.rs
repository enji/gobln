//! End-to-end and type-check tests for `std::sort` and sorting helpers across all
//! applicable stdlib collections (`Vec`, `Slice`, `Array`, `Deque`, `NonEmpty`, `Map`,
//! `Set`, `PriorityQueue`, `Heap`), including stability, `Float` total order, large inputs
//! (stack-safety), and Native / CLI WASI / Wasmtime `.wasm` / `.cwasm` parity.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln_syntax::diagnostic::{E0203_UNDEFINED_SYMBOL, E0303_UNSATISFIED_TRAIT_BOUND};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("gobln_e2e_sort_{tag}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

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

        manifest_dir.join("target/debug/gob")
    })
}

#[test]
fn sort_rejects_non_ord_types_and_stuttered_sort_sort() {
    // Non-Ord nominal type must fail `sort::merge_sort` with E0303.
    let no_ord = r#"
use std::sort;
type NoOrd = (x: i64);
fn main() {
  let xs: Vec[NoOrd] = [NoOrd(2), NoOrd(1)];
  let _ = sort::merge_sort(xs);
}
"#;
    let ast = gobln::parse_source("no_ord.gob", no_ord).expect("parse");
    let errs = gobln::check_program("no_ord.gob", no_ord, &ast)
        .expect_err("NoOrd must fail sort::merge_sort");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303 for NoOrd, got: {errs:?}"
    );

    // `sort::sort` must not exist (no stuttering).
    let stutter = r#"
use std::sort;
fn main() {
  let _ = sort::sort([3, 1, 2]);
}
"#;
    let ast2 = gobln::parse_source("stutter.gob", stutter).expect("parse");
    let errs2 =
        gobln::check_program("stutter.gob", stutter, &ast2).expect_err("sort::sort must not exist");
    assert!(
        errs2.iter().any(|e| e.error_code == E0203_UNDEFINED_SYMBOL),
        "expected E0203 for sort::sort, got: {errs2:?}"
    );
}

#[test]
fn e2e_sort_all_collections_large_input_parity_and_zero_leak() {
    let dir = TempDirGuard::new("parity");
    let src = r#"
use std::collections::array;
use std::collections::deque::{self, Deque};
use std::collections::heap::{self, Heap};
use std::collections::map::{self, Map};
use std::collections::nonempty::{self, NonEmpty};
use std::collections::priority_queue::{self, PriorityQueue};
use std::collections::set::{self, Set};
use std::collections::slice::{self, Slice};
use std::collections::vec;
use std::sort;

fn main() with(Console) {
  // std::sort: stability, desc, key, Float total order
  let pairs: Vec[(i64, String)] = [(2, "a"), (1, "b"), (2, "c"), (1, "d")];
  let stable = sort::merge_sort_by_key[(i64, String), i64](pairs, |p: (i64, String)| p.0);
  let desc_in: Vec[i64] = [3, -1, 4, -1, 2];
  let desc = sort::merge_sort_by(desc_in, |a: i64, b: i64| Ord::cmp(b, a));
  let nan = 0.0 / 0.0;
  let fin: Vec[f64] = [nan, 2.0, 1.0 / 0.0, -3.5, -1.0 / 0.0, 0.0];
  let fsorted = sort::merge_sort(fin);

  // Vec, Slice, Array (via vec::from_array), Deque, NonEmpty
  let v_in: Vec[i64] = [5, -2, 3, -2, 0];
  let v = vec::sort(v_in);
  let sl_base: Vec[i64] = [9, 4, 1, 3, 2];
  let sl = sl_base.slice(1usize, 5usize).sort().to_vec();
  let arr: Array[i64, 4] = [4, -1, 2, -1];
  let arr_s = sort::merge_sort(vec::from_array(arr));
  let dq = deque::new[i64]().push_back(3).push_front(-2).push_back(1).push_back(-2);
  let dq_s = dq.sort();
  let ne = nonempty::new(3, [1, 2, 1]).sort();

  // Map, Set, PriorityQueue, Heap
  let m = map::new[String, i64]().insert("c", 3).insert("a", 1).insert("b", 2);
  let mk = m.sorted_keys();
  let me = m.sorted_entries();
  let s = set::new[i64]().insert(5).insert(-1).insert(3).insert(-1);
  let sv = s.to_sorted_vec();
  let pq = priority_queue::new[i64]().push(4).push(-2).push(7).push(4);
  let pqv = pq.to_sorted_vec();
  let h = heap::new[i64]().push(4).push(-2).push(7).push(4);
  let hv = h.to_sorted_vec();

  // Large reverse-ordered input (1500 elements): stack-safe iterative merge sort
  let init_big: Vec[i64] = vec::with_capacity(1500usize);
  let big = (0i64..1500i64).fold(init_big, |acc, i| acc.push(1499i64 - i));
  let big_s = sort::merge_sort(big);
  let big_ok = sort::is_sorted(big_s);
  let big_first = big_s.get(0usize).get_or(-1);
  let big_last = big_s.get(1499usize).get_or(-1);

  // Parity: builtin `vec::sort_by_key` vs `std::sort::merge_sort_by_key`
  let empty_p: Vec[(i64, String)] = [];
  let one_p: Vec[(i64, String)] = [(7, "only")];
  let neg_p: Vec[(i64, String)] = [(-1, "a"), (-5, "b"), (0, "c"), (-1, "d"), (2, "e"), (-5, "f")];
  let str_p: Vec[(String, i64)] = [("b", 1), ("a", 2), ("b", 3), ("a", 4), ("c", 5)];
  let f64_p: Vec[(f64, String)] = [
    (0.0 / 0.0, "nan1"),
    (1.0 / 0.0, "pinf"),
    (0.0, "pz"),
    (-1.0 / 0.0, "ninf"),
    (bitcast[f64](0x8000_0000_0000_0000u64), "nz"),
    (0.0 / 0.0, "nan2"),
    (-2.5, "neg"),
  ];
  let f32_p: Vec[(f32, String)] = [
    (0.0f32 / 0.0f32, "nan1"),
    (1.0f32 / 0.0f32, "pinf"),
    (0.0f32, "pz"),
    (-1.0f32 / 0.0f32, "ninf"),
    (bitcast[f32](0x8000_0000u32), "nz"),
    (-1.5f32, "neg"),
  ];
  let pe_empty = vec::sort_by_key(empty_p, |p| p.0) == sort::merge_sort_by_key[(i64, String), i64](empty_p, |p: (i64, String)| p.0);
  let pe_one = vec::sort_by_key(one_p, |p| p.0) == sort::merge_sort_by_key[(i64, String), i64](one_p, |p: (i64, String)| p.0);
  let pe_neg = vec::sort_by_key(neg_p, |p| p.0) == sort::merge_sort_by_key[(i64, String), i64](neg_p, |p: (i64, String)| p.0);
  let pe_str = vec::sort_by_key(str_p, |p| p.0) == sort::merge_sort_by_key[(String, i64), String](str_p, |p: (String, i64)| p.0);
  let pe_f64 = vec::sort_by_key(f64_p, |p| p.0) == sort::merge_sort_by_key[(f64, String), f64](f64_p, |p: (f64, String)| p.0);
  let pe_f32 = vec::sort_by_key(f32_p, |p| p.0) == sort::merge_sort_by_key[(f32, String), f32](f32_p, |p: (f32, String)| p.0);
  let f64_ties = sort::merge_sort_by_key[(f64, String), f64](f64_p, |p: (f64, String)| p.0).map(|p| p.1);

  // Slice sort leaves original backing buffer untouched
  let sl_orig: Vec[i64] = [9, 3, 1, 2];
  let sl_sorted = sl_orig.slice(1usize, 4usize).sort().to_vec();

  Console::println("stable={stable}");
  Console::println("desc={desc}|{sort::is_sorted_by(desc, |a: i64, b: i64| Ord::cmp(b, a))}");
  Console::println("fsorted={fsorted}|{sort::is_sorted(fsorted)}");
  Console::println("vec={v}|{vec::is_sorted(v)}");
  Console::println("slice={sl}");
  Console::println("slice_imm={sl_orig}|{sl_sorted}");
  Console::println("array={arr_s}|{sort::is_sorted(arr_s)}");
  Console::println("deque={dq_s.get_or(0usize, 0)},{dq_s.get_or(1usize, 0)},{dq_s.get_or(2usize, 0)},{dq_s.get_or(3usize, 0)}|{dq_s.is_sorted()}");
  Console::println("nonempty={ne.get_or(0usize, 0)},{ne.get_or(1usize, 0)},{ne.get_or(2usize, 0)},{ne.get_or(3usize, 0)}|{ne.is_sorted()}");
  Console::println("map={mk}|{me}");
  Console::println("set={sv}");
  Console::println("pq={pqv}|{pq.peek()}");
  Console::println("heap={hv}|{h.peek()}");
  Console::println("big={big_ok}|{big_first}|{big_last}");
  Console::println("parity={pe_empty}|{pe_one}|{pe_neg}|{pe_str}|{pe_f64}|{pe_f32}");
  Console::println("f64_ties={f64_ties}");
}
"#;
    let gob = gob_binary();
    let src_path = dir.0.join("sort_e2e.gob");
    let native_path = dir.0.join("sort_e2e_native");
    let wasm_path = dir.0.join("sort_e2e.wasm");
    let cwasm_path = dir.0.join("sort_e2e.cwasm");
    fs::write(&src_path, src).expect("write src");

    let build_nat = Command::new(gob)
        .args([
            "build",
            "--target",
            "native",
            "-o",
            native_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("build native");
    assert!(
        build_nat.status.success(),
        "native build failed:\n{}",
        String::from_utf8_lossy(&build_nat.stderr)
    );
    let build_wasm = Command::new(gob)
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            wasm_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("build wasi");
    assert!(
        build_wasm.status.success(),
        "wasi build failed:\n{}",
        String::from_utf8_lossy(&build_wasm.stderr)
    );

    let nat_out = Command::new(&native_path).output().expect("run native");
    assert!(
        nat_out.status.success(),
        "native run failed: {}",
        String::from_utf8_lossy(&nat_out.stderr)
    );
    let expected = String::from_utf8(nat_out.stdout).expect("utf8 stdout");

    let wasi_out = Command::new(gob)
        .args([
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob run wasi");
    assert!(
        wasi_out.status.success(),
        "gob run wasi failed: {}",
        String::from_utf8_lossy(&wasi_out.stderr)
    );
    assert_eq!(
        String::from_utf8(wasi_out.stdout).unwrap(),
        expected,
        "gob run wasi mismatch"
    );

    let engine = wasmtime::Engine::default();
    let wasm_mod = wasmtime::Module::new(&engine, fs::read(&wasm_path).expect("read wasm"))
        .expect("compile wasm");
    let serialized = wasm_mod.serialize().expect("serialize cwasm");
    fs::write(&cwasm_path, serialized).expect("write cwasm");
    let cwasm_mod = unsafe { wasmtime::Module::deserialize_file(&engine, &cwasm_path) }
        .expect("deserialize cwasm");

    for (label, module) in [("wasm", &wasm_mod), ("cwasm", &cwasm_mod)] {
        let stdout_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let stdout_w = std::sync::Arc::clone(&stdout_buf);
        let mut linker = wasmtime::Linker::new(&engine);
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "proc_exit",
                |_c: wasmtime::Caller<'_, ()>, _code: i32| -> Result<(), wasmtime::Error> {
                    Ok(())
                },
            )
            .expect("proc_exit");
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_write",
                move |mut caller: wasmtime::Caller<'_, ()>,
                      fd: i32,
                      iovs: i32,
                      iovs_len: i32,
                      nwritten: i32|
                      -> i32 {
                    let mem = caller
                        .get_export("memory")
                        .and_then(|e| e.into_memory())
                        .unwrap();
                    let data = mem.data(&caller);
                    let mut total = 0usize;
                    for i in 0..(iovs_len as usize) {
                        let base = iovs as usize + i * 8;
                        let ptr =
                            u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
                        let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap())
                            as usize;
                        if fd == 1 {
                            stdout_w
                                .lock()
                                .unwrap()
                                .extend_from_slice(&data[ptr..ptr + len]);
                        }
                        total += len;
                    }
                    mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                        .copy_from_slice(&(total as u32).to_le_bytes());
                    0
                },
            )
            .expect("fd_write");

        let mut store = wasmtime::Store::new(&engine, ());
        let inst = linker.instantiate(&mut store, module).expect("instantiate");
        let start = inst
            .get_typed_func::<(), ()>(&mut store, "_start")
            .expect("_start");
        let live = inst
            .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
            .expect("__gob_live_allocs");
        start.call(&mut store, ()).expect("run _start");
        let got = String::from_utf8(stdout_buf.lock().unwrap().clone()).expect("utf8 stdout");
        assert_eq!(got, expected, "{label} stdout mismatch");
        assert_eq!(
            live.call(&mut store, ()).unwrap(),
            0,
            "{label} leaked allocations"
        );
    }

    assert!(expected.contains("big=true|0|1499\n"), "got:\n{expected}");
    assert!(
        expected.contains("slice_imm=[9, 3, 1, 2]|[1, 2, 3]\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("parity=true|true|true|true|true|true\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("f64_ties=[ninf, neg, pz, nz, pinf, nan1, nan2]\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("vec=[-2, -2, 0, 3, 5]|true\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("slice=[1, 2, 3, 4]\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("array=[-1, -1, 2, 4]|true\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("deque=-2,-2,1,3|true\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("nonempty=1,1,2,3|true\n"),
        "got:\n{expected}"
    );
    assert!(expected.contains("set=[-1, 3, 5]\n"), "got:\n{expected}");
    assert!(
        expected.contains("pq=[-2, 4, 4, 7]|Option::Some(7)\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("heap=[-2, 4, 4, 7]|Option::Some(-2)\n"),
        "got:\n{expected}"
    );
}
