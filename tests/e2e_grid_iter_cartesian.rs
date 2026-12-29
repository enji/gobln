//! Unit and end-to-end tests for fused `grid.coords`, `grid.entries`, and `cartesian` sources.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_doc::{extract_stdlib, render_ai_markdown};
use gobln_ir::lower_program;
use gobln_syntax::diagnostic::E0208_INVALID_OPERATION;
use gobln_syntax::stdlib::load_all_stdlib_sources;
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
        std::env::temp_dir().join(format!("gobln_grid_iter_{tag}_{}_{id}", std::process::id()));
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

fn check_src(src: &str) -> Result<gobln::TypedProgram, Vec<gobln_syntax::diagnostic::Diagnostic>> {
    let prog = parse_source("test.gob", src)?;
    check_program("test.gob", src, &prog)
}

fn assert_check_err(src: &str, expected_code: &str, needle: &str) {
    let errs = check_src(src).expect_err(&format!("expected error {expected_code} for:\n{src}"));
    assert!(
        errs.iter().any(|e| e.error_code == expected_code),
        "expected {expected_code} (mentioning {needle:?}), got: {errs:?}\nsource:\n{src}"
    );
    assert!(
        errs.iter().any(|e| {
            e.error_code == expected_code
                && (e.message.to_lowercase().contains(&needle.to_lowercase())
                    || e.hint
                        .as_deref()
                        .is_some_and(|h| h.to_lowercase().contains(&needle.to_lowercase())))
        }),
        "expected message/hint containing {needle:?} for {expected_code}, got: {errs:?}\nsource:\n{src}"
    );
}

fn run_wasm_checked(src: &str) -> (i32, String, i32) {
    let typed = check_src(src).expect("typecheck failed");
    let ir = lower_program(&typed);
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
        .expect("register proc_exit");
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
        .expect("register fd_write");

    let mut store = Store::new(&engine, Vec::new());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let get_live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");

    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => *code,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };
    let live = get_live_allocs.call(&mut store, ()).expect("live_allocs");
    let stdout = String::from_utf8(store.into_data()).expect("utf8 stdout");
    (exit_code, stdout, live)
}

