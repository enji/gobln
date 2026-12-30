//! End-to-end tests for `gob exec <file>`, `gob run [dir]`, and `gob clean`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("gobln_run_artifact_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("GOB_BIN") {
            return PathBuf::from(p);
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let release = dir.join("target/release/gob");
        if release.is_file() {
            return release;
        }
        dir.join("target/debug/gob")
    })
}

fn build_wasi(src: &PathBuf, out: &PathBuf) {
    let res = Command::new(gob_binary())
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            out.to_str().unwrap(),
            src.to_str().unwrap(),
        ])
        .output()
        .expect("run gob build --target wasi");
    assert!(
        res.status.success(),
        "gob build --target wasi failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
}

fn serialize_cwasm(wasm_path: &PathBuf, cwasm_path: &PathBuf) {
    let bytes = fs::read(wasm_path).expect("read .wasm");
    let mut cfg = wasmtime::Config::new();
    cfg.wasm_backtrace_details(wasmtime::WasmBacktraceDetails::Enable);
    let engine = wasmtime::Engine::new(&cfg).expect("create wasmtime engine");
    let module = wasmtime::Module::new(&engine, &bytes).expect("compile wasm module");
    let cwasm = module.serialize().expect("serialize .cwasm");
    fs::write(cwasm_path, cwasm).expect("write .cwasm");
}

fn has_gobln_abi_section(wasm_bytes: &[u8], expected: &[u8]) -> bool {
    for payload in wasmparser::Parser::new(0).parse_all(wasm_bytes) {
        if let Ok(wasmparser::Payload::CustomSection(sec)) = payload
            && sec.name() == "gobln_abi"
        {
            return sec.data() == expected;
        }
    }
    false
}

