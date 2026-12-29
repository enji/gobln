//! Unit and end-to-end tests for Task 14:
//! - `library/std/string.gob`: `split_once`, `strip_prefix`, `strip_suffix`, pure-`.gob` `join`
//! - `library/std/io.gob`: minimal stdio (`print`, `println`, `eprint`, `eprintln` with `with(Io)`)
//!
//! Covers `--target wasi` and `--target native` parity, separate `stdout`/`stderr` stream capture,
//! unhandled-effect diagnostics without `with(Io)`, UTF-8 edge cases, ADL pipelines, and native
//! zero-leak verification (`gob_get_live_allocs() == 0`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln_syntax::diagnostic::E0201_EFFECT_MISMATCH;

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_task14_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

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

        manifest_dir.join("target/debug/gob")
    })
}

fn run_both_targets_streams(tag: &str, source: &str, expected_stdout: &str, expected_stderr: &str) {
    let gob = gob_binary();
    let dir = fresh_temp_dir(tag);
    let path = dir.join(format!("{tag}.gob"));
    fs::write(&path, source).expect("write source");
    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args([
                "exec",
                "--no-cache",
                "--target",
                target,
                path.to_str().unwrap(),
            ])
            .output()
            .unwrap_or_else(|e| panic!("gob run --target {target} failed to launch: {e}"));
        assert!(
            out.status.success(),
            "gob run --target {target} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected_stdout,
            "stdout mismatch on target {target}"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            expected_stderr,
            "stderr mismatch on target {target}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_string_split_once_strip_and_join_wasi_and_native() {
    let src = r#"
use std::testing::{assert, assert_eq};

fn main() with(Io) {
  // 1. split_once: multiple separators, start/end, absent, empty sep, UTF-8, ADL
  assert_eq("--env=FOO=BAR".split_once("="), Option::Some(("--env", "FOO=BAR")));
  assert_eq("=value".split_once("="), Option::Some(("", "value")));
  assert_eq("key=".split_once("="), Option::Some(("key", "")));
  assert_eq("no_sep".split_once("="), Option::None);
  assert_eq("abc".split_once(""), Option::Some(("", "abc")));
  assert_eq("".split_once(""), Option::Some(("", "")));
  assert_eq("".split_once("="), Option::None);
  assert_eq("キー=値=余".split_once("="), Option::Some(("キー", "値=余")));
  assert_eq("a::b::c".split_once("::"), Option::Some(("a", "b::c")));

  // 2. strip_prefix & strip_suffix: match, non-match, empty, full match, UTF-8, ADL
  assert_eq("--output".strip_prefix("--"), Option::Some("output"));
  assert_eq("-o".strip_prefix("--"), Option::None);
  assert_eq("abc".strip_prefix(""), Option::Some("abc"));
  assert_eq("exact".strip_prefix("exact"), Option::Some(""));
  assert_eq("short".strip_prefix("longer_prefix"), Option::None);
  assert_eq("日本語.gob".strip_prefix("日本"), Option::Some("語.gob"));

  assert_eq("日本語.gob".strip_suffix(".gob"), Option::Some("日本語"));
  assert_eq("main.rs".strip_suffix(".gob"), Option::None);
  assert_eq("abc".strip_suffix(""), Option::Some("abc"));
  assert_eq("exact".strip_suffix("exact"), Option::Some(""));
  assert_eq("short".strip_suffix("longer_suffix"), Option::None);

  // Chained CLI-style parsing via ADL
  let flag = "--target=wasi"
    .strip_prefix("--")
    .and_then(|rest| rest.split_once("="));
  match flag {
    Option::Some((k, v)) -> {
      assert_eq(k, "target");
      assert_eq(v, "wasi");
    },
    Option::None -> assert(false),
  };

  // 3. join (pure .gob, string::join and Vec[String] ADL)
  let empty: Vec[String] = [];
  assert_eq(empty.join(","), "");
  let single: Vec[String] = ["only"];
  assert_eq(single.join(", "), "only");
  let parts: Vec[String] = ["a", "b", "c"];
  assert_eq(string::join(parts, ", "), "a, b, c");
  assert_eq(parts.join(""), "abc");
  assert_eq(parts.join("・"), "a・b・c");

  io::println("string_cli_ok");
}
"#;
    run_both_targets_streams("string_cli", src, "string_cli_ok\n", "");
}

#[test]
fn e2e_std_io_stdout_stderr_separation_wasi_and_native() {
    let src = r#"
use std::io::{print, println, eprint, eprintln};

fn main() with(Io) {
  io::print("out1:");
  print("out2");
  io::println("!");
  println("line2");

  io::eprint("err1:");
  eprint("err2");
  io::eprintln("!");
  eprintln("eline2");
}
"#;
    run_both_targets_streams(
        "io_streams",
        src,
        "out1:out2!\nline2\n",
        "err1:err2!\neline2\n",
    );
}

#[test]
fn e2e_std_io_console_delegation_minimal_effect_and_handler_interception() {
    // 1. Minimal `with(Console)` permission (without `Fs` or `Io`) and composed `with(Io)` alongside `Fs`.
    let src_effects = r#"
use std::io::{print, println, eprint, eprintln};
use std::testing::assert;

fn console_only() with(Console) {
  io::print("c1:");
  print("c2");
  io::println("!");
  println("c3");
  io::eprint("e1:");
  eprint("e2");
  io::eprintln("!");
  eprintln("e3");
}

fn composed_io() with(Io) {
  let _ = Fs::exists("/nonexistent_gobln_14b_probe_path");
  io::println("io-ok");
}

fn main() with(Io) {
  console_only();
  composed_io();
  assert(true);
}
"#;
    run_both_targets_streams(
        "io_console_minimal",
        src_effects,
        "c1:c2!\nc3\nio-ok\n",
        "e1:e2!\ne3\n",
    );

    // 2. Custom `Console` effect handler intercepts `io.print`/`println`/`eprint`/`eprintln`
    //    (and selectively imported `print`/`println`/`eprint`/`eprintln`) without writing to host stdio.
    let src_intercept = r#"
use std::io::{print, println, eprint, eprintln};
use std::testing::assert_eq;

fn emit_via_io() with(Console) {
  io::print("p1");
  print("p2");
  io::println("ln1");
  println("ln2");
  io::eprint("ep1");
  eprint("ep2");
  io::eprintln("eln1");
  eprintln("eln2");
}

fn main() with(Console) {
  let result = handle {
    emit_via_io();
    "done"
  } {
    Console::print(msg) -> {
      assert_eq(msg == "p1" || msg == "p2", true);
      resume(())
    },
    Console::println(msg) -> {
      assert_eq(msg == "ln1" || msg == "ln2", true);
      resume(())
    },
    Console::eprint(msg) -> {
      assert_eq(msg == "ep1" || msg == "ep2", true);
      resume(())
    },
    Console::eprintln(msg) -> {
      assert_eq(msg == "eln1" || msg == "eln2", true);
      resume(())
    },
    Console::read_line() -> resume(""),
    Console::read_line_opt() -> resume(None),
    Console::flush() -> resume(()),
    Console::read_bytes(_) -> resume([]),
    Console::read_all_bytes() -> resume([]),
    Console::read_all() -> resume(""),
  };
  Console::println("intercepted:{result}");
}
"#;
    // Because `emit_via_io()` is intercepted by the custom `Console` handler, ONLY `"intercepted:done\n"`
    // appears on host stdout and stderr remains completely empty!
    run_both_targets_streams(
        "io_console_intercept",
        src_intercept,
        "intercepted:done\n",
        "",
    );
}

#[test]
fn typeck_rejects_std_io_without_with_io_effect() {
    let cases = [
        r#"
fn pure_print() {
  io::print("nope");
}
"#,
        r#"
fn pure_println() {
  io::println("nope");
}
"#,
        r#"
fn pure_eprint() {
  io::eprint("nope");
}
"#,
        r#"
fn pure_eprintln() {
  io::eprintln("nope");
}
"#,
        r#"
use std::io::println;
fn pure_imported() {
  println("nope");
}
"#,
    ];

    for (idx, src) in cases.iter().enumerate() {
        let ast = gobln_syntax::parse_source("io_err.gob", src).expect("parse ok");
        let errs = gobln_typeck::check_program("io_err.gob", src, &ast)
            .expect_err("must reject unhandled Io");
        assert!(
            errs.iter().any(|d| d.error_code == E0201_EFFECT_MISMATCH),
            "case {idx} expected E0201_EFFECT_MISMATCH, got: {errs:?}"
        );
    }
}

#[test]
fn e2e_native_zero_rc_leaks_and_stdlib_conventions() {
    // 1. Verify library/std/string.gob and library/std/io.gob have no `pub` keyword and no `__*` functions.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for rel in ["library/std/string.gob", "library/std/io.gob"] {
        let text = fs::read_to_string(root.join(rel)).expect("read stdlib file");
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            assert!(
                !trimmed.starts_with("pub "),
                "{rel} must not use `pub`: `{trimmed}`"
            );
            assert!(
                !trimmed.contains("fn __"),
                "{rel} must not declare `__*` internal functions: `{trimmed}`"
            );
            if rel == "library/std/io.gob" {
                assert!(
                    !trimmed.starts_with("builtin fn "),
                    "library/std/io.gob must delegate to Console without builtin fn stubs: `{trimmed}`"
                );
            }
        }
    }

    // 2. Native zero-leak check: dynamic strings across split_once, strip_prefix, strip_suffix, join, and Io.
    let src = r#"