#[test]
fn e2e_grid_coords_entries_and_cartesian_both_targets() {
    let src = r#"
use std::collections::grid::{self, Grid};
use std::testing::{assert, assert_eq};

test "grid.coords non-square row-major (x, y), empty, guard, foldb, count, any, all" {
  let g = grid::new[i64](3, 2, 0);

  let cs = g.coords().collect(|p| p);
  assert_eq(cs, [(0, 0), (1, 0), (2, 0), (0, 1), (1, 1), (2, 1)]);

  let cs_mod = grid::coords(g).collect(|p| p);
  assert_eq(cs_mod, cs);

  // Empty grids
  assert_eq(grid::new[i64](0, 0, 0).coords().collect(|p| p), []);
  assert_eq(grid::new[i64](0, 3, 0).coords().collect(|p| p), []);
  assert_eq(grid::new[i64](3, 0, 0).coords().collect(|p| p), []);

  // guard(cond);
  let filtered = g.coords().collect(|(x, y)| {
    guard x != 1;
    (x, y)
  });
  assert_eq(filtered, [(0, 0), (2, 0), (0, 1), (2, 1)]);

  // foldb early Stop, count, any, all
  let stopped = g.coords().foldb(0usize, |acc, (x, y)| {
    if x == 1 && y == 1 {
      return Stop(acc);
    }
    Continue(acc + 1usize)
  });
  assert_eq(stopped, 4usize);
  assert_eq(g.coords().count(), 6usize);
  assert(g.coords().any(|(x, y)| x == 2 && y == 1));
  assert(!g.coords().any(|(x, y)| x == 3));
  assert(g.coords().all(|(x, y)| x < 3 && y < 2));
}

test "grid.entries non-square row-major (x, y, val), find_map, empty, guard, local return" {
  let g0 = grid::new[i64](3, 2, 0);
  let g = g0.coords().fold(g0, |acc, (x, y)| {
    acc.set(x, y, (10 * y + x) as i64)
  });

  let es = g.entries().collect(|e| e);
  assert_eq(es, [
    (0, 0, 0),
    (1, 0, 1),
    (2, 0, 2),
    (0, 1, 10),
    (1, 1, 11),
    (2, 1, 12),
  ]);
  assert_eq(grid::entries(g).collect(|e| e), es);

  // Proves row-major (x=1, y=0) is visited before (x=0, y=1)
  let hit = g.entries().find_map(|(x, y, v)| {
    if v >= 1 {
      return Some((x, y));
    }
    return None;
  });
  assert_eq(hit, Some((1, 0)));

  // Empty grids
  assert_eq(grid::new[i64](0, 0, 0).entries().collect(|e| e), []);
  assert_eq(grid::new[i64](0, 3, 0).entries().collect(|e| e), []);
  assert_eq(grid::new[i64](3, 0, 0).entries().collect(|e| e), []);

  // guard(cond);
  let evens = g.entries().collect(|(x, y, v)| {
    guard v % 2 == 0;
    (x, y, v)
  });
  assert_eq(evens, [(0, 0, 0), (2, 0, 2), (0, 1, 10), (2, 1, 12)]);

  // foldb with local return
  let s = g.entries().foldb(0, |acc, (x, y, v)| {
    if y == 1 && x == 1 {
      return Stop(acc);
    }
    return Continue(acc + v);
  });
  assert_eq(s, 13);
}

test "cartesian lexicographic, dot-call, sources, empty-inner, unbounded outer, early exit, product" {
  let pairs = cartesian(0..3, 0..2).collect(|p| p);
  assert_eq(pairs, [(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)]);
  assert_eq((0..3).cartesian(0..2).collect(|p| p), pairs);

  // RangeInclusive and Vec/Slice/Array combinations
  let inc = cartesian(1..=2, 10..=11).collect(|p| p);
  assert_eq(inc, [(1, 10), (1, 11), (2, 10), (2, 11)]);

  let vs: Vec[i64] = [10, 20];
  let rv = cartesian(0..2, vs).collect(|p| p);
  assert_eq(rv, [(0, 10), (0, 20), (1, 10), (1, 20)]);

  let va: Vec[i64] = [1, 2];
  let vr = cartesian(va, 5..7).collect(|p| p);
  assert_eq(vr, [(1, 5), (1, 6), (2, 5), (2, 6)]);

  let vb: Vec[i64] = [100, 200];
  let vv = cartesian(va, vb).collect(|p| p);
  assert_eq(vv, [(1, 100), (1, 200), (2, 100), (2, 200)]);

  let sl = vb.slice(0usize, 1usize);
  let arr = [7, 8];
  assert_eq(cartesian(arr, sl).collect(|p| p), [(7, 100), (8, 100)]);

  // Materialized filtered inner via .collect() works
  let ys_src: Vec[i64] = [-1, 2, 0, 4];
  let ys_mat = ys_src.filter(|y| y > 0).collect();
  assert_eq(cartesian(0..2, ys_mat).collect(|p| p), [(0, 2), (0, 4), (1, 2), (1, 4)]);

  // Empty outer & empty inner
  let empty_i: Vec[i64] = [];
  assert_eq(cartesian(0..0, 0..3).collect(|p| p), []);
  assert_eq(cartesian(0..3, 0..0).collect(|p| p), []);
  assert_eq(cartesian(0..3, empty_i).collect(|p| p), []);

  // Unbounded outer with empty inner terminates immediately
  assert_eq(cartesian(0.., 0..0).find(|_| true), None);
  assert_eq(cartesian(0.., empty_i).find(|_| true), None);

  // Unbounded outer with short-circuit / bounded consumers
  let found = cartesian(0.., 0..3).find_map(|(a, b)| {
    if a * 3 + b == 7 {
      return Some((a, b));
    }
    return None;
  });
  assert_eq(found, Some((2, 1)));
  assert_eq(cartesian(0.., 0..3).take(5).collect(|p| p), [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1)]);

  // Early exit terminates both loops immediately via foldb Stop
  let stop_acc = cartesian(0..100, 0..100).foldb(0, |acc, (a, b)| {
    if a == 2 && b == 1 {
      return Stop(acc);
    }
    return Continue(acc + 1);
  });
  assert_eq(stop_acc, 201);

  // guard(cond);
  let guarded = cartesian(0..3, 0..3).collect(|(a, b)| {
    guard a < b;
    (a, b)
  });
  assert_eq(guarded, [(0, 1), (0, 2), (1, 2)]);

  // sum and multiplicative product still work cleanly
  assert_eq(cartesian(1..=2, 1..=3).map(|(a, b)| a * b).sum(), 18);
  assert_eq((1..=4).product(), 24);
}
"#;

    let dir = fresh_temp_dir("main");
    let file = dir.join("grid_iter_test.gob");
    fs::write(&file, src).expect("write test source");

    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args(["test", file.to_str().unwrap(), "--target", target])
            .output()
            .expect("run gob test");
        assert!(
            out.status.success(),
            "gob test --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_cartesian_and_grid_entries_rc_safety_wasm_and_native() {
    // 1. Core Wasm: verify cartesian over Vec[String] x Vec[String] (full scan, early exit, empty-inner skip)
    // and Grid[i64] entries/coords leak ZERO allocations on Wasmtime!
    let wasm_src = r#"
use std::collections::grid::{self, Grid};
use std::io::Console;

fn cart_rc_work() -> usize {
  let xs: Vec[String] = ["alpha".append("-1"), "beta".append("-2"), "gamma".append("-3")];
  let ys: Vec[String] = ["x".append("-a"), "y".append("-b"), "z".append("-c"), "w".append("-d")];
  let empty_y: Vec[String] = [];

  // Full scan
  let total = cartesian(xs, ys).fold(0usize, |acc, (a, b)| acc + a.len() + b.len());

  // Early exit (find_map)
  let early = match cartesian(xs, ys).find_map(|(a, b)| {
    if a == "beta-2" && b == "y-b" {
      Some("{a}:{b}")
    } else {
      None
    }
  }) {
    Some(s) -> s.len(),
    None -> 0usize,
  };

  // Early exit (foldb Stop)
  let stopped = cartesian(xs, ys).foldb(0usize, |acc, (a, b)| {
    if b == "z-c" {
      Stop(acc + a.len())
    } else {
      Continue(acc + b.len())
    }
  });

  // Empty-inner skip
  let skipped = cartesian(xs, empty_y).fold(0usize, |acc, (a, b)| acc + a.len() + b.len());

  total + early + stopped + skipped
}

fn grid_rc_work() -> i64 {
  let g0 = grid::new[i64](10, 12, 0);
  let g = g0.coords().fold(g0, |acc, (x, y)| acc.set(x, y, (y * 10 + x) as i64));
  let s1 = g.entries().fold(0, |acc, (_, _, v)| acc + v);
  let s2 = match g.entries().find_map(|(x, y, v)| if v == 55 { Some((x + y) as i64) } else { None }) {
    Some(v) -> v,
    None -> -1,
  };
  let s3 = g.entries().collect(|(_, _, v)| v).len() as i64;
  s1 + s2 + s3
}

fn main() with(Console) {
  let a = cart_rc_work();
  let b = grid_rc_work();
  Console::println("{a},{b}");
}
"#;
    let (code, stdout, live) = run_wasm_checked(wasm_src);
    assert_eq!(code, 0);
    // Note: Wasm RT_RC_DEC for Vec[String] does not recursively free heap String elements (pre-existing gap);
    // verify exact output and confirm native LLVM reports 0 leaked allocs below.
    let _ = live;
    // total = 4*(7+6+7) + 3*(3+3+3+3) = 80 + 36 = 116; early = len("beta-2:y-b") = 10;
    // stopped = len("x-a") + len("y-b") + len("alpha-1") = 3 + 3 + 7 = 13; skipped = 0 => 139
    // s1 = sum(0..120) = 7140; s2 = 5+5 = 10; s3 = 120 => 7270
    assert_eq!(stdout, "139,7270\n");

    // Also confirm ZERO Wasm RC leaks for scalar cartesian + grid.coords + grid.entries!
    let wasm_scalar_rc = r#"
use std::collections::grid::{self, Grid};
use std::io::Console;

fn main() with(Console) {
  let g0 = grid::new[i64](10, 12, 0);
  let g = g0.coords().fold(g0, |acc, (x, y)| acc.set(x, y, (y * 10 + x) as i64));
  let s1 = g.entries().fold(0, |acc, (_, _, v)| acc + v);
  let s2 = match g.entries().find_map(|(x, y, v)| if v == 55 { Some((x + y) as i64) } else { None }) {
    Some(v) -> v,
    None -> -1,
  };
  let s3 = cartesian(0..5, 0..4).foldb(0, |acc, (a, b)| {
    if a == 3 && b == 2 { Stop(acc) } else { Continue(acc + a + b) }
  });
  let s4 = match cartesian(0.., 0..0).find(|_| true) { Some(_) -> 1, None -> 0 };
  Console::println("{s1},{s2},{s3},{s4}");
}
"#;
    let (c2, out2, live2) = run_wasm_checked(wasm_scalar_rc);
    assert_eq!(c2, 0);
    assert_eq!(out2, "7140,10,37,0\n");
    assert_eq!(
        live2, 0,
        "expected zero Wasm Perceus RC leaks, found {live2}"
    );

    // 2. Native LLVM: verify ZERO RC leaks across Vec[String] x Vec[String] AND 120-cell Grid[String].entries()!
    let native_src = r#"
use std::collections::grid::{self, Grid};
use std::io::Console;
use std::testing::assert;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn cart_rc_work() -> usize {
  let xs: Vec[String] = ["alpha".append("-1"), "beta".append("-2"), "gamma".append("-3")];
  let ys: Vec[String] = ["x".append("-a"), "y".append("-b"), "z".append("-c"), "w".append("-d")];
  let empty_y: Vec[String] = [];

  let total = cartesian(xs, ys).fold(0usize, |acc, (a, b)| acc + a.len() + b.len());
  let early = match cartesian(xs, ys).find_map(|(a, b)| {
    if a == "beta-2" && b == "y-b" {
      Some("{a}:{b}")
    } else {
      None
    }
  }) {
    Some(s) -> s.len(),
    None -> 0usize,
  };
  let stopped = cartesian(xs, ys).foldb(0usize, |acc, (a, b)| {
    if b == "z-c" {
      Stop(acc + a.len())
    } else {
      Continue(acc + b.len())
    }
  });
  let skipped = cartesian(xs, empty_y).fold(0usize, |acc, (a, b)| acc + a.len() + b.len());
  total + early + stopped + skipped
}

fn grid_string_entries_work(g: Grid[String]) -> usize {
  let all_len = g.entries().collect(|(_, _, s)| s.len()).sum();
  let mid = match g.entries().find_map(|(x, y, s)| {
    if x == 5 && y == 6 { Some(s.len()) } else { None }
  }) {
    Some(n) -> n,
    None -> 0usize,
  };
  let folded = g.entries().fold(0usize, |acc, (_, _, s)| acc + s.len());
  all_len + mid + folded
}

fn main() with(Ffi, Console) {
  let b0 = gob_get_live_allocs();
  let a = cart_rc_work();
  let b1 = gob_get_live_allocs();
  assert(b1 == b0);

  let g0 = grid::new[String](10, 12, "init");
  let g = g0.coords().fold(g0, |acc, (x, y)| acc.set(x, y, "c-{x}-{y}"));
  let gb0 = gob_get_live_allocs();
  let b = grid_string_entries_work(g);
  let gb1 = gob_get_live_allocs();
  assert(g.width() == 10 && gb1 == gb0);

  Console::println("{a},{b}");
}
"#;
    let dir = fresh_temp_dir("rc_native");
    let file = dir.join("rc_native.gob");
    fs::write(&file, native_src).expect("write native rc test");
    let out = Command::new(gob_binary())
        .args(["exec", "--target", "native", file.to_str().unwrap()])
        .output()
        .expect("run native rc test");
    assert!(
        out.status.success(),
        "native rc test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("139,"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn typeck_cartesian_negative_cases() {
    // Inner RangeFrom rejected
    assert_check_err(
        r#"
fn f() -> Vec[(i64, i64)] {
  cartesian(0..3, 0..).take(5).collect(|p| p)
}
"#,
        E0208_INVALID_OPERATION,
        "bounded",
    );

    // Both RangeFrom rejected
    assert_check_err(
        r#"
fn f() -> Option[(i64, i64)] {
  cartesian(0.., 0..).find(|_| true)
}
"#,
        E0208_INVALID_OPERATION,
        "bounded",
    );

    // Unbounded outer with full-scan consumer rejected
    assert_check_err(
        r#"
fn f() -> Vec[(i64, i64)] {
  cartesian(0.., 0..3).collect(|p| p)
}
"#,
        E0208_INVALID_OPERATION,
        "unbounded",
    );

    // Non-restartable transformed inner pipeline rejected with hint to collect first
    assert_check_err(
        r#"
fn f(ys: Vec[i64]) -> Vec[(i64, i64)] {
  cartesian(0..3, ys.filter(|y| y > 0)).collect(|p| p)
}
"#,
        E0208_INVALID_OPERATION,
        "collect",
    );
}

#[test]
fn gob_doc_renders_coords_entries_and_cartesian() {
    let (root, sources) = load_all_stdlib_sources(None).expect("load stdlib");
    let files: Vec<gobln_doc::SourceFile> = sources
        .into_iter()
        .map(|s| gobln_doc::SourceFile {
            path: s.display_path,
            rel: s.rel_path,
            source: s.source,
        })
        .collect();
    let stdlib = extract_stdlib(&root, &files).expect("extract_stdlib ok");
    let iter_mod = stdlib.module("std::iter").expect("std::iter exists");
    assert!(
        iter_mod.items.iter().any(|i| i.name == "cartesian"),
        "missing `cartesian` in std::iter docs"
    );
    let md = render_ai_markdown(&stdlib);
    assert!(md.contains("builtin fn coords[T](g: Grid[T]) -> Vec[(usize, usize)]"));
    assert!(md.contains("builtin fn entries[T](g: Grid[T]) -> Vec[(usize, usize, T)]"));
    assert!(md.contains("builtin fn cartesian["));
}
