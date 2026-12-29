use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, time};

use gobln_ir::lower_program;
use gobln_syntax::{format_diagnostics_json, parse_source};
use gobln_typeck::check_program;
use gobln_wasm::emit_wasm;
use wasmtime::{Caller, Engine, Linker, Module, Store};

#[derive(Debug)]
struct ProcExit(i32);

impl std::fmt::Display for ProcExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

fn gob_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob")
}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = time::SystemTime::now()
        .duration_since(time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "gobln_fmt_fixed_{tag}_{}_{}_{id}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_wasm_zero_leaks(source: &str) {
    let ast = parse_source("fmt_fixed.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("fmt_fixed.gob", source, &ast)
        .unwrap_or_else(|diags| panic!("typeck failed:\n{}", format_diagnostics_json(&diags)));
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
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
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
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let data = mem.data_mut(&mut caller);
                let mut total = 0u32;
                for i in 0..iovs_len as usize {
                    let base = iovs as usize + i * 8;
                    let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap());
                    total += len;
                }
                data[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                0
            },
        )
        .expect("fd_write");

    let mut store = Store::new(&engine, ());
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
    assert_eq!(exit_code, 0, "expected exit code 0");
    let live = get_live_allocs.call(&mut store, ()).expect("live_allocs");
    assert_eq!(live, 0, "expected zero Wasm RC leaks, found {live}");
}

fn check_error_code(source: &str, expected_code: &str) {
    let diags = match parse_source("neg.gob", source) {
        Ok(ast) => match check_program("neg.gob", source, &ast) {
            Ok(_) => panic!("expected `{expected_code}` but program succeeded:\n{source}"),
            Err(diags) => diags,
        },
        Err(diags) => diags,
    };
    let json = format_diagnostics_json(&diags);
    assert!(
        diags.iter().any(|d| d.error_code == expected_code),
        "expected `{expected_code}`, got:\n{json}"
    );
}