use std::testing::{assert, assert_eq};

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn work_pure() {
  let dyn_arg = string::append("--env=", "FOO=BAR");
  match dyn_arg.strip_prefix("--") {
    Option::Some(rest) -> match rest.split_once("=") {
      Option::Some((k, v)) -> {
        assert_eq(k, "env");
        assert_eq(v, "FOO=BAR");
      },
      Option::None -> assert(false),
    },
    Option::None -> assert(false),
  };

  let empty_split_in = string::append("hello", "_world");
  match empty_split_in.split_once("") {
    Option::Some((a, b)) -> {
      assert_eq(a, "");
      assert_eq(b, "hello_world");
    },
    Option::None -> assert(false),
  };

  let miss = string::append("no_match", "_here");
  match miss.split_once("=") {
    Option::None -> (),
    Option::Some(_) -> assert(false),
  };

  let fname = string::append("日本語", ".gob");
  match fname.strip_suffix(".gob") {
    Option::Some(stem) -> assert_eq(stem, "日本語"),
    Option::None -> assert(false),
  };

  let parts: Vec[String] = [
    string::append("one", "1"),
    string::append("two", "2"),
    string::append("three", "3")
  ];
  let sep = string::append("-", "-");
  let joined = parts.join(sep);
  assert_eq(joined, "one1--two2--three3");
}

