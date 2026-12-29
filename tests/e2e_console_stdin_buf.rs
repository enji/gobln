//! End-to-end tests for buffered Wasm `Console::read_line` / `read_line_opt`,
//! residual-buffer draining across interleaved `read_line*` / `read_bytes` / `read_all*`,
//! unsigned `read_bytes(max > i64::MAX)`, cross-chunk `\r\n`, and invalid UTF-8 parity
//! across Native LLVM, CLI WASI (`gob run --target wasi`), Wasmtime `.wasm`, and `.cwasm`.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "gobln_e2e_stdin_buf_{tag}_{}_{id}",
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
        .expect("build native");
    assert!(
        nat.status.success(),
        "native build failed:\n{}",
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
        .expect("build wasi");
    assert!(
        wasi.status.success(),
        "wasi build failed:\n{}",
        String::from_utf8_lossy(&wasi.stderr)
    );

    (src_path, native_path, wasm_path)
}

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
        .expect("spawn");
    let mut stdin = child.stdin.take().expect("stdin");
    let payload = input.to_vec();
    let out = std::thread::scope(|s| {
        let h = s.spawn(move || {
            let _ = stdin.write_all(&payload);
            drop(stdin);
        });
        let out = child.wait_with_output().expect("wait");
        let _ = h.join();
        out
    });
    (out.status.code(), out.stdout, out.stderr)
}

struct WasmIo {
    stdin: Vec<u8>,
    pos: usize,
    stdout: Vec<u8>,
    fd_read_calls: usize,
}

fn run_wasm_module(
    engine: &Engine,
    module: &Module,
    input: &[u8],
    max_chunk: usize,
) -> (Result<(), wasmtime::Error>, Vec<u8>, i32, usize) {
    let state = Arc::new(Mutex::new(WasmIo {
        stdin: input.to_vec(),
        pos: 0,
        stdout: Vec::new(),
        fd_read_calls: 0,
    }));
    let r_st = Arc::clone(&state);
    let w_st = Arc::clone(&state);
    let mut linker = Linker::new(engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_c: Caller<'_, ()>, _code: i32| -> Result<(), wasmtime::Error> { Ok(()) },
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
                  nread_ptr: i32|
                  -> i32 {
                if fd != 0 {
                    return 8;
                }
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let mut ranges = Vec::new();
                {
                    let data = mem.data(&caller);
                    for i in 0..(iovs_len as usize) {
                        let base = iovs as usize + i * 8;
                        let ptr =
                            u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
                        let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap())
                            as usize;
                        ranges.push((ptr, len));
                    }
                }
                let mut total = 0usize;
                let mut guard = r_st.lock().unwrap();
                guard.fd_read_calls += 1;
                for (ptr, len) in ranges {
                    if len == 0 {
                        continue;
                    }
                    let avail = guard.stdin.len().saturating_sub(guard.pos);
                    let take = avail.min(len).min(max_chunk);
                    if take == 0 {
                        break;
                    }
                    let slice = guard.stdin[guard.pos..guard.pos + take].to_vec();
                    guard.pos += take;
                    mem.data_mut(&mut caller)[ptr..ptr + take].copy_from_slice(&slice);
                    total += take;
                    if take < len {
                        break;
                    }
                }
                drop(guard);
                mem.data_mut(&mut caller)[nread_ptr as usize..nread_ptr as usize + 4]
                    .copy_from_slice(&(total as u32).to_le_bytes());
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
                let mut guard = w_st.lock().unwrap();
                for i in 0..(iovs_len as usize) {
                    let base = iovs as usize + i * 8;
                    let ptr = u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
                    let len =
                        u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap()) as usize;
                    if fd == 1 {
                        guard.stdout.extend_from_slice(&data[ptr..ptr + len]);
                    }
                    total += len;
                }
                drop(guard);
                mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&(total as u32).to_le_bytes());
                0
            },
        )
        .expect("fd_write");

    let mut store = Store::new(engine, ());
    let inst = linker.instantiate(&mut store, module).expect("instantiate");
    let start = inst
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let live = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let res = start.call(&mut store, ());
    let live_after = live.call(&mut store, ()).unwrap_or(-1);
    let guard = state.lock().unwrap();
    (res, guard.stdout.clone(), live_after, guard.fd_read_calls)
}