#[test]
fn run_pure_wasm_with_args_forwarding_and_abi_section() {
    assert_eq!(gobln_wasm::runtime::USER_FUNC_BASE, 75);
    assert_eq!(gobln_wasm::runtime::TYPE_START, 75);
    assert_eq!(gobln_wasm::runtime::TYPE_THUNK_1, 76);
    assert_eq!(gobln_wasm::runtime::TYPE_THUNK_4, 79);
    assert_eq!(gobln_wasm::runtime::USER_TYPE_BASE, 80);

    let dir = fresh_temp_dir("pure");
    let src = dir.join("app.gob");
    let wasm = dir.join("app.wasm");
    fs::write(
        &src,
        r#"
use std::sys::Sys;

fn main() with(Console, Sys) {
  let argv = Sys::args();
  let extra = argv.drop(1usize).join(",");
  Console::println("sum={2 + 3} args={extra}");
}
"#,
    )
    .unwrap();
    build_wasi(&src, &wasm);

    let wasm_bytes = fs::read(&wasm).unwrap();
    assert!(
        has_gobln_abi_section(&wasm_bytes, b"wasi-abi-v4"),
        "emitted .wasm must carry gobln_abi=wasi-abi-v4 custom section"
    );

    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(&engine, &wasm_bytes).unwrap();
    assert!(
        !module.imports().any(|i| i.module() == "gobln_host"),
        "pure compute + Sys::args module must emit zero gobln_host imports"
    );

    let out = Command::new(gob_binary())
        .args(["exec", wasm.to_str().unwrap(), "--", "alpha", "beta"])
        .output()
        .expect("run gob exec app.wasm");
    assert!(
        out.status.success(),
        "gob exec app.wasm failed:\nstderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "sum=5 args=alpha,beta\n"
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("deprecated"),
        "gob exec must not print deprecation warning"
    );

    // Passing a file path to `gob run <file>` is rejected and directs users to `gob exec`.
    let compat = Command::new(gob_binary())
        .args(["run", wasm.to_str().unwrap(), "--", "alpha", "beta"])
        .output()
        .expect("run gob run app.wasm");
    assert!(
        !compat.status.success(),
        "expected `gob run <file>` to fail for non-directory path"
    );
    let compat_err = String::from_utf8_lossy(&compat.stderr);
    assert!(
        compat_err.contains("not a project directory") && compat_err.contains("gob exec"),
        "expected error pointing to `gob exec`, got:\n{compat_err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_wasm_and_cwasm_with_fs_and_regex_parity_and_trust_gate() {
    let dir = fresh_temp_dir("host_cwasm");
    let src = dir.join("host_app.gob");
    let wasm = dir.join("host_app.wasm");
    let cwasm = dir.join("host_app.cwasm");
    let fake_wasm = dir.join("fake.wasm");
    let data_file = dir.join("sample.txt");
    fs::write(&data_file, "éあ🦀 42\n").unwrap();

    fs::write(
        &src,
        r#"
use std::io::Fs;
use std::regex::Regex;
use std::sys::Sys;

fn main() with(Console, Fs, Sys) {
  let argv = Sys::args();
  let path = argv[1usize];
  let content = match Fs::read_to_string(path) {
    Ok(s) -> s,
    Err(e) -> {
      Console::println("ERR:{e.message}");
      Sys::exit(2);
    },
  };
  match std::regex::compile("([0-9]+)") {
    Ok(re) -> match std::regex::find(re, content) {
      Some(m) -> {
        Console::println("{m.start}:{m.end}:{m.text}");
        Sys::exit(7);
      },
      None -> Console::println("NONE"),
    },
    Err(e) -> Console::println("RE_ERR:{e.message}"),
  };
}
"#,
    )
    .unwrap();
    build_wasi(&src, &wasm);
    serialize_cwasm(&wasm, &cwasm);
    fs::copy(&cwasm, &fake_wasm).unwrap();

    let arg = data_file.to_str().unwrap();

    // Baseline: exec from .gob source
    let from_gob = Command::new(gob_binary())
        .args(["exec", "--no-cache", src.to_str().unwrap(), "--", arg])
        .output()
        .unwrap();
    assert_eq!(from_gob.status.code(), Some(7));
    let expected_stdout = String::from_utf8_lossy(&from_gob.stdout).into_owned();
    assert_eq!(expected_stdout, "10:12:42\n");

    // Passing a `.gob` file path to `gob run <file>` fails and suggests `gob exec`.
    let compat_gob = Command::new(gob_binary())
        .args(["run", "--no-cache", src.to_str().unwrap(), "--", arg])
        .output()
        .unwrap();
    assert!(
        !compat_gob.status.success(),
        "expected `gob run <file>` to reject single `.gob` file"
    );
    let compat_gob_err = String::from_utf8_lossy(&compat_gob.stderr);
    assert!(
        compat_gob_err.contains("not a project directory") && compat_gob_err.contains("gob exec"),
        "expected error pointing to `gob exec` on `gob run <file>`, got:\n{compat_gob_err}"
    );

    // 1. Direct .wasm execution matches stdout & exit code
    let from_wasm = Command::new(gob_binary())
        .args(["exec", wasm.to_str().unwrap(), "--", arg])
        .output()
        .unwrap();
    assert_eq!(from_wasm.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&from_wasm.stdout), expected_stdout);

    // 2. .cwasm without --allow-precompiled refused before deserialization
    let denied = Command::new(gob_binary())
        .args(["exec", cwasm.to_str().unwrap(), "--", arg])
        .output()
        .unwrap();
    assert!(!denied.status.success());
    let denied_err = String::from_utf8_lossy(&denied.stderr);
    assert!(
        denied_err.contains("--allow-precompiled") && denied_err.contains("trusted"),
        "expected trust-gate diagnostic, got:\n{denied_err}"
    );

    // 3. .cwasm renamed to fake.wasm without --allow-precompiled refused (content detection)
    let fake_denied = Command::new(gob_binary())
        .args(["exec", fake_wasm.to_str().unwrap(), "--", arg])
        .output()
        .unwrap();
    assert!(!fake_denied.status.success());
    let fake_err = String::from_utf8_lossy(&fake_denied.stderr);
    assert!(
        fake_err.contains("--allow-precompiled"),
        "renamed .cwasm must be refused without --allow-precompiled, got:\n{fake_err}"
    );

    // 4. .cwasm with --allow-precompiled succeeds with identical stdout & exit code
    let allowed = Command::new(gob_binary())
        .args([
            "exec",
            "--allow-precompiled",
            cwasm.to_str().unwrap(),
            "--",
            arg,
        ])
        .output()
        .unwrap();
    assert_eq!(
        allowed.status.code(),
        Some(7),
        "stderr={}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&allowed.stdout), expected_stdout);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_conflicting_flags_and_corrupt_wasm_cleanly() {
    let dir = fresh_temp_dir("flags");
    let src = dir.join("ok.gob");
    let wasm = dir.join("ok.wasm");
    let bad_wasm = dir.join("bad.wasm");
    let bad_abi = dir.join("bad_abi.wasm");
    fs::write(&src, "fn main() with(Console) { Console::println(\"hi\"); }\n").unwrap();
    build_wasi(&src, &wasm);
    fs::write(&bad_wasm, b"\x7fELFnot_a_wasmtime_module").unwrap();

    // Conflicting flags
    for (args, expected_needle) in [
        (vec!["exec", "--target", "native", wasm.to_str().unwrap()], "--target"),
        (vec!["exec", "--no-cache", wasm.to_str().unwrap()], "--no-cache"),
        (
            vec!["exec", "--allow-precompiled", src.to_str().unwrap()],
            "--allow-precompiled",
        ),
        (
            vec!["exec", "--allow-precompiled", wasm.to_str().unwrap()],
            "--allow-precompiled",
        ),
    ] {
        let out = Command::new(gob_binary()).args(&args).output().unwrap();
        assert!(!out.status.success(), "expected failure for {args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected_needle) && !stderr.contains("panicked at"),
            "args={args:?}: expected `{expected_needle}` without panic, got:\n{stderr}"
        );
    }

    // Corrupt/arbitrary bytes named bad.wasm
    let bad_out = Command::new(gob_binary())
        .args(["exec", bad_wasm.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!bad_out.status.success());
    let bad_err = String::from_utf8_lossy(&bad_out.stderr);
    assert!(
        bad_err.contains("neither a valid WebAssembly") && !bad_err.contains("panicked at"),
        "expected clean corrupt-binary error, got:\n{bad_err}"
    );

    // Mismatched gobln_abi custom section rejected
    let mut bad_abi_bytes = fs::read(&wasm).unwrap();
    let needle = b"wasi-abi-v4";
    let pos = bad_abi_bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("gobln_abi tag present");
    bad_abi_bytes[pos..pos + needle.len()].copy_from_slice(b"wasi-abi-v0");
    fs::write(&bad_abi, bad_abi_bytes).unwrap();
    let abi_out = Command::new(gob_binary())
        .args(["exec", bad_abi.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!abi_out.status.success());
    let abi_err = String::from_utf8_lossy(&abi_out.stderr);
    assert!(
        abi_err.contains("incompatible `gobln_abi`"),
        "expected gobln_abi mismatch error, got:\n{abi_err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn target_precedence_flat_outputs_and_gob_clean_safety() {
    let dir = fresh_temp_dir("clean_targets");
    let proj = dir.join("demo_app");
    let outside = dir.join("outside_secret");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "safe").unwrap();

    // 1. `gob new` includes `[build]` + `target = "llvm"`.
    let new_out = Command::new(gob_binary())
        .args(["new", proj.to_str().unwrap()])
        .output()
        .expect("run gob new");
    assert!(new_out.status.success(), "stderr={}", String::from_utf8_lossy(&new_out.stderr));
    let toml = fs::read_to_string(proj.join("gob.toml")).unwrap();
    assert!(
        toml.contains("[build]") && toml.contains("target = \"llvm\""),
        "expected [build] target = \"llvm\" in gob.toml, got:\n{toml}"
    );

    // 2. Default `gob build` uses `llvm` -> flat `target/demo_app`; `--target wasi` overrides -> flat `target/demo_app.wasm`.
    let b_def = Command::new(gob_binary())
        .arg("build")
        .current_dir(&proj)
        .output()
        .unwrap();
    assert!(b_def.status.success(), "stderr={}", String::from_utf8_lossy(&b_def.stderr));
    assert!(proj.join("target/demo_app").is_file());
    assert!(!proj.join("target/debug").exists());
    assert!(!proj.join("target/release").exists());
    assert!(!proj.join("target/llvm").exists());

    let b_wasi = Command::new(gob_binary())
        .args(["build", "--target", "wasi"])
        .current_dir(&proj)
        .output()
        .unwrap();
    assert!(b_wasi.status.success(), "stderr={}", String::from_utf8_lossy(&b_wasi.stderr));
    assert!(proj.join("target/demo_app.wasm").is_file());
    assert!(!proj.join("target/wasi").exists());

    // 3. `gob clean --dry-run` leaves `target/` intact; `gob clean` removes it and is idempotent.
    let dry = Command::new(gob_binary())
        .args(["clean", "--dry-run"])
        .current_dir(proj.join("src"))
        .output()
        .unwrap();
    assert!(dry.status.success(), "stderr={}", String::from_utf8_lossy(&dry.stderr));
    assert!(String::from_utf8_lossy(&dry.stdout).contains("would remove"));
    assert!(proj.join("target/demo_app").is_file());

    let clean = Command::new(gob_binary())
        .arg("clean")
        .current_dir(&proj)
        .output()
        .unwrap();
    assert!(clean.status.success(), "stderr={}", String::from_utf8_lossy(&clean.stderr));
    assert!(!proj.join("target").exists());

    let clean2 = Command::new(gob_binary())
        .arg("clean")
        .current_dir(&proj)
        .output()
        .unwrap();
    assert!(clean2.status.success());
    assert!(String::from_utf8_lossy(&clean2.stdout).contains("nothing to clean"));

    // 4. Omitted `[build]` falls back to `llvm` (flat `target/demo_app`).
    fs::write(
        proj.join("gob.toml"),
        "[package]\nname = \"demo_app\"\nversion = \"0.1.0\"\nedition = \"2026\"\n",
    )
    .unwrap();
    let b_fallback = Command::new(gob_binary())
        .arg("build")
        .current_dir(&proj)
        .output()
        .unwrap();
    assert!(b_fallback.status.success(), "stderr={}", String::from_utf8_lossy(&b_fallback.stderr));
    assert!(proj.join("target/demo_app").is_file());

    // 5. Symlink `target/` pointing outside project root is refused without deleting target contents.
    #[cfg(unix)]
    {
        fs::remove_dir_all(proj.join("target")).unwrap();
        std::os::unix::fs::symlink(&outside, proj.join("target")).unwrap();
        let sym_clean = Command::new(gob_binary())
            .arg("clean")
            .current_dir(&proj)
            .output()
            .unwrap();
        assert!(!sym_clean.status.success());
        assert!(String::from_utf8_lossy(&sym_clean.stderr).contains("symlink"));
        assert!(outside.join("keep.txt").is_file());
    }

    let _ = fs::remove_dir_all(&dir);
}
