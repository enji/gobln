//! End-to-end tests for Core Wasm Reactor mode (`--reactor`, `--export`) and the locked minimal host ABI.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::{fmt, fs};

use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_reactor_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gob");
        assert!(status.success(), "cargo build --bin gob failed");
        manifest_dir.join("target/debug/gob")
    })
}

#[derive(Debug)]
struct GuestExit(i32);

impl fmt::Display for GuestExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for GuestExit {}

#[test]
fn reactor_mode_exports_helpers_repeated_strings_console_and_exit() {
    let src = r#"
use std::io::Console;
use std::sys::Sys;

fn add(a: i64, b: i64) -> i64 {
  a + b
}

fn greet(name: String) -> String {
  "hello, {name}!"
}

fn identity(s: String) -> String {
  s
}

fn log_msg(msg: String) with(Console) {
  println(msg);
}

fn bail(code: i32) with(Sys) {
  Sys::exit(code);
}

fn unused_dead_fn() -> i64 {
  999
}
"#;
    let dir = fresh_temp_dir("basic");
    let gob_path = dir.join("lib.gob");
    let wasm_path = dir.join("lib.wasm");
    fs::write(&gob_path, src).expect("write source");

    let build_out = Command::new(gob_binary())
        .args([
            "build",
            "--target",
            "wasi",
            "--reactor",
            "--export",
            "add,greet",
            "--export",
            "identity",
            "--export",
            "log_msg,bail",
            "-o",
            wasm_path.to_str().unwrap(),
            gob_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob build --reactor");
    assert!(
        build_out.status.success(),
        "gob build --reactor failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&build_out.stdout),
        String::from_utf8_lossy(&build_out.stderr)
    );

    let wasm_bytes = fs::read(&wasm_path).expect("read wasm");
    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("reactor wasm must validate");

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("load module");

    // Zero gobln_host imports; only minimal wasi_snapshot_preview1::{proc_exit, fd_write}.
    let imports: Vec<String> = module
        .imports()
        .map(|imp| format!("{}::{}", imp.module(), imp.name()))
        .collect();
    assert!(
        !imports.iter().any(|i| i.starts_with("gobln_host::")),
        "reactor must not emit gobln_host imports: {imports:?}"
    );
    assert!(imports.contains(&"wasi_snapshot_preview1::proc_exit".to_string()));
    assert!(imports.contains(&"wasi_snapshot_preview1::fd_write".to_string()));

    // Exports must omit _start/main and expose the full locked Reactor ABI.
    let exports: Vec<&str> = module.exports().map(|e| e.name()).collect();
    assert!(!exports.contains(&"_start"));
    assert!(!exports.contains(&"main"));
    assert!(!exports.contains(&"unused_dead_fn"));
    for required in [
        "memory",
        "gob_init",
        "gob_alloc",
        "gob_free",
        "gob_string_new",
        "gob_string_ptr",
        "gob_string_len",
        "gob_drop",
        "add",
        "greet",
        "identity",
        "log_msg",
        "bail",
    ] {
        assert!(
            exports.contains(&required),
            "missing export `{required}` in {exports:?}"
        );
    }

    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stdout_w = Arc::clone(&stdout_buf);
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(GuestExit(code)))
            },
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
                for i in 0..iovs_len as usize {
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

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let mem = instance.get_memory(&mut store, "memory").expect("memory");
    let gob_init = instance
        .get_typed_func::<(), ()>(&mut store, "gob_init")
        .expect("gob_init");
    let gob_alloc = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, "gob_alloc")
        .expect("gob_alloc");
    let gob_free = instance
        .get_typed_func::<(i32, i32, i32), ()>(&mut store, "gob_free")
        .expect("gob_free");
    let gob_string_new = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, "gob_string_new")
        .expect("gob_string_new");
    let gob_string_ptr = instance
        .get_typed_func::<i32, i32>(&mut store, "gob_string_ptr")
        .expect("gob_string_ptr");
    let gob_string_len = instance
        .get_typed_func::<i32, i32>(&mut store, "gob_string_len")
        .expect("gob_string_len");
    let gob_drop = instance
        .get_typed_func::<i32, ()>(&mut store, "gob_drop")
        .expect("gob_drop");
    let live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let add = instance
        .get_typed_func::<(i64, i64), i64>(&mut store, "add")
        .expect("add");
    let greet = instance
        .get_typed_func::<i32, i32>(&mut store, "greet")
        .expect("greet");
    let identity = instance
        .get_typed_func::<i32, i32>(&mut store, "identity")
        .expect("identity");
    let log_msg = instance
        .get_typed_func::<i32, ()>(&mut store, "log_msg")
        .expect("log_msg");
    let bail = instance
        .get_typed_func::<i32, ()>(&mut store, "bail")
        .expect("bail");

    gob_init.call(&mut store, ()).expect("gob_init");
    assert_eq!(add.call(&mut store, (19, 23)).expect("add"), 42);

    let make_str = |store: &mut Store<()>, s: &str| -> i32 {
        let bytes = s.as_bytes();
        let len = bytes.len() as i32;
        let tmp = gob_alloc.call(&mut *store, (len, 1)).expect("gob_alloc");
        if !bytes.is_empty() {
            mem.data_mut(&mut *store)[tmp as usize..tmp as usize + bytes.len()]
                .copy_from_slice(bytes);
        }
        let handle = gob_string_new
            .call(&mut *store, (tmp, len))
            .expect("gob_string_new");
        gob_free.call(&mut *store, (tmp, len, 1)).expect("gob_free");
        handle
    };
    let read_str = |store: &mut Store<()>, h: i32| -> String {
        let ptr = gob_string_ptr.call(&mut *store, h).expect("gob_string_ptr") as usize;
        let len = gob_string_len.call(&mut *store, h).expect("gob_string_len") as usize;
        let out =
            String::from_utf8(mem.data(&*store)[ptr..ptr + len].to_vec()).expect("valid utf8");
        out
    };

    let pages_before = mem.size(&store);
    for i in 0..200 {
        let input = if i % 3 == 0 {
            format!("世界-{i}")
        } else if i % 3 == 1 {
            String::new()
        } else {
            format!("user-{i}")
        };
        // greet (allocates new String)
        let arg = make_str(&mut store, &input);
        let ret = greet.call(&mut store, arg).expect("greet");
        let got = read_str(&mut store, ret);
        gob_drop.call(&mut store, ret).expect("drop ret");
        gob_drop.call(&mut store, arg).expect("drop arg");
        assert_eq!(got, format!("hello, {input}!"));

        // identity (returns borrowed arg directly — exercises export shim RcInc!)
        let arg2 = make_str(&mut store, &input);
        let ret2 = identity.call(&mut store, arg2).expect("identity");
        let got2 = read_str(&mut store, ret2);
        gob_drop.call(&mut store, ret2).expect("drop ret2");
        gob_drop.call(&mut store, arg2).expect("drop arg2");
        assert_eq!(got2, input);
    }
    assert_eq!(
        mem.size(&store),
        pages_before,
        "repeated String calls must not grow linear memory"
    );
    assert_eq!(
        live_allocs.call(&mut store, ()).expect("live"),
        0,
        "zero Perceus leaks after 200 calls"
    );

    let msg = make_str(&mut store, "reactor log ok");
    log_msg.call(&mut store, msg).expect("log_msg");
    gob_drop.call(&mut store, msg).expect("drop msg");
    assert_eq!(
        String::from_utf8(stdout_buf.lock().unwrap().clone()).unwrap(),
        "reactor log ok\n"
    );
    assert_eq!(live_allocs.call(&mut store, ()).expect("live"), 0);

    let exit_err = bail
        .call(&mut store, 42)
        .expect_err("bail must unwind via proc_exit");
    let exit_code = exit_err.downcast_ref::<GuestExit>().map(|e| e.0);
    assert_eq!(exit_code, Some(42));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reactor_mode_rejects_invalid_exports_and_native_target() {
    let src = r#"
type Point = (x: i64, y: i64);
fn id[T](x: T) -> T { x }
fn bad_param(p: Point) -> i64 { p.x }
fn bad_fail() -> i64 with(Failed[String]) { 1 }
fn ok(x: i64) -> i64 { x }
"#;
    let dir = fresh_temp_dir("neg");
    let gob_path = dir.join("neg.gob");
    let wasm_path = dir.join("neg.wasm");
    fs::write(&gob_path, src).expect("write source");

    let cases = [
        (
            "missing",
            vec!["--target", "wasi", "--reactor", "--export", "nope"],
        ),
        (
            "generic",
            vec!["--target", "wasi", "--reactor", "--export", "id"],
        ),
        (
            "non_abi",
            vec!["--target", "wasi", "--reactor", "--export", "bad_param"],
        ),
        (
            "failed_eff",
            vec!["--target", "wasi", "--reactor", "--export", "bad_fail"],
        ),
        (
            "native",
            vec!["--target", "native", "--reactor", "--export", "ok"],
        ),
    ];
    for (label, mut args) in cases {
        args.push("-o");
        args.push(wasm_path.to_str().unwrap());
        args.push(gob_path.to_str().unwrap());
        let out = Command::new(gob_binary())
            .args(["build"])
            .args(&args)
            .output()
            .expect("gob build");
        assert!(
            !out.status.success(),
            "case `{label}` must fail, stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