fn main() with(Ffi) {
  work_pure();
  assert_eq(gob_get_live_allocs(), 0);
}
"#;
    let gob = gob_binary();
    let dir = fresh_temp_dir("leaks");
    let path = dir.join("leaks.gob");
    fs::write(&path, src).expect("write");
    let out = Command::new(gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("run native leaks");
    assert!(
        out.status.success(),
        "native leak test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Also verify io.print / println / eprint / eprintln drop dynamic String arguments with 0 delta leaks.
    let io_leak_src = r#"
use std::testing::assert_eq;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn emit_dynamic() with(Console) {
  io::print(string::append("a", "b"));
  io::println(string::append("c", "d"));
  io::eprint(string::append("e", "f"));
  io::eprintln(string::append("g", "h"));
}

fn emit_intercepted() {
  let _ = handle {
    io::print(string::append("x", "1"));
    io::println(string::append("x", "2"));
    io::eprint(string::append("y", "1"));
    io::eprintln(string::append("y", "2"));
  } {
    Console::print(_) -> resume(()),
    Console::println(_) -> resume(()),
    Console::eprint(_) -> resume(()),
    Console::eprintln(_) -> resume(()),
    Console::read_line() -> resume(""),
    Console::read_line_opt() -> resume(None),
    Console::flush() -> resume(()),
    Console::read_bytes(_) -> resume([]),
    Console::read_all_bytes() -> resume([]),
    Console::read_all() -> resume(""),
  };
}

fn main() with(Console, Ffi) {
  let before = gob_get_live_allocs();
  emit_dynamic();
  emit_intercepted();
  let after = gob_get_live_allocs();
  assert_eq(after - before, 0);
}
"#;
    let io_path = dir.join("io_leaks.gob");
    fs::write(&io_path, io_leak_src).expect("write");
    let io_out = Command::new(gob)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            io_path.to_str().unwrap(),
        ])
        .output()
        .expect("run io leaks");
    assert!(
        io_out.status.success(),
        "native io leak test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&io_out.stdout),
        String::from_utf8_lossy(&io_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&io_out.stdout), "abcd\n");
    assert_eq!(String::from_utf8_lossy(&io_out.stderr), "efgh\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_wasi_println_only_has_zero_gobln_host_imports() {
    use std::sync::{Arc, Mutex};
    use wasmtime::{Caller, Engine, Linker, Module, Store};

    let src = r#"
fn main() with(Console) {
  println("hello standalone wasi");
}
"#;
    let gob = gob_binary();
    let dir = fresh_temp_dir("standalone_wasi_println");
    let gob_path = dir.join("hello.gob");
    let wasm_path = dir.join("hello.wasm");
    fs::write(&gob_path, src).expect("write source");

    let build_out = Command::new(gob)
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            wasm_path.to_str().unwrap(),
            gob_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob build --target wasi");
    assert!(
        build_out.status.success(),
        "gob build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&build_out.stdout),
        String::from_utf8_lossy(&build_out.stderr)
    );

    let wasm_bytes = fs::read(&wasm_path).expect("read wasm");
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("load wasm module");

    let host_imports: Vec<_> = module
        .imports()
        .filter(|imp| imp.module() == "gobln_host")
        .map(|imp| format!("{}::{}", imp.module(), imp.name()))
        .collect();
    assert!(
        host_imports.is_empty(),
        "println-only WASI module must not import gobln_host functions, found: {host_imports:?}"
    );

    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let captured_w = Arc::clone(&captured);
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, ()>, _code: i32| -> Result<(), wasmtime::Error> { Ok(()) },
        )
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            move |mut caller: Caller<'_, ()>,
                  fd: i32,
                  iovs: i32,
                  iovs_len: i32,
                  nwritten: i32|
                  -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let data = mem.data(&caller);
                let mut total = 0usize;
                for i in 0..(iovs_len as usize) {
                    let base = iovs as usize + i * 8;
                    let ptr = u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
                    let len =
                        u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap()) as usize;
                    if fd == 1 {
                        captured_w
                            .lock()
                            .unwrap()
                            .extend_from_slice(&data[ptr..ptr + len]);
                    }
                    total += len;
                }
                mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&(total as u32).to_le_bytes());
                0
            },
        )
        .expect("fd_write");

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate with WASI only");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    start.call(&mut store, ()).expect("run _start");

    let stdout = String::from_utf8(captured.lock().unwrap().clone()).expect("utf8 stdout");
    assert_eq!(stdout, "hello standalone wasi\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_wasi_console_read_line_uses_fd_read_with_zero_gobln_host_imports() {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use wasmtime::{Caller, Engine, Linker, Module, Store};

    let src = r#"
fn main() with(Console) {
  let l1 = Console::read_line();
  let l2 = Console::read_line();
  let l3 = Console::read_line();
  let l4 = Console::read_line();
  let l5 = Console::read_line();
  let l6 = Console::read_line();
  let l7 = Console::read_line();
  println("[{l1}]");
  println("[{l2}]");
  println("[{l3}]");
  println("[{l4}]");
  println("[{l5}]");
  println("[{l6}]");
  println("[{l7}]");
}
"#;
    let gob = gob_binary();
    let dir = fresh_temp_dir("standalone_wasi_read_line");
    let gob_path = dir.join("read_line.gob");
    let wasm_path = dir.join("read_line.wasm");
    fs::write(&gob_path, src).expect("write source");

    let build_out = Command::new(gob)
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            wasm_path.to_str().unwrap(),
            gob_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob build --target wasi");
    assert!(
        build_out.status.success(),
        "gob build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&build_out.stdout),
        String::from_utf8_lossy(&build_out.stderr)
    );

    let wasm_bytes = fs::read(&wasm_path).expect("read wasm");
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("load wasm module");

    let host_imports: Vec<_> = module
        .imports()
        .filter(|imp| imp.module() == "gobln_host")
        .map(|imp| format!("{}::{}", imp.module(), imp.name()))
        .collect();
    assert!(
        host_imports.is_empty(),
        "Console::read_line WASI module must not import gobln_host functions, found: {host_imports:?}"
    );
    assert!(
        module
            .imports()
            .any(|imp| imp.module() == "wasi_snapshot_preview1" && imp.name() == "fd_read"),
        "expected wasi_snapshot_preview1::fd_read import"
    );

    let run_with_stdin = |input: &[u8],
                          errno_override: i32|
     -> Result<(String, i32), wasmtime::Error> {
        let stdin_buf = Arc::new(Mutex::new(VecDeque::from(input.to_vec())));
        let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stdin_r = Arc::clone(&stdin_buf);
        let stdout_w = Arc::clone(&stdout_buf);

        let mut linker = Linker::new(&engine);
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "proc_exit",
                |_caller: Caller<'_, ()>, _code: i32| -> Result<(), wasmtime::Error> { Ok(()) },
            )
            .expect("proc_exit");
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_read",
                move |mut caller: Caller<'_, ()>,
                      fd: i32,
                      iovs: i32,
                      iovs_len: i32,
                      nread: i32|
                      -> i32 {
                    if errno_override != 0 {
                        return errno_override;
                    }
                    if fd != 0 {
                        return 8;
                    }
                    let mem = caller
                        .get_export("memory")
                        .and_then(|e| e.into_memory())
                        .unwrap();
                    let mut total = 0u32;
                    for i in 0..(iovs_len as usize) {
                        let base = iovs as usize + i * 8;
                        let (ptr, len) = {
                            let data = mem.data(&caller);
                            (
                                u32::from_le_bytes(data[base..base + 4].try_into().unwrap())
                                    as usize,
                                u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap())
                                    as usize,
                            )
                        };
                        let mut q = stdin_r.lock().unwrap();
                        let mut n = 0usize;
                        while n < len {
                            match q.pop_front() {
                                Some(b) => {
                                    mem.data_mut(&mut caller)[ptr + n] = b;
                                    n += 1;
                                }
                                None => break,
                            }
                        }
                        total += n as u32;
                    }
                    mem.data_mut(&mut caller)[nread as usize..nread as usize + 4]
                        .copy_from_slice(&total.to_le_bytes());
                    0
                },
            )
            .expect("fd_read");
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_write",
                move |mut caller: Caller<'_, ()>,
                      fd: i32,
                      iovs: i32,
                      iovs_len: i32,
                      nwritten: i32|
                      -> i32 {
                    let mem = caller
                        .get_export("memory")
                        .and_then(|e| e.into_memory())
                        .unwrap();
                    let data = mem.data(&caller);
                    let mut total = 0usize;
                    for i in 0..(iovs_len as usize) {
                        let base = iovs as usize + i * 8;
                        let ptr =
                            u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
                        let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap())
                            as usize;
                        if fd == 1 {
                            stdout_w
                                .lock()
                                .unwrap()
                                .extend_from_slice(&data[ptr..ptr + len]);
                        }
                        total += len;
                    }
                    mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                        .copy_from_slice(&(total as u32).to_le_bytes());
                    0
                },
            )
            .expect("fd_write");

        let mut store = Store::new(&engine, ());
        let instance = linker.instantiate(&mut store, &module)?;
        let start = instance.get_typed_func::<(), ()>(&mut store, "_start")?;
        let get_live = instance.get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")?;
        start.call(&mut store, ())?;
        let live = get_live.call(&mut store, ())?;
        let out = String::from_utf8(stdout_buf.lock().unwrap().clone()).expect("utf8 stdout");
        Ok((out, live))
    };

    let long_line = "x".repeat(150);
    let input = format!("first\nsecond\r\n\n\r\n{long_line}\ntrailing-no-nl");
    let (stdout, live_allocs) = run_with_stdin(input.as_bytes(), 0).expect("run with valid stdin");
    let expected = format!("[first]\n[second]\n[]\n[]\n[{long_line}]\n[trailing-no-nl]\n[]\n");
    assert_eq!(stdout, expected);
    assert_eq!(
        live_allocs, 0,
        "Console::read_line must not leak Wasm heap allocations"
    );

    // Nonzero fd_read errno must trap cleanly
    let err_res = run_with_stdin(b"ignored\n", 29);
    assert!(err_res.is_err(), "nonzero fd_read errno must trap");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_wasi_io_println_only_and_unused_effects_have_zero_gobln_host_imports() {
    use gobln::{check_program, emit_wasm, format_diagnostics_json, lower_program, parse_source};
    use std::sync::{Arc, Mutex};
    use wasmtime::{Caller, Engine, Linker, Module, Store};

    let cases = [
        (
            "io_println",
            "fn main() with(Io) {\n  println(\"Hello, World!\");\n}\n",
            true,
        ),
        (
            "unused_fs",
            "fn main() with(Fs) {\n  let _ = 1;\n}\n",
            false,
        ),
        (
            "unused_clock",
            "use std::io::Clock;\nfn main() with(Clock) {\n  let _ = 1;\n}\n",
            false,
        ),
        (
            "unused_shell",
            "fn main() with(Shell) {\n  let _ = 1;\n}\n",
            false,
        ),
        (
            "unused_async",
            "fn main() with(Async) {\n  let _ = 1;\n}\n",
            false,
        ),
    ];

    let engine = Engine::default();
    for (tag, src, check_stdout) in cases {
        let ast = parse_source(&format!("{tag}.gob"), src)
            .unwrap_or_else(|d| panic!("parse failed ({tag}):\n{}", format_diagnostics_json(&d)));
        let typed = check_program(&format!("{tag}.gob"), src, &ast)
            .unwrap_or_else(|d| panic!("typeck failed ({tag}):\n{}", format_diagnostics_json(&d)));
        let ir = lower_program(&typed);
        let wasm_bytes = emit_wasm(&ir);
        wasmparser::Validator::new()
            .validate_all(&wasm_bytes)
            .expect("emitted wasm must validate");

        let module = Module::new(&engine, &wasm_bytes).expect("load wasm module");
        let host_imports: Vec<_> = module
            .imports()
            .filter(|imp| imp.module() == "gobln_host")
            .map(|imp| format!("{}::{}", imp.module(), imp.name()))
            .collect();
        assert!(
            host_imports.is_empty(),
            "{tag} must emit zero gobln_host imports, found: {host_imports:?}"
        );

        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let captured_w = Arc::clone(&captured);
        let mut linker = Linker::new(&engine);
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "proc_exit",
                |_caller: Caller<'_, ()>, _code: i32| -> Result<(), wasmtime::Error> { Ok(()) },
            )
            .expect("proc_exit");
        if check_stdout {
            linker
                .func_wrap(
                    "wasi_snapshot_preview1",
                    "fd_write",
                    move |mut caller: Caller<'_, ()>,
                          fd: i32,
                          iovs: i32,
                          iovs_len: i32,
                          nwritten: i32|
                          -> i32 {
                        let mem = caller
                            .get_export("memory")
                            .and_then(|e| e.into_memory())
                            .unwrap();
                        let data = mem.data(&caller);
                        let mut total = 0usize;
                        for i in 0..iovs_len as usize {
                            let base = iovs as usize + i * 8;
                            let ptr = u32::from_le_bytes(data[base..base + 4].try_into().unwrap())
                                as usize;
                            let len =
                                u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap())
                                    as usize;
                            if fd == 1 {
                                captured_w
                                    .lock()
                                    .unwrap()
                                    .extend_from_slice(&data[ptr..ptr + len]);
                            }
                            total += len;
                        }
                        mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                            .copy_from_slice(&(total as u32).to_le_bytes());
                        0
                    },
                )
                .expect("fd_write");
        }
        let mut store = Store::new(&engine, ());
        let instance = linker
            .instantiate(&mut store, &module)
            .unwrap_or_else(|e| panic!("{tag} must instantiate with no gobln_host module: {e:?}"));
        let start = instance
            .get_typed_func::<(), ()>(&mut store, "_start")
            .expect("_start");
        start.call(&mut store, ()).expect("call _start");
        if check_stdout {
            let stdout = String::from_utf8(captured.lock().unwrap().clone()).expect("utf8 stdout");
            assert_eq!(stdout, "Hello, World!\n");
        }
    }
}

