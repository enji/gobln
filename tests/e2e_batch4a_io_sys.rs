//! End-to-end parity & zero-leak tests for Batch 4a:
//! structured `IoError` (`kind` + `io::to_error`), `FileType`/`Metadata`,
//! `Fs::{metadata, append, append_string}`, `io::{is_file, is_dir}`,
//! `DirEntry.file_type` (non-symlink-following), and `Sys::temp_dir`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("gobln_e2e_b4a_{tag}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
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
            .expect("failed to build gob");
        assert!(cli_status.success(), "cargo build -p gobln-cli failed");
        manifest_dir.join("target/debug/gob")
    })
}

fn assert_wasm_cwasm_zero_leaks(gob: &PathBuf, src_path: &PathBuf, expected: &str) {
    let dir = src_path.parent().unwrap();
    let wasm_path = dir.join("prog.wasm");
    let cwasm_path = dir.join("prog.cwasm");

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

    let engine = wasmtime::Engine::default();
    let wasm_mod = wasmtime::Module::new(&engine, fs::read(&wasm_path).unwrap()).unwrap();
    fs::write(&cwasm_path, wasm_mod.serialize().unwrap()).unwrap();
    let cwasm_mod = unsafe { wasmtime::Module::deserialize_file(&engine, &cwasm_path) }.unwrap();

    for (label, module) in [("wasm", &wasm_mod), ("cwasm", &cwasm_mod)] {
        let stdout_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let stdout_w = std::sync::Arc::clone(&stdout_buf);
        let mut linker = wasmtime::Linker::new(&engine);
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "proc_exit",
                |_c: wasmtime::Caller<'_, ()>, _code: i32| -> Result<(), wasmtime::Error> {
                    Ok(())
                },
            )
            .expect("proc_exit");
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
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "environ_sizes_get",
                |mut caller: wasmtime::Caller<'_, ()>, count_ptr: i32, size_ptr: i32| -> i32 {
                    let mem = caller
                        .get_export("memory")
                        .and_then(|e| e.into_memory())
                        .unwrap();
                    let data = mem.data_mut(&mut caller);
                    data[count_ptr as usize..count_ptr as usize + 4]
                        .copy_from_slice(&0u32.to_le_bytes());
                    data[size_ptr as usize..size_ptr as usize + 4]
                        .copy_from_slice(&0u32.to_le_bytes());
                    0
                },
            )
            .expect("environ_sizes_get");
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "environ_get",
                |_c: wasmtime::Caller<'_, ()>, _env: i32, _buf: i32| -> i32 { 0 },
            )
            .expect("environ_get");

        let mut store = wasmtime::Store::new(&engine, ());
        let inst = linker.instantiate(&mut store, module).expect("instantiate");
        let start = inst
            .get_typed_func::<(), ()>(&mut store, "_start")
            .expect("_start");
        let live = inst
            .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
            .expect("__gob_live_allocs");
        start.call(&mut store, ()).expect("run _start");
        let got = String::from_utf8(stdout_buf.lock().unwrap().clone()).unwrap();
        assert_eq!(got, expected, "{label} mismatch");
        assert_eq!(
            live.call(&mut store, ()).unwrap(),
            0,
            "{label} leaked allocations"
        );
    }
}

