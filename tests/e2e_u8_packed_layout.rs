//! Dual-backend parity and Wasm leak tests for packed `elem_size = 1` `[u8]` containers:
//! `Vec[u8]`, `Slice[u8]`, `Deque[u8]`, `Array[u8, N]`, `Grid[u8]`, `Map[u8, V]`, `Set[u8]`,
//! cross-producer `vec::append`, `Fs`/`Console` raw byte round-trips, and `String::from_bytes`.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::{check_program, emit_wasm, lower_program, parse_source};
use wasmtime::{Caller, Engine, Linker, Module, Store};

static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

        manifest_dir.join("target").join("debug").join("gob")
    })
}

fn fresh_temp_dir(name: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "gobln_u8_pack_{name}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_both_targets_with_stdin(name: &str, src: &str, stdin_bytes: &[u8], expected_stdout: &str) {
    let bin = gob_binary();
    let dir = fresh_temp_dir(name);
    let file = dir.join(format!("{name}.gob"));
    fs::write(&file, src).expect("write source");

    for target in ["wasi", "native"] {
        let mut child = Command::new(bin)
            .args(["exec", "--no-cache", "--target", target])
            .arg(&file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {target} failed: {e}"));
        let payload = stdin_bytes.to_vec();
        let mut stdin = child.stdin.take().expect("piped stdin");
        let out = std::thread::scope(|s| {
            let h = s.spawn(move || {
                let _ = stdin.write_all(&payload);
                drop(stdin);
            });
            let out = child.wait_with_output().expect("wait_with_output");
            let _ = h.join();
            out
        });
        assert!(
            out.status.success(),
            "[{name} / {target}] failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected_stdout,
            "[{name} / {target}] stdout mismatch"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_u8_packed_containers_io_and_boundaries_wasi_and_native() {
    let dir = fresh_temp_dir("io");
    let raw_file = dir.join("raw.bin");
    let empty_file = dir.join("empty.bin");
    let out_file = dir.join("out.bin");
    let raw_payload: Vec<u8> = vec![0x00, 0x01, 0x7F, 0x80, 0xFE, 0xFF];
    fs::write(&raw_file, &raw_payload).expect("write raw.bin");
    fs::write(&empty_file, []).expect("write empty.bin");
    let raw_s = raw_file.to_str().unwrap().replace('\\', "/");
    let empty_s = empty_file.to_str().unwrap().replace('\\', "/");
    let out_s = out_file.to_str().unwrap().replace('\\', "/");

    let src = format!(
        r#"
use std::collections::array;
use std::collections::deque;
use std::collections::grid;
use std::collections::map;
use std::collections::set;
use std::collections::vec;
use std::string;
use std::testing::{{assert, assert_eq}};

type ByteBox = (tag: u8, data: Array[u8, 3]);

fn unwrap_vec(r: Result[Vec[u8], IoError]) -> Vec[u8] {{
  match r {{
    Ok(v) -> v,
    Err(_) -> vec::new[u8](),
  }}
}}

fn unwrap_ok(r: Result[(), IoError]) -> bool {{
  match r {{
    Ok(_) -> true,
    Err(_) -> false,
  }}
}}

fn main() with(Console, Fs) {{
  // 1. Unsigned boundaries + b'...' literals + Vec[u8] growth/swap/reverse/pop/CoW
  let init: Vec[u8] = [0u8, 1u8, 127u8, 128u8, 254u8, 255u8, b'A', b'z'];
  assert_eq(init[0usize], 0u8);
  assert_eq(init[2usize], 127u8);
  assert_eq(init[3usize], 128u8);
  assert_eq(init[5usize], 255u8);
  assert_eq(init[6usize], 65u8);
  assert_eq(init[7usize], 122u8);

  let grown = (0..1030).fold(vec::new[u8](), |acc, i| acc.push((i % 256) as u8));
  assert_eq(len(grown), 1030usize);
  assert_eq(grown[0usize], 0u8);
  assert_eq(grown[127usize], 127u8);
  assert_eq(grown[128usize], 128u8);
  assert_eq(grown[255usize], 255u8);
  assert_eq(grown[1029usize], 5u8);
  let swapped = grown.swap(1usize, 128usize).reverse();
  assert_eq(swapped[len(swapped) - 2usize], 128u8);
  assert_eq(grown[1usize], 1u8); // CoW preserved original
  let (popped_v, popped_opt) = swapped.pop();
  assert_eq(len(popped_v), 1029usize);
  assert_eq(popped_opt.get_or(0u8), 0u8);

  // 2. Slice[u8] odd offsets + to_vec + CoW
  let sl1 = vec::slice(init, 1usize, 4usize); // [1, 127, 128]
  let sl2 = vec::slice(init, 3usize, 5usize); // [128, 254]
  let sl0 = vec::slice(init, 0usize, 1usize); // [0]
  assert_eq(sl1[0usize], 1u8);
  assert_eq(sl1[2usize], 128u8);
  assert_eq(sl2[0usize], 128u8);
  assert_eq(sl2[1usize], 254u8);
  assert_eq(sl0[0usize], 0u8);
  let sl_vec = sl2.to_vec();
  assert_eq(len(sl_vec), 2usize);
  assert_eq(sl_vec[1usize], 254u8);

  // 3. Deque[u8] ring-buffer wraparound & resize with 0/128/255
  let dq0 = deque::new[u8]()
    .push_back(1u8)
    .push_back(128u8)
    .push_back(255u8)
    .push_front(0u8)
    .push_front(127u8);
  let (dq1, f1) = dq0.pop_front();
  assert_eq(f1.get_or(0u8), 127u8);
  let dq2 = (0..20).fold(dq1, |d, i| d.push_front(((i + 200) % 256) as u8));
  assert_eq(len(dq2), 24usize);
  assert_eq(dq2.get(dq2.len() - 2usize).get_or(0u8), 128u8);
  let (_, b1) = dq2.pop_back();
  assert_eq(b1.get_or(0u8), 255u8);

  // 4. Array[u8, N] odd lengths, struct embedding, == / !=, Vec <-> Array
  let a1: Array[u8, 1] = [255u8];
  let a3a: Array[u8, 3] = [0u8, 128u8, 255u8];
  let a3b: Array[u8, 3] = [0u8, 128u8, 255u8];
  let a3c: Array[u8, 3] = [0u8, 128u8, 254u8];
  let a5: Array[u8, 5] = [1u8, 2u8, 127u8, 128u8, 255u8];
  let a7: Array[u8, 7] = [0u8, 1u8, 2u8, 3u8, 128u8, 254u8, 255u8];
  let a9: Array[u8, 9] = [9u8, 8u8, 7u8, 6u8, 5u8, 4u8, 3u8, 2u8, 1u8];
  assert_eq(a1[0usize], 255u8);
  assert(a3a == a3b);
  assert(a3a != a3c);
  assert_eq(a5[3usize], 128u8);
  assert_eq(a7[6usize], 255u8);
  assert_eq(a9[0usize], 9u8);
  let bx = ByteBox(tag: 128u8, data: a3a);
  assert_eq(bx.tag, 128u8);
  assert_eq(bx.data[1usize], 128u8);
  let av = vec::from_array(a3a);
  assert_eq(len(av), 3usize);
  assert_eq(av[2usize], 255u8);
  let back_a = array::from_vec[3](av);
  assert(back_a.get_or(a3c) == a3b);

  // 5. Grid[u8] & Map[u8, i64] & Set[u8]
  let g = grid::new(2usize, 2usize, 255u8).set(1usize, 0usize, 128u8);
  assert_eq(g.get(0usize, 0usize).get_or(0u8), 255u8);
  assert_eq(g.get(1usize, 0usize).get_or(0u8), 128u8);
  let mp = map::new[u8, i64]().insert(0u8, 10).insert(128u8, 20).insert(255u8, 30);
  assert_eq(mp.get(128u8).get_or(0), 20);
  assert_eq(mp.get(255u8).get_or(0), 30);
  let st = set::new[u8]().insert(127u8).insert(128u8).insert(255u8);
  assert(st.contains(128u8) && !st.contains(1u8));

  // 6. Cross-producer vec::append (verifies NO stray elem_size=4 producers remain!)
  let from_fs = unwrap_vec(Fs::read("{raw_s}"));
  let from_fs_empty = unwrap_vec(Fs::read("{empty_s}"));
  assert_eq(len(from_fs), 6usize);
  assert_eq(len(from_fs_empty), 0usize);
  let from_stdin_zero = Console::read_bytes(0usize);
  let from_stdin_all = Console::read_all_bytes();
  let from_str = string::bytes("ok");
  let lit_bytes: Vec[u8] = [42u8, 200u8];
  let c1 = vec::append(from_fs_empty, from_stdin_zero);
  let c2 = vec::append(c1, vec::new[u8]());
  let c3 = vec::append(c2, from_fs);
  let c4 = vec::append(c3, from_stdin_all);
  let c5 = vec::append(c4, from_str);
  let c6 = vec::append(c5, lit_bytes);
  let combined = vec::append(c6, vec::from_array(a3a));
  assert_eq(len(combined), 6usize + 3usize + 2usize + 2usize + 3usize);
  assert_eq(combined[0usize], 0x00u8);
  assert_eq(combined[3usize], 0x80u8);
  assert_eq(combined[5usize], 0xFFu8);
  assert_eq(combined[6usize], 0x80u8);
  assert_eq(combined[8usize], 0xFFu8);
  assert_eq(combined[9usize], b'o');
  assert_eq(combined[11usize], 42u8);
  assert_eq(combined[12usize], 200u8);
  assert_eq(combined[15usize], 255u8);

  // 7. Fs::write + Fs::append + Fs::read raw round-trip
  let tail: Vec[u8] = [1u8, 255u8];
  assert(unwrap_ok(Fs::write("{out_s}", combined)));
  assert(unwrap_ok(Fs::append("{out_s}", tail)));
  let rt = unwrap_vec(Fs::read("{out_s}"));
  assert_eq(len(rt), len(combined) + 2usize);
  assert_eq(rt[len(rt) - 1usize], 255u8);

  // 8. String::from_bytes UTF-8 round-trip and invalid UTF-8 rejection
  let utf8_ok = match string::from_bytes(string::bytes("héllo")) {{
    Ok(s) -> s,
    Err(_) -> "",
  }};
  assert_eq(utf8_ok, "héllo");
  let bad_bytes: Vec[u8] = [0xFFu8, 0xFEu8];
  assert(match string::from_bytes(bad_bytes) {{ Ok(_) -> false, Err(_) -> true }});

  Console::println("u8-pack-ok");
}}
"#
    );

    run_both_targets_with_stdin("u8_pack_all", &src, &[0x80, 0x7F, 0xFF], "u8-pack-ok\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wasm_telemetry_packed_u8_containers_zero_leaks() {
    let src = r#"
use std::collections::deque;
use std::collections::vec;
use std::testing::assert_eq;

fn main() {
  let v: Vec[u8] = [0u8, 127u8, 128u8, 255u8];
  let v2 = (0..100).fold(v, |acc, i| acc.push((i % 256) as u8));
  let s = vec::slice(v2, 3usize, 10usize);
  let sv = s.to_vec();
  let d = (0..20).fold(deque::new[u8](), |acc, i| acc.push_front((i + 120) as u8));
  let (d1, _) = d.pop_back();
  let a: Array[u8, 5] = [1u8, 2u8, 128u8, 254u8, 255u8];
  let av = vec::from_array(a);
  assert_eq(sv[0usize], 255u8);
  assert_eq(len(d1), 19usize);
  assert_eq(av[2usize], 128u8);
}
"#;
    let ast = parse_source("u8_telem.gob", src).expect("parse ok");
    let typed = check_program("u8_telem.gob", src, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let wasm = emit_wasm(&ir);
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm).expect("compile wasm");
    let mut linker = Linker::new(&engine);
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
            "fd_write",
            |mut caller: Caller<'_, ()>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                let mem = caller.get_export("memory").unwrap().into_memory().unwrap();
                let data = mem.data(&caller);
                let mut total = 0u32;
                for i in 0..iovs_len {
                    let base = (iovs + i * 8) as usize;
                    let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap());
                    total += len;
                }
                mem.data_mut(&mut caller)[nwritten_ptr as usize..nwritten_ptr as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                Ok(0)
            },
        )
        .expect("fd_write");
    let mut store = Store::new(&engine, ());
    let inst = linker.instantiate(&mut store, &module).expect("instantiate");
    inst.get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start")
        .call(&mut store, ())
        .expect("run _start");
    let live = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs")
        .call(&mut store, ())
        .expect("call __gob_live_allocs");
    assert_eq!(live, 0, "packed u8 containers leaked {live} allocations");
}
