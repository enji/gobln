//! Dual-backend parity, IR/LLVM/Wasm vectorization & safety tests for P2:
//! branchless overflow-free wrapping `I64` increment for bounded pure `FusedSink::Count`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::{check_program, emit_wasm, lower_program, parse_source};
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, optimize_llvm_ir};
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
    let dir = std::env::temp_dir().join(format!(
        "gobln_fused_count_{name}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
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
            .unwrap_or_else(|e| panic!("run {target} failed: {e}"));
        assert!(
            out.status.success(),
            "[{name} / {target}] failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected_stdout,
            "[{name} / {target}] stdout mismatch"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

fn run_wasm_and_get_live_allocs(name: &str, src: &str) -> i32 {
    let ast = parse_source(name, src).expect("parse ok");
    let typed = check_program(name, src, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let wasm = emit_wasm(&ir);
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm).expect("compile wasm");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_c: Caller<'_, ()>, _code: i32| -> Result<(), wasmtime::Error> { Ok(()) },
        )
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, ()>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                let mem = caller.get_export("memory").unwrap().into_memory().unwrap();
                let data = mem.data(&caller);
                let mut total = 0u32;
                for i in 0..iovs_len {
                    let base = (iovs + i * 8) as usize;
                    let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap());
                    total += len;
                }
                mem.data_mut(&mut caller)[nwritten_ptr as usize..nwritten_ptr as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                Ok(0)
            },
        )
        .expect("fd_write");
    let mut store = Store::new(&engine, ());
    let inst = linker.instantiate(&mut store, &module).expect("instantiate");
    inst.get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start")
        .call(&mut store, ())
        .expect("run _start");
    inst.get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs")
        .call(&mut store, ())
        .expect("call __gob_live_allocs")
}

#[test]
fn sieve_count_is_branchless_vectorized_and_dynamic_full_range_stays_checked() {
    let sieve_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bench/gob/sieve.gob");
    let sieve_src = fs::read_to_string(&sieve_path).expect("read sieve.gob");
    let ast = parse_source("sieve.gob", &sieve_src).expect("parse sieve");
    let typed = check_program("sieve.gob", &sieve_src, &ast).expect("typecheck sieve");
    let ir = lower_program(&typed);

    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let opt_ll = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("opt sieve");

    // Sieve counting loop must auto-vectorize without explicit loop metadata hints.
    assert!(
        opt_ll.contains("vector.body:") && opt_ll.contains("llvm.vector.reduce.add.v2i64"),
        "expected sieve counting loop to auto-vectorize:\n{opt_ll}"
    );
    // Only outer p + 1 should retain uadd.with.overflow.i64 (NOT the counting loop).
    // (Skip the `declare` line by matching `call ... @llvm.uadd.with.overflow.i64(`.)
    let uadd_count = opt_ll.matches("call { i64, i1 } @llvm.uadd.with.overflow.i64(").count();
    assert_eq!(
        uadd_count, 1,
        "expected only outer p + 1 uadd.with.overflow.i64 (got {uadd_count}):\n{opt_ll}"
    );

    let wasm = emit_wasm(&ir);
    let engine = Engine::default();
    Module::new(&engine, &wasm).expect("valid sieve wasm");

    // Negative check: dynamic possibly-full inclusive `start..=end` on `usize` MUST keep checked Add.
    let dyn_full_src = r#"
fn count_dyn(start: usize, end: usize) -> usize {
  (start..=end).filter(|i| i % 2usize == 0usize).count()
}

fn main() with(Console) {
  let c = count_dyn(2usize, 10usize);
  println("{c}");
}
"#;
    let ast2 = parse_source("dyn_full.gob", dyn_full_src).expect("parse dyn_full");
    let typed2 = check_program("dyn_full.gob", dyn_full_src, &ast2).expect("typecheck dyn_full");
    let ir2 = lower_program(&typed2);
    let raw2 = emit_llvm_ir(&ir2, EmitMode::Executable);
    // `gobln-ir`'s inliner may inline `count_dyn` into `main`, so check `raw2` as a whole:
    // both `i + 1` and `count + 1` must stay checked `Usize` adds, and no branchless `zext i1`
    // count increment may be emitted.
    let dyn_uadd = raw2
        .matches("call { i64, i1 } @llvm.uadd.with.overflow.i64(")
        .count();
    assert!(
        dyn_uadd >= 2,
        "dynamic start..=end count must retain checked overflow add (found {dyn_uadd}):\n{raw2}"
    );
    assert!(
        !raw2.contains("zext i1"),
        "dynamic start..=end count must not emit branchless zext i1 increment:\n{raw2}"
    );
}

