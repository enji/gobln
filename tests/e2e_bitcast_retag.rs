use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::{OptLevel, compile_to_llvm_ir, compile_to_wasm};
use gobln_syntax::diagnostic::{
    E0109_FORBIDDEN_CONSTRUCT, E0202_TYPE_MISMATCH, E0209_INVALID_CONVERSION,
};
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(workspace_root())
            .status()
            .expect("failed to build gobln-runtime");
        assert!(rt_status.success(), "building gobln-runtime failed");

        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli"])
            .current_dir(workspace_root())
            .status()
            .expect("failed to build gobln-cli");
        assert!(cli_status.success(), "building gobln-cli failed");
        workspace_root().join("target/debug/gob")
    })
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "gobln_bitcast_retag_{label}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_both_targets(label: &str, src: &str, expected_stdout: &str) {
    let gob = gob_binary();
    let dir = fresh_temp_dir(label);
    let file = dir.join(format!("{label}.gob"));
    fs::write(&file, src).expect("write test .gob");

    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args([
                "exec",
                "--target",
                target,
                "--no-cache",
                file.to_str().unwrap(),
            ])
            .output()
            .unwrap_or_else(|e| panic!("failed to run gob ({target}): {e}"));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "[{label}][target={target}] failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert_eq!(
            stdout, expected_stdout,
            "[{label}][target={target}] stdout mismatch"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[derive(Debug)]
struct ProcExit(i32);
impl std::fmt::Display for ProcExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}
impl std::error::Error for ProcExit {}

#[derive(Debug, Clone, Copy)]
struct WasmTelemetry {
    exit_code: i32,
    alloc_count: i32,
    live_allocs: i32,
}

fn run_wasm_telemetry(src: &str) -> WasmTelemetry {
    let wasm = compile_to_wasm("bitcast_retag_tel.gob", src).unwrap_or_else(|diags| {
        panic!(
            "compilation failed:\n{}",
            diags.iter().map(|d| d.format_human()).collect::<String>()
        )
    });
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm).expect("valid wasm");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |_caller: Caller<'_, ()>, _fd: i32, _iovs: i32, _len: i32, _nwritten: i32| -> i32 { 0 },
        )
        .expect("fd_write");

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => err
            .downcast_ref::<ProcExit>()
            .map(|p| p.0)
            .unwrap_or_else(|| panic!("Wasm trapped unexpectedly: {err:?}")),
    };
    let alloc_count = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .expect("__gob_alloc_count")
        .call(&mut store, ())
        .expect("call __gob_alloc_count");
    let live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs")
        .call(&mut store, ())
        .expect("call __gob_live_allocs");
    WasmTelemetry {
        exit_code,
        alloc_count,
        live_allocs,
    }
}

#[test]
fn e2e_bitcast_same_width_primitives_and_pipelines_wasi_and_native() {
    let src = r#"
fn main() with(Console) {
  // 32-bit IEEE 754 bit reinterpretation (`f32 <-> u32` and `f32 <-> i32`)
  let f1: f32 = 1.0f32;
  let bits32: u32 = bitcast[u32](f1);
  assert(bits32 == 0x3F80_0000u32);
  let f2: f32 = bitcast[f32](0x4000_0000u32);
  assert(f2 == 2.0f32);
  let neg_zero_bits: u32 = (-0.0f32).bitcast[u32]();
  assert(neg_zero_bits == 0x8000_0000u32);

  let i32_bits: i32 = bitcast[i32](1.0f32);
  assert(i32_bits == 0x3F80_0000i32);
  assert(bitcast[f32](i32_bits) == 1.0f32);

  // 32-bit signed/unsigned bitcast (`i32 <-> u32`)
  let neg1_u32: u32 = bitcast[u32](-1i32);
  assert(neg1_u32 == 0xFFFF_FFFFu32);
  assert(bitcast[i32](neg1_u32) == -1i32);

  // 64-bit IEEE 754 bit reinterpretation (`f64 <-> u64` and `f64 <-> i64`)
  let bits64: u64 = 1.0.bitcast[u64]();
  assert(bits64 == 0x3FF0_0000_0000_0000u64);
  let d2: f64 = 0x4000_0000_0000_0000u64.bitcast[f64]();
  assert(d2 == 2.0);
  let i64_bits: i64 = bitcast[i64](1.0);
  assert(i64_bits == 0x3FF0_0000_0000_0000);
  assert(bitcast[f64](i64_bits) == 1.0);

  // 64-bit signed/unsigned bitcast (`i64 <-> u64`) + dot-call chaining
  let neg1_u64: u64 = (-1).bitcast[u64]();
  assert(neg1_u64 == 0xFFFF_FFFF_FFFF_FFFFu64);
  assert(neg1_u64.bitcast[i64]() == -1);

  Console::println("bitcast-ok");
}
"#;
    run_both_targets("bitcast_all", src, "bitcast-ok\n");

    // Also verify LLVM IR lowers `bitcast` cleanly without AST shortcutting.
    let (_ir, llvm_ir) =
        compile_to_llvm_ir("bitcast_llvm.gob", src, OptLevel::O0).expect("llvm ir");
    assert!(
        llvm_ir.contains("bitcast float") && llvm_ir.contains("bitcast double"),
        "expected LLVM bitcast instructions for f32/f64"
    );
}

