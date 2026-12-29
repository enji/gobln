//! E2E test verifying aligned description columns in `std::cmdopt::render_help`
//! across Native LLVM, `gob run --target wasi`, and standalone `wasmtime` (`.wasm` / `.cwasm`),
//! including zero `gobln_host` imports and `__gob_live_allocs == 0`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_cmdopt_help_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_bin() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gobln-runtime");
        assert!(rt_status.success());
        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gob");
        assert!(cli_status.success());
        manifest_dir.join("target/debug/gob")
    })
}

fn check_wasm_no_host_imports_and_zero_leaks(
    wasm_path: &Path,
    cwasm_path: &Path,
    expected_stdout: &str,
) {
    let wasm_bytes = fs::read(wasm_path).expect("read wasm");
    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("valid wasm");

    let engine = wasmtime::Engine::default();
    let wasm_mod = wasmtime::Module::new(&engine, &wasm_bytes).expect("compile wasm");
    assert!(
        !wasm_mod.imports().any(|imp| imp.module() == "gobln_host"),
        "pure cmdopt::render_help module must not import gobln_host"
    );

    let cwasm_bytes = wasm_mod.serialize().expect("serialize cwasm");
    fs::write(cwasm_path, &cwasm_bytes).expect("write cwasm");
    let cwasm_mod = unsafe { wasmtime::Module::deserialize_file(&engine, cwasm_path) }
        .expect("deserialize cwasm");

    for (label, module) in [("inproc-wasm", wasm_mod), ("inproc-cwasm", cwasm_mod)] {
        let mut linker = wasmtime::Linker::new(&engine);
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "proc_exit",
                |_c: wasmtime::Caller<'_, Vec<u8>>, _code: i32| -> Result<(), wasmtime::Error> {
                    Ok(())
                },
            )
            .unwrap();
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_write",
                |mut caller: wasmtime::Caller<'_, Vec<u8>>,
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
                            let chunk = mem.data(&caller)[ptr..ptr + len].to_vec();
                            caller.data_mut().extend_from_slice(&chunk);
                        }
                        total += len as u32;
                    }
                    mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                        .copy_from_slice(&total.to_le_bytes());
                    0
                },
            )
            .unwrap();

        let mut store = wasmtime::Store::new(&engine, Vec::new());
        let inst = linker.instantiate(&mut store, &module).expect(label);
        let start = inst
            .get_typed_func::<(), ()>(&mut store, "_start")
            .expect("_start");
        start.call(&mut store, ()).expect(label);

        let live = inst
            .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
            .expect("__gob_live_allocs");
        let leaked = live.call(&mut store, ()).expect("call __gob_live_allocs");
        let stdout = String::from_utf8(store.into_data()).expect("utf8 stdout");
        assert_eq!(stdout, expected_stdout, "{label} stdout mismatch");
        assert_eq!(leaked, 0, "{label} leaked {leaked} allocations");
    }
}

