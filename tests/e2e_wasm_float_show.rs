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
        "gobln_wasm_float_show_{tag}_{}_{}_{id}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_wasm_zero_leaks(source: &str) {
    let ast = parse_source("float_show.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("float_show.gob", source, &ast)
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

#[test]
fn dual_backend_float_show_exact_parity_and_zero_leaks() {
    let src = r#"
use std::io::Console;

fn main() with(Console) {
  let nan = 0.0 / 0.0;
  let neg_nan = -nan;
  let pos_inf = 1.0 / 0.0;
  let neg_inf = -1.0 / 0.0;

  // Special values
  println("{0.0}");
  println("{-0.0}");
  println("{-0.0f32}");
  println("{nan}");
  println("{neg_nan}");
  println("{pos_inf}");
  println("{neg_inf}");

  // Exact integers under e < 0 and e >= 0
  println("{1.0}");
  println("{-1.0}");
  println("{2.0}");
  println("{100.0}");
  println("{1000000.0}");
  println("{4503599627370495.0}");
  println("{4503599627370496.0}");
  println("{1.0e20}");
  println("{1.0e308}");
  println("{1.7976931348623157e308}");

  // Subnormals & tiny values
  println("{5.0e-324}");
  println("{1.0e-323}");
  println("{1.5e-323}");
  println("{2.225073858507201e-308}");
  println("{2.2250738585072014e-308}");
  println("{-1.0e-10}");
  println("{1.0e-20}");

  // Unequal-margin boundaries (m == 2^52 && e > -1074) & adjacent ULPs
  println("{0.25}");
  println("{0.5}");
  println("{0.49999999999999994}");
  println("{0.5000000000000001}");
  println("{0.9999999999999999}");
  println("{1.0000000000000002}");
  println("{1.9999999999999998}");
  println("{2.0000000000000004}");
  println("{3.9999999999999996}");
  println("{4.000000000000001}");
  println("{1023.9999999999999}");
  println("{1024.0000000000002}");

  // Classic rounding / carries / f32 widening / nbody values
  println("{0.1}");
  println("{0.1f32}");
  println("{0.15}");
  println("{0.19999999999999998}");
  println("{1.005}");
  println("{9.999}");
  let sum = 0.1 + 0.2;
  println("{sum}");
  println("{1.5}");
  println("{2.5}");
  println("{-0.5}");
  println("{-1.5}");
  println("{-0.169075164}");
  println("{-0.169059907}");

  // top_bits == 32 shift boundaries (k = 30, 31, 62, 63, 94, 95)
  println("{4194304.0}");
  println("{4194304.000000001}");
  println("{2097152.0}");
  println("{2097152.0000000005}");
  println("{0.0009765625}");
  println("{0.0009765625000000002}");
  println("{0.00048828125}");
  println("{0.0004882812500000001}");
  println("{2.2737367544323206e-13}");
  println("{2.273736754432321e-13}");
  println("{1.1368683772161603e-13}");
  println("{1.1368683772161605e-13}");

  // to_string() path
  println(to_string(0.1f64));
  println(to_string(-0.0));
  println(to_string(1.0 / 0.0));

  // Exact midpoint ties (round-half-to-even parity between Native and Core Wasm Dragon4)
  println(to_string(bitcast[f64](0x4310_0000_0000_0001u64)));
  println(to_string(bitcast[f64](0xc310_0000_0000_0001u64)));
  println(to_string(bitcast[f64](0x430c_6bf5_2634_0002u64)));
  println(to_string(bitcast[f64](0xc30c_6bf5_2634_0002u64)));
  println(to_string(bitcast[f64](0xc087_1b72_a000_0000u64)));
  println(to_string(bitcast[f64](0x4087_1b72_a000_0000u64)));
  println(to_string(bitcast[f64](0xc2e9_66ae_8e3b_f994u64)));
  println(to_string(bitcast[f64](0x42a0_3e7a_49ac_aaa0u64)));
  println(to_string(bitcast[f64](0xc2d0_0000_0000_0008u64)));

  // Shadow-stack stress loop (600 calls)
  let last = (0..600).fold("", |_, i| {
    let v = (i as f64) * 0.1;
    to_string(v)
  });
  println(last);
}
"#;

    let dir = fresh_temp_dir("parity");
    let path = dir.join("float_show.gob");
    fs::write(&path, src).expect("write float_show.gob");
    let gob = gob_binary();

    let mut outputs = Vec::new();
    for target in ["native", "wasi"] {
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
        "native and wasi float Show outputs must match byte-for-byte"
    );

    // Spot-check key values
    let lines: Vec<&str> = outputs[1].lines().collect();
    assert_eq!(lines[0], "0.0");
    assert_eq!(lines[1], "-0.0");
    assert_eq!(lines[2], "-0.0");
    assert_eq!(lines[3], "NaN");
    assert_eq!(lines[4], "NaN");
    assert_eq!(lines[5], "inf");
    assert_eq!(lines[6], "-inf");
    assert_eq!(lines[16].len(), 311); // f64::MAX (309 digits + ".0")
    assert_eq!(lines[17], format!("{}", 5.0e-324f64));
    assert_eq!(lines[22], "-0.0000000001");
    assert_eq!(lines[36], "0.1");
    assert_eq!(lines[37], "0.10000000149011612");
    assert_eq!(lines[40], "1.005");
    assert_eq!(lines[41], "9.999");

    // Exact midpoint-tie round-half-to-even assertions
    let tie_start = lines
        .iter()
        .position(|&l| l == "1125899906842624.2")
        .expect("midpoint tie output present");
    assert_eq!(
        &lines[tie_start..tie_start + 9],
        &[
            "1125899906842624.2",
            "-1125899906842624.2",
            "1000000000000000.2",
            "-1000000000000000.2",
            "-739.4309692382812",
            "739.4309692382812",
            "-223430447325132.62",
            "8930262832725.312",
            "-70368744177664.12",
        ]
    );

    // Strict zero-leak check on Core Wasm
    run_wasm_zero_leaks(src);

    // Strict zero-leak check on Native LLVM with alloc telemetry enabled
    let leak_src = r#"
use std::io::Console;
extern "C" {
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
}

fn work() -> usize {
  let a = to_string(0.1);
  let b = to_string(5.0e-324);
  let c = to_string(1.0e308);
  let d = to_string(0.1f32);
  let e = to_string(9.999);
  len(a) + len(b) + len(c) + len(d) + len(e)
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
    fs::write(&leak_path, leak_src).expect("write native_leak.gob");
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
        "native leak check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = s.trim().split(':').collect();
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
fn float_show_web_reactor_and_nbody_standalone_wasmtime() {
    let dir = fresh_temp_dir("web_nbody");
    let gob = gob_binary();

    // 1) --target web --reactor smoke check
    let src_path = dir.join("web.gob");
    let wasm_path = dir.join("web.wasm");
    fs::write(
        &src_path,
        "fn fmt(s: String) -> String { let _ = s; to_string(1.005) }\n",
    )
    .expect("write web.gob");
    let out = Command::new(&gob)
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
        "web reactor build failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = fs::read(&wasm_path).expect("read web.wasm");
    wasmparser::Validator::new()
        .validate_all(&bytes)
        .expect("web reactor wasm must validate");

    // 2) nbody_smoke standalone wasmtime raw-byte newline check
    if Command::new("wasmtime").arg("--version").output().is_ok() {
        let nbody_smoke =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bench/build/nbody_smoke.gob");
        if nbody_smoke.exists() {
            let nw = dir.join("nbody_smoke.wasm");
            let nb = Command::new(&gob)
                .args([
                    "build",
                    "--target",
                    "wasi",
                    nbody_smoke.to_str().unwrap(),
                    "-o",
                    nw.to_str().unwrap(),
                ])
                .output()
                .expect("build nbody_smoke.wasm");
            assert!(
                nb.status.success(),
                "build nbody_smoke failed:\n{}",
                String::from_utf8_lossy(&nb.stderr)
            );
            let wt = Command::new("wasmtime")
                .args(["run", nw.to_str().unwrap()])
                .output()
                .expect("wasmtime run nbody_smoke");
            assert!(
                wt.status.success(),
                "wasmtime failed:\n{}",
                String::from_utf8_lossy(&wt.stderr)
            );
            assert_eq!(wt.stdout, b"-0.169075164\n-0.169087605\n");
        }
    }

    let _ = fs::remove_dir_all(&dir);
}