#[test]
fn e2e_retag_nominal_phantom_and_fbip_uniqueness_wasi_and_native() {
    let src = r#"
use std::collections::arena::{Arena, Id};

type User = (name: String);
type Admin = (name: String);

type UserId = (raw: u64);
type OrderId = (raw: u64);

type Point = (x: i64, y: i64);
type Velocity = (dx: i64, dy: i64);

type Unauth = ();
type Auth = ();

enum Conn[S] {
  Open(fd: i64),
  Closed,
}

type BufA = (label: String, items: Vec[i64]);
type BufB = (title: String, nums: Vec[i64]);

fn read_authed_fd(c: Conn[Auth]) -> i64 {
  match c {
    Conn::Open(fd) -> fd,
    Conn::Closed -> -1,
  }
}

fn accept_admin_id(id: Id[Admin]) -> Id[Admin] {
  id
}

fn main() with(Console) {
  // 1. Nominal `type` wrappers & tuple retagging (direct + pipeline)
  let uid: UserId = (12345u64,);
  let oid: OrderId = retag[OrderId](uid);
  assert(oid.raw == 12345u64);

  let p: Point = (3, 4);
  let v: Velocity = p.retag[Velocity]();
  let raw: (i64, i64) = retag[(i64, i64)](v);
  assert(raw.0 == 3 && raw.1 == 4);

  // 2. Phantom-typed `Id[User]` -> `Id[Admin]` via pipeline
  let a0: Arena[User] = arena::new[User]();
  let (_, user_id) = arena::alloc(a0, ("alice",));
  let admin_id: Id[Admin] = accept_admin_id(user_id.retag[Id[Admin]]());
  let round_trip: Id[User] = retag[Id[User]](admin_id);
  assert(round_trip == user_id);

  // 3. Phantom-typed generic enum `Conn[Unauth]` -> `Conn[Auth]`
  let c0: Conn[Unauth] = Conn::Open(77);
  let c1: Conn[Auth] = c0.retag[Conn[Auth]]();
  assert(read_authed_fd(c1) == 77);
  let closed0: Conn[Unauth] = Conn::Closed;
  let closed1: Conn[Auth] = retag[Conn[Auth]](closed0);
  assert(read_authed_fd(closed1) == -1);

  // 4. Heap-backed payloads (`String` + `Vec[i64]`) preserved through `retag`
  let a: BufA = (string::concat("hel", "lo"), vec::push([1, 2], 3));
  let b: BufB = a.retag[BufB]();
  assert(b.title == "hello");
  assert(b.nums.sum() == 6);

  Console::println("retag-ok");
}
"#;
    run_both_targets("retag_all", src, "retag-ok\n");

    // 5. Verify FBIP uniqueness and ZERO leaks when retagging heap-backed wrappers (`String` + `Vec[i64]`).
    //    Also verify `retag` itself allocates 0 objects and preserves `rc == 1` so `vec.push` reuses capacity in-place.
    let tel_src = r#"
type WrapA = (label: String, xs: Vec[i64]);
type WrapB = (title: String, ys: Vec[i64]);

fn main() {
  let s = string::concat("fb", "ip");
  let xs: Vec[i64] = vec::push(vec::push([], 10), 20);
  let a: WrapA = (s, xs);
  let b: WrapB = a.retag[WrapB]();
  let ys2 = vec::push(b.ys, 30);
  assert(b.title == "fbip");
  assert(ys2.sum() == 60);
}
"#;
    let st = run_wasm_telemetry(tel_src);
    assert_eq!(st.exit_code, 0);
    assert_eq!(
        st.live_allocs, 0,
        "retag of heap-backed String/Vec wrapper must leave 0 live allocs (got {})",
        st.live_allocs
    );
    assert!(
        st.alloc_count <= 8,
        "retag must be zero-cost and preserve FBIP uniqueness (got alloc_count={})",
        st.alloc_count
    );
}