#[test]
fn dual_backend_format_fixed_parity_and_zero_leaks() {
    let src = r#"
use std::io::Console;
use std::float;

fn main() with(Console) {
  let nan = 0.0 / 0.0;
  let neg_nan = -nan;
  let pos_inf = 1.0 / 0.0;
  let neg_inf = -1.0 / 0.0;

  // Special values & signed zero
  println(float::format_fixed(0.0, 2));
  println(float::format_fixed(-0.0, 2));
  println(float::format_fixed(-0.0001, 2));
  println(float::format_fixed(nan, 2));
  println(float::format_fixed(neg_nan, 2));
  println(float::format_fixed(pos_inf, 2));
  println(float::format_fixed(neg_inf, 2));

  // digits == 0 and round-half-to-even ties
  println(float::format_fixed(3.14, 0));
  println(float::format_fixed(-0.4, 0));
  println(float::format_fixed(-0.5, 0));
  println(float::format_fixed(0.5, 0));
  println(float::format_fixed(1.5, 0));
  println(float::format_fixed(2.5, 0));
  println(float::format_fixed(-1.5, 0));

  // Exact binary rounding & carries
  println(float::format_fixed(0.15, 1));
  println(float::format_fixed(1.005, 2));
  println(float::format_fixed(9.999, 2));
  println(float::format_fixed(99.999, 2));
  println(float::format_fixed(0.009, 2));

  // Extremes & subnormals
  println(float::format_fixed(1.0e308, 2));
  println(float::format_fixed(1.7976931348623157e308, 2));
  println(float::format_fixed(5.0e-324, 324));
  println(float::format_fixed(5.0e-324, 323));
  let max_d = float::format_fixed(1.25, 1024);
  println("{len(max_d)}");

  // f32 vs f64 & signed -0.0f32
  println(float::format_fixed(0.1f32, 10));
  println(float::format_fixed(0.1f64, 10));
  println(float::format_fixed(-0.0f32, 2));

  // nbody values & call styles (qualified, ADL, deferred IntLit var)
  let e0 = -0.1690751642;
  let e1 = -0.1690599071;
  let d = 9;
  println(float::format_fixed(e0, 9));
  println(e1.format_fixed(9));
  println(float::format_fixed(e0, d));

  // Loop smoke check for shadow-stack hygiene across repeated calls
  let last = (0..200).fold("", |_, i| {
    let v = (i as f64) * 0.125;
    v.format_fixed(3)
  });
  println(last);
}
"#;

    let dir = fresh_temp_dir("parity");
    let path = dir.join("parity.gob");
    fs::write(&path, src).expect("write source");

    let gob = gob_binary();
    let mut outputs = Vec::new();
    for target in ["wasi", "native"] {
        let out = Command::new(&gob)
            .args([
                "exec",
                "--no-cache",
                "--target",
                target,
                path.to_str().unwrap(),
            ])
            .output()
            .unwrap_or_else(|e| panic!("gob run --target {target} failed: {e}"));
        assert!(
            out.status.success(),
            "gob run --target {target} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        outputs.push(String::from_utf8_lossy(&out.stdout).to_string());
    }
    assert_eq!(
        outputs[0], outputs[1],
        "wasi and native outputs must match byte-for-byte"
    );

    let lines: Vec<&str> = outputs[0].lines().collect();
    assert_eq!(lines[0], "0.00");
    assert_eq!(lines[1], "-0.00");
    assert_eq!(lines[2], "-0.00");
    assert_eq!(lines[3], "NaN");
    assert_eq!(lines[4], "NaN");
    assert_eq!(lines[5], "inf");
    assert_eq!(lines[6], "-inf");
    assert_eq!(lines[7], "3");
    assert_eq!(lines[8], "-0");
    assert_eq!(lines[9], "-0");
    assert_eq!(lines[10], "0");
    assert_eq!(lines[11], "2");
    assert_eq!(lines[12], "2");
    assert_eq!(lines[13], "-2");
    assert_eq!(lines[14], "0.1");
    assert_eq!(lines[15], "1.00");
    assert_eq!(lines[16], "10.00");
    assert_eq!(lines[17], "100.00");
    assert_eq!(lines[18], "0.01");
    assert_eq!(lines[19], format!("{:.2}", 1.0e308f64));
    assert_eq!(lines[20], format!("{:.2}", 1.7976931348623157e308f64));
    assert_eq!(lines[21], format!("{:.324}", 5.0e-324f64));
    assert_eq!(lines[22], format!("{:.323}", 5.0e-324f64));
    assert_eq!(lines[23], "1026"); // "1." + 1024 digits
    assert_eq!(lines[24], "0.1000000015");
    assert_eq!(lines[25], "0.1000000000");
    assert_eq!(lines[26], "-0.00");
    assert_eq!(lines[27], "-0.169075164");
    assert_eq!(lines[28], "-0.169059907");
    assert_eq!(lines[29], "-0.169075164");
    assert_eq!(lines[30], "24.875");

    // Strict zero-leak check on Core Wasm
    run_wasm_zero_leaks(src);

    // Strict zero-leak check on Native LLVM with alloc telemetry enabled
    let native_leak_src = r#"
use std::io::Console;
use std::float;
extern "C" {
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
}

fn work() -> usize {
  let s1 = float::format_fixed(-0.1690751642, 9);
  let s2 = (9.999).format_fixed(2);
  let s3 = (0.1f32).format_fixed(10);
  let s4 = (1.0e308).format_fixed(2);
  let s5 = (5.0e-324).format_fixed(324);
  len(s1) + len(s2) + len(s3) + len(s4) + len(s5)
}

fn main() with(Console, Ffi) {
  let en = gob_alloc_telemetry_enabled();
  let before = gob_get_live_allocs();
  let total = work();
  let after = gob_get_live_allocs();
  println("{en}:{after - before}:{total}");
}
"#;
    let leak_path = dir.join("native_leak.gob");
    fs::write(&leak_path, native_leak_src).expect("write native_leak.gob");
    let out = Command::new(&gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            leak_path.to_str().unwrap(),
        ])
        .output()
        .expect("run native leak check");
    assert!(
        out.status.success(),
        "native leak check failed:\nstderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let leak_stdout = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = leak_stdout.trim().split(':').collect();
    assert_eq!(
        parts[0], "1",
        "expected native alloc telemetry enabled in debug build"
    );
    assert_eq!(
        parts[1], "0",
        "expected native live_allocs delta == 0, got {}",
        parts[1]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn format_fixed_traps_above_max_digits_and_keeps_unused_call() {
    let dir = fresh_temp_dir("trap");
    let gob = gob_binary();

    let cases = [
        ("over_cap", "let _ = float::format_fixed(1.0, 1025);"),
        (
            "usize_max",
            "let _ = float::format_fixed(1.0, 18446744073709551615usize);",
        ),
    ];
    for (name, stmt) in cases {
        let src = format!("use std::float;\nfn main() {{\n  {stmt}\n}}\n");
        let path = dir.join(format!("{name}.gob"));
        fs::write(&path, &src).expect("write trap source");
        for target in ["wasi", "native"] {
            let out = Command::new(&gob)
                .args([
                    "exec",
                    "--no-cache",
                    "--target",
                    target,
                    path.to_str().unwrap(),
                ])
                .output()
                .expect("run trap case");
            assert!(
                !out.status.success(),
                "expected trap for `{name}` on target `{target}`, but exited 0"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            let expected_trap = if target == "wasi" {
                stderr.contains("unreachable") || stderr.contains("trap")
            } else {
                stderr.contains("format_fixed")
            };
            assert!(
                expected_trap,
                "expected runtime trap (not link/compile error) for `{name}` on `{target}`, got stderr:\n{stderr}"
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn format_fixed_diagnostics_and_web_reactor_smoke() {
    // Typed i64 as digits -> E0202_TYPE_MISMATCH
    check_error_code(
        "use std::float;\nfn f(x: f64, d: i64) -> String { float::format_fixed(x, d) }\n",
        "E0202_TYPE_MISMATCH",
    );
    // Negative literal direct & via deferred let -> E0103_INVALID_LITERAL
    check_error_code(
        "use std::float;\nfn f(x: f64) -> String { float::format_fixed(x, -1) }\n",
        "E0103_INVALID_LITERAL",
    );
    check_error_code(
        "use std::float;\nfn f(x: f64) -> String { let d = -1; float::format_fixed(x, d) }\n",
        "E0103_INVALID_LITERAL",
    );
    // Non-float receiver -> E0208_INVALID_OPERATION
    check_error_code(
        "use std::float;\nfn f(x: i64) -> String { float::format_fixed(x, 2) }\n",
        "E0208_INVALID_OPERATION",
    );

    // Web reactor smoke check
    let dir = fresh_temp_dir("web");
    let src_path = dir.join("web.gob");
    let wasm_path = dir.join("web.wasm");
    fs::write(
    &src_path,
    "use std::float;\nfn fmt(s: String) -> String { let _ = s; float::format_fixed(-0.1690751642, 9) }\n",
  )
  .expect("write web.gob");
    let out = Command::new(gob_binary())
        .args([
            "build",
            "--target",
            "web",
            "--reactor",
            "--export",
            "fmt",
            src_path.to_str().unwrap(),
            "-o",
            wasm_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob build --target web --reactor");
    assert!(
        out.status.success(),
        "web reactor build failed:\nstderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = fs::read(&wasm_path).expect("read web.wasm");
    wasmparser::Validator::new()
        .validate_all(&bytes)
        .expect("web reactor wasm must validate");
    let _ = fs::remove_dir_all(&dir);
}
