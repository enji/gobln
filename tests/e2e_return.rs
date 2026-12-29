//! Unit and end-to-end tests for Rust-style local `return` expressions.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::lower_program;
use gobln_syntax::diagnostic::{E0202_TYPE_MISMATCH, E0208_INVALID_OPERATION};
use gobln_wasm::emit_wasm;
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug)]
struct ProcExit(i32);

impl std::fmt::Display for ProcExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_return_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");
        manifest_dir.join("target/debug/gob")
    })
}

fn check_src(src: &str) -> Result<gobln::TypedProgram, Vec<gobln_syntax::diagnostic::Diagnostic>> {
    let prog = parse_source("test.gob", src)?;
    check_program("test.gob", src, &prog)
}

fn assert_check_err(src: &str, expected_code: &str, needle: &str) {
    let errs = check_src(src).expect_err(&format!("expected error {expected_code} for:\n{src}"));
    assert!(
        errs.iter().any(|e| e.error_code == expected_code),
        "expected {expected_code} (mentioning {needle:?}), got: {errs:?}\nsource:\n{src}"
    );
    assert!(
        errs.iter().any(|e| e.error_code == expected_code
            && e.message.to_lowercase().contains(&needle.to_lowercase())),
        "expected message containing {needle:?} for {expected_code}, got: {errs:?}\nsource:\n{src}"
    );
}

fn run_gob_target(file: &PathBuf, target: &str) -> (bool, String, String) {
    let out = Command::new(gob_binary())
        .args(["exec", "--target", target, file.to_str().unwrap()])
        .output()
        .expect("run gob");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn run_wasm_checked(src: &str) -> (i32, String) {
    let typed = check_src(src).expect("typecheck failed");
    let ir = lower_program(&typed);
    let wasm_bytes = emit_wasm(&ir);

    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("emitted .wasm must pass wasmparser validation");

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("wasmtime load");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, Vec<u8>>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("register proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, Vec<u8>>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let mut total = 0u32;
                for i in 0..iovs_len {
                    let base = (iovs + i * 8) as usize;
                    let mut buf = [0u8; 8];
                    mem.read(&caller, base, &mut buf).unwrap();
                    let ptr = u32::from_le_bytes(buf[0..4].try_into().unwrap()) as usize;
                    let len = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
                    let mut data = vec![0u8; len];
                    mem.read(&caller, ptr, &mut data).unwrap();
                    caller.data_mut().extend_from_slice(&data);
                    total += len as u32;
                }
                mem.write(&mut caller, nwritten as usize, &total.to_le_bytes())
                    .unwrap();
                0
            },
        )
        .expect("register fd_write");

    let mut store = Store::new(&engine, Vec::new());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let get_live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");

    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => *code,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };
    let live = get_live_allocs.call(&mut store, ()).expect("live_allocs");
    assert_eq!(live, 0, "expected zero Wasm Perceus RC leaks, found {live}");
    let stdout = String::from_utf8(store.into_data()).expect("utf8 stdout");
    (exit_code, stdout)
}