#[test]
fn e2e_bitcast_retag_and_legacy_convert_diagnostics() {
    // 1. `bitcast` errors (`E0209_INVALID_CONVERSION`): width mismatch, nominal record, non-numeric.
    for (label, src, hint_substr) in [
        (
            "bitcast_width",
            "fn f() -> i64 { bitcast[i64](1i32) }",
            "widen",
        ),
        (
            "bitcast_float_width",
            "fn f() -> f32 { bitcast[f32](1.0) }",
            "narrow",
        ),
        (
            "bitcast_nominal",
            "type P = (x: i64); type V = (dx: i64); fn f(p: P) -> V { bitcast[V](p) }",
            "retag",
        ),
        (
            "bitcast_string",
            "fn f() -> u64 { bitcast[u64](\"abc\") }",
            "bitcast",
        ),
        (
            "bitcast_bool",
            "fn f() -> u32 { bitcast[u32](true) }",
            "bitcast",
        ),
    ] {
        let errs = compile_to_wasm(label, src).expect_err(&format!("{label} must fail"));
        assert!(
            errs.iter().any(|d| d.error_code == E0209_INVALID_CONVERSION
                && d.hint.as_deref().is_some_and(|h| h.contains(hint_substr))),
            "{label}: expected {E0209_INVALID_CONVERSION} with hint containing `{hint_substr}`, got {errs:?}"
        );
    }

    // 2. `retag` errors (`E0209_INVALID_CONVERSION`): layout mismatch, scalar vs RC ptr, primitive bitcast.
    for (label, src, hint_substr) in [
        (
            "retag_layout",
            "fn f(x: (i64, i32)) -> (i64, i64) { retag[(i64, i64)](x) }",
            "layout",
        ),
        (
            "retag_scalar_rc",
            "fn f(x: (i64,)) -> (String,) { retag[(String,)](x) }",
            "reference-counting",
        ),
        (
            "retag_vec_rc",
            "fn f(xs: Vec[i64]) -> Vec[String] { retag[Vec[String]](xs) }",
            "reference-counting",
        ),
        (
            "retag_prim_i64_u64",
            "fn f() -> u64 { retag[u64](1) }",
            "bitcast",
        ),
        (
            "retag_prim_f32_u32",
            "fn f() -> u32 { retag[u32](1.0f32) }",
            "bitcast",
        ),
        (
            "retag_boxed_unboxed",
            "type U = (v: u64); fn f(u: U) -> u64 { retag[u64](u) }",
            "layout",
        ),
    ] {
        let errs = compile_to_wasm(label, src).expect_err(&format!("{label} must fail"));
        assert!(
            errs.iter().any(|d| d.error_code == E0209_INVALID_CONVERSION
                && d.hint.as_deref().is_some_and(|h| h.contains(hint_substr))),
            "{label}: expected {E0209_INVALID_CONVERSION} with hint containing `{hint_substr}`, got {errs:?}"
        );
    }

    // 3. Phantom types remain strictly distinct without explicit `retag` (`E0202_TYPE_MISMATCH`).
    let phantom_mismatch = r#"
type Unauth = ();
type Auth = ();
enum Conn[S] { Open(fd: i64) }
fn need_auth(c: Conn[Auth]) -> i64 { match c { Conn::Open(fd) -> fd } }
fn bad() -> i64 {
  let c: Conn[Unauth] = Conn::Open(1);
  need_auth(c)
}
"#;
    let errs = compile_to_wasm("phantom_mismatch.gob", phantom_mismatch)
        .expect_err("Conn[Unauth] != Conn[Auth]");
    assert!(
        errs.iter().any(|d| d.error_code == E0202_TYPE_MISMATCH),
        "expected {E0202_TYPE_MISMATCH}, got {errs:?}"
    );

    // 4. Legacy `convert[T](expr)` rejected with `E0109_FORBIDDEN_CONSTRUCT` + migration hint.
    for (label, src) in [(
        "legacy_direct",
        "type P = (x: i64); type V = (dx: i64); fn f(p: P) -> V { convert[V](p) }",
    )] {
        let errs = compile_to_wasm(label, src).expect_err(&format!("{label} must fail"));
        assert!(
            errs.iter().any(|d| {
                d.error_code == E0109_FORBIDDEN_CONSTRUCT
                    && d.hint
                        .as_deref()
                        .is_some_and(|h| h.contains("bitcast") && h.contains("retag"))
            }),
            "{label}: expected {E0109_FORBIDDEN_CONSTRUCT} with bitcast/retag hint, got {errs:?}"
        );
    }
}
