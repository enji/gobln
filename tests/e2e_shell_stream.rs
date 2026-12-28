//! End-to-end tests for `Shell::{open, poll, stop}` (LLVM Native + WASI `gobln_host` parity)
//! and `gob query` effect-operation discovery.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("gobln_shell_stream_{tag}_{}_{id}", std::process::id()));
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

fn run_gob_exec(src: &PathBuf, target: &str, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(gob_binary());
    cmd.args(["exec", "--no-cache", "--target", target, src.to_str().unwrap()]);
    if !args.is_empty() {
        cmd.arg("--");
        cmd.args(args);
    }
    cmd.output().expect("run gob exec")
}

#[test]
fn shell_open_poll_multichunk_raw_bytes_and_opts_parity() {
    let dir = fresh_temp_dir("multichunk");
    let src = dir.join("stream_basic.gob");
    let script = dir.join("gen.py");
    let sub_dir = dir.join("work_sub");
    fs::create_dir_all(&sub_dir).unwrap();
    fs::write(
        &script,
        r#"import os, sys
stdout_bytes = b"A" * 20000 + b"\xff\xfe\x80" + b"\xc3" + b"B" * 10000
stderr_bytes = b"E" * 20000 + b"\xa9" + b"\x81\x82" + b"F" * 10000
out = sys.stdout.buffer
err = sys.stderr.buffer
for off in range(0, max(len(stdout_bytes), len(stderr_bytes)), 4096):
    if off < len(stdout_bytes):
        out.write(stdout_bytes[off:off+4096])
        out.flush()
    if off < len(stderr_bytes):
        err.write(stderr_bytes[off:off+4096])
        err.flush()
tag = os.environ.get("GOB_STREAM_TAG", "missing")
cwd_tail = os.path.basename(os.getcwd())
stdin_data = sys.stdin.buffer.read()
out.write(f"|{tag}|{cwd_tail}|{len(stdin_data)}".encode("ascii"))
out.flush()
"#,
    )
    .unwrap();

    fs::write(
        &src,
        r#"
use std::io::Console;
use std::shell::{CmdOptions, Shell, ShellEvent, ShellStream};
use std::sys::Sys;

fn drain(
  stream: ShellStream,
  o_len: usize,
  o_sum: u64,
  o_chunks: usize,
  e_len: usize,
  e_sum: u64,
  e_chunks: usize,
) -> (usize, u64, usize, usize, u64, usize, Option[i32]) with(Console, Shell, Diverge) {
  match Shell::poll(stream) {
    ShellEvent::Stdout(bs) -> {
      let s = bs.fold(0u64, |acc, b| acc + widen[u64](b));
      Console::println("O:{len(bs)}");
      drain(stream, o_len + len(bs), o_sum + s, o_chunks + 1usize, e_len, e_sum, e_chunks)
    },
    ShellEvent::Stderr(bs) -> {
      let s = bs.fold(0u64, |acc, b| acc + widen[u64](b));
      Console::println("E:{len(bs)}");
      drain(stream, o_len, o_sum, o_chunks, e_len + len(bs), e_sum + s, e_chunks + 1usize)
    },
    ShellEvent::Eof(code) -> (o_len, o_sum, o_chunks, e_len, e_sum, e_chunks, code),
    ShellEvent::Err(e) -> {
      Console::println("POLL_ERR:{e.message}");
      (o_len, o_sum, o_chunks, e_len, e_sum, e_chunks, Some(98i32))
    },
  }
}

fn main() with(Console, Shell, Sys, Diverge) {
  let argv = Sys::args();
  let script = argv[1usize];
  let work_dir = argv[2usize];
  let opts = CmdOptions(
    cwd: Some(work_dir),
    env: [("GOB_STREAM_TAG", "ok_tag")],
    env_remove: [],
    stdin: Some("hello-stdin"),
  );
  match Shell::open("python3", [script], opts) {
    Ok(s) -> {
      let res = drain(s, 0usize, 0u64, 0usize, 0usize, 0u64, 0usize);
      let (o_len, o_sum, o_chunks, e_len, e_sum, e_chunks, code) = res;
      let c_str = match code {
        Some(c) -> "{c}",
        None -> "NONE",
      };
      Console::println("SUM:{o_len}:{o_sum}:{o_chunks}:{e_len}:{e_sum}:{e_chunks}:{c_str}");
      // Poll after EOF must cleanly return Err (never UB / trap).
      match Shell::poll(s) {
        ShellEvent::Err(_) -> Console::println("AFTER_EOF:ERR"),
        _ -> Console::println("AFTER_EOF:BAD"),
      };
      // Double stop on closed handle must be an idempotent no-op.
      Shell::stop(s);
      Shell::stop(s);
      Console::println("STOP_OK");
    },
    Err(e) -> Console::println("OPEN_ERR:{e.message}"),
  };
}
"#,
    )
    .unwrap();

    let mut expected_stdout = b"A".repeat(20000);
    expected_stdout.extend_from_slice(&[0xff, 0xfe, 0x80, 0xc3]);
    expected_stdout.extend_from_slice(&b"B".repeat(10000));
    expected_stdout.extend_from_slice(b"|ok_tag|work_sub|11");
    let exp_out_len: usize = expected_stdout.len();
    let exp_out_sum: u64 = expected_stdout.iter().map(|&b| b as u64).sum();

    let mut expected_stderr = b"E".repeat(20000);
    expected_stderr.extend_from_slice(&[0xa9, 0x81, 0x82]);
    expected_stderr.extend_from_slice(&b"F".repeat(10000));
    let exp_err_len: usize = expected_stderr.len();
    let exp_err_sum: u64 = expected_stderr.iter().map(|&b| b as u64).sum();

    for target in ["llvm", "wasi"] {
        let out = run_gob_exec(&src, target, &[script.to_str().unwrap(), sub_dir.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "target={target} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        let mut saw_sum = false;
        let mut saw_after_eof = false;
        let mut saw_stop_ok = false;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("SUM:") {
                let parts: Vec<&str> = rest.split(':').collect();
                assert_eq!(parts.len(), 7, "target={target}: bad SUM line `{line}`");
                let o_len: usize = parts[0].parse().unwrap();
                let o_sum: u64 = parts[1].parse().unwrap();
                let o_chunks: usize = parts[2].parse().unwrap();
                let e_len: usize = parts[3].parse().unwrap();
                let e_sum: u64 = parts[4].parse().unwrap();
                let e_chunks: usize = parts[5].parse().unwrap();
                assert_eq!(parts[6], "0", "target={target}: expected exit code 0");
                assert_eq!(o_len, exp_out_len, "target={target}: stdout byte len mismatch");
                assert_eq!(o_sum, exp_out_sum, "target={target}: stdout checksum mismatch");
                assert!(o_chunks >= 2, "target={target}: expected >=2 stdout chunks, got {o_chunks}");
                assert_eq!(e_len, exp_err_len, "target={target}: stderr byte len mismatch");
                assert_eq!(e_sum, exp_err_sum, "target={target}: stderr checksum mismatch");
                assert!(e_chunks >= 2, "target={target}: expected >=2 stderr chunks, got {e_chunks}");
                saw_sum = true;
            } else if line == "AFTER_EOF:ERR" {
                saw_after_eof = true;
            } else if line == "STOP_OK" {
                saw_stop_ok = true;
            } else if line.starts_with("O:") || line.starts_with("E:") {
                // Live incremental chunk log from inside caller's Console effect.
            } else {
                panic!("target={target}: unexpected line `{line}` in:\n{text}");
            }
        }
        assert!(saw_sum, "target={target}: missing SUM line in:\n{text}");
        assert!(saw_after_eof, "target={target}: missing AFTER_EOF:ERR in:\n{text}");
        assert!(saw_stop_ok, "target={target}: missing STOP_OK in:\n{text}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn shell_open_early_stop_spawn_error_and_default_wrapper() {
    let dir = fresh_temp_dir("stop_err");
    let src = dir.join("stop_and_err.gob");
    let spam_py = dir.join("spam.py");
    fs::write(
        &spam_py,
        r#"import sys
chunk = b"X" * 4096
while True:
    try:
        sys.stdout.buffer.write(chunk)
        sys.stdout.buffer.flush()
    except BrokenPipeError:
        break
"#,
    )
    .unwrap();

    fs::write(
        &src,
        r#"
use std::io::Console;
use std::shell::{self, Shell, ShellEvent};
use std::sys::Sys;

fn read_first_and_stop(script: String) -> usize with(Shell) {
  match shell::open("python3", [script]) {
    Ok(s) -> {
      let n = match Shell::poll(s) {
        ShellEvent::Stdout(bs) -> len(bs),
        ShellEvent::Stderr(bs) -> len(bs),
        _ -> 0usize,
      };
      Shell::stop(s);
      Shell::stop(s);
      n
    },
    Err(_) -> 0usize,
  }
}

fn main() with(Console, Shell, Sys) {
  let argv = Sys::args();
  let script = argv[1usize];
  let n = read_first_and_stop(script);
  Console::println("FIRST_GT0:{n > 0usize}");
  match shell::open("definitely-nonexistent-gobln-cmd-9999", []) {
    Ok(s) -> {
      Shell::stop(s);
      Console::println("SPAWN:OK");
    },
    Err(_) -> Console::println("SPAWN:ERR"),
  };
}
"#,
    )
    .unwrap();

    for target in ["llvm", "wasi"] {
        let start = Instant::now();
        let out = run_gob_exec(&src, target, &[spam_py.to_str().unwrap()]);
        let elapsed = start.elapsed();
        assert!(
            out.status.success(),
            "target={target} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "target={target}: early Shell::stop took too long ({elapsed:?}) — possible hang/reap bug"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "FIRST_GT0:true\nSPAWN:ERR\n",
            "target={target}: unexpected stdout"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn shell_open_zero_imports_when_unused() {
    let dir = fresh_temp_dir("zero_imports");
    let src = dir.join("unused.gob");
    let wasm = dir.join("unused.wasm");
    fs::write(
        &src,
        r#"
use std::shell::Shell;
fn main() with(Console) {
  Console::println("ok");
}
"#,
    )
    .unwrap();

    let res = Command::new(gob_binary())
        .args(["build", "--target", "wasi", "-o", wasm.to_str().unwrap(), src.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(res.status.success(), "stderr={}", String::from_utf8_lossy(&res.stderr));
    let bytes = fs::read(&wasm).unwrap();
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(&engine, &bytes).unwrap();
    assert!(
        !module.imports().any(|i| i.module() == "gobln_host"),
        "unused std::shell import must emit zero gobln_host imports"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn gob_query_exposes_effect_operations() {
    let q = Command::new(gob_binary())
        .args([
            "query",
            "Shell::run",
            "Shell::run_with",
            "Shell::open",
            "Shell::poll",
            "Shell::stop",
            "Fs::read_to_string",
        ])
        .output()
        .unwrap();
    assert!(
        q.status.success(),
        "gob query failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&q.stdout),
        String::from_utf8_lossy(&q.stderr)
    );
    let q_out = String::from_utf8_lossy(&q.stdout);
    for needle in [
        "Shell::run",
        "Shell::run_with",
        "Shell::open",
        "Shell::poll",
        "Shell::stop",
        "Fs::read_to_string",
    ] {
        assert!(q_out.contains(needle), "missing `{needle}` in:\n{q_out}");
    }

    let list = Command::new(gob_binary()).args(["query", "--list"]).output().unwrap();
    assert!(list.status.success(), "stderr={}", String::from_utf8_lossy(&list.stderr));
    let list_out = String::from_utf8_lossy(&list.stdout);
    for needle in [
        "stdlib\teffect_op\tstd::shell\tShell::run\t",
        "stdlib\teffect_op\tstd::shell\tShell::run_with\t",
        "stdlib\teffect_op\tstd::shell\tShell::open\t",
        "stdlib\teffect_op\tstd::shell\tShell::poll\t",
        "stdlib\teffect_op\tstd::shell\tShell::stop\t",
        "stdlib\teffect_op\tstd::io\tFs::read_to_string\t",
    ] {
        assert!(list_out.contains(needle), "missing `{needle}` in gob query --list");
    }

    let search = Command::new(gob_binary())
        .args(["query", "--search", "stream"])
        .output()
        .unwrap();
    assert!(search.status.success(), "stderr={}", String::from_utf8_lossy(&search.stderr));
    let search_out = String::from_utf8_lossy(&search.stdout);
    assert!(
        search_out.contains("ShellStream") && search_out.contains("ShellEvent"),
        "expected ShellStream/ShellEvent in `gob query --search stream`, got:\n{search_out}"
    );
}