#[test]
fn e2e_batch4a_io_error_metadata_append_and_dir_entry_file_type() {
    let dir = TempDirGuard::new("fs");
    let root = dir.0.join("root");
    let sub = root.join("sub");
    let target_file = root.join("hello.txt");
    let link_file = root.join("link_to_hello");
    let bin_file = root.join("append.bin");
    let str_file = root.join("append.txt");
    let missing = root.join("does_not_exist.txt");

    fs::create_dir_all(&sub).expect("create sub");
    fs::write(&target_file, b"hello").expect("write target");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target_file, &link_file).expect("create symlink");
    #[cfg(not(unix))]
    fs::write(&link_file, b"hello").expect("write fallback");

    let expect_link_ft = if cfg!(unix) {
        "FileType::Symlink"
    } else {
        "FileType::File"
    };

    let src = format!(
        r#"
use std::io;
use std::io::{{file_name, file_type}};
use std::path;

fn main() with(Io) {{
  // 1. IoError.kind + io::to_error
  let nf_ok = match Fs::read_to_string("{missing}") {{
    Ok(_) -> false,
    Err(e) -> {{
      let std_err = io::to_error(e);
      let via_dot = e.to_error();
      e.kind == ErrorKind::NotFound
        && std_err.kind == ErrorKind::NotFound
        && std_err.cause == None
        && via_dot == std_err
    }},
  }};
  assert(nf_ok);

  let ae_ok = match Fs::create_dir("{sub}") {{
    Ok(_) -> false,
    Err(e) -> e.kind == ErrorKind::AlreadyExists && len(e.message) > 0,
  }};
  assert(ae_ok);

  // 2. Fs::metadata (follows symlinks) + modified_ms
  let mf = match Fs::metadata("{target_file}") {{
    Ok(m) -> {{
      let mt_ok = match m.modified_ms {{ Some(ms) -> ms > 0i64, None -> false }};
      m.file_type == FileType::File && m.len == 5u64 && mt_ok
    }},
    Err(_) -> false,
  }};
  assert(mf);

  let md = match Fs::metadata(path::new("{sub}")) {{
    Ok(m) -> m.file_type == FileType::Dir,
    Err(_) -> false,
  }};
  assert(md);

  let ml = match Fs::metadata("{link_file}") {{
    Ok(m) -> m.file_type == FileType::File && m.len == 5u64,
    Err(_) -> false,
  }};
  assert(ml);

  let mm = match Fs::metadata("{missing}") {{
    Ok(_) -> false,
    Err(e) -> e.kind == ErrorKind::NotFound,
  }};
  assert(mm);

  // 3. io::is_file / io::is_dir (NotFound -> Ok(false))
  assert_eq(io::is_file("{target_file}"), Ok(true));
  assert_eq(io::is_dir("{target_file}"), Ok(false));
  assert_eq(io::is_file("{sub}"), Ok(false));
  assert_eq(io::is_dir("{sub}"), Ok(true));
  assert_eq(io::is_file("{link_file}"), Ok(true));
  assert_eq(io::is_file("{missing}"), Ok(false));
  assert_eq(io::is_dir("{missing}"), Ok(false));

  // 4. Fs::append (Vec[u8] including 0x80, 0xFF, 0x00) + Fs::append_string (create + append)
  assert(match Fs::append("{bin_file}", [0u8, 128u8]) {{ Ok(_) -> true, Err(_) -> false }});
  assert(match Fs::append(path::new("{bin_file}"), [255u8, 42u8]) {{ Ok(_) -> true, Err(_) -> false }});
  let bin_ok = match Fs::read("{bin_file}") {{
    Ok(bs) -> len(bs) == 4 && bs[0] == 0u8 && bs[1] == 128u8 && bs[2] == 255u8 && bs[3] == 42u8,
    Err(_) -> false,
  }};
  assert(bin_ok);

  assert(match Fs::append_string("{str_file}", "alpha") {{ Ok(_) -> true, Err(_) -> false }});
  assert(match Fs::append_string(path::new("{str_file}"), "-beta") {{ Ok(_) -> true, Err(_) -> false }});
  assert_eq(Fs::read_to_string("{str_file}"), Ok("alpha-beta"));

  // 5. Fs::read_dir: DirEntry.file_type (non-symlink-following) + sorted by (file_name, path)
  let rd_ok = match Fs::read_dir("{root}") {{
    Ok(es) -> {{
      len(es) == 5
        && file_name(es[0]) == "append.bin"
        && file_type(es[0]) == FileType::File
        && file_name(es[1]) == "append.txt"
        && es[1].file_type == FileType::File
        && file_name(es[2]) == "hello.txt"
        && es[2].file_type == FileType::File
        && file_name(es[3]) == "link_to_hello"
        && es[3].file_type == {expect_link_ft}
        && file_name(es[4]) == "sub"
        && es[4].file_type == FileType::Dir
    }},
    Err(_) -> false,
  }};
  assert(rd_ok);

  Console::println("b4a_fs_ok");
}}
"#,
        missing = missing.display(),
        sub = sub.display(),
        target_file = target_file.display(),
        link_file = link_file.display(),
        bin_file = bin_file.display(),
        str_file = str_file.display(),
        root = root.display(),
        expect_link_ft = expect_link_ft,
    );

    let gob = gob_binary();
    let src_path = dir.0.join("b4a_fs.gob");
    let native_path = dir.0.join("b4a_fs_native");
    fs::write(&src_path, src).expect("write b4a_fs.gob");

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
    let nat_out = Command::new(&native_path).output().expect("run native");
    assert!(
        nat_out.status.success(),
        "native run failed: {}",
        String::from_utf8_lossy(&nat_out.stderr)
    );
    assert_eq!(String::from_utf8(nat_out.stdout).unwrap(), "b4a_fs_ok\n");

    // Remove files created by Native run so WASI exercises create-if-missing too.
    let _ = fs::remove_file(&bin_file);
    let _ = fs::remove_file(&str_file);

    let wasi_out = Command::new(gob)
        .args([
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob run wasi");
    assert!(
        wasi_out.status.success(),
        "gob run wasi failed: {}",
        String::from_utf8_lossy(&wasi_out.stderr)
    );
    assert_eq!(String::from_utf8(wasi_out.stdout).unwrap(), "b4a_fs_ok\n");
}

#[test]
fn e2e_batch4a_sys_temp_dir_parity_and_zero_leak() {
    let dir = TempDirGuard::new("temp_dir");
    let src = r#"
use std::sys::Sys;

fn main() with(Io, Sys) {
  Console::println(Sys::temp_dir());
}
"#;
    let gob = gob_binary();
    let src_path = dir.0.join("tmp.gob");
    let native_path = dir.0.join("tmp_native");
    let wasm_path = dir.0.join("tmp.wasm");
    fs::write(&src_path, src).expect("write tmp.gob");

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

    assert_wasm_cwasm_zero_leaks(gob, &src_path, "/tmp\n");

    let cli_cwasm_path = dir.0.join("tmp_cli.cwasm");
    let has_wasmtime = Command::new("wasmtime").arg("--version").output().is_ok();
    if has_wasmtime {
        let comp = Command::new("wasmtime")
            .args([
                "compile",
                "-o",
                cli_cwasm_path.to_str().unwrap(),
                wasm_path.to_str().unwrap(),
            ])
            .output()
            .expect("wasmtime compile");
        assert!(
            comp.status.success(),
            "wasmtime compile failed: {}",
            String::from_utf8_lossy(&comp.stderr)
        );
    }

    let cases: [(&str, Option<&str>, &str); 3] = [
        ("unset", None, "/tmp\n"),
        ("empty", Some(""), "/tmp\n"),
        ("custom", Some("/var/custom-tmp"), "/var/custom-tmp\n"),
    ];

    for (label, env_val, expected) in cases {
        let mut nat_cmd = Command::new(&native_path);
        nat_cmd.env_remove("TMPDIR");
        if let Some(v) = env_val {
            nat_cmd.env("TMPDIR", v);
        }
        let nat_out = nat_cmd.output().expect("run native");
        assert!(nat_out.status.success(), "native {label} failed");
        assert_eq!(
            String::from_utf8(nat_out.stdout).unwrap(),
            expected,
            "native {label}"
        );

        let mut wasi_cmd = Command::new(gob);
        wasi_cmd.args([
            "exec",
            "--target",
            "wasi",
            "--no-cache",
            src_path.to_str().unwrap(),
        ]);
        wasi_cmd.env_remove("TMPDIR");
        if let Some(v) = env_val {
            wasi_cmd.env("TMPDIR", v);
        }
        let wasi_out = wasi_cmd.output().expect("run wasi");
        assert!(wasi_out.status.success(), "wasi {label} failed");
        assert_eq!(
            String::from_utf8(wasi_out.stdout).unwrap(),
            expected,
            "wasi {label}"
        );

        if has_wasmtime {
            for (wlabel, extra_args) in [
                ("wasmtime-wasm", vec![wasm_path.to_str().unwrap()]),
                (
                    "wasmtime-cwasm",
                    vec!["--allow-precompiled", cli_cwasm_path.to_str().unwrap()],
                ),
            ] {
                let mut wt_cmd = Command::new("wasmtime");
                wt_cmd.arg("run");
                if let Some(v) = env_val {
                    wt_cmd.args(["--env", &format!("TMPDIR={v}")]);
                }
                wt_cmd.args(extra_args);
                let wt_out = wt_cmd.output().expect("run wasmtime");
                assert!(
                    wt_out.status.success(),
                    "{wlabel} {label} failed: {}",
                    String::from_utf8_lossy(&wt_out.stderr)
                );
                assert_eq!(
                    String::from_utf8(wt_out.stdout).unwrap(),
                    expected,
                    "{wlabel} {label}"
                );
            }
        }
    }
}
