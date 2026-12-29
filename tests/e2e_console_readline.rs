//! End-to-end tests for `Console::read_line() -> String` across:
//! - Native LLVM (`gob build --target native`)
//! - CLI WASI (`gob run --target wasi --no-cache`)
//! - Wasmtime in-memory `.wasm` (`Engine` + `Module::new` + `__gob_live_allocs`)
//! - Wasmtime precompiled `.cwasm` (`Module::serialize` + `Module::deserialize_file`)
//!
//! Covers valid line shapes (ASCII, empty, EOF, no trailing newline, CRLF, embedded `\r`,
//! multi-byte UTF-8), a 10,000-byte line, stdout interleaving, 3-run `.cwasm` reuse with
//! independent `stdin`, a 200-line leak check (`__gob_live_allocs == 0`), strict RFC 3629
//! invalid-UTF-8 traps with post-trap `__gob_live_allocs == 0`, and `Console`/`Io` effects.

use std::collections::VecDeque;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use gobln_syntax::diagnostic::E0201_EFFECT_MISMATCH;
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "gobln_e2e_readline_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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

fn build_fixture(dir: &Path, name: &str, src: &str) -> (PathBuf, PathBuf, PathBuf) {
    let gob = gob_binary();
    let src_path = dir.join(format!("{name}.gob"));
    let native_path = dir.join(format!("{name}_native"));
    let wasm_path = dir.join(format!("{name}.wasm"));
    fs::write(&src_path, src).expect("write source");

    let nat = Command::new(gob)
        .args([
            "build",
            "--target",
            "native",
            "-o",
            native_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob build --target native");
    assert!(
        nat.status.success(),
        "native build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&nat.stdout),
        String::from_utf8_lossy(&nat.stderr)
    );

    let wasi = Command::new(gob)
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            wasm_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob build --target wasi");
    assert!(
        wasi.status.success(),
        "wasi build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&wasi.stdout),
        String::from_utf8_lossy(&wasi.stderr)
    );

    (src_path, native_path, wasm_path)
}

/// Runs a child process with piped `stdin` written on a scoped thread and closed before
/// `wait_with_output()`, preventing pipe deadlocks on large payloads (`10 KB`+).
fn run_cmd_with_stdin(
    program: &Path,
    args: &[&str],
    input: &[u8],
) -> (Option<i32>, Vec<u8>, Vec<u8>) {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", program.display()));
    let mut stdin = child.stdin.take().expect("piped stdin");
    let payload = input.to_vec();
    let writer = std::thread::scope(|s| {
        let handle = s.spawn(move || {
            // Ignore BrokenPipe when child traps early (e.g., invalid UTF-8 on line 1).
            let _ = stdin.write_all(&payload);
            drop(stdin);
        });
        let out = child.wait_with_output().expect("wait_with_output");
        let _ = handle.join();
        out
    });
    (writer.status.code(), writer.stdout, writer.stderr)
}

struct WasmRunResult {
    outcome: Result<(), wasmtime::Error>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    live_allocs: i32,
}

fn compile_cwasm_module(engine: &Engine, wasm_path: &Path, cwasm_path: &Path) -> (Module, Module) {
    let wasm_bytes = fs::read(wasm_path).expect("read wasm");
    let module = Module::new(engine, &wasm_bytes).expect("compile wasm module");
    assert!(
        !module.imports().any(|imp| imp.module() == "gobln_host"),
        "Console::read_line WASI module must not import gobln_host functions"
    );
    assert!(
        module
            .imports()
            .any(|imp| imp.module() == "wasi_snapshot_preview1" && imp.name() == "fd_read"),
        "expected wasi_snapshot_preview1::fd_read import"
    );
    let serialized = module.serialize().expect("serialize .cwasm");
    fs::write(cwasm_path, serialized).expect("write .cwasm");
    let cwasm_module =
        unsafe { Module::deserialize_file(engine, cwasm_path) }.expect("deserialize .cwasm");
    (module, cwasm_module)
}

fn run_wasm_with_stdin(engine: &Engine, module: &Module, input: &[u8]) -> WasmRunResult {
    let stdin_buf = Arc::new(Mutex::new(VecDeque::from(input.to_vec())));
    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));

    let stdin_r = Arc::clone(&stdin_buf);
    let stdout_w = Arc::clone(&stdout_buf);
    let stderr_w = Arc::clone(&stderr_buf);

    let mut linker = Linker::new(engine);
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
                if fd != 0 {
                    return 8; // EBADF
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
                            u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize,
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
                    let ptr = u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
                    let len =
                        u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap()) as usize;
                    if fd == 1 {
                        stdout_w
                            .lock()
                            .unwrap()
                            .extend_from_slice(&data[ptr..ptr + len]);
                    } else if fd == 2 {
                        stderr_w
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

    let mut store = Store::new(engine, ());
    let instance = linker.instantiate(&mut store, module).expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let get_live = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let outcome = start.call(&mut store, ());
    let live_allocs = get_live
        .call(&mut store, ())
        .expect("call __gob_live_allocs");
    let stdout = stdout_buf.lock().unwrap().clone();
    let stderr = stderr_buf.lock().unwrap().clone();
    WasmRunResult {
        outcome,
        stdout,
        stderr,
        live_allocs,
    }
}

#[test]
fn e2e_console_read_line_valid_shapes_long_line_and_interleaving() {
    let dir = TempDirGuard::new("valid");
    let src = r#"
fn main() with(Console) {
  let l1 = Console::read_line();
  let l2 = Console::read_line();
  let l3 = Console::read_line();
  let l4 = Console::read_line();
  Console::println("1:len={l1.len()}:[{l1}]");
  Console::println("2:len={l2.len()}:[{l2}]");
  Console::println("3:len={l3.len()}:[{l3}]");
  Console::println("4:len={l4.len()}:[{l4}]");
}
"#;
    let (src_path, native_path, wasm_path) = build_fixture(dir.path(), "shapes", src);
    let gob = gob_binary();
    let engine = Engine::default();
    let cwasm_path = dir.path().join("shapes.cwasm");
    let (wasm_mod, cwasm_mod) = compile_cwasm_module(&engine, &wasm_path, &cwasm_path);

    let long_line = format!("{}{}", "A".repeat(5000), "B".repeat(5000));
    let cases: Vec<(&str, Vec<u8>, Vec<u8>)> = vec![
        (
            "basic_empty_no_nl_eof",
            b"hello\n\nlast".to_vec(),
            b"1:len=5:[hello]\n2:len=0:[]\n3:len=4:[last]\n4:len=0:[]\n".to_vec(),
        ),
        (
            "crlf_and_blank_crlf",
            b"crlf-line\r\n\r\nend".to_vec(),
            b"1:len=9:[crlf-line]\n2:len=0:[]\n3:len=3:[end]\n4:len=0:[]\n".to_vec(),
        ),
        (
            "embedded_cr",
            b"a\rb\r\n".to_vec(),
            b"1:len=3:[a\rb]\n2:len=0:[]\n3:len=0:[]\n4:len=0:[]\n".to_vec(),
        ),
        (
            "multibyte_utf8",
            "日本語テスト\n🚀\n".as_bytes().to_vec(),
            "1:len=18:[日本語テスト]\n2:len=4:[🚀]\n3:len=0:[]\n4:len=0:[]\n"
                .as_bytes()
                .to_vec(),
        ),
        (
            "immediate_eof",
            Vec::new(),
            b"1:len=0:[]\n2:len=0:[]\n3:len=0:[]\n4:len=0:[]\n".to_vec(),
        ),
        (
            "long_10kb_line",
            format!("{long_line}\ntail\n").into_bytes(),
            format!("1:len=10000:[{long_line}]\n2:len=4:[tail]\n3:len=0:[]\n4:len=0:[]\n")
                .into_bytes(),
        ),
    ];

    for (name, input, expected) in &cases {
        // 1. Native LLVM
        let (code, out, err) = run_cmd_with_stdin(&native_path, &[], input);
        assert_eq!(
            code,
            Some(0),
            "{name} native failed: stderr={}",
            String::from_utf8_lossy(&err)
        );
        assert_eq!(&out, expected, "{name} native stdout mismatch");
        assert!(err.is_empty(), "{name} native unexpected stderr");

        // 2. CLI `gob run --target wasi --no-cache`
        let (code, out, err) = run_cmd_with_stdin(
            gob,
            &[
                "exec",
                "--target",
                "wasi",
                "--no-cache",
                src_path.to_str().unwrap(),
            ],
            input,
        );
        assert_eq!(
            code,
            Some(0),
            "{name} gob wasi failed: stderr={}",
            String::from_utf8_lossy(&err)
        );
        assert_eq!(&out, expected, "{name} gob wasi stdout mismatch");
        assert!(err.is_empty(), "{name} gob wasi unexpected stderr");

        // 3. Wasmtime `.wasm`
        let wres = run_wasm_with_stdin(&engine, &wasm_mod, input);
        assert!(
            wres.outcome.is_ok(),
            "{name} wasm trapped: {:?}",
            wres.outcome
        );
        assert_eq!(&wres.stdout, expected, "{name} wasm stdout mismatch");
        assert!(wres.stderr.is_empty(), "{name} wasm unexpected stderr");
        assert_eq!(wres.live_allocs, 0, "{name} wasm leaked allocs");

        // 4. Wasmtime `.cwasm`
        let cres = run_wasm_with_stdin(&engine, &cwasm_mod, input);
        assert!(
            cres.outcome.is_ok(),
            "{name} cwasm trapped: {:?}",
            cres.outcome
        );
        assert_eq!(&cres.stdout, expected, "{name} cwasm stdout mismatch");
        assert!(cres.stderr.is_empty(), "{name} cwasm unexpected stderr");
        assert_eq!(cres.live_allocs, 0, "{name} cwasm leaked allocs");
    }

    // Sequential prompt interleaving (print without newline + println + 3 read_line calls).
    let interleave_src = r#"
fn main() with(Console) {
  Console::print("a> ");
  let a = Console::read_line();
  Console::println("got:{a}");
  Console::print("b> ");
  let b = Console::read_line();
  Console::print("c> ");
  let c = Console::read_line();
  Console::println("pair:{b}|{c}");
}
"#;
    let (i_src, i_nat, i_wasm) = build_fixture(dir.path(), "interleave", interleave_src);
    let i_cwasm = dir.path().join("interleave.cwasm");
    let (i_wmod, i_cmod) = compile_cwasm_module(&engine, &i_wasm, &i_cwasm);
    let i_in = b"one\ntwo\nthree\n";
    let i_exp = b"a> got:one\nb> c> pair:two|three\n";

    let (c, o, e) = run_cmd_with_stdin(&i_nat, &[], i_in);
    assert_eq!(
        c,
        Some(0),
        "interleave native stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), i_exp);
    let (c, o, e) = run_cmd_with_stdin(
        gob,
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            i_src.to_str().unwrap(),
        ],
        i_in,
    );
    assert_eq!(
        c,
        Some(0),
        "interleave gob wasi stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), i_exp);
    let w = run_wasm_with_stdin(&engine, &i_wmod, i_in);
    assert!(w.outcome.is_ok() && w.stdout.as_slice() == i_exp && w.live_allocs == 0);
    let cw = run_wasm_with_stdin(&engine, &i_cmod, i_in);
    assert!(cw.outcome.is_ok() && cw.stdout.as_slice() == i_exp && cw.live_allocs == 0);
}

#[test]
fn e2e_console_read_line_cwasm_reuse_isolated_stdin() {
    let dir = TempDirGuard::new("cwasm_reuse");
    let src = r#"
fn main() with(Console) {
  let s = Console::read_line();
  Console::println("{s.len()}:[{s}]");
}
"#;
    let (_, _, wasm_path) = build_fixture(dir.path(), "reuse", src);
    let engine = Engine::default();
    let cwasm_path = dir.path().join("reuse.cwasm");
    let (_, cwasm_mod) = compile_cwasm_module(&engine, &wasm_path, &cwasm_path);

    let runs: [(&[u8], &[u8]); 3] = [
        (b"alpha\n", b"5:[alpha]\n"),
        (b"beta\n", b"4:[beta]\n"),
        (b"", b"0:[]\n"),
    ];
    for (i, (input, expected)) in runs.iter().enumerate() {
        let res = run_wasm_with_stdin(&engine, &cwasm_mod, input);
        assert!(
            res.outcome.is_ok(),
            "cwasm reuse run {i} failed: {:?}",
            res.outcome
        );
        assert_eq!(
            res.stdout.as_slice(),
            *expected,
            "cwasm reuse run {i} stdout mismatch"
        );
        assert!(
            res.stderr.is_empty(),
            "cwasm reuse run {i} unexpected stderr"
        );
        assert_eq!(res.live_allocs, 0, "cwasm reuse run {i} leaked allocs");
    }
}

#[test]
fn e2e_console_read_line_200_lines_zero_leaks_and_parity() {
    let dir = TempDirGuard::new("loop200");
    let src = r#"
fn main() with(Console) {
  let (count, total_len, checksum) = (0..200).fold((0i64, 0i64, 0i64), |(c, t, h), _| {
    let s = Console::read_line();
    let l = s.len() as i64;
    (c + 1i64, t + l, (h * 31i64 + l) % 1000000007i64)
  });
  let eof = Console::read_line();
  Console::println("count={count} total_len={total_len} checksum={checksum} eof_len={eof.len()}");
}
"#;
    let (src_path, native_path, wasm_path) = build_fixture(dir.path(), "loop200", src);
    let gob = gob_binary();
    let engine = Engine::default();
    let cwasm_path = dir.path().join("loop200.cwasm");
    let (wasm_mod, cwasm_mod) = compile_cwasm_module(&engine, &wasm_path, &cwasm_path);

    let mut lines = Vec::with_capacity(200);
    let mut total_len = 0i64;
    let mut checksum = 0i64;
    for i in 0..200 {
        let line = if i % 5 == 0 {
            String::new()
        } else if i % 3 == 0 {
            "x".repeat(512)
        } else {
            format!("line-{i}")
        };
        let l = line.len() as i64;
        total_len += l;
        checksum = (checksum * 31 + l) % 1_000_000_007;
        lines.push(line);
    }
    let input = format!("{}\n", lines.join("\n")).into_bytes();
    let expected =
        format!("count=200 total_len={total_len} checksum={checksum} eof_len=0\n").into_bytes();

    let (c, o, e) = run_cmd_with_stdin(&native_path, &[], &input);
    assert_eq!(
        c,
        Some(0),
        "loop200 native stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o, expected);
    assert!(e.is_empty());

    let (c, o, e) = run_cmd_with_stdin(
        gob,
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src_path.to_str().unwrap(),
        ],
        &input,
    );
    assert_eq!(
        c,
        Some(0),
        "loop200 gob wasi stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o, expected);
    assert!(e.is_empty());

    let w = run_wasm_with_stdin(&engine, &wasm_mod, &input);
    assert!(w.outcome.is_ok(), "loop200 wasm trapped: {:?}", w.outcome);
    assert_eq!(w.stdout, expected);
    assert_eq!(w.live_allocs, 0, "loop200 wasm leaked allocs");

    let cw = run_wasm_with_stdin(&engine, &cwasm_mod, &input);
    assert!(
        cw.outcome.is_ok(),
        "loop200 cwasm trapped: {:?}",
        cw.outcome
    );
    assert_eq!(cw.stdout, expected);
    assert_eq!(cw.live_allocs, 0, "loop200 cwasm leaked allocs");
}

#[test]
fn e2e_console_read_line_invalid_utf8_traps_without_leaks() {
    let dir = TempDirGuard::new("invalid_utf8");
    // Test (a): invalid UTF-8 as the very first line (zero caller-owned allocations live).
    let src_single = r#"
fn main() with(Console) {
  let s = Console::read_line();
  Console::println("{s}");
}
"#;
    // Test (b): valid line read and dropped inside a helper BEFORE reading the invalid second line.
    let src_after_valid = r#"
fn read_first_len() -> usize with(Console) {
  let first = Console::read_line();
  first.len()
}

fn main() with(Console) {
  let n = read_first_len();
  Console::println("first_len={n}");
  let bad = Console::read_line();
  Console::println("{bad}");
}
"#;

    let (s1_path, s1_nat, s1_wasm) = build_fixture(dir.path(), "single", src_single);
    let (s2_path, s2_nat, s2_wasm) = build_fixture(dir.path(), "after_valid", src_after_valid);
    let gob = gob_binary();
    let engine = Engine::default();
    let (s1_wmod, s1_cmod) =
        compile_cwasm_module(&engine, &s1_wasm, &dir.path().join("single.cwasm"));
    let (s2_wmod, s2_cmod) =
        compile_cwasm_module(&engine, &s2_wasm, &dir.path().join("after_valid.cwasm"));

    let long_invalid = [vec![b'A'; 10_000], b"\xff\n".to_vec()].concat();
    let first_line_cases: [(&str, &[u8]); 10] = [
        ("mid_line_invalid", b"ab\x80cd\nnext\n"),
        ("overlong_2byte", b"\xc0\xaf\n"),
        ("overlong_3byte", b"\xe0\x80\xaf\n"),
        ("overlong_4byte", b"\xf0\x80\x80\x80\n"),
        ("utf16_surrogate", b"\xed\xa0\x80\n"),
        ("above_max_codepoint", b"\xf4\x90\x80\x80\n"),
        ("truncated_before_nl", b"\xe3\x81\n"),
        ("truncated_at_eof", b"\xe3\x81"),
        ("lone_continuation", b"\x80\n"),
        ("long_10kb_invalid", &long_invalid),
    ];

    for (name, input) in first_line_cases {
        // Native
        let (code, _, err) = run_cmd_with_stdin(&s1_nat, &[], input);
        assert_ne!(code, Some(0), "{name} native unexpectedly succeeded");
        assert!(
            String::from_utf8_lossy(&err).contains("invalid UTF-8"),
            "{name} native missing diagnostic: {}",
            String::from_utf8_lossy(&err)
        );

        // CLI `gob run --target wasi --no-cache`
        let (code, _, err) = run_cmd_with_stdin(
            gob,
            &[
                "exec",
                "--target",
                "wasi",
                "--no-cache",
                s1_path.to_str().unwrap(),
            ],
            input,
        );
        assert_ne!(code, Some(0), "{name} gob wasi unexpectedly succeeded");
        assert!(
            String::from_utf8_lossy(&err).contains("invalid UTF-8"),
            "{name} gob wasi missing diagnostic: {}",
            String::from_utf8_lossy(&err)
        );

        // Wasmtime `.wasm`
        let w = run_wasm_with_stdin(&engine, &s1_wmod, input);
        assert!(w.outcome.is_err(), "{name} wasm unexpectedly succeeded");
        assert!(
            String::from_utf8_lossy(&w.stderr).contains("invalid UTF-8"),
            "{name} wasm missing diagnostic: {}",
            String::from_utf8_lossy(&w.stderr)
        );
        // Wasmtime traps do not unwind `__gob_entry_main`, so its single `Console` EffectDict
        // remains live (1). Assert exact count == 1 to prove `__gob_wasi_read_line` freed both
        // `buf` (including any 2x-grown buffers) and `scratch` before calling `__gobln_trap`.
        assert_eq!(
            w.live_allocs, 1,
            "{name} wasm leaked read_line allocs on invalid UTF-8 trap"
        );

        // Wasmtime `.cwasm`
        let cw = run_wasm_with_stdin(&engine, &s1_cmod, input);
        assert!(cw.outcome.is_err(), "{name} cwasm unexpectedly succeeded");
        assert!(
            String::from_utf8_lossy(&cw.stderr).contains("invalid UTF-8"),
            "{name} cwasm missing diagnostic: {}",
            String::from_utf8_lossy(&cw.stderr)
        );
        assert_eq!(
            cw.live_allocs, 1,
            "{name} cwasm leaked read_line allocs on invalid UTF-8 trap"
        );
    }

    // Whole-line invalid UTF-8 AFTER a valid line dropped cleanly inside `read_first_len`.
    let second_in = b"ok\n\xff\xfe\nafter\n";
    let (code, out, err) = run_cmd_with_stdin(&s2_nat, &[], second_in);
    assert_ne!(code, Some(0), "second_line native unexpectedly succeeded");
    assert_eq!(out, b"first_len=2\n");
    assert!(String::from_utf8_lossy(&err).contains("invalid UTF-8"));

    let (code, out, err) = run_cmd_with_stdin(
        gob,
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            s2_path.to_str().unwrap(),
        ],
        second_in,
    );
    assert_ne!(code, Some(0), "second_line gob wasi unexpectedly succeeded");
    assert_eq!(out, b"first_len=2\n");
    assert!(String::from_utf8_lossy(&err).contains("invalid UTF-8"));

    let w2 = run_wasm_with_stdin(&engine, &s2_wmod, second_in);
    assert!(
        w2.outcome.is_err(),
        "second_line wasm unexpectedly succeeded"
    );
    assert_eq!(w2.stdout, b"first_len=2\n");
    assert!(String::from_utf8_lossy(&w2.stderr).contains("invalid UTF-8"));
    assert_eq!(
        w2.live_allocs, 1,
        "second_line wasm leaked allocs after dropping first line"
    );

    let cw2 = run_wasm_with_stdin(&engine, &s2_cmod, second_in);
    assert!(
        cw2.outcome.is_err(),
        "second_line cwasm unexpectedly succeeded"
    );
    assert_eq!(cw2.stdout, b"first_len=2\n");
    assert!(String::from_utf8_lossy(&cw2.stderr).contains("invalid UTF-8"));
    assert_eq!(
        cw2.live_allocs, 1,
        "second_line cwasm leaked allocs after dropping first line"
    );
}

#[test]
fn e2e_console_read_line_effect_checks() {
    let missing_effect = "fn f() -> String { Console::read_line() }\nfn main() {}";
    let ast = gobln::parse_source("missing_effect.gob", missing_effect).expect("parse");
    let errs = gobln::check_program("missing_effect.gob", missing_effect, &ast)
        .expect_err("Console::read_line without Console/Io effect must fail");
    assert!(
        errs.iter().any(|e| e.error_code == E0201_EFFECT_MISMATCH),
        "expected E0201_EFFECT_MISMATCH, got: {errs:?}"
    );

    let with_io = "fn main() with(Io) { let s = Console::read_line(); println(\"{s}\"); }";
    let ast_ok = gobln::parse_source("with_io.gob", with_io).expect("parse");
    gobln::check_program("with_io.gob", with_io, &ast_ok)
        .expect("Console::read_line under with(Io) must typecheck");

    // Stage 1 & 2: Console::read_line_opt(), flush(), read_bytes(), read_all_bytes(), read_all() require Console / Io.
    for (name, body) in [
        (
            "read_line_opt",
            "fn f() -> Option[String] { Console::read_line_opt() }\nfn main() {}",
        ),
        ("flush", "fn f() { Console::flush(); }\nfn main() {}"),
        (
            "read_bytes",
            "fn f() -> Vec[u8] { Console::read_bytes(4usize) }\nfn main() {}",
        ),
        (
            "read_all_bytes",
            "fn f() -> Vec[u8] { Console::read_all_bytes() }\nfn main() {}",
        ),
        (
            "read_all",
            "fn f() -> String { Console::read_all() }\nfn main() {}",
        ),
    ] {
        let ast = gobln::parse_source(name, body).expect("parse");
        let errs = gobln::check_program(name, body, &ast)
            .expect_err(&format!("{name} without Console/Io must fail"));
        assert!(
            errs.iter().any(|e| e.error_code == E0201_EFFECT_MISMATCH),
            "{name} expected E0201_EFFECT_MISMATCH, got: {errs:?}"
        );
    }
}

#[test]
fn e2e_console_read_line_opt_and_flush_all_runners() {
    let dir = TempDirGuard::new("opt_and_flush");
    let src = r#"
fn fmt_opt(o: Option[String]) -> String {
  match o {
    Some(s) -> "Some({s.len()}:[{s}])",
    None -> "None",
  }
}

fn main() with(Console) {
  Console::print("p> ");
  Console::flush();
  let o1 = Console::read_line_opt();
  let o2 = Console::read_line_opt();
  let o3 = Console::read_line_opt();
  let o4 = Console::read_line_opt();
  Console::println("{fmt_opt(o1)}|{fmt_opt(o2)}|{fmt_opt(o3)}|{fmt_opt(o4)}");
}
"#;
    let (src_path, native_path, wasm_path) = build_fixture(dir.path(), "opt_shapes", src);
    let gob = gob_binary();
    let engine = Engine::default();
    let (wasm_mod, cwasm_mod) =
        compile_cwasm_module(&engine, &wasm_path, &dir.path().join("opt_shapes.cwasm"));

    let cases: [(&str, &[u8], &[u8]); 3] = [
        ("immediate_eof", b"", b"p> None|None|None|None\n"),
        (
            "empty_line_then_eof",
            b"\n",
            b"p> Some(0:[])|None|None|None\n",
        ),
        (
            "crlf_empty_last_eof",
            b"a\r\n\r\nlast",
            b"p> Some(1:[a])|Some(0:[])|Some(4:[last])|None\n",
        ),
    ];
    for (name, input, expected) in cases {
        let (c, o, e) = run_cmd_with_stdin(&native_path, &[], input);
        assert_eq!(
            c,
            Some(0),
            "{name} native stderr={}",
            String::from_utf8_lossy(&e)
        );
        assert_eq!(o.as_slice(), expected, "{name} native stdout mismatch");
        assert!(e.is_empty());

        let (c, o, e) = run_cmd_with_stdin(
            gob,
            &[
                "exec",
                "--target",
                "wasi",
                "--no-cache",
                src_path.to_str().unwrap(),
            ],
            input,
        );
        assert_eq!(
            c,
            Some(0),
            "{name} gob wasi stderr={}",
            String::from_utf8_lossy(&e)
        );
        assert_eq!(o.as_slice(), expected, "{name} gob wasi stdout mismatch");
        assert!(e.is_empty());

        let w = run_wasm_with_stdin(&engine, &wasm_mod, input);
        assert!(w.outcome.is_ok(), "{name} wasm trapped: {:?}", w.outcome);
        assert_eq!(w.stdout.as_slice(), expected, "{name} wasm stdout mismatch");
        assert!(w.stderr.is_empty());
        assert_eq!(w.live_allocs, 0, "{name} wasm leaked allocs");

        let cw = run_wasm_with_stdin(&engine, &cwasm_mod, input);
        assert!(cw.outcome.is_ok(), "{name} cwasm trapped: {:?}", cw.outcome);
        assert_eq!(
            cw.stdout.as_slice(),
            expected,
            "{name} cwasm stdout mismatch"
        );
        assert!(cw.stderr.is_empty());
        assert_eq!(cw.live_allocs, 0, "{name} cwasm leaked allocs");
    }

    // Interleaving: print("prompt: ") -> Console::flush() -> read_line_opt() -> read_line().
    let mix_src = r#"
fn main() with(Console) {
  Console::print("prompt: ");
  Console::flush();
  let first = match Console::read_line_opt() {
    Some(s) -> s,
    None -> "<eof>",
  };
  let second = Console::read_line();
  Console::println("1=[{first}] 2=[{second}]");
}
"#;
    let (m_src, m_nat, m_wasm) = build_fixture(dir.path(), "opt_mix", mix_src);
    let (m_wmod, m_cmod) =
        compile_cwasm_module(&engine, &m_wasm, &dir.path().join("opt_mix.cwasm"));
    let m_in = b"hello\nworld\n";
    let m_exp = b"prompt: 1=[hello] 2=[world]\n";
    let (c, o, e) = run_cmd_with_stdin(&m_nat, &[], m_in);
    assert_eq!(
        c,
        Some(0),
        "opt_mix native stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), m_exp);
    let (c, o, e) = run_cmd_with_stdin(
        gob,
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            m_src.to_str().unwrap(),
        ],
        m_in,
    );
    assert_eq!(
        c,
        Some(0),
        "opt_mix gob wasi stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), m_exp);
    let mw = run_wasm_with_stdin(&engine, &m_wmod, m_in);
    assert!(mw.outcome.is_ok() && mw.stdout.as_slice() == m_exp && mw.live_allocs == 0);
    let mcw = run_wasm_with_stdin(&engine, &m_cmod, m_in);
    assert!(mcw.outcome.is_ok() && mcw.stdout.as_slice() == m_exp && mcw.live_allocs == 0);

    // Invalid UTF-8 via Console::read_line_opt() (mid-line AND after dropping valid line 1).
    let bad_src = r#"
fn read_first_len() -> usize with(Console) {
  match Console::read_line_opt() {
    Some(s) -> s.len(),
    None -> 0usize,
  }
}

fn main() with(Console) {
  let n = read_first_len();
  Console::println("first_len={n}");
  let _ = Console::read_line_opt();
}
"#;
    let (b_src, b_nat, b_wasm) = build_fixture(dir.path(), "opt_bad", bad_src);
    let (b_wmod, b_cmod) =
        compile_cwasm_module(&engine, &b_wasm, &dir.path().join("opt_bad.cwasm"));

    for (name, input, exp_out) in [
        (
            "opt_mid_line_invalid",
            b"ab\x80cd\n".as_slice(),
            b"".as_slice(),
        ),
        (
            "opt_second_line_invalid",
            b"ok\n\xff\xfe\n".as_slice(),
            b"first_len=2\n".as_slice(),
        ),
    ] {
        let (code, out, err) = run_cmd_with_stdin(&b_nat, &[], input);
        assert_ne!(code, Some(0), "{name} native unexpectedly succeeded");
        assert_eq!(out.as_slice(), exp_out);
        assert!(
            String::from_utf8_lossy(&err).contains("invalid UTF-8"),
            "{name} native err={}",
            String::from_utf8_lossy(&err)
        );

        let (code, out, err) = run_cmd_with_stdin(
            gob,
            &[
                "exec",
                "--target",
                "wasi",
                "--no-cache",
                b_src.to_str().unwrap(),
            ],
            input,
        );
        assert_ne!(code, Some(0), "{name} gob wasi unexpectedly succeeded");
        assert_eq!(out.as_slice(), exp_out);
        assert!(
            String::from_utf8_lossy(&err).contains("invalid UTF-8"),
            "{name} gob wasi err={}",
            String::from_utf8_lossy(&err)
        );

        let w = run_wasm_with_stdin(&engine, &b_wmod, input);
        assert!(w.outcome.is_err(), "{name} wasm unexpectedly succeeded");
        assert_eq!(w.stdout.as_slice(), exp_out);
        assert!(String::from_utf8_lossy(&w.stderr).contains("invalid UTF-8"));
        assert_eq!(w.live_allocs, 1, "{name} wasm leaked read_line_opt allocs");

        let cw = run_wasm_with_stdin(&engine, &b_cmod, input);
        assert!(cw.outcome.is_err(), "{name} cwasm unexpectedly succeeded");
        assert_eq!(cw.stdout.as_slice(), exp_out);
        assert!(String::from_utf8_lossy(&cw.stderr).contains("invalid UTF-8"));
        assert_eq!(
            cw.live_allocs, 1,
            "{name} cwasm leaked read_line_opt allocs"
        );
    }
}

#[test]
fn e2e_console_stage2_read_bytes_and_read_all() {
    let dir = TempDirGuard::new("stage2");
    let gob = gob_binary();
    let engine = Engine::default();

    // Helper: format Vec[u8] as comma-separated decimals.
    let mixed_src = r#"
fn fmt_bytes(bs: Vec[u8]) -> String {
  bs.fold("", |acc, b| {
    if acc.len() == 0usize { "{b}" } else { "{acc},{b}" }
  })
}

fn main() with(Console) {
  let hdr = match Console::read_line_opt() {
    Some(s) -> s,
    None -> "<eof>",
  };
  let mid = Console::read_bytes(4usize);
  let line = Console::read_line();
  let rest = Console::read_all_bytes();
  Console::println("hdr=[{hdr}] mid={mid.len()}:[{fmt_bytes(mid)}] line=[{line}] rest={rest.len()}:[{fmt_bytes(rest)}]");
}
"#;
    let (mx_src, mx_nat, mx_wasm) = build_fixture(dir.path(), "mixed", mixed_src);
    let (mx_wmod, mx_cmod) =
        compile_cwasm_module(&engine, &mx_wasm, &dir.path().join("mixed.cwasm"));
    let mx_in = b"hdr\nABCDrest\n\xff\x01";
    let mx_exp = b"hdr=[hdr] mid=4:[65,66,67,68] line=[rest] rest=2:[255,1]\n";
    let (c, o, e) = run_cmd_with_stdin(&mx_nat, &[], mx_in);
    assert_eq!(
        c,
        Some(0),
        "mixed native stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), mx_exp);
    let (c, o, e) = run_cmd_with_stdin(
        gob,
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            mx_src.to_str().unwrap(),
        ],
        mx_in,
    );
    assert_eq!(
        c,
        Some(0),
        "mixed gob wasi stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), mx_exp);
    let w = run_wasm_with_stdin(&engine, &mx_wmod, mx_in);
    assert!(
        w.outcome.is_ok() && w.stdout.as_slice() == mx_exp && w.live_allocs == 0,
        "mixed wasm: {:?} live={}",
        w.outcome,
        w.live_allocs
    );
    let cw = run_wasm_with_stdin(&engine, &mx_cmod, mx_in);
    assert!(
        cw.outcome.is_ok() && cw.stdout.as_slice() == mx_exp && cw.live_allocs == 0,
        "mixed cwasm: {:?} live={}",
        cw.outcome,
        cw.live_allocs
    );

    // read_bytes bounds: max = 0 consumes nothing; large max = 10_000_000 caps at 65536 and returns 3 bytes.
    let bounds_src = r#"
fn fmt_bytes(bs: Vec[u8]) -> String {
  bs.fold("", |acc, b| {
    if acc.len() == 0usize { "{b}" } else { "{acc},{b}" }
  })
}

fn main() with(Console) {
  let z = Console::read_bytes(0usize);
  let big = Console::read_bytes(10000000usize);
  let eof = Console::read_bytes(8usize);
  Console::println("z={z.len()} big={big.len()}:[{fmt_bytes(big)}] eof={eof.len()}");
}
"#;
    let (bd_src, bd_nat, bd_wasm) = build_fixture(dir.path(), "bounds", bounds_src);
    let (bd_wmod, bd_cmod) =
        compile_cwasm_module(&engine, &bd_wasm, &dir.path().join("bounds.cwasm"));
    let bd_in = b"xyz";
    let bd_exp = b"z=0 big=3:[120,121,122] eof=0\n";
    let (c, o, e) = run_cmd_with_stdin(&bd_nat, &[], bd_in);
    assert_eq!(
        c,
        Some(0),
        "bounds native stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), bd_exp);
    let (c, o, e) = run_cmd_with_stdin(
        gob,
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            bd_src.to_str().unwrap(),
        ],
        bd_in,
    );
    assert_eq!(
        c,
        Some(0),
        "bounds gob wasi stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), bd_exp);
    let w = run_wasm_with_stdin(&engine, &bd_wmod, bd_in);
    assert!(w.outcome.is_ok() && w.stdout.as_slice() == bd_exp && w.live_allocs == 0);
    let cw = run_wasm_with_stdin(&engine, &bd_cmod, bd_in);
    assert!(cw.outcome.is_ok() && cw.stdout.as_slice() == bd_exp && cw.live_allocs == 0);

    // read_all: empty, trailing newline preserved, no trailing newline preserved, >8192B multi-chunk UTF-8.
    let rall_src = r#"
fn main() with(Console) {
  let all = Console::read_all();
  Console::print("len={all.len()}:");
  Console::print(all);
  Console::print(":END");
}
"#;
    let (ra_src, ra_nat, ra_wasm) = build_fixture(dir.path(), "read_all", rall_src);
    let (ra_wmod, ra_cmod) =
        compile_cwasm_module(&engine, &ra_wasm, &dir.path().join("read_all.cwasm"));
    let big_utf8 = format!("{}日本語\n{}", "a".repeat(4500), "b".repeat(4500));
    for (name, input) in [
        ("empty", b"".as_slice()),
        ("trailing_nl", b"line1\nline2\n".as_slice()),
        ("no_trailing_nl", b"line1\r\nline2".as_slice()),
        ("multichunk_utf8", big_utf8.as_bytes()),
    ] {
        let mut exp = format!("len={}:", input.len()).into_bytes();
        exp.extend_from_slice(input);
        exp.extend_from_slice(b":END");
        let (c, o, e) = run_cmd_with_stdin(&ra_nat, &[], input);
        assert_eq!(
            c,
            Some(0),
            "read_all {name} native stderr={}",
            String::from_utf8_lossy(&e)
        );
        assert_eq!(o, exp, "read_all {name} native mismatch");
        let (c, o, e) = run_cmd_with_stdin(
            gob,
            &[
                "exec",
                "--target",
                "wasi",
                "--no-cache",
                ra_src.to_str().unwrap(),
            ],
            input,
        );
        assert_eq!(
            c,
            Some(0),
            "read_all {name} gob wasi stderr={}",
            String::from_utf8_lossy(&e)
        );
        assert_eq!(o, exp, "read_all {name} gob wasi mismatch");
        let w = run_wasm_with_stdin(&engine, &ra_wmod, input);
        assert!(
            w.outcome.is_ok() && w.stdout == exp && w.live_allocs == 0,
            "read_all {name} wasm live={}",
            w.live_allocs
        );
        let cw = run_wasm_with_stdin(&engine, &ra_cmod, input);
        assert!(
            cw.outcome.is_ok() && cw.stdout == exp && cw.live_allocs == 0,
            "read_all {name} cwasm live={}",
            cw.live_allocs
        );
    }

    // read_all invalid UTF-8: traps with exact live_allocs == 1 (Console EffectDict only).
    for (name, input) in [
        ("read_all_invalid", b"ok\n\xff\xfe\n".as_slice()),
        (
            "read_all_multichunk_invalid",
            &[vec![b'a'; 5000], b"\x80tail".to_vec()].concat()[..],
        ),
    ] {
        let (c, _, e) = run_cmd_with_stdin(&ra_nat, &[], input);
        assert_ne!(c, Some(0), "{name} native unexpectedly succeeded");
        assert!(
            String::from_utf8_lossy(&e).contains("invalid UTF-8"),
            "{name} native err={}",
            String::from_utf8_lossy(&e)
        );
        let (c, _, e) = run_cmd_with_stdin(
            gob,
            &[
                "exec",
                "--target",
                "wasi",
                "--no-cache",
                ra_src.to_str().unwrap(),
            ],
            input,
        );
        assert_ne!(c, Some(0), "{name} gob wasi unexpectedly succeeded");
        assert!(
            String::from_utf8_lossy(&e).contains("invalid UTF-8"),
            "{name} gob wasi err={}",
            String::from_utf8_lossy(&e)
        );
        let w = run_wasm_with_stdin(&engine, &ra_wmod, input);
        assert!(w.outcome.is_err() && String::from_utf8_lossy(&w.stderr).contains("invalid UTF-8"));
        assert_eq!(w.live_allocs, 1, "{name} wasm leaked read_all allocs");
        let cw = run_wasm_with_stdin(&engine, &ra_cmod, input);
        assert!(
            cw.outcome.is_err() && String::from_utf8_lossy(&cw.stderr).contains("invalid UTF-8")
        );
        assert_eq!(cw.live_allocs, 1, "{name} cwasm leaked read_all allocs");
    }

    // read_all_bytes: raw binary including NUL + invalid UTF-8 bytes returned verbatim.
    let rab_src = r#"
fn fmt_bytes(bs: Vec[u8]) -> String {
  bs.fold("", |acc, b| {
    if acc.len() == 0usize { "{b}" } else { "{acc},{b}" }
  })
}

fn main() with(Console) {
  let bs = Console::read_all_bytes();
  Console::println("{bs.len()}:[{fmt_bytes(bs)}]");
}
"#;
    let (rb_src, rb_nat, rb_wasm) = build_fixture(dir.path(), "rab", rab_src);
    let (rb_wmod, rb_cmod) = compile_cwasm_module(&engine, &rb_wasm, &dir.path().join("rab.cwasm"));
    let rb_in = b"\xff\x00\xfe\x80";
    let rb_exp = b"4:[255,0,254,128]\n";
    let (c, o, e) = run_cmd_with_stdin(&rb_nat, &[], rb_in);
    assert_eq!(
        c,
        Some(0),
        "rab native stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), rb_exp);
    let (c, o, e) = run_cmd_with_stdin(
        gob,
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            rb_src.to_str().unwrap(),
        ],
        rb_in,
    );
    assert_eq!(
        c,
        Some(0),
        "rab gob wasi stderr={}",
        String::from_utf8_lossy(&e)
    );
    assert_eq!(o.as_slice(), rb_exp);
    let w = run_wasm_with_stdin(&engine, &rb_wmod, rb_in);
    assert!(w.outcome.is_ok() && w.stdout.as_slice() == rb_exp && w.live_allocs == 0);
    let cw = run_wasm_with_stdin(&engine, &rb_cmod, rb_in);
    assert!(cw.outcome.is_ok() && cw.stdout.as_slice() == rb_exp && cw.live_allocs == 0);
}
