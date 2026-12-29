//! Unit and end-to-end tests for `std.collections.grid` (`grid.*`, `Grid[T]`, `(width, height)` / `(x, y)` `usize` API, and helpers).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_doc::{extract_stdlib, render_ai_markdown};
use gobln_ir::lower_program;
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, optimize_llvm_ir};
use gobln_syntax::diagnostic::{
    E0202_TYPE_MISMATCH, E0203_UNDEFINED_SYMBOL, E0208_INVALID_OPERATION,
};
use gobln_syntax::stdlib::load_all_stdlib_sources;
use gobln_wasm::emit_wasm;
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_grid_{tag}_{}_{id}", std::process::id()));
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

#[test]
fn e2e_grid_width_height_xy_nonsquare_helpers_and_string_elems() {
    let dir = fresh_temp_dir("main");
    let file = dir.join("grid_test.gob");
    let src = r#"
use std::collections::grid::{self, Grid};
use std::testing::{assert, assert_eq};

fn sum_grid(g: grid::Grid[u32]) -> u32 {
  (0..g.height()).fold(0u32, |acc, y| {
    (0..g.width()).fold(acc, |inner, x| {
      inner + g.get_or(x, y, 0u32)
    })
  })
}

test "grid casing, qualified type, usize interop, and explicit type arg" {
  let w: usize = 20;
  let h: usize = 12;
  let g0: grid::Grid[u32] = grid::new[u32](w, h, 0);
  assert_eq(g0.width(), w);
  assert_eq(g0.height(), h);
  assert_eq(g0.len(), 240);
  assert(!g0.is_empty());
  assert(g0.in_bounds(19, 11));
  assert(!g0.in_bounds(20, 0));
  assert(!g0.in_bounds(0, 12));

  let g1 = g0.set(18, 2, 10u32).set(10, 11, 32u32);
  assert_eq(sum_grid(g1), 42u32);
  assert_eq(g1.get(18, 2), Some(10u32));
  assert_eq(g1.get(2, 18), None);
  assert_eq(g1.get(20, 0), None);
  assert_eq(g1.get_or(0, 12, 99u32), 99u32);
}

test "non-square grid (width=3, height=2) asymmetric coordinates, row, col, swap, and CoW" {
  let g0 = grid::new[i64](3, 2, 0);
  assert_eq(g0.width(), 3);
  assert_eq(g0.height(), 2);
  assert_eq(g0.len(), 6);

  let g = (0usize..2).fold(g0, |acc, y| {
    (0usize..3).fold(acc, |acc2, x| {
      acc2.set(x, y, (10 * y + x) as i64)
    })
  });

  // Verify every cell reads back identically under (x, y)
  (0usize..2).each(|y| {
    (0usize..3).each(|x| {
      assert_eq(g.get(x, y), Some((10 * y + x) as i64));
    });
  });

  // Asymmetric bounds checks catch width/height swaps
  assert(g.in_bounds(2, 1));
  assert(!g.in_bounds(3, 0));
  assert(!g.in_bounds(0, 2));
  assert(!g.in_bounds(1, 2));

  // Row-major row/col slices
  assert_eq(g.row(0), Some([0, 1, 2]));
  assert_eq(g.row(1), Some([10, 11, 12]));
  assert_eq(g.row(2), None);
  assert_eq(g.col(0), Some([0, 10]));
  assert_eq(g.col(1), Some([1, 11]));
  assert_eq(g.col(2), Some([2, 12]));
  assert_eq(g.col(3), None);

  // CoW: keeping `g` alive forces copy on `sw`; swaps (x=2, y=0) [2] with (x=0, y=1) [10]
  let sw = g.swap(2, 0, 0, 1);
  assert_eq(g.get(2, 0), Some(2));
  assert_eq(g.get(0, 1), Some(10));
  assert_eq(sw.get(2, 0), Some(10));
  assert_eq(sw.get(0, 1), Some(2));
  assert_eq(sw.row(0), Some([0, 1, 10]));
  assert_eq(sw.row(1), Some([2, 11, 12]));

  // Self-swap and OOB swap return unchanged
  let same = sw.swap(2, 0, 2, 0);
  assert_eq(same.get(2, 0), Some(10));
  let oob = same.swap(0, 0, 0, 2);
  assert_eq(oob.get(0, 0), Some(0));
  let oob2 = oob.swap(3, 0, 0, 0);
  assert_eq(oob2.get(0, 0), Some(0));

  let filled = oob2.fill(7);
  assert_eq(filled.width(), 3);
  assert_eq(filled.height(), 2);
  assert_eq(filled.get(0, 0), Some(7));
  assert_eq(filled.get(2, 1), Some(7));
}

test "grid zero-sized dimensions" {
  let z00 = grid::new[i64](0, 0, 1);
  let z03 = grid::new[i64](0, 3, 1);
  let z30 = grid::new[i64](3, 0, 1);
  assert_eq(z00.len(), 0);
  assert_eq(z03.len(), 0);
  assert_eq(z30.len(), 0);
  assert(z00.is_empty());
  assert(z03.is_empty());
  assert(z30.is_empty());
  assert(!z00.in_bounds(0, 0));
  assert(!z03.in_bounds(0, 0));
  assert(!z30.in_bounds(0, 0));
  assert_eq(z00.get(0, 0), None);
  assert_eq(z03.get(0, 0), None);
  assert_eq(z30.get(0, 0), None);
  assert_eq(z00.row(0), None);
  assert_eq(z03.row(0), Some([]));
  assert_eq(z30.row(0), None);
  assert_eq(z00.col(0), None);
  assert_eq(z03.col(0), None);
  assert_eq(z30.col(0), Some([]));
}

test "grid helpers with String elements" {
  let g = grid::new[String](3, 2, "x")
    .set(2, 0, "c")
    .set(0, 1, "b")
    .swap(2, 0, 0, 1);
  assert_eq(g.get(2, 0), Some("b"));
  assert_eq(g.get(0, 1), Some("c"));
  assert_eq(g.get_or(3, 0, "fallback"), "fallback");
  assert_eq(g.get_or(0, 2, "fallback"), "fallback");
  assert_eq(g.row(0), Some(["x", "x", "b"]));
  assert_eq(g.col(0), Some(["x", "c"]));
  let f = g.fill("z");
  assert_eq(f.width(), 3);
  assert_eq(f.height(), 2);
  assert_eq(f.get(2, 1), Some("z"));
}
"#;
    fs::write(&file, src).expect("write grid_test.gob");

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
fn e2e_grid_set_oob_traps_on_wasi_and_native() {
    let dir = fresh_temp_dir("oob");
    let file_x = dir.join("oob_x.gob");
    let file_y = dir.join("oob_y.gob");
    fs::write(
        &file_x,
        r#"
use std::collections::grid::{self, Grid};

fn main() {
  let g = grid::new[i64](3, 2, 0);
  let _ = g.set(3, 0, 1);
}
"#,
    )
    .expect("write oob_x.gob");
    fs::write(
        &file_y,
        r#"
use std::collections::grid::{self, Grid};

fn main() {
  let g = grid::new[i64](3, 2, 0);
  let _ = g.set(0, 2, 1);
}
"#,
    )
    .expect("write oob_y.gob");

    for file in [&file_x, &file_y] {
        for target in ["wasi", "native"] {
            let out = Command::new(gob_binary())
                .args(["exec", file.to_str().unwrap(), "--target", target])
                .output()
                .expect("run gob run");
            assert!(
                !out.status.success(),
                "expected OOB grid::set ({}) to trap on --target {target}, but exited 0",
                file.display()
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn grid_rejects_removed_rows_cols_i64_indices_and_legacy_pascal_module_calls() {
    // 1. Legacy `Grid.new` fails with E0203 and lowercase migration hint.
    let leg = r#"
use std::collections::grid::Grid;
fn bad() -> Grid[i64] {
  Grid::new(2, 2, 0)
}
"#;
    let ast = parse_source("legacy_grid.gob", leg).expect("parse ok");
    let errs = check_program("legacy_grid.gob", leg, &ast).expect_err("Grid.new must be rejected");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0203_UNDEFINED_SYMBOL && e.message.contains("grid::new")),
        "expected E0203 mentioning grid::new, got {errs:?}"
    );

    // 2. Removed `rows` / `cols` aliases fail with E0203 (no stale wrapper aliases).
    let old_methods = r#"
use std::collections::grid::{self, Grid};
fn bad_dims(g: Grid[i64]) -> usize {
  g.rows() + g.cols() + grid::rows(g) + grid::cols(g)
}
"#;
    let ast_old = parse_source("old_grid_methods.gob", old_methods).expect("parse ok");
    let errs_old = check_program("old_grid_methods.gob", old_methods, &ast_old)
        .expect_err("rows/cols must be rejected");
    let undefs = errs_old
        .iter()
        .filter(|e| e.error_code == E0203_UNDEFINED_SYMBOL)
        .count();
    assert!(
        undefs >= 4,
        "expected >= 4 E0203_UNDEFINED_SYMBOL diagnostics for removed rows/cols, got {errs_old:?}"
    );

    // 3. Explicit `i64` variables rejected for `width`, `height`, `x`, `y` (expect `usize`).
    let bad_ty = r#"
use std::collections::grid::{self, Grid};
fn bad(n: i64) -> Option[i64] {
  let g = grid::new[i64](n, n, 0);
  let g2 = g.set(n, 0, 1);
  g2.get(0, n)
}
"#;
    let ast2 = parse_source("bad_grid_ty.gob", bad_ty).expect("parse ok");
    let errs2 =
        check_program("bad_grid_ty.gob", bad_ty, &ast2).expect_err("i64 grid indices must fail");
    let mismatches = errs2
        .iter()
        .filter(|e| e.error_code == E0202_TYPE_MISMATCH)
        .count();
    assert!(
        mismatches >= 4,
        "expected >= 4 E0202_TYPE_MISMATCH diagnostics for i64 width/height/x/y, got {errs2:?}"
    );
}

#[test]
fn gob_doc_for_grid_uses_width_height_xy_and_row_major() {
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
    let grid_mod = stdlib
        .module("std::collections::grid")
        .expect("std::collections::grid exists");
    let names: Vec<&str> = grid_mod.items.iter().map(|i| i.name.as_str()).collect();
    for expected in [
        "len",
        "is_empty",
        "in_bounds",
        "get_or",
        "row",
        "col",
        "swap",
        "fill",
    ] {
        assert!(
            names.contains(&expected),
            "missing `{expected}` in std::collections::grid docs: {names:?}"
        );
    }
    assert!(!names.contains(&"grid_area"), "grid_area must be removed");
    assert!(
        !names.contains(&"unused_collections_helper"),
        "unused_collections_helper must be removed"
    );

    let md = render_ai_markdown(&stdlib);
    assert!(md.contains("builtin fn new[T](width: usize, height: usize, fill: T) -> Grid[T]"));
    assert!(md.contains("builtin fn width[T](g: Grid[T]) -> usize"));
    assert!(md.contains("builtin fn height[T](g: Grid[T]) -> usize"));
    assert!(md.contains("y * width + x"));
    assert!(!md.contains("grid::rows"));
    assert!(!md.contains("grid::cols"));
    assert!(!md.contains("Grid.new"));
}

#[derive(Debug)]
struct ProcExit(i32);
impl std::fmt::Display for ProcExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}
impl std::error::Error for ProcExit {}

fn run_wasm_checked(src: &str) -> (i32, String, i32) {
    let owned = src.to_string();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let ast = parse_source("grid_rc.gob", &owned).expect("parse ok");
            let typed = check_program("grid_rc.gob", &owned, &ast).expect("typeck ok");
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

fn verify_grid_dual_backend(tag: &str, uses: &str, body: &str, expected_stdout: &str) {
    let wasm_src = format!("{uses}\n{body}\nfn main() with(Console) {{ run_all(); }}\n");
    let (wcode, wout, wlive) = run_wasm_checked(&wasm_src);
    assert_eq!(wcode, 0, "`{tag}` wasm exited {wcode}, out={wout}");
    assert_eq!(wout, expected_stdout, "`{tag}` wasm stdout mismatch");
    assert_eq!(wlive, 0, "`{tag}` wasm leaked {wlive} allocations");

    let ast = parse_source("grid_rc.gob", &wasm_src).expect("parse ok");
    let typed = check_program("grid_rc.gob", &wasm_src, &ast).expect("typeck ok");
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
    let dir = fresh_temp_dir(tag);
    let file = dir.join(format!("{tag}.gob"));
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
        "`{tag}` native failed:\nstdout={stdout}\nstderr={stderr}"
    );
    assert_eq!(
        stdout,
        format!("{expected_stdout}NATIVE_ZERO_LEAK\n"),
        "`{tag}` native stdout/leak mismatch"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn grid_rc_lifecycle_cow_zero_dims_escaping_get_and_entries_dual_backend() {
    let uses = "use std::collections::grid::{self, Grid};";
    let body = r#"
type Named = (label: String, xs: Vec[i64]);
type Body = (x: f64, y: f64, z: f64);
type FnWrap = (f: fn(i64) -> i64);

fn escape_get_string(i: i64) -> Option[String] {
  let g = grid::new(2, 2, "esc-{i}");
  let g2 = g.set(1, 0, "hit-{i}");
  g2.get(1, 0)
}

fn run_all() with(Console) {
  // 1. Grid[String]: drop, overwrite, self-overwrite, CoW, immortal static literal.
  let g_str = grid::new(2, 2, "fill-{1}");
  let g_str2 = g_str.set(0, 0, "new-{2}");
  let alias_s = g_str2;
  let g_str3 = g_str2.set(1, 1, "cow-{3}");
  let self_val = g_str3.get(0, 0).get_or("none");
  let g_str4 = g_str3.set(0, 0, self_val);
  let g_static = grid::new(2, 2, "static-imm").set(0, 1, "static-new");
  let s_a = alias_s.get(1, 1).get_or("");
  let s_b = g_str4.get(0, 0).get_or("");
  let s_c = g_str4.get(1, 1).get_or("");
  let s_d = g_static.get(0, 1).get_or("");
  let str_check = "{s_a}|{s_b}|{s_c}|{s_d}";

  // 2. 0x0, 0x3, and 3x0 grids with heap-RC fill (fill must drop exactly once).
  let z0 = grid::new(0, 0, "z0-{1}");
  let z1 = grid::new(0, 3, Named(label: "z1-{2}", xs: vec::from_array([1, 2])));
  let z2 = grid::new(3, 0, vec::from_array([10, 20, 30]));
  let z_sum = z0.len() + z1.len() + z2.len();

  // 3. Escaping GridGet held past grid drop.
  let esc = escape_get_string(42).get_or("miss");

  // 4. Grid[Named] CoW + overwrite.
  let gn0 = grid::new(2, 2, Named(label: "n0-{1}", xs: vec::from_array([1, 2])));
  let gn1 = gn0.set(1, 0, Named(label: "n1-{2}", xs: vec::from_array([3, 4])));
  let gn_alias = gn1;
  let gn2 = gn1.set(0, 1, Named(label: "n2-{3}", xs: vec::from_array([5, 6])));
  let empty_named = Named(label: "", xs: vec::new());
  let n_a = gn_alias.get(0, 1).get_or(empty_named).label;
  let n_b = gn2.get(0, 1).get_or(Named(label: "", xs: vec::new())).label;
  let named_ok = "{n_a}|{n_b}";

  // 5. Grid[Option[String]], Grid[Vec[i64]], Grid[InlineArray[Named, 2]], Grid[Body] (boxed POD).
  let go: Grid[Option[String]] = grid::new(2, 2, Option::Some("opt-{1}")).set(0, 0, Option::None);
  let gv: Grid[Vec[i64]] = grid::new(2, 1, vec::from_array([7, 8])).set(1, 0, vec::from_array([9]));
  let pair0: Array[Named, 2] = [Named(label: "p0-{1}", xs: vec::from_array([1])), Named(label: "p1-{2}", xs: vec::from_array([2]))];
  let pair1: Array[Named, 2] = [Named(label: "q0-{3}", xs: vec::from_array([3])), Named(label: "q1-{4}", xs: vec::from_array([4]))];
  let ga = grid::new(2, 1, pair0).set(1, 0, pair1);
  let gb = grid::new(2, 2, Body(x: 1.0, y: 2.0, z: 3.0)).set(1, 1, Body(x: 4.0, y: 5.0, z: 6.0));
  let gb_x = gb.get(1, 1).get_or(Body(x: 0.0, y: 0.0, z: 0.0)).x;

  // 6. Vec[Grid[String]] (validates RcKind::Grid = 11 -> Vec tag = 12 < VEC_DROP_FN_TAG = 13).
  let vg = vec::from_array([
    grid::new(2, 1, "vg0-{1}"),
    grid::new(1, 2, "vg1-{2}").set(0, 1, "vg2-{3}"),
  ]);
  let vg_s = vg.get(1).get_or(grid::new(0, 0, "")).get(0, 1).get_or("");

  // 7. grid::entries() with RC String elements (must leave 0 live allocs).
  let ge = grid::new(2, 2, "ent-{1}").set(1, 0, "ent-{2}");
  let ent_len = ge.entries().fold(0 as usize, |acc, (_, _, s)| acc + s.len());

  // 8. Grid wrapping a struct holding a capturing closure (drops via drop_fn).
  let k = 10;
  let fw0 = grid::new(2, 1, FnWrap(f: |x| x + k));
  let fw1 = fw0.set(1, 0, FnWrap(f: |x| x + k + 5));
  let fw_v = match fw1.get(1, 0) {
    Option::Some(w) -> w.f(2),
    Option::None -> 0,
  };

  let go_s = match go.get(1, 1) {
    Option::Some(Option::Some(s)) -> s,
    _ -> "bad",
  };
  let gv_l = gv.get(1, 0).get_or(vec::new()).len();
  let ga_l = ga.len();
  Console::println("{str_check}|{z_sum}|{esc}|{named_ok}|{go_s}|{gv_l}|{ga_l}|{gb_x}|{vg_s}|{ent_len}|{fw_v}");
}
"#;
    verify_grid_dual_backend(
        "grid_rc_lifecycle",
        uses,
        body,
        "fill-1|new-2|cow-3|static-new|0|hit-42|n0-1|n2-3|opt-1|1|2|4.0|vg2-3|20|17\n",
    );
}

#[test]
fn grid_rejects_direct_fn_elements_with_e0208() {
    let cases = [
        (
            "grid_new_explicit_fn",
            "use std::collections::grid;\nfn f(x: i64) -> i64 { x }\nfn main() { let _g = grid::new[fn(i64) -> i64](2, 2, f); }",
        ),
        (
            "grid_new_inferred_fn",
            "use std::collections::grid;\nfn f(x: i64) -> i64 { x }\nfn main() { let _g = grid::new(2, 2, f); }",
        ),
    ];
    for (name, src) in cases {
        let ast = parse_source("neg_grid_fn.gob", src).expect("parse ok");
        let errs = check_program("neg_grid_fn.gob", src, &ast)
            .expect_err(&format!("case `{name}` must fail"));
        assert!(
            errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION),
            "case `{name}` expected {E0208_INVALID_OPERATION}, got {errs:?}"
        );
    }
}
