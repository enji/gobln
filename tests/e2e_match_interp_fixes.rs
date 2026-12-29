//! E2E regression tests for:
//! 1. Nested nullary enum variant resolution (`Ok(None)`, `Ok(Color::Red)`, etc.) without E0204.
//! 2. Nested finite-domain exhaustiveness (`Ok(false)`/`Ok(true)`, `Option[bool]`, `Result[Color, _]`)
//!    while preserving E0205 on missing/guarded arms and E0204 on `let None = ...`.
//! 3. Raw unescaped Gobln quotes and `{{`/`}}` brace escaping inside `{...}` interpolation,
//!    including UTF-8 text and heap `String` locals with `__gob_live_allocs == 0` across
//!    Native LLVM, `gob run --target wasi`, and standalone `wasmtime` (`.wasm` and `.cwasm`).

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
        "gobln_match_interp_{tag}_{}_{id}",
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
        "pure match/interp module must not import gobln_host"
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
fn e2e_nested_match_and_raw_quote_interpolation_parity() {
    let src = r#"
use std::string;

enum Color {
  Red,
  Blue,
}

fn classify_res_opt(r: Result[Option[String], String]) -> String {
  match r {
    Ok(Some(v)) -> "some:{v}",
    Ok(None) -> "none",
    Err(e) -> "err:{e}",
  }
}

fn classify_color(r: Result[Color, String]) -> String {
  match r {
    Ok(Color::Red) -> "red",
    Ok(Color::Blue) -> "blue",
    Err(e) -> "err:{e}",
  }
}

fn classify_res_bool(r: Result[bool, String]) -> String {
  match r {
    Ok(false) -> "false",
    Ok(true) -> "true",
    Err(e) -> "err:{e}",
  }
}

fn classify_opt_bool(o: Option[bool]) -> String {
  match o {
    Some(true) -> "yes",
    Some(false) -> "no",
    None -> "empty",
  }
}

fn main() with(Console) {
  let h1 = string::append("heap_", "val");
  let h2 = string::append("bad_", "msg");
  println(classify_res_opt(Ok(Some(h1))));
  println(classify_res_opt(Ok(None)));
  println(classify_res_opt(Err(h2)));

  println(classify_color(Ok(Color::Red)));
  println(classify_color(Ok(Color::Blue)));
  println(classify_color(Err(string::append("c_", "err"))));

  println(classify_res_bool(Ok(false)));
  println(classify_res_bool(Ok(true)));
  println(classify_res_bool(Err(string::append("b_", "err"))));

  println(classify_opt_bool(Some(true)));
  println(classify_opt_bool(Some(false)));
  println(classify_opt_bool(None));

  let xs: Vec[String] = [string::append("α", "_1"), string::append("日本語", "_2")];
  let joined = "{string::join(xs, "\n")}\n";
  print(joined);

  let rep = string::append("\u{FFFD}", "\u{FFFD}");
  let eq_line = "eq={rep == "\u{FFFD}\u{FFFD}"}";
  let brace_line = "brace=${{VAR:-unset}}";
  let jp_line = "確認={string::append("結果:", "OK")}";
  println("{eq_line}|{brace_line}|{jp_line}");
}
"#;

    let expected = "\
some:heap_val\n\
none\n\
err:bad_msg\n\
red\n\
blue\n\
err:c_err\n\
false\n\
true\n\
err:b_err\n\
yes\n\
no\n\
empty\n\
α_1\n\
日本語_2\n\
eq=true|brace=${VAR:-unset}|確認=結果:OK\n";

    let dir = fresh_temp_dir("parity");
    let src_path = dir.join("main.gob");
    let wasm_path = dir.join("out.wasm");
    let inproc_cwasm_path = dir.join("inproc.cwasm");
    let cli_cwasm_path = dir.join("cli.cwasm");
    let native_path = dir.join("out_native");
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
        "native build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build_native.stdout),
        String::from_utf8_lossy(&build_native.stderr)
    );
    let run_native = Command::new(&native_path).output().expect("run native");
    assert!(
        run_native.status.success(),
        "native run failed: {}",
        String::from_utf8_lossy(&run_native.stderr)
    );
    assert_eq!(
        String::from_utf8(run_native.stdout).unwrap(),
        expected,
        "native stdout mismatch"
    );

    // 2. CLI `gob run --target wasi`
    let run_wasi = Command::new(gob_bin())
        .args(["exec", "--target", "wasi", src_path.to_str().unwrap()])
        .output()
        .expect("run wasi");
    assert!(
        run_wasi.status.success(),
        "wasi run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_wasi.stdout),
        String::from_utf8_lossy(&run_wasi.stderr)
    );
    assert_eq!(
        String::from_utf8(run_wasi.stdout).unwrap(),
        expected,
        "wasi stdout mismatch"
    );

    // 3. Build Core Wasm + in-process Wasmtime `.wasm` / `.cwasm` with zero host imports & zero leaks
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

    // 4. Standalone `wasmtime` CLI (`.wasm` and precompiled `.cwasm`)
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

#[test]
fn e2e_negative_nested_match_exhaustiveness_and_let_shadowing() {
    let dir = fresh_temp_dir("neg");
    let cases = [
        (
            "ok_true_only",
            "fn f(r: Result[bool, String]) -> i64 { match r { Ok(true) -> 1, Err(_) -> 0 } }\nfn main() {}\n",
            "E0205_NON_EXHAUSTIVE_MATCH",
        ),
        (
            "ok_true_guarded",
            "fn f(r: Result[bool, String], g: bool) -> i64 { match r { Ok(true) if g -> 1, Ok(false) -> 0, Err(_) -> 2 } }\nfn main() {}\n",
            "E0205_NON_EXHAUSTIVE_MATCH",
        ),
        (
            "ok_none_only",
            "fn f(r: Result[Option[i64], String]) -> i64 { match r { Ok(None) -> 0, Err(_) -> 1 } }\nfn main() {}\n",
            "E0205_NON_EXHAUSTIVE_MATCH",
        ),
        (
            "let_none_shadow",
            "fn f(x: Option[i64]) -> i64 { let None = x; 0 }\nfn main() {}\n",
            "E0204_DUPLICATE_DEFINITION",
        ),
    ];

    for (name, src, expected_code) in cases {
        let path = dir.join(format!("{name}.gob"));
        fs::write(&path, src).expect("write neg case");
        let out = Command::new(gob_bin())
            .args(["check", "--error-format=json", path.to_str().unwrap()])
            .output()
            .expect("run gob check");
        assert!(!out.status.success(), "case `{name}` unexpectedly passed");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let combined = format!("{stdout}\n{stderr}");
        assert!(
            combined.contains(expected_code),
            "case `{name}` expected `{expected_code}`, got:\n{combined}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
