//! Dual-backend (Native LLVM + Core Wasm) OOB trap parity tests for Commit A:
//! `Vec[T]` indexing (`v[i]`) and `.set(i, x)` (scalar, u8, RC, POD, CoW, empty),
//! `InlineArray` dynamic indexing & `.set`, `TBAA_VEC_LEN` on `VecGetRaw`, and
//! Wasm `__gob_live_allocs == 0` on non-trapping paths.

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
        "gobln_oob_parity_{name}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn assert_traps_both_targets(name: &str, src: &str) {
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
            !out.status.success(),
            "[{name} / {target}] expected trap, but succeeded!\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn oob_vec_and_inline_array_trap_on_both_wasi_and_native() {
    let cases: &[(&str, &str)] = &[
        // Vec[i64]
        (
            "vec_i64_get_len",
            "fn main() with(Console) { let v: Vec[i64] = [1, 2]; let x = v[2usize]; println(\"{x}\"); }\n",
        ),
        (
            "vec_i64_get_max",
            "fn main() with(Console) { let v: Vec[i64] = [1, 2]; let x = v[18446744073709551615usize]; println(\"{x}\"); }\n",
        ),
        (
            "vec_i64_empty",
            "use std::collections::vec;\nfn main() with(Console) { let v: Vec[i64] = vec::new[i64](); let x = v[0usize]; println(\"{x}\"); }\n",
        ),
        (
            "vec_i64_set_len_uniq",
            "fn main() with(Console) { let v: Vec[i64] = [1, 2]; let v2 = v.set(2usize, 9); println(\"{len(v2)}\"); }\n",
        ),
        (
            "vec_i64_set_max_cow",
            "fn main() with(Console) { let v: Vec[i64] = [1, 2]; let v2 = v.set(18446744073709551615usize, 9); println(\"{v[0usize]} {len(v2)}\"); }\n",
        ),
        // Vec[u8]
        (
            "vec_u8_get_len",
            "fn main() with(Console) { let v: Vec[u8] = [1u8, 2u8]; let x = v[2usize]; println(\"{x}\"); }\n",
        ),
        (
            "vec_u8_set_len",
            "fn main() with(Console) { let v: Vec[u8] = [1u8, 2u8]; let v2 = v.set(2usize, 9u8); println(\"{len(v2)}\"); }\n",
        ),
        // Vec[String] (RC)
        (
            "vec_str_get_len",
            "fn main() with(Console) { let v: Vec[String] = [\"a\", \"b\"]; println(\"{v[2usize]}\"); }\n",
        ),
        (
            "vec_str_set_len_cow",
            "fn main() with(Console) { let v: Vec[String] = [\"a\", \"b\"]; let v2 = v.set(2usize, \"c\"); println(\"{v[0usize]} {len(v2)}\"); }\n",
        ),
        // Vec[PodStruct]
        (
            "vec_pod_get_len",
            "type P = (x: i64, y: i64);\nfn main() with(Console) { let v: Vec[P] = [P(x: 1, y: 2)]; let p = v[1usize]; println(\"{p.x}\"); }\n",
        ),
        (
            "vec_pod_set_len",
            "type P = (x: i64, y: i64);\nfn main() with(Console) { let v: Vec[P] = [P(x: 1, y: 2)]; let v2 = v.set(1usize, P(x: 3, y: 4)); println(\"{len(v2)}\"); }\n",
        ),
        // InlineArray dynamic indexing & set
        (
            "arr_i64_get_dyn_oob",
            "use std::collections::array;\nfn idx() -> usize { 3usize }\nfn main() with(Console) { let a: Array[i64, 3] = [1, 2, 3]; let x = array::get(a, idx()); println(\"{x}\"); }\n",
        ),
        (
            "arr_i64_get_dyn_max",
            "use std::collections::array;\nfn idx() -> usize { 18446744073709551615usize }\nfn main() with(Console) { let a: Array[i64, 3] = [1, 2, 3]; let x = array::get(a, idx()); println(\"{x}\"); }\n",
        ),
        (
            "arr_u8_set_dyn_oob",
            "use std::collections::array;\nfn idx() -> usize { 3usize }\nfn main() with(Console) { let a: Array[u8, 3] = [1u8, 2u8, 3u8]; let b = array::set(a, idx(), 9u8); println(\"{b[0usize]}\"); }\n",
        ),
        (
            "arr_u8_set_dyn_max",
            "use std::collections::array;\nfn idx() -> usize { 18446744073709551615usize }\nfn main() with(Console) { let a: Array[u8, 3] = [1u8, 2u8, 3u8]; let b = array::set(a, idx(), 9u8); println(\"{b[0usize]}\"); }\n",
        ),
    ];
    for (name, src) in cases {
        assert_traps_both_targets(name, src);
    }
}

#[test]
fn vec_get_raw_emits_tbaa_vec_len_and_non_trapping_paths_zero_leaks() {
    let sieve_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bench/gob/sieve.gob");
    let sieve_src = fs::read_to_string(&sieve_path).expect("read sieve.gob");
    let ast = parse_source("sieve.gob", &sieve_src).expect("parse sieve");
    let typed = check_program("sieve.gob", &sieve_src, &ast).expect("typecheck sieve");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    assert!(
        raw_ll.contains("!tbaa !13"),
        "expected TBAA_VEC_LEN (!13) on VecGetRaw len loads"
    );
    let opt_ll = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("opt sieve");
    assert!(
        opt_ll.contains("gob_vec_len") || opt_ll.contains("!\"gob_vec_len\""),
        "expected gob_vec_len TBAA metadata in optimized sieve LLVM IR"
    );

    // Non-trapping OOB `.get` returns None with zero leaks on Wasm.
    let ok_src = r#"
use std::collections::vec;
use std::testing::assert_eq;

fn main() {
  let v: Vec[i64] = [10, 20, 30];
  let s = vec::slice(v, 0usize, 2usize);
  assert(match v.get(3usize) { Some(_) -> false, None -> true });
  assert(match s.get(2usize) { Some(_) -> false, None -> true });
  assert_eq(v[1usize], 20);
  let v2 = v.set(1usize, 99);
  assert_eq(v[1usize], 20);
  assert_eq(v2[1usize], 99);
}
"#;
    let ast2 = parse_source("oob_ok.gob", ok_src).expect("parse ok");
    let typed2 = check_program("oob_ok.gob", ok_src, &ast2).expect("typecheck ok");
    let ir2 = lower_program(&typed2);
    let wasm = emit_wasm(&ir2);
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
}
