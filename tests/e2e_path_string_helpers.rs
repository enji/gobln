//! End-to-end parity tests for `std::path::{file_stem, with_extension, strip_prefix}`
//! and `std::string::{rsplit_once, to_ascii_lowercase, to_ascii_uppercase}` across
//! Native LLVM, CLI WASI (`gob run --target wasi`), Wasmtime `.wasm`, and `.cwasm`.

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
        let dir = std::env::temp_dir().join(format!(
            "gobln_e2e_path_str_{tag}_{}_{id}",
            std::process::id()
        ));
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
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");

        manifest_dir.join("target/debug/gob")
    })
}

#[test]
fn e2e_path_and_string_helpers_parity_and_zero_leak() {
    let dir = TempDirGuard::new("parity");
    let src = r#"
use std::path;
use std::string;

fn main() with(Console) {
  // string::rsplit_once
  assert_eq(string::rsplit_once("/a/b", "/"), Some(("/a", "b")));
  assert_eq(string::rsplit_once("a/", "/"), Some(("a", "")));
  assert_eq(string::rsplit_once("a", "/"), None);
  assert_eq(string::rsplit_once("aaa", "aa"), Some(("a", "")));
  assert_eq(string::rsplit_once("abc", ""), Some(("abc", "")));
  assert_eq(string::rsplit_once("", ""), Some(("", "")));
  assert_eq(string::rsplit_once("", "/"), None);
  assert_eq(string::rsplit_once("a", "long"), None);
  assert_eq(string::rsplit_once("日本語::🦀::末尾", "::"), Some(("日本語::🦀", "末尾")));

  // string::to_ascii_lowercase / to_ascii_uppercase (including ASCII boundaries & UTF-8)
  let boundary = string::concat("@AZ[`az", "\u{007B}09!日本語🦀");
  let exp_lo = string::concat("@az[`az", "\u{007B}09!日本語🦀");
  let exp_up = string::concat("@AZ[`AZ", "\u{007B}09!日本語🦀");
  assert_eq(boundary.to_ascii_lowercase(), exp_lo);
  assert_eq(boundary.to_ascii_uppercase(), exp_up);
  assert_eq("".to_ascii_lowercase(), "");
  assert_eq("".to_ascii_uppercase(), "");

  // path::file_stem (consistent with path::extension on trailing dot)
  assert_eq(path::new(".gitignore").file_stem(), Some(".gitignore"));
  assert_eq(path::new(".foo.txt").file_stem(), Some(".foo"));
  assert_eq(path::new("foo.tar.gz").file_stem(), Some("foo.tar"));
  assert_eq(path::new("foo").file_stem(), Some("foo"));
  assert_eq(path::new("foo.").file_stem(), Some("foo"));
  assert_eq(path::new("foo.").extension(), Some(""));
  assert_eq(path::new("").file_stem(), None);
  assert_eq(path::new("/").file_stem(), None);
  assert_eq(path::new(".").file_stem(), None);
  assert_eq(path::new("..").file_stem(), None);
  assert_eq(path::new("日本語/文書.v2.txt").file_stem(), Some("文書.v2"));

  // path::with_extension
  assert_eq(path::new("a/b.txt").with_extension("md").to_string(), "a/b.md");
  assert_eq(path::new("a/b.txt").with_extension("").to_string(), "a/b");
  assert_eq(path::new("a/b.txt").with_extension(".rs").to_string(), "a/b.rs");
  assert_eq(path::new("a/b.txt").with_extension(".").to_string(), "a/b");
  assert_eq(path::new("a/b").with_extension("rs").to_string(), "a/b.rs");
  assert_eq(path::new("a/b.tar.gz").with_extension("xz").to_string(), "a/b.tar.xz");
  assert_eq(path::new(".gitignore").with_extension("bak").to_string(), ".gitignore.bak");
  assert_eq(path::new("/a/b.txt/").with_extension("md").to_string(), "/a/b.md");
  assert_eq(path::new("/").with_extension("rs").to_string(), "/");
  assert_eq(path::new(".").with_extension("rs").to_string(), ".");
  assert_eq(path::new("..").with_extension("rs").to_string(), "..");
  assert_eq(path::new("").with_extension("rs").to_string(), "");

  // path::strip_prefix (component-aware, normalized, AsPath)
  assert_eq(path::new("/a/b/c").strip_prefix("/a/b/"), Some(path::new("c")));
  assert_eq(path::new("/a/b/c").strip_prefix(path::new("/a/b")), Some(path::new("c")));
  assert_eq(path::new("/a/b").strip_prefix("/a/b"), Some(path::new("")));
  assert_eq(path::new("/a/b").strip_prefix("/"), Some(path::new("a/b")));
  assert_eq(path::new("/foo/barbaz").strip_prefix("/foo/bar"), None);
  assert_eq(path::new("/a/b").strip_prefix("a"), None);
  assert_eq(path::new("a/b").strip_prefix("/a"), None);
  assert_eq(path::new("/a/c").strip_prefix("/a/b"), None);
  assert_eq(path::new("a/b").strip_prefix(""), Some(path::new("a/b")));
  assert_eq(path::new("/a/b").strip_prefix(""), None);
  assert_eq(path::new("/a/b/../c/d").strip_prefix("/a/./c"), Some(path::new("d")));
  assert_eq(path::new("../../a/b").strip_prefix(".."), Some(path::new("../a/b")));
  assert_eq(path::new("a/b").strip_prefix("a/b/c"), None);

  let s1 = string::rsplit_once("日本語::🦀::末尾", "::");
  let s2 = string::rsplit_once("aaa", "aa");
  let s3 = string::rsplit_once("abc", "");
  let lo = "GobLN-日本語🦀!".to_ascii_lowercase();
  let up = "GobLN-日本語🦀!".to_ascii_uppercase();

  let st1 = path::new("foo.tar.gz").file_stem();
  let st2 = path::new(".gitignore").file_stem();
  let st3 = path::new("foo.").file_stem();
  let we1 = path::new("a/b.txt").with_extension("md");
  let we2 = path::new("a/b.txt").with_extension("");
  let we3 = path::new("a/b.txt").with_extension(".rs");
  let sp1 = path::new("/a/b/../c/d").strip_prefix("/a/./c");
  let sp2 = path::new("/foo/barbaz").strip_prefix("/foo/bar");
  let sp3 = path::new("/a/b").strip_prefix(path::new("/a/b"));

  Console::println("rs={s1}|{s2}|{s3}");
  Console::println("case={lo}|{up}");
  Console::println("stem={st1}|{st2}|{st3}");
  Console::println("ext={we1}|{we2}|{we3}");
  Console::println("sp={sp1}|{sp2}|{sp3}");
}
"#;
    let gob = gob_binary();
    let src_path = dir.0.join("helpers.gob");
    let native_path = dir.0.join("helpers_native");
    let wasm_path = dir.0.join("helpers.wasm");
    let cwasm_path = dir.0.join("helpers.cwasm");
    fs::write(&src_path, src).expect("write src");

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

    let nat_out = Command::new(&native_path).output().expect("run native");
    assert!(
        nat_out.status.success(),
        "native run failed: {}",
        String::from_utf8_lossy(&nat_out.stderr)
    );
    let expected = String::from_utf8(nat_out.stdout).expect("utf8 stdout");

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
    assert_eq!(String::from_utf8(wasi_out.stdout).unwrap(), expected);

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

    assert!(
        expected.contains(
            "rs=Option::Some((日本語::🦀, 末尾))|Option::Some((a, ))|Option::Some((abc, ))\n"
        ),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("case=gobln-日本語🦀!|GOBLN-日本語🦀!\n"),
        "got:\n{expected}"
    );
    assert!(
        expected
            .contains("stem=Option::Some(foo.tar)|Option::Some(.gitignore)|Option::Some(foo)\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("ext=a/b.md|a/b|a/b.rs\n"),
        "got:\n{expected}"
    );
    assert!(
        expected.contains("sp=Option::Some(d)|Option::None|Option::Some()\n"),
        "got:\n{expected}"
    );
}

#[test]
fn path_normalize_and_prefix_suffix_zero_leaks_wasi_and_native() {
    let dir = TempDirGuard::new("norm_rc");
    let src = r#"
use std::path;
use std::string;

fn main() with(Console) {
  let rel1 = path::new(string::append("a/b", "/../c")).normalize();
  let rel2 = path::new(string::append("./foo", "/bar")).normalize();
  let rel3 = path::new(string::append("f", "oo")).normalize();
  let col1 = path::new(string::append("a", "/..")).normalize();
  let col2 = path::new(string::append(".", "")).normalize();
  let col3 = path::new(string::append("", "")).normalize();
  let abs1 = path::new(string::append("/a/b", "/../c")).normalize();
  let abs2 = path::new(string::append("/", "")).normalize();
  Console::println("norm={rel1}|{rel2}|{rel3}|{col1}|{col2}|{col3}|{abs1}|{abs2}");

  let loop_norm_len = (0..10).fold(0usize, |acc, _| {
    let s = string::append("a/b", "/../c");
    let p = path::new(s).normalize();
    acc + len(p.to_string())
  });
  let loop_sw = (0..10).fold(0usize, |acc, _| {
    let s = string::append("abc", "def");
    let hit_short = if s.starts_with("/") { 1usize } else { 0usize };
    let hit_long = if s.starts_with("abcdefghi") { 1usize } else { 0usize };
    let hit_ok = if s.starts_with("abc") { 1usize } else { 0usize };
    acc + hit_short + hit_long + hit_ok
  });
  let loop_ew = (0..10).fold(0usize, |acc, _| {
    let s = string::append("abc", "def");
    let hit_short = if s.ends_with("/") { 1usize } else { 0usize };
    let hit_long = if s.ends_with("abcdefghi") { 1usize } else { 0usize };
    let hit_ok = if s.ends_with("def") { 1usize } else { 0usize };
    acc + hit_short + hit_long + hit_ok
  });
  Console::println("loops={loop_norm_len}|{loop_sw}|{loop_ew}");
}
"#;
    let gob = gob_binary();
    let src_path = dir.0.join("norm_rc.gob");
    let native_path = dir.0.join("norm_rc_native");
    let wasm_path = dir.0.join("norm_rc.wasm");
    let cwasm_path = dir.0.join("norm_rc.cwasm");
    fs::write(&src_path, src).expect("write src");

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

    let nat_out = Command::new(&native_path).output().expect("run native");
    assert!(
        nat_out.status.success(),
        "native run failed: {}",
        String::from_utf8_lossy(&nat_out.stderr)
    );
    let expected = String::from_utf8(nat_out.stdout).expect("utf8 stdout");
    assert_eq!(
        expected,
        "norm=a/c|foo/bar|foo|.|.|.|/a/c|/\nloops=30|10|10\n"
    );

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
    assert_eq!(String::from_utf8(wasi_out.stdout).unwrap(), expected);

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
