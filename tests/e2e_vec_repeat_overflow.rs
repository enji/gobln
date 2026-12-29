//! Tests for Commit C:
//! Overflow and `u64::MAX` / `> i32::MAX` / `> i64::MAX` trap alignment for
//! `VecRepeatByte` and `VecWithCapacity` on both Core Wasm and Native LLVM.
//!
//! IMPORTANT: Never executes a 4 GiB runtime allocation on Native.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::{check_program, emit_wasm, lower_program, parse_source};
use gobln_llvm::{EmitMode, emit_llvm_ir};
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
        "gobln_vec_repeat_ovf_{name}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn assert_traps(target: &str, name: &str, src: &str) {
    let bin = gob_binary();
    let dir = fresh_temp_dir(name);
    let file = dir.join(format!("{name}.gob"));
    fs::write(&file, src).expect("write source");
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", target])
        .arg(&file)
        .output()
        .unwrap_or_else(|e| panic!("run {target} failed: {e}"));
    let _ = fs::remove_dir_all(&dir);
    assert!(
        !out.status.success(),
        "[{name} / {target}] expected trap, but succeeded!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn wasm_traps_on_repeat_and_with_capacity_overflow() {
    let cases: &[(&str, &str)] = &[
        (
            "u8_2p32_p5",
            "use std::collections::vec;\nfn main() with(Console) { let v = vec::repeat(1u8, (1usize << 32usize) + 5usize); println(\"{len(v)}\"); }\n",
        ),
        (
            "u8_2p32",
            "use std::collections::vec;\nfn main() with(Console) { let v = vec::repeat(1u8, 1usize << 32usize); println(\"{len(v)}\"); }\n",
        ),
        (
            "u8_2p32_m1",
            "use std::collections::vec;\nfn main() with(Console) { let v = vec::repeat(1u8, 4294967295usize); println(\"{len(v)}\"); }\n",
        ),
        (
            "u8_i64max",
            "use std::collections::vec;\nfn main() with(Console) { let v = vec::repeat(1u8, 9223372036854775807usize); println(\"{len(v)}\"); }\n",
        ),
        (
            "u8_u64max",
            "use std::collections::vec;\nfn main() with(Console) { let v = vec::repeat(1u8, 18446744073709551615usize); println(\"{len(v)}\"); }\n",
        ),
        (
            "i64_mul_ovf",
            "use std::collections::vec;\nfn main() with(Console) { let v = vec::repeat(1i64, 1usize << 29usize); println(\"{len(v)}\"); }\n",
        ),
        (
            "cap_2p32",
            "use std::collections::vec;\nfn f(n: usize) -> usize { len(vec::with_capacity[u8](n)) }\nfn main() with(Console) { let n = f(1usize << 32usize); println(\"{n}\"); }\n",
        ),
        (
            "cap_u64max",
            "use std::collections::vec;\nfn f(n: usize) -> usize { len(vec::with_capacity[u8](n)) }\nfn main() with(Console) { let n = f(18446744073709551615usize); println(\"{n}\"); }\n",
        ),
        (
            "cap_i64_mul_ovf",
            "use std::collections::vec;\nfn f(n: usize) -> usize { len(vec::with_capacity[i64](n)) }\nfn main() with(Console) { let n = f(1usize << 29usize); println(\"{n}\"); }\n",
        ),
    ];
    for (name, src) in cases {
        assert_traps("wasi", name, src);
    }
}

#[test]
fn native_traps_on_u64max_and_checked_mul_and_emits_ugt_guard() {
    // Safe runtime traps (no 4 GiB alloc: > i64::MAX traps immediately before gob_vec_new,
    // and 1 << 61 * 8 overflows usize checked_mul in gob_vec_new).
    let cases: &[(&str, &str)] = &[
        (
            "nat_u8_u64max",
            "use std::collections::vec;\nfn main() with(Console) { let v = vec::repeat(1u8, 18446744073709551615usize); println(\"{len(v)}\"); }\n",
        ),
        (
            "nat_cap_u64max",
            "use std::collections::vec;\nfn f(n: usize) -> usize { len(vec::with_capacity[u8](n)) }\nfn main() with(Console) { let n = f(18446744073709551615usize); println(\"{n}\"); }\n",
        ),
        (
            "nat_i64_mul_ovf",
            "use std::collections::vec;\nfn main() with(Console) { let v = vec::repeat(1i64, 1usize << 61usize); println(\"{len(v)}\"); }\n",
        ),
    ];
    for (name, src) in cases {
        assert_traps("native", name, src);
    }

    // LLVM IR assertion for both VecRepeatByte and VecWithCapacity unsigned > i64::MAX guard.
    let src = r#"
use std::collections::vec;

fn mk_byte(n: usize) -> Vec[u8] {
  vec::repeat(1u8, n)
}

fn mk_cap(n: usize) -> Vec[u8] {
  vec::with_capacity[u8](n)
}

fn main() {
  let _ = len(mk_byte(0usize)) + len(mk_cap(0usize));
}
"#;
    let ast = parse_source("ovf_ir.gob", src).expect("parse ok");
    let typed = check_program("ovf_ir.gob", src, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let guard_count = raw_ll.matches("icmp ugt i64").count();
    assert!(
        guard_count >= 2 && raw_ll.contains("9223372036854775807"),
        "expected unsigned > i64::MAX guards for VecRepeatByte and VecWithCapacity:\n{raw_ll}"
    );
}

#[test]
fn valid_repeat_and_with_capacity_zero_leaks_wasm_and_native() {
    let src = r#"
use std::collections::vec;
use std::testing::assert_eq;

fn main() {
  let b0 = vec::repeat(9u8, 0usize);
  let b1 = vec::repeat(9u8, 1usize);
  let b15 = vec::repeat(255u8, 15usize);
  let b1k = vec::repeat(127u8, 1024usize);
  let i0 = vec::repeat(7i64, 0usize);
  let i15 = vec::repeat(7i64, 15usize);
  let c0 = vec::with_capacity[u8](0usize);
  let c15 = vec::with_capacity[i64](15usize);
  assert_eq(len(b0), 0usize);
  assert_eq(b1[0usize], 9u8);
  assert_eq(b15[14usize], 255u8);
  assert_eq(b1k[1023usize], 127u8);
  assert_eq(len(i0), 0usize);
  assert_eq(i15[14usize], 7i64);
  assert_eq(len(c0), 0usize);
  assert_eq(len(c15), 0usize);
}
"#;
    let ast = parse_source("valid_rep.gob", src).expect("parse ok");
    let typed = check_program("valid_rep.gob", src, &ast).expect("typecheck ok");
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
    let live = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs")
        .call(&mut store, ())
        .expect("call __gob_live_allocs");
    assert_eq!(live, 0, "leaked {live} allocations");

    let bin = gob_binary();
    let dir = fresh_temp_dir("valid_nat");
    let file = dir.join("valid_nat.gob");
    fs::write(&file, src).expect("write source");
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .expect("run native");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "native valid test failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