#[test]
fn e2e_stdin_buffered_crlf_boundary_and_large_input_parity() {
    let dir = TempDirGuard::new("crlf_large");
    let src = r#"
fn main() with(Console, Diverge) {
  let (count, total_len, last) = (0..100000).foldb((0i64, 0usize, ""), |(c, s, _), _| {
    match Console::read_line_opt() {
      None -> Stop((c, s, "")),
      Some(line) -> Continue((c + 1, s + len(line), line)),
    }
  });
  let eof1 = match Console::read_line_opt() {
    None -> "NONE",
    Some(x) -> x,
  };
  let eof2 = Console::read_line();
  Console::println("{count}|{total_len}|{eof1}|{len(eof2)}");
}
"#;
    let (src_path, native_path, wasm_path) = build_fixture(dir.path(), "lines", src);
    let engine = Engine::default();
    let wasm_mod = Module::new(&engine, fs::read(&wasm_path).unwrap()).unwrap();
    let cwasm_path = dir.path().join("lines.cwasm");
    fs::write(&cwasm_path, wasm_mod.serialize().unwrap()).unwrap();
    let cwasm_mod = unsafe { Module::deserialize_file(&engine, &cwasm_path) }.unwrap();

    // Case 1: `\r` at byte 4095, `\n` at byte 4096, empty line, long line (> 4096 B), tail without newline.
    let mut payload = vec![b'a'; 4095];
    payload.push(b'\r');
    payload.push(b'\n');
    payload.push(b'\n'); // empty line -> Some("")
    payload.extend(vec![b'b'; 5000]);
    payload.push(b'\n');
    payload.extend_from_slice(b"tail-no-nl");

    let (code, nat_out, nat_err) = run_cmd_with_stdin(&native_path, &[], &payload);
    assert_eq!(
        code,
        Some(0),
        "native err: {}",
        String::from_utf8_lossy(&nat_err)
    );
    let expected = String::from_utf8(nat_out).unwrap();
    assert_eq!(expected, "4|9105|NONE|0\n");

    let (wcode, wout, werr) = run_cmd_with_stdin(
        gob_binary(),
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src_path.to_str().unwrap(),
        ],
        &payload,
    );
    assert_eq!(
        wcode,
        Some(0),
        "wasi err: {}",
        String::from_utf8_lossy(&werr)
    );
    assert_eq!(String::from_utf8(wout).unwrap(), expected);

    for (label, module) in [("wasm", &wasm_mod), ("cwasm", &cwasm_mod)] {
        let (res, out, live, fd_reads) = run_wasm_module(&engine, module, &payload, 4096);
        assert!(res.is_ok(), "{label} failed: {res:?}");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            expected,
            "{label} mismatch"
        );
        assert_eq!(live, 0, "{label} leaked allocations");
        assert!(
            fd_reads <= 10,
            "{label} expected buffered reads, got {fd_reads} fd_read calls"
        );
    }

    // Case 2: 2048 short lines (~80 KiB) — confirm buffered Wasm uses far fewer than 1 fd_read/byte.
    let mut many = Vec::new();
    for i in 0..2048usize {
        many.extend_from_slice(format!("line-{i:04}-payload-0123456789abcdef\n").as_bytes());
    }
    let (code2, nat_out2, _) = run_cmd_with_stdin(&native_path, &[], &many);
    assert_eq!(code2, Some(0));
    let expected2 = String::from_utf8(nat_out2).unwrap();
    let (res2, out2, live2, fd_reads2) = run_wasm_module(&engine, &cwasm_mod, &many, 65536);
    assert!(res2.is_ok(), "cwasm many lines failed: {res2:?}");
    assert_eq!(String::from_utf8(out2).unwrap(), expected2);
    assert_eq!(live2, 0, "cwasm leaked on 2048 lines");
    assert!(
        fd_reads2 < 64,
        "expected chunked stdin buffer, got {fd_reads2} fd_read calls"
    );
}

#[test]
fn e2e_stdin_interleaved_reads_and_unsigned_max() {
    let dir = TempDirGuard::new("interleaved");
    let src_mix = r#"
fn main() with(Console) {
  let first = Console::read_line();
  let zero = Console::read_bytes(0usize);
  let five = Console::read_bytes(5usize);
  let rest = Console::read_all();
  Console::println("{first}|{len(zero)}|{len(five)}|{five[0]}|{five[4]}|{rest}");
}
"#;
    let (src1, nat1, wasm1) = build_fixture(dir.path(), "mix1", src_mix);
    let input1 = b"header\nABCDErest-of-stream\n";

    let (c1, no1, ne1) = run_cmd_with_stdin(&nat1, &[], input1);
    assert_eq!(c1, Some(0), "nat1 err: {}", String::from_utf8_lossy(&ne1));
    let exp1 = String::from_utf8(no1).unwrap();
    assert_eq!(exp1, "header|0|5|65|69|rest-of-stream\n\n");

    let (wc1, wo1, we1) = run_cmd_with_stdin(
        gob_binary(),
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src1.to_str().unwrap(),
        ],
        input1,
    );
    assert_eq!(wc1, Some(0), "wasi1 err: {}", String::from_utf8_lossy(&we1));
    assert_eq!(String::from_utf8(wo1).unwrap(), exp1);

    let engine = Engine::default();
    let wm1 = Module::new(&engine, fs::read(&wasm1).unwrap()).unwrap();
    let cp1 = dir.path().join("mix1.cwasm");
    fs::write(&cp1, wm1.serialize().unwrap()).unwrap();
    let cm1 = unsafe { Module::deserialize_file(&engine, &cp1) }.unwrap();
    for (label, m) in [("wasm", &wm1), ("cwasm", &cm1)] {
        let (res, out, live, _) = run_wasm_module(&engine, m, input1, 4096);
        assert!(res.is_ok(), "{label} mix1 failed: {res:?}");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            exp1,
            "{label} mix1 mismatch"
        );
        assert_eq!(live, 0, "{label} mix1 leaked");
    }

    // Interleaved read_line_opt() -> read_all_bytes() with raw non-UTF-8 bytes after line 1.
    let src_raw = r#"