#[test]
fn e2e_cmdopt_render_help_aligns_columns_native_and_wasi() {
    let src = r#"
use std::cmdopt;

fn main() with(Console) {
  let cli = cmdopt::command("scan_audit")
    .version("0.1.0")
    .about("Scan files and inspect assets.")
    .add_subcommand(cmdopt::command("run").about("Run audit"))
    .add_subcommand(cmdopt::command("validate").about(""))
    .add_pos(cmdopt::pos("in").help("Input path").required())
    .add_pos(cmdopt::pos("extra").help("Extra paths").multiple())
    .add_flag(cmdopt::flag("run-checks").help("Run verification probes"))
    .add_flag(cmdopt::flag("verbose").short('v').help("Enable verbose output"))
    .add_flag(cmdopt::flag("quiet").short('q'))
    .add_opt(cmdopt::opt("root").value_name("DIR").help("Root directory").required())
    .add_opt(cmdopt::opt("ext").short('e').value_name("EXT").help("Filter extension"));

  println(cmdopt::render_help(cli));
  println("---");
  println(cmdopt::render_help(cmdopt::command("bare")));
}
"#;

    // Max command width: "validate" (8) + gap 4 => desc starts at col 14 ("  validate" + 4).
    // Max arg width:     "<extra...>" (10) + gap 4 => desc starts at col 16.
    // Max option width:  "    --root <DIR>" (16) + gap 4 => desc starts at col 22.
    let expected = "\
scan_audit 0.1.0
Scan files and inspect assets.

Usage: scan_audit [OPTIONS] <in> [extra...] [COMMAND]

Commands:
  run         Run audit
  validate

Arguments:
  <in>          Input path (required)
  <extra...>    Extra paths

Options:
      --run-checks    Run verification probes
  -v, --verbose       Enable verbose output
  -q, --quiet
      --root <DIR>    Root directory (required)
  -e, --ext <EXT>     Filter extension
  -h, --help          Print help information
  -V, --version       Print version information
---
bare

Usage: bare [OPTIONS]

Options:
  -h, --help       Print help information
  -V, --version    Print version information
";

    let dir = fresh_temp_dir("align");
    let src_path = dir.join("main.gob");
    let native_path = dir.join("out_native");
    let wasm_path = dir.join("out.wasm");
    let inproc_cwasm_path = dir.join("inproc.cwasm");
    let cli_cwasm_path = dir.join("cli.cwasm");
    fs::write(&src_path, src).expect("write src");

    // 1. Native LLVM
    let build_native = Command::new(gob_bin())
        .args([
            "build",
            "--target",
            "native",
            "-o",
            native_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("build native");
    assert!(
        build_native.status.success(),
        "native build failed:\nstderr: {}",
        String::from_utf8_lossy(&build_native.stderr)
    );
    let run_native = Command::new(&native_path).output().expect("run native");
    assert!(
        run_native.status.success(),
        "native run failed: {}",
        String::from_utf8_lossy(&run_native.stderr)
    );
    let native_out = String::from_utf8(run_native.stdout).unwrap();
    assert_eq!(
        native_out, expected,
        "native stdout mismatch:\n{native_out}"
    );

    // Verify no line has trailing whitespace.
    for (idx, line) in native_out.lines().enumerate() {
        assert_eq!(
            line,
            line.trim_end(),
            "trailing whitespace on line {idx}: {line:?}"
        );
    }

    // 2. CLI `gob run --target wasi`
    let run_wasi = Command::new(gob_bin())
        .args(["exec", "--target", "wasi", src_path.to_str().unwrap()])
        .output()
        .expect("run wasi");
    assert!(
        run_wasi.status.success(),
        "wasi run failed:\nstderr: {}",
        String::from_utf8_lossy(&run_wasi.stderr)
    );
    assert_eq!(
        String::from_utf8(run_wasi.stdout).unwrap(),
        expected,
        "wasi stdout mismatch"
    );

    // 3. Core Wasm + in-process Wasmtime (`.wasm` / `.cwasm`, zero host imports, zero leaks)
    let build_wasm = Command::new(gob_bin())
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            wasm_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("build wasi");
    assert!(
        build_wasm.status.success(),
        "wasm build failed:\nstderr: {}",
        String::from_utf8_lossy(&build_wasm.stderr)
    );
    check_wasm_no_host_imports_and_zero_leaks(&wasm_path, &inproc_cwasm_path, expected);

    // 4. Standalone `wasmtime` CLI (`.wasm` and `.cwasm`)
    if Command::new("wasmtime").arg("--version").output().is_ok() {
        let comp = Command::new("wasmtime")
            .args([
                "compile",
                wasm_path.to_str().unwrap(),
                "-o",
                cli_cwasm_path.to_str().unwrap(),
            ])
            .output()
            .expect("wasmtime compile");
        assert!(
            comp.status.success(),
            "wasmtime compile failed: {}",
            String::from_utf8_lossy(&comp.stderr)
        );

        for (label, args) in [
            ("wasmtime-wasm", vec![wasm_path.to_str().unwrap()]),
            (
                "wasmtime-cwasm",
                vec!["--allow-precompiled", cli_cwasm_path.to_str().unwrap()],
            ),
        ] {
            let out = Command::new("wasmtime").args(&args).output().expect(label);
            assert!(
                out.status.success(),
                "{label} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8(out.stdout).unwrap(),
                expected,
                "{label} stdout mismatch"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}