#[test]
fn e2e_wasi_fs_read_to_string_imports_only_used_host_op() {
    use wasmtime::{Engine, Module};

    let gob = gob_binary();
    let dir = fresh_temp_dir("fs_read_only_host_op");
    let data_path = dir.join("sample.txt");
    let gob_path = dir.join("read_file.gob");
    let wasm_path = dir.join("read_file.wasm");
    fs::write(&data_path, "from-fs-ok").expect("write sample");
    let src = format!(
        "use std::io::{{Console, Fs}};\nfn main() with(Console, Fs) {{\n  match Fs::read_to_string(\"{}\") {{\n    Ok(s) -> println(s),\n    Err(e) -> println(\"err:{{e.message}}\"),\n  }}\n}}\n",
        data_path.display()
    );
    fs::write(&gob_path, src).expect("write gob");

    let build_out = Command::new(gob)
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            wasm_path.to_str().unwrap(),
            gob_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob build");
    assert!(
        build_out.status.success(),
        "gob build failed:\n{}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    let wasm_bytes = fs::read(&wasm_path).expect("read wasm");
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("load module");
    let host_imports: Vec<_> = module
        .imports()
        .filter(|imp| imp.module() == "gobln_host")
        .map(|imp| imp.name().to_string())
        .collect();
    assert_eq!(
        host_imports,
        vec!["fs_read_to_string".to_string()],
        "only the reachable fs_read_to_string host import must be emitted"
    );

    let run_out = Command::new(gob)
        .args(["exec", "--target", "wasi", gob_path.to_str().unwrap()])
        .output()
        .expect("gob run");
    assert!(
        run_out.status.success(),
        "gob run failed:\n{}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout), "from-fs-ok\n");
    let _ = fs::remove_dir_all(&dir);
}
