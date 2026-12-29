//! Dual-backend parity, IR/LLVM/Wasm lowering, and leak tests for P1:
//! `vec::repeat(val: u8, count: usize)` lowered to `@llvm.memset.p0.i64` / Wasm `memory.fill`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::{check_program, emit_wasm, lower_program, parse_source};
use gobln_ir::IrInst;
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
        "gobln_vec_repeat_byte_{name}_{}_{seq}",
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
fn ir_llvm_and_wasm_lower_u8_repeat_to_bulk_fill_only() {
    let sieve_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bench/gob/sieve.gob");
    let sieve_src = fs::read_to_string(&sieve_path).expect("read sieve.gob");
    let ast = parse_source("sieve.gob", &sieve_src).expect("parse sieve");
    let typed = check_program("sieve.gob", &sieve_src, &ast).expect("typecheck sieve");
    let ir = lower_program(&typed);

    let main_fn = ir
        .functions
        .iter()
        .find(|f| f.name == "main")
        .expect("main fn");
    let repeat_byte_count = main_fn
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::VecRepeatByte { .. }))
        .count();
    let vec_push_count = main_fn
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::VecPush { .. }))
        .count();
    assert_eq!(repeat_byte_count, 1, "sieve must lower repeat to VecRepeatByte");
    assert_eq!(vec_push_count, 0, "sieve must not emit VecPush loop");

    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let opt_ll = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("opt sieve");
    assert!(
        !opt_ll.contains("gob_vec_push64"),
        "sieve LLVM IR must not call gob_vec_push64:\n{opt_ll}"
    );
    assert!(
        opt_ll.contains("@llvm.memset.p0.i64"),
        "sieve LLVM IR must emit @llvm.memset.p0.i64:\n{opt_ll}"
    );

    let wasm = emit_wasm(&ir);
    let engine = Engine::default();
    Module::new(&engine, &wasm).expect("valid wasm with memory.fill");

    // Negative check: non-u8 repeats must keep the VecWithCapacity + VecPush loop.
    let non_u8_src = r#"
use std::collections::vec;

fn main() {
  let ss = vec::repeat("hi", 4usize);
  let xs = vec::repeat(42i64, 4usize);
  let _ = len(ss) + len(xs);
}
"#;
    let ast2 = parse_source("non_u8.gob", non_u8_src).expect("parse non_u8");
    let typed2 = check_program("non_u8.gob", non_u8_src, &ast2).expect("typecheck non_u8");
    let ir2 = lower_program(&typed2);
    let m2 = ir2
        .functions
        .iter()
        .find(|f| f.name == "main")
        .expect("main fn");
    let rb2 = m2
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::VecRepeatByte { .. }))
        .count();
    let vp2 = m2
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::VecPush { .. }))
        .count();
    assert_eq!(rb2, 0, "Vec[String]/Vec[i64] repeat must not use VecRepeatByte");
    assert_eq!(vp2, 2, "Vec[String] and Vec[i64] repeats must keep VecPush loops");
}

#[test]
fn e2e_vec_repeat_byte_parity_cow_and_append_wasi_and_native() {
    let src = r#"
use std::collections::vec;
use std::testing::assert_eq;

fn main() with(Console) {
  // Lengths: 0, 1, 15, 1024, 100_000; bytes: 0, 1, 127, 128, 255
  let e = vec::repeat(255u8, 0usize);
  assert_eq(len(e), 0usize);
  let e2 = e.push(7u8);
  assert_eq(len(e2), 1usize);
  assert_eq(e2[0usize], 7u8);

  let s1 = vec::repeat(128u8, 1usize);
  assert_eq(len(s1), 1usize);
  assert_eq(s1[0usize], 128u8);

  let s15 = vec::repeat(255u8, 15usize);
  assert_eq(len(s15), 15usize);
  assert_eq(s15[0usize], 255u8);
  assert_eq(s15[14usize], 255u8);

  let z = vec::repeat(0u8, 1024usize);
  assert_eq(len(z), 1024usize);
  assert_eq(z[0usize], 0u8);
  assert_eq(z[1023usize], 0u8);

  let h = vec::repeat(127u8, 100000usize);
  assert_eq(len(h), 100000usize);
  assert_eq(h[0usize], 127u8);
  assert_eq(h[50000usize], 127u8);
  assert_eq(h[99999usize], 127u8);

  // CoW alias mutation (rc > 1) after repeat
  let base = vec::repeat(1u8, 8usize);
  let mutated = base.set(3usize, 200u8);
  assert_eq(base[3usize], 1u8);
  assert_eq(mutated[3usize], 200u8);

  // Cross-producer append & slice (verifies elem_size = 1)
  let lit: Vec[u8] = [10u8, 20u8];
  let joined = vec::append(vec::repeat(254u8, 3usize), lit);
  assert_eq(len(joined), 5usize);
  assert_eq(joined[0usize], 254u8);
  assert_eq(joined[2usize], 254u8);
  assert_eq(joined[3usize], 10u8);
  assert_eq(joined[4usize], 20u8);

  let sl = vec::slice(joined, 1usize, 4usize);
  let sv = sl.to_vec();
  assert_eq(len(sv), 3usize);
  assert_eq(sv[0usize], 254u8);
  assert_eq(sv[1usize], 254u8);
  assert_eq(sv[2usize], 10u8);

  println("repeat-byte-ok");
}
"#;
    run_both_targets("repeat_byte", src, "repeat-byte-ok\n");
}

#[test]
fn wasm_telemetry_vec_repeat_byte_zero_leaks() {
    let src = r#"
use std::collections::vec;
use std::testing::assert_eq;

fn main() {
  let e = vec::repeat(0u8, 0usize);
  let b = vec::repeat(255u8, 1024usize);
  let c = b.set(10usize, 1u8);
  let s = vec::repeat("hi", 4usize);
  assert_eq(len(e), 0usize);
  assert_eq(b[10usize], 255u8);
  assert_eq(c[10usize], 1u8);
  assert_eq(len(s), 4usize);
}
"#;
    let live = run_wasm_and_get_live_allocs("repeat_byte_telem.gob", src);
    assert_eq!(live, 0, "vec::repeat leaked {live} allocations");
}