fn main() with(Console) {
  let l = match Console::read_line_opt() {
    Some(s) -> s,
    None -> "NONE",
  };
  let raw = Console::read_all_bytes();
  Console::println("{l}|{len(raw)}|{raw[0]}|{raw[1]}|{raw[2]}");
}
"#;
    let (src2, nat2, wasm2) = build_fixture(dir.path(), "mix2", src_raw);
    let input2 = b"ok\n\xFF\xFE\x00";
    let (c2, no2, ne2) = run_cmd_with_stdin(&nat2, &[], input2);
    assert_eq!(c2, Some(0), "nat2 err: {}", String::from_utf8_lossy(&ne2));
    let exp2 = String::from_utf8(no2).unwrap();
    assert_eq!(exp2, "ok|3|255|254|0\n");

    let (wc2, wo2, we2) = run_cmd_with_stdin(
        gob_binary(),
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src2.to_str().unwrap(),
        ],
        input2,
    );
    assert_eq!(wc2, Some(0), "wasi2 err: {}", String::from_utf8_lossy(&we2));
    assert_eq!(String::from_utf8(wo2).unwrap(), exp2);

    let wm2 = Module::new(&engine, fs::read(&wasm2).unwrap()).unwrap();
    let (res2, out2, live2, _) = run_wasm_module(&engine, &wm2, input2, 4096);
    assert!(res2.is_ok(), "wasm2 failed: {res2:?}");
    assert_eq!(String::from_utf8(out2).unwrap(), exp2);
    assert_eq!(live2, 0, "wasm2 leaked");

    // Unsigned max > i64::MAX (`u64::MAX`) must NOT return empty Vec[u8].
    let src_umax = r#"
fn main() with(Console) {
  let first = Console::read_line();
  let huge = Console::read_bytes(18446744073709551615usize);
  Console::println("{first}|{len(huge)}|{huge[0]}");
}
"#;
    let (src3, nat3, wasm3) = build_fixture(dir.path(), "umax", src_umax);
    let input3 = b"hi\nxyz";
    let (c3, no3, ne3) = run_cmd_with_stdin(&nat3, &[], input3);
    assert_eq!(c3, Some(0), "nat3 err: {}", String::from_utf8_lossy(&ne3));
    let exp3 = String::from_utf8(no3).unwrap();
    assert_eq!(exp3, "hi|3|120\n");

    let (wc3, wo3, we3) = run_cmd_with_stdin(
        gob_binary(),
        &[
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src3.to_str().unwrap(),
        ],
        input3,
    );
    assert_eq!(wc3, Some(0), "wasi3 err: {}", String::from_utf8_lossy(&we3));
    assert_eq!(String::from_utf8(wo3).unwrap(), exp3);

    let wm3 = Module::new(&engine, fs::read(&wasm3).unwrap()).unwrap();
    let (res3, out3, live3, _) = run_wasm_module(&engine, &wm3, input3, 4096);
    assert!(res3.is_ok(), "wasm3 failed: {res3:?}");
    assert_eq!(String::from_utf8(out3).unwrap(), exp3);
    assert_eq!(live3, 0, "wasm3 leaked");

    // Also test read_bytes(u64::MAX) with empty buffer (direct fd_read path, > 65536 bytes available).
    let src_umax_big = r#"
fn main() with(Console) {
  let huge = Console::read_bytes(18446744073709551615usize);
  Console::println("{len(huge)}");
}
"#;
    let (_src4, nat4, wasm4) = build_fixture(dir.path(), "umax_big", src_umax_big);
    let input4 = vec![b'z'; 70_000];
    let (c4, no4, _) = run_cmd_with_stdin(&nat4, &[], &input4);
    assert_eq!(c4, Some(0));
    assert_eq!(String::from_utf8(no4).unwrap(), "65536\n");

    let wm4 = Module::new(&engine, fs::read(&wasm4).unwrap()).unwrap();
    let (res4, out4, live4, _) = run_wasm_module(&engine, &wm4, &input4, 70_000);
    assert!(res4.is_ok(), "wasm4 failed: {res4:?}");
    assert_eq!(String::from_utf8(out4).unwrap(), "65536\n");
    assert_eq!(live4, 0, "wasm4 leaked");
}
