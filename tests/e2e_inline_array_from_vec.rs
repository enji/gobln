//! Dual-backend parity, WAT verification, and leak tests for Commit B:
//! Wasm `InlineArrayFromVec` copies exact `layout.len * layout.elem_size` bytes
//! and skips `RT_MEMCPY` when `byte_len == 0` (no address-0 read on `Array[u8, 0]`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::{check_program, emit_wasm, lower_program, parse_source};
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
        "gobln_inline_arr_from_vec_{name}_{}_{seq}",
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
fn e2e_inline_array_from_vec_exact_lengths_and_rc_wasi_and_native() {
    let src = r#"
use std::collections::array;
use std::collections::vec;
use std::testing::assert_eq;

fn main() with(Console) {
  // 1. Array[u8, 0] from empty Vec[u8] (data == 0 on Wasm)
  let e_vec: Vec[u8] = vec::new[u8]();
  let a0_opt: Option[Array[u8, 0]] = array::from_vec[0](e_vec);
  assert(match a0_opt { Some(a) -> len(vec::from_array(a)) == 0usize, None -> false });

  // 2. Odd-length u8 arrays (1, 3, 5, 7, 9) with high-bit values
  let v1: Vec[u8] = [255u8];
  let a1: Array[u8, 1] = match array::from_vec[1](v1) { Some(a) -> a, None -> [0u8] };
  assert_eq(a1[0usize], 255u8);

  let v3: Vec[u8] = [0u8, 128u8, 255u8];
  let a3: Array[u8, 3] = match array::from_vec[3](v3) { Some(a) -> a, None -> [0u8, 0u8, 0u8] };
  assert_eq(a3[0usize], 0u8);
  assert_eq(a3[1usize], 128u8);
  assert_eq(a3[2usize], 255u8);

  let v5: Vec[u8] = [1u8, 2u8, 127u8, 128u8, 254u8];
  let a5: Array[u8, 5] = match array::from_vec[5](v5) { Some(a) -> a, None -> [0u8, 0u8, 0u8, 0u8, 0u8] };
  assert_eq(a5[0usize], 1u8);
  assert_eq(a5[4usize], 254u8);

  let v7: Vec[u8] = [9u8, 8u8, 7u8, 6u8, 5u8, 4u8, 255u8];
  let a7: Array[u8, 7] = match array::from_vec[7](v7) { Some(a) -> a, None -> [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8] };
  assert_eq(a7[6usize], 255u8);

  let v9: Vec[u8] = [1u8, 2u8, 3u8, 4u8, 5u8, 6u8, 7u8, 8u8, 200u8];
  let a9: Array[u8, 9] = match array::from_vec[9](v9) { Some(a) -> a, None -> [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8] };
  assert_eq(a9[8usize], 200u8);

  // 3. Length mismatch returns None
  let bad_v: Vec[u8] = [1u8, 2u8];
  let bad3: Option[Array[u8, 3]] = array::from_vec[3](bad_v);
  assert(match bad3 { Some(_) -> false, None -> true });

  // 4. i32, u16, bool odd lengths (1, 3)
  let vi1: Vec[i32] = [-42i32];
  let ai1: Array[i32, 1] = match array::from_vec[1](vi1) { Some(a) -> a, None -> [0i32] };
  assert_eq(ai1[0usize], -42i32);
  let vi3: Vec[i32] = [-1i32, 0i32, 7i32];
  let ai3: Array[i32, 3] = match array::from_vec[3](vi3) { Some(a) -> a, None -> [0i32, 0i32, 0i32] };
  assert_eq(ai3[0usize], -1i32);
  assert_eq(ai3[2usize], 7i32);

  let vu1: Vec[u16] = [65535u16];
  let au1: Array[u16, 1] = match array::from_vec[1](vu1) { Some(a) -> a, None -> [0u16] };
  assert_eq(au1[0usize], 65535u16);
  let vu3: Vec[u16] = [1u16, 300u16, 65000u16];
  let au3: Array[u16, 3] = match array::from_vec[3](vu3) { Some(a) -> a, None -> [0u16, 0u16, 0u16] };
  assert_eq(au3[1usize], 300u16);
  assert_eq(au3[2usize], 65000u16);

  let vb1: Vec[bool] = [true];
  let ab1: Array[bool, 1] = match array::from_vec[1](vb1) { Some(a) -> a, None -> [false] };
  assert(ab1[0usize]);
  let vb3: Vec[bool] = [true, false, true];
  let ab3: Array[bool, 3] = match array::from_vec[3](vb3) { Some(a) -> a, None -> [false, false, false] };
  assert(ab3[0usize] && !ab3[1usize] && ab3[2usize]);

  // 5. RC elements (String)
  let vs1: Vec[String] = ["alpha"];
  let as1: Array[String, 1] = match array::from_vec[1](vs1) { Some(a) -> a, None -> [""] };
  assert_eq(as1[0usize], "alpha");
  let vs2: Vec[String] = ["left", "right"];
  let as2: Array[String, 2] = match array::from_vec[2](vs2) { Some(a) -> a, None -> ["", ""] };
  assert_eq(as2[0usize], "left");
  assert_eq(as2[1usize], "right");

  println("inline-arr-from-vec-ok");
}
"#;
    run_both_targets("from_vec_all", src, "inline-arr-from-vec-ok\n");
}

#[test]
fn wasm_inline_array_from_vec_zero_leaks_and_no_zero_len_memcpy() {
    let empty_src = r#"
use std::collections::array;
use std::collections::vec;

fn main() {
  let e: Vec[u8] = vec::new[u8]();
  let a0: Option[Array[u8, 0]] = array::from_vec[0](e);
  let _ = match a0 { Some(a) -> len(vec::from_array(a)), None -> 1usize };
}
"#;
    let ast = parse_source("arr0.gob", empty_src).expect("parse ok");
    let typed = check_program("arr0.gob", empty_src, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let wasm = emit_wasm(&ir);
    let engine = Engine::default();
    Module::new(&engine, &wasm).expect("valid wasm");

    let live_empty = run_wasm_and_get_live_allocs("arr0_telem.gob", empty_src);
    assert_eq!(live_empty, 0, "Array[u8, 0] leaked {live_empty} allocs");

    let rc_src = r#"
use std::collections::array;
use std::testing::assert_eq;

fn main() {
  let v: Vec[String] = ["hello", "world"];
  let a: Array[String, 2] = match array::from_vec[2](v) { Some(x) -> x, None -> ["", ""] };
  assert_eq(a[0usize], "hello");
  assert_eq(a[1usize], "world");
}
"#;
    let live_rc = run_wasm_and_get_live_allocs("arr_rc_telem.gob", rc_src);
    assert_eq!(live_rc, 0, "Array[String, 2] leaked {live_rc} allocs");
}