#[test]
fn e2e_fused_count_branchless_edge_cases_wasi_and_native() {
    let src = r#"
use std::collections::vec;
use std::testing::assert_eq;

fn count_dyn_inc(start: usize, end: usize) -> usize {
  (start..=end).filter(|i| i % 2usize == 0usize).count()
}

fn main() with(Console) {
  // Empty ranges
  assert_eq((5..5).filter(|_| true).count(), 0usize);
  assert_eq((5..3).filter(|_| true).count(), 0usize);
  assert_eq((5..=3).filter(|_| true).count(), 0usize);

  // Single element matching / non-matching
  assert_eq((5..=5).filter(|i| i == 5).count(), 1usize);
  assert_eq((5..=5).filter(|i| i == 4).count(), 0usize);

  // All-true / all-false / alternating
  assert_eq((0..10).filter(|_| true).count(), 10usize);
  assert_eq((0..10).filter(|_| false).count(), 0usize);
  assert_eq((0..10).filter(|i| i % 2 == 0).count(), 5usize);
  assert_eq((0..=10).filter(|i| i % 2 == 0).count(), 6usize);

  // Near u64::MAX / usize::MAX boundary
  let umax = 18446744073709551615u64;
  let ustart = umax - 5u64;
  assert_eq((ustart..=umax).filter(|x| x % 2u64 == 1u64).count(), 3usize);
  assert_eq((ustart..umax).filter(|x| x % 2u64 == 1u64).count(), 2usize);
  let zmax = 18446744073709551615usize;
  let zstart = zmax - 4usize;
  assert_eq((zstart..=zmax).filter(|_| true).count(), 5usize);

  // Dynamic possibly-full inclusive range
  assert_eq(count_dyn_inc(2usize, 10usize), 5usize);
  assert_eq(count_dyn_inc(5usize, 3usize), 0usize);

  // Signed negative-to-positive range
  assert_eq((-5..=5).filter(|i| i >= 0).count(), 6usize);

  // Finite containers: Vec, Slice, String
  let xs: Vec[i64] = [1, 2, 3, 4, 5, 6];
  assert_eq(xs.filter(|x| x % 2 == 0).count(), 3usize);
  let sl = vec::slice(xs, 1usize, 5usize);
  assert_eq(sl.filter(|x| x >= 3).count(), 3usize);
  assert_eq("ababa".chars().filter(|c| c == 'a').count(), 3usize);

  // Chained filter().filter().count() and filter().take(n).count()
  assert_eq((0..20).filter(|i| i % 2 == 0).filter(|i| i % 3 == 0).count(), 4usize);
  assert_eq((0..100).filter(|i| i % 2 == 0).take(5).count(), 5usize);

  println("fused-count-ok");
}
"#;
    run_both_targets("fused_count", src, "fused-count-ok\n");
}

#[test]
fn wasm_telemetry_fused_count_zero_leaks() {
    let src = r#"
use std::collections::vec;
use std::testing::assert_eq;

fn main() {
  let xs: Vec[u8] = vec::repeat(1u8, 64usize).set(5usize, 0u8).set(17usize, 0u8);
  let c = (0usize..64usize).filter(|i| xs[i] != 0u8).count();
  assert_eq(c, 62usize);
}
"#;
    let live = run_wasm_and_get_live_allocs("fused_count_telem.gob", src);
    assert_eq!(live, 0, "fused count leaked {live} allocations");
}
