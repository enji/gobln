//! Regression tests for `Fs::read` `Vec[u8]` element-width parity (`elem_size = 1`, packed `u8` bytes)
//! across Native LLVM and Core Wasm (WASI):
//! - `vec::append(fs_bytes, [1u8, 2u8])` and `vec::append([1u8, 2u8], fs_bytes)`
//! - `vec::append(fs_bytes, Console::read_all_bytes())`
//! - Empty-file `Fs::read` (`Ok` with `len == 0`)

use std::collections::VecDeque;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "gobln_fs_vec_parity_{tag}_{}_{id}",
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

fn run_with_stdin(program: &Path, args: &[&str], input: &[u8]) -> (Option<i32>, String, String) {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn process");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let payload = input.to_vec();
    let out = std::thread::scope(|s| {
        let h = s.spawn(move || {
            let _ = stdin.write_all(&payload);
            drop(stdin);
        });
        let out = child.wait_with_output().expect("wait_with_output");
        let _ = h.join();
        out
    });
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn e2e_fs_read_vec_append_and_empty_file_parity_wasi_and_native() {
    let dir = TempDirGuard::new("append");
    let data_file = dir.path().join("bytes.bin");
    let empty_file = dir.path().join("empty.bin");
    fs::write(&data_file, [10u8, 20u8, 30u8, 40u8, 255u8]).expect("write bytes.bin");
    fs::write(&empty_file, []).expect("write empty.bin");

    let src = format!(
        r#"
use std::collections::vec;
use std::io::{{Console, Fs}};

fn fmt_bytes(bs: Vec[u8]) -> String {{
  bs.fold("", |acc, b| {{
    if acc.len() == 0usize {{ "{{b}}" }} else {{ "{{acc}},{{b}}" }}
  }})
}}

fn main() with(Console, Fs) {{
  let fs_bytes = match Fs::read("{data_path}") {{
    Ok(bs) -> bs,
    Err(_) -> [],
  }};
  let empty_bytes = match Fs::read("{empty_path}") {{
    Ok(bs) -> bs,
    Err(_) -> [99u8],
  }};
  let lit1: Vec[u8] = [1u8, 2u8];
  let lit2: Vec[u8] = [1u8, 2u8];
  let fs_copy: Vec[u8] = fs_bytes;
  let fs_copy2: Vec[u8] = fs_bytes;
  let stdin_bytes = Console::read_all_bytes();

  let a = vec::append(fs_bytes, lit1);
  let b = vec::append(lit2, fs_copy);
  let c = vec::append(fs_copy2, stdin_bytes);
  let d = vec::append(empty_bytes, [7u8, 8u8]);

  Console::println("empty={{empty_bytes.len()}}");
  Console::println("a={{a.len()}}:[{{fmt_bytes(a)}}]");
  Console::println("b={{b.len()}}:[{{fmt_bytes(b)}}]");
  Console::println("c={{c.len()}}:[{{fmt_bytes(c)}}]");
  Console::println("d={{d.len()}}:[{{fmt_bytes(d)}}]");
}}
"#,
        data_path = data_file.to_str().unwrap(),
        empty_path = empty_file.to_str().unwrap(),
    );

    let src_path = dir.path().join("fs_vec_parity.gob");
    fs::write(&src_path, src).expect("write source");
    let gob = gob_binary();
    let stdin_payload = [0xAAu8, 0xBBu8, 0xCCu8];
    let expected = "\
empty=0
a=7:[10,20,30,40,255,1,2]
b=7:[1,2,10,20,30,40,255]
c=8:[10,20,30,40,255,170,187,204]
d=2:[7,8]
";

    for target in ["native", "wasi"] {
        let (code, stdout, stderr) = run_with_stdin(
            gob,
            &[
                "exec",
                "--no-cache",
                "--target",
                target,
                src_path.to_str().unwrap(),
            ],
            &stdin_payload,
        );
        assert_eq!(
            code,
            Some(0),
            "target {target} failed:\nstdout={stdout}\nstderr={stderr}"
        );
        assert_eq!(stdout, expected, "stdout mismatch on target {target}");
        assert!(
            stderr.is_empty(),
            "unexpected stderr on target {target}: {stderr}"
        );
    }

    // Also verify zero live allocations on Wasmtime directly for the Console+Fs append program.
    let wasm_path = dir.path().join("fs_vec_parity.wasm");
    let build = Command::new(gob)
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            wasm_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob build wasi");
    assert!(
        build.status.success(),
        "wasi build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(&engine, fs::read(&wasm_path).expect("read wasm"))
        .expect("compile wasm");
    let stdin_buf = Arc::new(Mutex::new(VecDeque::from(stdin_payload.to_vec())));
    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stdin_r = Arc::clone(&stdin_buf);
    let stdout_w = Arc::clone(&stdout_buf);

    let mut linker = wasmtime::Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: wasmtime::Caller<'_, ()>, _code: i32| -> Result<(), wasmtime::Error> {
                Ok(())
            },
        )
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_read",
            move |mut caller: wasmtime::Caller<'_, ()>,
                  fd: i32,
                  iovs: i32,
                  iovs_len: i32,
                  nread: i32|
                  -> i32 {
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
            move |mut caller: wasmtime::Caller<'_, ()>,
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
                    }
                    total += len;
                }
                mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&(total as u32).to_le_bytes());
                0
            },
        )
        .expect("fd_write");
    linker
        .func_wrap(
            "gobln_host",
            "fs_read",
            |mut caller: wasmtime::Caller<'_, ()>,
             path_ptr: i32,
             path_len: i32,
             out_slot: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let p = String::from_utf8(
                    mem.data(&caller)[path_ptr as usize..(path_ptr + path_len) as usize].to_vec(),
                )
                .expect("utf8 path");
                let bytes = fs::read(p).expect("read file");
                let alloc = caller
                    .get_export("__gob_alloc")
                    .and_then(|e| e.into_func())
                    .unwrap()
                    .typed::<i32, i32>(&caller)
                    .unwrap();
                let len = bytes.len() as i32;
                let hdr = alloc.call(&mut caller, 24).unwrap();
                let dp = if bytes.is_empty() {
                    0
                } else {
                    alloc.call(&mut caller, len).unwrap()
                };
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let d = mem.data_mut(&mut caller);
                let hp = hdr as usize;
                d[hp..hp + 4].copy_from_slice(&1i32.to_le_bytes());
                d[hp + 4..hp + 8].copy_from_slice(&len.to_le_bytes());
                d[hp + 8..hp + 12].copy_from_slice(&len.to_le_bytes());
                d[hp + 12..hp + 16].copy_from_slice(&1i32.to_le_bytes());
                d[hp + 16..hp + 20].copy_from_slice(&dp.to_le_bytes());
                d[hp + 20..hp + 24].copy_from_slice(&0i32.to_le_bytes());
                if !bytes.is_empty() {
                    let dp_u = dp as usize;
                    d[dp_u..dp_u + bytes.len()].copy_from_slice(&bytes);
                }
                d[out_slot as usize..out_slot as usize + 4].copy_from_slice(&hdr.to_le_bytes());
                0
            },
        )
        .expect("fs_read");

    let mut store = wasmtime::Store::new(&engine, ());
    let inst = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = inst
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let live = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    start.call(&mut store, ()).expect("run _start");
    assert_eq!(
        String::from_utf8(stdout_buf.lock().unwrap().clone()).unwrap(),
        expected
    );
    assert_eq!(
        live.call(&mut store, ()).unwrap(),
        0,
        "Fs::read + vec::append leaked Wasm allocations"
    );
}