#[test]
fn e2e_return_basics_never_closures_fusion_and_failed_both_targets() {
    let src = r#"
use std::io::Console;
use std::error::{catch, Error, ErrorKind};

fn early_guard(x: i64) -> i64 {
  if x < 0 {
    return 0;
  }
  if x == 0 {
    return 1;
  }
  x * 2
}

fn only_return() -> i64 {
  return 42;
}

fn match_early(opt: Option[i64]) -> i64 {
  let v = match opt {
    Option::Some(n) -> n,
    Option::None -> return -1,
  };
  v + 10
}

fn bare_unit(flag: bool) with(Console) {
  if flag {
    return;
  }
  Console::println("not-early");
}

fn count_divisors(n: i64) -> i64 {
  if n <= 0 {
    return 0;
  }
  let r = (1..=n).foldb(0, |acc, d| {
    if d * d > n {
      return Step::Stop(acc);
    }
    if n % d == 0 {
      if d * d == n {
        return Step::Continue(acc + 1);
      }
      return Step::Continue(acc + 2);
    }
    return Step::Continue(acc);
  });
  r
}

fn never_positions(flag: bool) -> i64 {
  let a: i64 = if flag { return 99; } else { 5 };
  let b = match flag {
    true -> return 88,
    false -> a + 3,
  };
  b
}

fn add_two(x: i64, y: i64) -> i64 {
  x + y
}

fn never_subexprs(flag: bool) -> i64 {
  if flag {
    let dead_x: i64 = return 7;
    let dead_s = "dead".append("x");
    return dead_x + (len(dead_s) as i64);
  }
  if flag {
    return 1 + return 12;
  }
  if flag {
    return add_two(1, return 13);
  }
  100
}

fn closure_returns(xs: Vec[i64]) -> i64 {
  let mapped = xs.map(|x| {
    if x < 0 {
      return 0;
    }
    x * 2
  });
  let found = xs.find_map(|x| {
    if x == 3 {
      return Option::Some(x * 10);
    }
    return Option::None;
  });
  let flat = xs.flat_map(|x| {
    if x <= 0 {
      return [];
    }
    return [x, x];
  }).sum();
  let unit_flags: Vec[bool] = [true, false];
  unit_flags.each(|flag| {
    if flag {
      return;
    }
  });
  let none_i: Option[i64] = Option::None;
  let thunk_val = none_i.get_or_else(|| return 5);
  let f_val = match found {
    Option::Some(v) -> v,
    Option::None -> 0,
  };
  mapped.sum() + f_val + flat + thunk_val
}

fn outer_local_fn(x: i64) -> i64 {
  fn inner(y: i64) -> i64 {
    if y < 0 {
      return 1;
    }
    y + 2
  }
  inner(x) + 10
}

fn may_fail(flag: bool) -> i64 with(Failed[Error]) {
  if flag {
    return 7;
  }
  let res: Result[i64, Error] = Result::Ok(20);
  let v = res?;
  v + 1
}

fn handle_with_nested_fn(x: i64) -> i64 {
  handle {
    fn helper(v: i64) -> i64 {
      if v < 0 {
        return 0;
      }
      v + 1
    }
    let none_i: Option[i64] = Option::None;
    let from_cb = none_i.get_or_else(|| {
      return 10;
    });
    helper(x) + from_cb
  } {
    Console::println(s) -> resume(()),
    Console::print(s) -> resume(()),
    Console::eprintln(s) -> resume(()),
    Console::eprint(s) -> resume(()),
    Console::read_line() -> resume(""),
    Console::read_line_opt() -> resume(None),
    Console::flush() -> resume(()),
    Console::read_bytes(_) -> resume([]),
    Console::read_all_bytes() -> resume([]),
    Console::read_all() -> resume(""),
  }
}

fn main() with(Console) {
  bare_unit(true);
  bare_unit(false);
  let xs: Vec[i64] = [-1, 2, 3];
  let r1 = early_guard(-5);
  let r2 = early_guard(0);
  let r3 = early_guard(4);
  let r4 = only_return();
  let r5 = match_early(Option::Some(5));
  let r6 = match_early(Option::None);
  let r7 = count_divisors(12);
  let r8 = count_divisors(0);
  let r9 = count_divisors(9);
  let r10 = never_positions(true);
  let r11 = never_positions(false);
  let r12 = never_subexprs(true);
  let r13 = never_subexprs(false);
  let r14 = closure_returns(xs);
  let r15 = outer_local_fn(-3);
  let r16 = match catch(|| may_fail(true)) {
    Result::Ok(v) -> v,
    Result::Err(_) -> -1,
  };
  let r17 = match catch(|| may_fail(false)) {
    Result::Ok(v) -> v,
    Result::Err(_) -> -1,
  };
  let r18 = handle_with_nested_fn(5);
  Console::println("{r1},{r2},{r3},{r4},{r5},{r6},{r7},{r8},{r9},{r10},{r11},{r12},{r13},{r14},{r15},{r16},{r17},{r18}");
}
"#;

    let expected = "not-early\n0,1,8,42,15,-1,6,0,3,99,8,7,100,55,11,7,21,16\n";

    // 1. Direct Wasmtime validation + zero RC leaks
    let (code, wasm_stdout) = run_wasm_checked(src);
    assert_eq!(code, 0);
    assert_eq!(wasm_stdout, expected);

    // 2. CLI --target wasi and --target native
    let dir = fresh_temp_dir("basics");
    let file = dir.join("app.gob");
    fs::write(&file, src).expect("write test source");

    let (wasi_ok, wasi_out, wasi_err) = run_gob_target(&file, "wasi");
    assert!(wasi_ok, "wasi run failed: {wasi_err}");
    assert_eq!(wasi_out, expected);

    let (native_ok, native_out, native_err) = run_gob_target(&file, "native");
    assert!(native_ok, "native run failed: {native_err}");
    assert_eq!(native_out, expected);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_return_rc_cleanup_zero_leaks_wasm_and_native() {
    // Note: On Core Wasm, `RT_RC_DEC` for `Vec[T]` frees the Vec header and buffer without
    // recursively dropping heap-RC elements inside `Vec[String]` (pre-existing gap unrelated to
    // `return`), so the Wasm zero-leak check uses `String`, `Path`, and `Vec[i64]`, while the
    // native LLVM check also verifies `Vec[String]` (`gob_get_live_allocs() == 0`).
    let wasm_src = r#"
use std::io::Console;
use std::path::{self, Path};

fn early_return_drops(flag: bool) -> i64 {
  let s1 = "hello".append("-world");
  let s2 = "extra".append("-heap");
  let xs: Vec[i64] = [1, 2, 3];
  let p: Path = path::new("dir".append("/file.txt"));
  if flag {
    return (len(s1) as i64);
    let dead = "never".append("-seen");
    return (len(dead) as i64);
  }
  (len(s2) as i64) + (xs.len() as i64) + (len(p.to_string()) as i64)
}

fn return_owned_drop_other(flag: bool) -> String {
  let keep = "keep".append("-value");
  let other = "drop".append("-value");
  if flag {
    return keep;
  }
  other
}

fn return_derived(flag: bool) -> usize {
  let s = "gobln".append("-lang");
  let p: Path = path::new("a/b".append("/c"));
  if flag {
    return s.bytes().len();
  }
  return p.to_string().len();
}

fn foldb_rc_loop(n: i64) -> i64 {
  let outer = "outer".append("-alive");
  let sum = (0..n).foldb(0, |acc, i| {
    let tmp_s = "item".append("-{i}");
    let tmp_v: Vec[i64] = [i, i + 1];
    if i >= 120 {
      return Step::Stop(acc + (len(outer) as i64));
    }
    if i % 2 == 0 {
      return Step::Continue(acc + (tmp_v.len() as i64) + (len(tmp_s) as i64) - (len(tmp_s) as i64));
    }
    return Step::Continue(acc + 1);
  });
  sum + (len(outer) as i64)
}

fn main() with(Console) {
  let a = early_return_drops(true);
  let b = early_return_drops(false);
  let c = return_owned_drop_other(true);
  let d = return_owned_drop_other(false);
  let e = return_derived(true);
  let f = return_derived(false);
  let g = foldb_rc_loop(200);
  Console::println("{a},{b},{c},{d},{e},{f},{g}");
}
"#;

    let expected = "11,25,keep-value,drop-value,10,5,202\n";
    let (code, wasm_stdout) = run_wasm_checked(wasm_src);
    assert_eq!(code, 0);
    assert_eq!(wasm_stdout, expected);

    // Native LLVM leak check via gob_get_live_allocs() (also covers Vec[String])
    let native_src = r#"
use std::testing::assert;
use std::io::Console;
use std::path::{self, Path};

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn early_return_drops(flag: bool) -> i64 {
  let s1 = "hello".append("-world");
  let s2 = "extra".append("-heap");
  let xs: Vec[String] = ["a".append("1"), "b".append("2"), "c".append("3")];
  let p: Path = path::new("dir".append("/file.txt"));
  if flag {
    return (len(s1) as i64);
    let dead = "never".append("-seen");
    return (len(dead) as i64);
  }
  (len(s2) as i64) + (xs.len() as i64) + (len(p.to_string()) as i64)
}

fn return_owned_drop_other(flag: bool) -> String {
  let keep = "keep".append("-value");
  let other = "drop".append("-value");
  if flag {
    return keep;
  }
  other
}

fn return_derived(flag: bool) -> usize {
  let s = "gobln".append("-lang");
  let p: Path = path::new("a/b".append("/c"));
  if flag {
    return s.bytes().len();
  }
  return p.to_string().len();
}

fn foldb_rc_loop(n: i64) -> i64 {
  let outer = "outer".append("-alive");
  let sum = (0..n).foldb(0, |acc, i| {
    let tmp_s = "item".append("-{i}");
    let tmp_v: Vec[String] = [tmp_s, "x".append("-y")];
    if i >= 120 {
      return Step::Stop(acc + (len(outer) as i64));
    }
    if i % 2 == 0 {
      return Step::Continue(acc + (tmp_v.len() as i64));
    }
    return Step::Continue(acc + 1);
  });
  sum + (len(outer) as i64)
}

fn work() -> String {
  let a = early_return_drops(true);
  let b = early_return_drops(false);
  let c = return_owned_drop_other(true);
  let d = return_owned_drop_other(false);
  let e = return_derived(true);
  let f = return_derived(false);
  let g = foldb_rc_loop(200);
  "{a},{b},{c},{d},{e},{f},{g}"
}

fn main() with(Ffi, Console) {
  let before = gob_get_live_allocs();
  let res = work();
  Console::println(res);
  let after = gob_get_live_allocs();
  assert(after == before);
}
"#;

    let dir = fresh_temp_dir("rc_native");
    let file = dir.join("app.gob");
    fs::write(&file, native_src).expect("write native rc test");
    let (ok, out, err) = run_gob_target(&file, "native");
    assert!(ok, "native rc test failed: {err}");
    assert_eq!(out, expected);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn typeck_return_negative_cases() {
    // Bare return in non-unit function
    assert_check_err(
        r#"
fn f() -> i64 {
  return;
}
"#,
        E0202_TYPE_MISMATCH,
        "mismatch",
    );

    // Return value type mismatch
    assert_check_err(
        r#"
fn f() -> i64 {
  return "hi";
}
"#,
        E0202_TYPE_MISMATCH,
        "mismatch",
    );

    // Conflicting closure return type across `return` and tail
    assert_check_err(
        r#"
fn f(xs: Vec[i64]) -> Vec[i64] {
  xs.map(|x| {
    if x < 0 {
      return 0;
    }
    "bad"
  })
}
"#,
        E0202_TYPE_MISMATCH,
        "mismatch",
    );

    // Local return inside foldb cannot return enclosing fn type instead of Step[...]
    assert_check_err(
        r#"
fn f(n: i64) -> i64 {
  (0..n).foldb(0, |acc, i| {
    if i == 3 {
      return acc * 2;
    }
    Step::Continue(acc + 1)
  })
}
"#,
        E0202_TYPE_MISMATCH,
        "mismatch",
    );

    // Return crossing handle body boundary
    assert_check_err(
        r#"
use std::io::Console;

fn f() -> i64 {
  handle {
    return 1;
  } {
    Console::println(s) -> resume(()),
    Console::print(s) -> resume(()),
    Console::eprintln(s) -> resume(()),
    Console::eprint(s) -> resume(()),
    Console::read_line() -> resume(""),
    Console::read_line_opt() -> resume(None),
    Console::flush() -> resume(()),
    Console::read_bytes(_) -> resume([]),
    Console::read_all_bytes() -> resume([]),
    Console::read_all() -> resume(""),
  }
}
"#,
        E0208_INVALID_OPERATION,
        "handle",
    );

    // Return crossing handle arm boundary
    assert_check_err(
        r#"
use std::io::Console;

fn f() -> i64 {
  handle {
    Console::println("hi");
    0
  } {
    Console::println(s) -> return 1,
    Console::print(s) -> resume(()),
    Console::eprintln(s) -> resume(()),
    Console::eprint(s) -> resume(()),
    Console::read_line() -> resume(""),
    Console::read_line_opt() -> resume(None),
    Console::flush() -> resume(()),
    Console::read_bytes(_) -> resume([]),
    Console::read_all_bytes() -> resume([]),
    Console::read_all() -> resume(""),
  }
}
"#,
        E0208_INVALID_OPERATION,
        "handle",
    );

    // Return inside const initializer
    assert_check_err(
        r#"
const X: i64 = return 1;
"#,
        E0208_INVALID_OPERATION,
        "only allowed inside",
    );
}
