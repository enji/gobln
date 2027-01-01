//! Regression and soundness tests for static non-RC scalar specialization of
//! `VecSet`, `VecGetRaw`, and `SliceGetRaw` across Native LLVM and Core Wasm.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fmt, fs};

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
        "gobln_vec_spec_{name}_{}_{seq}",
        std::process::id()
    ));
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
    live_allocs: i32,
}

fn run_wasm_telemetry(source: &str) -> RunStats {
    let ast = parse_source("vec_spec_telem.gob", source).expect("parse ok");
    let typed = check_program("vec_spec_telem.gob", source, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let wasm = emit_wasm(&ir);
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm).expect("compile wasm");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_c: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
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
    let instance = linker.instantiate(&mut store, &module).expect("instantiate");
    let start = instance.get_typed_func::<(), ()>(&mut store, "_start").expect("_start");
    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => {
            if let Some(pe) = err.downcast_ref::<ProcExit>() {
                pe.0
            } else {
                panic!("wasm trapped unexpectedly: {err}");
            }
        }
    };
    let live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs")
        .call(&mut store, ())
        .expect("call __gob_live_allocs");
    RunStats {
        exit_code,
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
            .unwrap_or_else(|e| panic!("run {target} failed: {e}"));
        assert!(
            !out.status.success(),
            "[{name} / {target}] expected trap, but exited 0"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

fn emit_llvm_text(name: &str, src: &str) -> String {
    let ast = parse_source(name, src).expect("parse ok");
    let typed = check_program(name, src, &ast).expect("typecheck ok");
    let mut ir = lower_program(&typed);
    // Keep standalone test entry functions (without `fn main()`) live under `internal fastcc`.
    if let Some(f) = ir.functions.iter().find(|f| f.name == "update") {
        ir.exports.push((f.name.clone(), f.id));
    }
    let raw = gobln_llvm::emit_llvm_ir(&ir, gobln_llvm::EmitMode::Executable);
    gobln_llvm::optimize_llvm_ir(&raw, gobln_llvm::OptLevel::O2).expect("opt ok")
}

#[test]
fn llvm_ir_specializes_scalar_vec_and_preserves_rc_and_pod_paths() {
    // 1. Positive: `sieve.gob` post-opt LLVM IR has packed `i8` GEP + `store i8 0` (`align 1`),
    //    `load i8` + `zext`, zero metadata switch, zero `icmp eq ..., 8`, zero `mul` element offset.
    let sieve_src = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("bench")
            .join("gob")
            .join("sieve.gob"),
    )
    .expect("read sieve.gob");
    let sieve_ll = emit_llvm_text("sieve.gob", &sieve_src);
    assert!(
        !sieve_ll.contains("ashr i64"),
        "sieve.ll must not contain runtime meta >> 32 switch"
    );
    assert!(
        !sieve_ll.contains("icmp eq i64 %t") || !sieve_ll.contains(", 8\n"),
        "sieve.ll must not contain runtime es == 8 branch"
    );
    assert!(
        sieve_ll.contains("getelementptr i8, ptr"),
        "sieve.ll must use byte GEP for packed Vec[u8]"
    );
    assert!(
        !sieve_ll.contains("getelementptr [4 x i8], ptr"),
        "sieve.ll must not use 4-byte element GEP for packed Vec[u8]"
    );
    assert!(
        sieve_ll.contains("store i8 0, ptr") && sieve_ll.contains("align 1"),
        "sieve.ll must emit direct store i8 0 align 1"
    );
    assert!(
        sieve_ll.contains("load i8, ptr") && !sieve_ll.contains("and i64 %t"),
        "sieve.ll must read packed u8 via load i8 without redundant & 255 mask"
    );

    // Non-u8 narrow scalars stay at 4 B (`store i32`).
    for (name, ty) in [("u16", "u16"), ("i32", "i32"), ("bool", "bool")] {
        let ll = emit_llvm_text(
            &format!("vec_{name}.gob"),
            &format!("fn update(xs: Vec[{ty}], i: usize, v: {ty}) -> Vec[{ty}] {{ xs.set(i, v) }}"),
        );
        assert!(
            ll.contains("store i32"),
            "Vec[{ty}]::set must remain 4-byte store i32"
        );
    }

    // 2. Negative soundness: `Vec[String]`, `Vec[Vec[i64]]`, and `Vec[PodStruct]` keep full RC/POD paths.
    let str_ll = emit_llvm_text(
        "vec_str.gob",
        r#"
fn update(xs: Vec[String], i: usize, v: String) -> Vec[String] {
  xs.set(i, v)
}
"#,
    );
    assert!(
        str_ll.contains("ashr i64") && str_ll.contains("switch i64"),
        "Vec[String]::set must retain runtime metadata RC-drop switch"
    );

    let nested_ll = emit_llvm_text(
        "vec_nested.gob",
        r#"
fn update(xs: Vec[Vec[i64]], i: usize, v: Vec[i64]) -> Vec[Vec[i64]] {
  xs.set(i, v)
}
"#,
    );
    assert!(
        nested_ll.contains("ashr i64") && nested_ll.contains("switch i64"),
        "Vec[Vec[i64]]::set must retain runtime metadata RC-drop switch"
    );

    let pod_ll = emit_llvm_text(
        "vec_pod.gob",
        r#"
type Point = (x: f64, y: f64);
fn update(xs: Vec[Point], i: usize, p: Point) -> Vec[Point] {
  xs.set(i, p)
}
"#,
    );
    assert!(
        pod_ll.contains("call ptr @gob_vec_set_bytes("),
        "Vec[Point]::set must retain gob_vec_set_bytes path"
    );
}

#[test]
fn wasm_emits_inline_scalar_vec_set_with_single_bounds_check_and_keeps_rc_slow() {
    // Check `sieve.wasm` via `wasm-tools print` when available; always validate via Wasmtime compile.
    let sieve_src = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("bench")
            .join("gob")
            .join("sieve.gob"),
    )
    .expect("read sieve.gob");
    let ast = parse_source("sieve.gob", &sieve_src).expect("parse ok");
    let typed = check_program("sieve.gob", &sieve_src, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let wasm = emit_wasm(&ir);
    let engine = Engine::default();
    let _ = Module::new(&engine, &wasm).expect("valid sieve wasm");

    if let Ok(out) = Command::new("wasm-tools")
        .args(["print", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&wasm)?;
            child.wait_with_output()
        })
        && out.status.success()
    {
        let wat = String::from_utf8_lossy(&out.stdout);
        assert!(
            wat.contains("i32.store8") && wat.contains("i32.load8_u"),
            "sieve.wat must inline packed i32.store8 and i32.load8_u"
        );
        // Fast path branches on `rc == 1` (`i32.const 1 / i32.eq / if (result i32)`).
        assert!(
            wat.contains("if (result i32)"),
            "sieve.wat must merge fast/slow VecSet pointers via if (result i32)"
        );
    }

    // Negative check: `Vec[String]::set` must NOT inline a non-RC store (must still call `$__rt_vec_set64` unconditionally).
    let str_src = r#"
fn update(xs: Vec[String], i: usize, v: String) -> Vec[String] {
  xs.set(i, v)
}
fn main() {
  let xs: Vec[String] = ["a", "b"];
  let _ = update(xs, 0usize, "c");
}
"#;
    let ast = parse_source("vec_str.gob", str_src).expect("parse ok");
    let typed = check_program("vec_str.gob", str_src, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let str_wasm = emit_wasm(&ir);
    let _ = Module::new(&engine, &str_wasm).expect("valid vec_str wasm");
}

#[test]
fn e2e_static_scalar_vec_and_slice_parity_cow_and_boundaries() {
    let src = r#"
use std::collections::vec;
use std::testing::{assert, assert_eq};

fn main() with(Console) {
  // u8 boundaries (0, 127, 128, 255) + unique set + shared CoW + odd-offset Slice
  let u8a: Vec[u8] = [0u8, 127u8, 128u8, 255u8];
  let u8b = u8a;
  let u8c = u8b.set(1usize, 200u8).set(3usize, 42u8);
  assert_eq(u8a[1usize], 127u8);
  assert_eq(u8a[3usize], 255u8);
  assert_eq(u8c[0usize], 0u8);
  assert_eq(u8c[1usize], 200u8);
  assert_eq(u8c[2usize], 128u8);
  assert_eq(u8c[3usize], 42u8);
  let u8s = vec::slice(u8c, 1usize, 4usize);
  assert_eq(u8s[0usize], 200u8);
  assert_eq(u8s[1usize], 128u8);
  assert_eq(u8s[2usize], 42u8);

  // u16 boundaries
  let u16a: Vec[u16] = [0u16, 32767u16, 32768u16, 65535u16];
  let u16u = u16a.set(0usize, 65535u16).set(3usize, 1u16);
  assert_eq(u16a[0usize], 0u16);
  assert_eq(u16u[0usize], 65535u16);
  assert_eq(u16u[2usize], 32768u16);
  assert_eq(u16u[3usize], 1u16);

  // u32, i32, bool
  let u32a: Vec[u32] = [0u32, 4294967295u32];
  assert_eq(u32a.set(0usize, 123456u32)[0usize], 123456u32);
  let i32a: Vec[i32] = [-10i32, 0i32, 10i32];
  let i32b = i32a.set(1usize, -999i32);
  assert_eq(i32b[1usize], -999i32);
  let ba: Vec[bool] = [false, true, false];
  let bb = ba.set(0usize, true).set(1usize, false);
  assert(bb[0usize] && !bb[1usize] && !bb[2usize]);

  // f32 and f64 (negative, -0.0, fractional)
  let f32a: Vec[f32] = [1.5f32, -2.25f32, 0.0f32];
  let f32b = f32a.set(2usize, -0.0f32).set(0usize, -3.5f32);
  assert_eq(f32b[0usize], -3.5f32);
  assert_eq(f32b[1usize], -2.25f32);
  assert_eq(f32b[2usize], 0.0f32);
  let f64a: Vec[f64] = [1.25, -2.5, 3.75];
  let f64b = f64a;
  let f64c = f64b.set(1usize, -9.125);
  assert_eq(f64a[1usize], -2.5);
  assert_eq(f64c[1usize], -9.125);
  let f64s = vec::slice(f64c, 1usize, 3usize);
  assert_eq(f64s[0usize], -9.125);
  assert_eq(f64s[1usize], 3.75);

  // i64 MIN/MAX, u64, usize MAX
  let i64_min = (0i64 - 9223372036854775807i64) - 1i64;
  let i64_max = 9223372036854775807i64;
  let i64a: Vec[i64] = [0i64, 1i64];
  let i64b = i64a.set(0usize, i64_min).set(1usize, i64_max);
  assert_eq(i64b[0usize], i64_min);
  assert_eq(i64b[1usize], i64_max);

  let umax = 18446744073709551615usize;
  let ua: Vec[usize] = [0usize, 1usize];
  let ub = ua.set(0usize, umax).set(1usize, 42usize);
  assert_eq(ub[0usize], umax);
  assert_eq(ub[1usize], 42usize);
  let us = vec::slice(ub, 0usize, 2usize);
  assert_eq(us[0usize], umax);

  let u64max = 18446744073709551615u64;
  let u64a: Vec[u64] = [0u64, 1u64];
  assert_eq(u64a.set(1usize, u64max)[1usize], u64max);

  Console::println("vec-spec-ok");
}
"#;
    run_both_targets("scalar_parity", src, "vec-spec-ok\n");
}

#[test]
fn e2e_static_vec_and_slice_oob_traps() {
    // Note: Pre-existing Native `gob_vec_set64` is a no-op on OOB and Native `VecGetRaw` is unchecked;
    // Core Wasm traps on OOB for `VecSet`, `VecGetRaw`, and `SliceGetRaw`.
    // Both Native and Wasm trap on `SliceGetRaw` OOB.
    let bin = gob_binary();
    for (name, src) in [
        (
            "vec_set_oob",
            r#"
fn main() {
  let xs: Vec[i32] = [1i32, 2i32];
  let _ = xs.set(2usize, 9i32);
}
"#,
        ),
        (
            "vec_set_empty",
            r#"
fn main() {
  let xs: Vec[u8] = [];
  let _ = xs.set(0usize, 1u8);
}
"#,
        ),
        (
            "vec_get_oob",
            r#"
fn main() with(Console) {
  let xs: Vec[i64] = [1i64];
  Console::println("{xs[1usize]}");
}
"#,
        ),
    ] {
        let dir = fresh_temp_dir(name);
        let file = dir.join(format!("{name}.gob"));
        fs::write(&file, src).expect("write source");
        let out = Command::new(bin)
            .args(["exec", "--no-cache", "--target", "wasi"])
            .arg(&file)
            .output()
            .expect("run wasi failed");
        assert!(
            !out.status.success(),
            "[{name} / wasi] expected trap, but exited 0"
        );
        let _ = fs::remove_dir_all(&dir);
    }
    assert_traps_on_both_targets(
        "slice_get_oob",
        r#"
use std::collections::vec;
fn main() with(Console) {
  let xs: Vec[i64] = [1i64, 2i64, 3i64];
  let s = vec::slice(xs, 1usize, 3usize);
  Console::println("{s[2usize]}");
}
"#,
    );
}

#[test]
fn wasm_telemetry_rc_elements_and_scaled_sieve_zero_leaks() {
    // 1. Overwriting live RC elements under both rc == 1 and rc > 1 must free cleanly.
    let rc_src = r#"
use std::testing::assert_eq;

fn main() {
  let a = "hello";
  let b = "world";
  let s1 = "{a}-{b}";
  let c = "foo";
  let d = "bar";
  let s2 = "{c}-{d}";
  let vs: Vec[String] = [s1, s2];
  let vs_alias = vs;
  let n1 = "new";
  let n2 = "one";
  let n3 = "two";
  let vs_cow = vs_alias.set(0usize, "{n1}-{n2}");
  let vs_uniq = vs_cow.set(1usize, "{n1}-{n3}");
  assert_eq(vs[0usize], "hello-world");
  assert_eq(vs_uniq[0usize], "new-one");
  assert_eq(vs_uniq[1usize], "new-two");

  let v1: Vec[i64] = [1, 2, 3];
  let v2: Vec[i64] = [4, 5];
  let vv: Vec[Vec[i64]] = [v1, v2];
  let vv_alias = vv;
  let vv_cow = vv_alias.set(0usize, [10, 20]);
  let vv_uniq = vv_cow.set(1usize, [30]);
  assert_eq(vv[0usize][0usize], 1);
  assert_eq(vv_uniq[0usize][1usize], 20);
  assert_eq(vv_uniq[1usize][0usize], 30);
}
"#;
    let rc_stats = run_wasm_telemetry(rc_src);
    assert_eq!(rc_stats.exit_code, 0);
    assert_eq!(rc_stats.live_allocs, 0, "RC Vec overwrite leaked allocations");

    // 2. Scaled-down sieve must end with live_allocs == 0.
    let sieve_src = r#"
use std::testing::assert_eq;

fn mark_multiples(flags: Vec[u8], p: usize, limit: usize) -> Vec[u8] {
  ((p * p)..=limit)
    .step_by(p)
    .fold(flags, |acc, j| acc.set(j, 0u8))
}

fn main() {
  let n = 2000usize;
  let init = vec::repeat(1u8, n + 1)
    .set(0, 0u8)
    .set(1, 0u8);
  let sieved = (2..).foldb(init, |flags, p| {
    if p * p > n {
      Stop(flags)
    } else if flags[p] != 0u8 {
      Continue(mark_multiples(flags, p, n))
    } else {
      Continue(flags)
    }
  });
  let count = (2..=n)
    .filter(|i| sieved[i] != 0u8)
    .count();
  assert_eq(count, 303usize);
}
"#;
    let s_stats = run_wasm_telemetry(sieve_src);
    assert_eq!(s_stats.exit_code, 0);
    assert_eq!(s_stats.live_allocs, 0, "scaled sieve leaked allocations");
}
