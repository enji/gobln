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
        "gobln_wasi_println_{tag}_{}_{}_{id}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_wasm_zero_leaks_with_short_write(
    source: &str,
    max_bytes_per_write: usize,
) -> (Vec<u8>, Vec<u8>) {
    let ast = parse_source("wasi_println.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("wasi_println.gob", source, &ast)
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
            |_caller: Caller<'_, (Vec<u8>, Vec<u8>)>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            move |mut caller: Caller<'_, (Vec<u8>, Vec<u8>)>,
                  fd: i32,
                  iovs: i32,
                  iovs_len: i32,
                  nwritten_ptr: i32|
                  -> Result<i32, wasmtime::Error> {
                assert_eq!(iovs_len, 1, "Console write_all must pass iovs_len == 1");
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .expect("memory");
                let chunk = {
                    let data = mem.data(&caller);
                    let off = iovs as usize;
                    let ptr = u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
                    let len =
                        u32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()) as usize;
                    let take = len.min(max_bytes_per_write);
                    data[ptr..ptr + take].to_vec()
                };
                let n = chunk.len() as u32;
                if fd == 1 {
                    caller.data_mut().0.extend_from_slice(&chunk);
                } else if fd == 2 {
                    caller.data_mut().1.extend_from_slice(&chunk);
                }
                mem.data_mut(&mut caller)[nwritten_ptr as usize..nwritten_ptr as usize + 4]
                    .copy_from_slice(&n.to_le_bytes());
                Ok(0)
            },
        )
        .expect("fd_write");

    let mut store = Store::new(&engine, (Vec::new(), Vec::new()));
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
    store.into_data()
}

#[test]
fn wasi_println_and_eprintln_emit_exact_newlines_across_hosts() {
    let src = r#"
use std::io::Console;

fn main() with(Console) {
  Console::println("a");
  Console::println("");
  Console::print("b");
  Console::print("");
  Console::eprintln("c");
  Console::eprint("d");
  Console::eprintln("");
  Console::eprintln("e");
  Console::println("first");
  Console::println("second");
  let long = (0..10000).fold("", |s, _| string::append(s, "x"));
  Console::println(long);
}
"#;
    let expected_long = "x".repeat(10000);
    let expected_stdout = format!("a\n\nbfirst\nsecond\n{expected_long}\n").into_bytes();
    let expected_stderr = b"c\nd\ne\n".to_vec();

    // Short-write simulation (7 bytes per fd_write) + zero-leak check
    let (sw_out, sw_err) = run_wasm_zero_leaks_with_short_write(src, 7);
    assert_eq!(sw_out, expected_stdout, "short-write WASI stdout mismatch");
    assert_eq!(sw_err, expected_stderr, "short-write WASI stderr mismatch");

    let dir = fresh_temp_dir("hosts");
    let src_path = dir.join("probe.gob");
    let wasm_path = dir.join("probe.wasm");
    fs::write(&src_path, src).expect("write probe.gob");
    let gob = gob_binary();

    // 1) Native parity
    let nat = Command::new(&gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob run native");
    assert!(
        nat.status.success(),
        "native failed: {}",
        String::from_utf8_lossy(&nat.stderr)
    );
    assert_eq!(nat.stdout, expected_stdout, "native stdout mismatch");
    assert_eq!(nat.stderr, expected_stderr, "native stderr mismatch");

    // 2) gob run --target wasi
    let wasi = Command::new(&gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "wasi",
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob run wasi");
    assert!(
        wasi.status.success(),
        "wasi failed: {}",
        String::from_utf8_lossy(&wasi.stderr)
    );
    assert_eq!(wasi.stdout, expected_stdout, "gob run wasi stdout mismatch");
    assert_eq!(wasi.stderr, expected_stderr, "gob run wasi stderr mismatch");

    // 3) Standalone wasmtime run (if installed)
    if Command::new("wasmtime").arg("--version").output().is_ok() {
        let build = Command::new(&gob)
            .args([
                "build",
                "--target",
                "wasi",
                src_path.to_str().unwrap(),
                "-o",
                wasm_path.to_str().unwrap(),
            ])
            .output()
            .expect("gob build wasi");
        assert!(
            build.status.success(),
            "gob build wasi failed: {}",
            String::from_utf8_lossy(&build.stderr)
        );

        let wt = Command::new("wasmtime")
            .args(["run", wasm_path.to_str().unwrap()])
            .output()
            .expect("wasmtime run");
        assert!(
            wt.status.success(),
            "wasmtime failed: {}",
            String::from_utf8_lossy(&wt.stderr)
        );
        assert_eq!(
            wt.stdout, expected_stdout,
            "standalone wasmtime stdout mismatch"
        );
        assert_eq!(
            wt.stderr, expected_stderr,
            "standalone wasmtime stderr mismatch"
        );
    }

    // 4) Empty-first sequence on standalone wasmtime
    let empty_src = "use std::io::Console;\nfn main() with(Console) {\n  Console::println(\"\");\n  Console::println(\"a\");\n}\n";
    let (e_out, e_err) = run_wasm_zero_leaks_with_short_write(empty_src, 1);
    assert_eq!(e_out, b"\na\n");
    assert_eq!(e_err, b"");

    let _ = fs::remove_dir_all(&dir);
}
