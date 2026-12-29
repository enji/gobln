//! End-to-end tests for Task 04: Closed Built-in Traits and Type-Directed Static Dispatch.
//!
//! Verifies:
//! 1. `trait`, `impl`, and `for` are rejected unconditionally with `E0109_FORBIDDEN_CONSTRUCT`
//!    and migration hints.
//! 2. `derive(Eq, Ord, Hash, Show)` works on `type` records and `enum` sum types, including
//!    nested containers (`Vec[Point]`, `Option[Command]`, `Map[Point, String]`, `Array[Point, 2]`).
//! 3. Generic functions bounded by closed built-in traits (`[T: Eq]`, `[T: Show]`, `[T: Ord]`)
//!    compile and run identically on `--target wasi` and `--target native` with zero `DictCall`.
//! 4. Unsatisfied trait bounds (`Map` key without `derive(Hash, Eq)`, `"{val}"` / `to_string`
//!    without `derive(Show)`, non-closed/derive-only bounds) report `E0303_UNSATISFIED_TRAIT_BOUND`.
//! 5. Type-directed static dispatch across `get_or`, `get_or_else`, `and_then`, `len`, `is_empty`,
//!    `to_string`, and `collect` (`Vec`, `Set`, `Map`, `Deque`, `String`), including short-circuit
//!    laziness and zero-leak RC telemetry on heap values.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fmt, fs};

use gobln::{
    IrModule, check_program, emit_wasm, format_diagnostics_json, lower_program, parse_source,
};
use gobln_ir::IrInst;
use gobln_syntax::diagnostic::{
    E0109_FORBIDDEN_CONSTRUCT, E0208_INVALID_OPERATION, E0303_UNSATISFIED_TRAIT_BOUND,
};
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_closed_traits_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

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

#[derive(Debug)]
struct ProcExit(i32);

impl fmt::Display for ProcExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

struct WasmStats {
    exit_code: i32,
    live_allocs: i32,
    ir: IrModule,
}

fn run_wasm_telemetry(source: &str) -> WasmStats {
    let ast = parse_source("closed_traits.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("closed_traits.gob", source, &ast)
        .unwrap_or_else(|diags| panic!("typeck failed:\n{}", format_diagnostics_json(&diags)));
    let ir = lower_program(&typed);
    let wasm_bytes = emit_wasm(&ir);

    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("emitted .wasm must pass wasmparser validation");

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("wasmtime must load module");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("register proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, ()>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let data = mem.data_mut(&mut caller);
                let mut total = 0u32;
                for i in 0..iovs_len as usize {
                    let base = iovs as usize + i * 8;
                    let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap());
                    total += len;
                }
                data[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                0
            },
        )
        .expect("register fd_write");

    let mut store = Store::new(&engine, ());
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
    let live_allocs = get_live_allocs
        .call(&mut store, ())
        .expect("read live_allocs");
    WasmStats {
        exit_code,
        live_allocs,
        ir,
    }
}

fn run_on_wasi_and_native(tag: &str, source: &str) -> String {
    let dir = fresh_temp_dir(tag);
    let path = dir.join(format!("{tag}.gob"));
    fs::write(&path, source).expect("write source");
    let gob = gob_binary();
    let mut outputs = Vec::new();
    for target in ["wasi", "native"] {
        let out = Command::new(&gob)
            .args(["exec", "--target", target, path.to_str().unwrap()])
            .output()
            .unwrap_or_else(|e| panic!("gob run --target {target} failed to launch: {e}"));
        assert!(
            out.status.success(),
            "gob run --target {target} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        outputs.push(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    assert_eq!(outputs[0], outputs[1], "wasi and native outputs must match");
    let _ = fs::remove_dir_all(&dir);
    outputs.remove(0)
}

#[test]
fn rejects_trait_impl_and_for_with_e0109_and_migration_hints() {
    let cases = [
        ("trait Foo { fn bar(x: Self) -> i64; }", "derive"),
        ("impl Bar { fn bar(x: Bar) -> i64 { 0 } }", "top-level"),
        ("fn main() -> i64 { for x in [1, 2] { x } }", "fold"),
    ];
    for (src, hint_substr) in cases {
        let errs = parse_source("forbidden.gob", src).expect_err(&format!("must reject: {src}"));
        let diag = errs
            .iter()
            .find(|d| d.error_code == E0109_FORBIDDEN_CONSTRUCT)
            .unwrap_or_else(|| {
                panic!("expected E0109_FORBIDDEN_CONSTRUCT for `{src}`, got {errs:?}")
            });
        let hint = diag.hint.as_deref().unwrap_or("");
        assert!(
            hint.contains(hint_substr),
            "expected migration hint containing `{hint_substr}` for `{src}`, got `{hint}`"
        );
    }
}

#[test]
fn rejects_unsatisfied_or_non_closed_trait_bounds_with_e0303() {
    let cases = [
        // Map key missing derive(Hash, Eq)
        r#"
      use std::collections::map::Map;
      type RawKey = (id: i64);
      fn f() -> usize {
        let m: Map[RawKey, String] = map::new();
        len(m)
      }
    "#,
        // String interpolation on type without derive(Show)
        r#"
      type Opaque = (n: i64);
      fn f(v: Opaque) -> String { "v={v}" }
    "#,
        // Prelude to_string on type without derive(Show)
        r#"
      type Opaque = (n: i64);
      fn f(v: Opaque) -> String { to_string(v) }
    "#,
        // Derive-only marker used as generic bound
        r#"
      fn f[T: Discriminant](x: T) -> T { x }
    "#,
        // Removed container trait used as generic bound
        r#"
      fn f[C: Iterable](x: C) -> C { x }
    "#,
        // Unknown trait bound
        r#"
      fn f[T: Foo](x: T) -> T { x }
    "#,
    ];
    for src in cases {
        let ast = parse_source("bad_bound.gob", src).expect("should parse");
        let errs = check_program("bad_bound.gob", src, &ast)
            .expect_err(&format!("must fail typeck:\n{src}"));
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
            "expected E0303_UNSATISFIED_TRAIT_BOUND for:\n{src}\ngot: {errs:?}"
        );
    }

    // Unsupported custom type in type-directed prelude `len` / `map` reports E0208_INVALID_OPERATION.
    for bad_dispatch in [
        "type Boxed = (n: i64);\nfn f(b: Boxed) -> usize { len(b) }",
        "type Boxed = (n: i64);\nfn f(b: Boxed) -> Vec[i64] { b.map(|x| x) }",
    ] {
        let ast = parse_source("bad_dispatch.gob", bad_dispatch).expect("should parse");
        let errs = check_program("bad_dispatch.gob", bad_dispatch, &ast)
            .expect_err("must reject unsupported receiver");
        assert!(
            errs.iter().any(|e| e.error_code == E0208_INVALID_OPERATION),
            "expected E0208_INVALID_OPERATION for `{bad_dispatch}`, got {errs:?}"
        );
    }
}

#[test]
fn derive_closed_traits_nested_containers_and_generic_bounds_wasi_and_native() {
    let src = r#"
use std::collections::map::Map;
use std::collections::set::Set;
use std::testing::assert;

type Point = (x: i64, y: i64) derive(Eq, Ord, Hash, Show);

enum Command derive(Eq, Ord, Hash, Show) {
  Move(Point),
  Reset,
}

fn contains[T: Eq](xs: Vec[T], target: T) -> bool {
  xs.any(|x| x == target)
}

fn join_show[T: Show](xs: Vec[T], sep: String) -> String {
  xs.map(|x| to_string(x)).(string::join)(sep)
}

fn max_pair[T: Ord](a: T, b: T) -> T {
  if a >= b { a } else { b }
}

fn main() with(Console) {
  let p1: Point = (1, 2);
  let p2: Point = (3, 4);
  let pts: Vec[Point] = [p1, p2];
  assert(contains(pts, (3, 4)));
  assert(!contains(pts, (9, 9)));

  let cmds: Vec[Option[Command]] = [Some(Command::Move(p1)), None, Some(Command::Reset)];
  assert(contains(cmds, Some(Command::Reset)));

  let arr_a: Array[Point, 2] = [p1, p2];
  let arr_b: Array[Point, 2] = [(1, 2), (3, 4)];
  assert(arr_a == arr_b);

  let m: Map[Point, String] = map::new()
    .(map::insert)(p1, "origin-ish")
    .(map::insert)(p2, "target");
  let label = map::get(m, (3, 4)).get_or("missing");
  assert(label == "target");

  let top = max_pair(p1, p2);
  assert(top == p2);

  let s_pts = join_show(pts, "; ");
  let s_cmds = join_show([Command::Move(p1), Command::Reset], " | ");
  let s_arr = to_string(arr_a);
  Console::println("{s_pts} :: {s_cmds} :: {s_arr} :: {label}");
}
"#;

    let stats = run_wasm_telemetry(src);
    assert_eq!(stats.exit_code, 0);
    let has_dict_call = stats
        .ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .any(|i| matches!(i, IrInst::DictCall { .. }));
    assert!(
        !has_dict_call,
        "closed built-in traits and generic bounds must emit zero DictCall instructions"
    );

    let output = run_on_wasi_and_native("closed_traits_generic", src);
    assert_eq!(
        output,
        "Point(x: 1, y: 2); Point(x: 3, y: 4) :: Command::Move(Point(x: 1, y: 2)) | Command::Reset :: [Point(x: 1, y: 2), Point(x: 3, y: 4)] :: target"
    );
}

#[test]
fn type_directed_prelude_static_dispatch_wasi_native_and_zero_leak() {
    let src = r#"
use std::collections::deque::Deque;
use std::collections::grid::{self, Grid};
use std::collections::map::Map;
use std::collections::set::Set;
use std::testing::assert;

fn parse_pos(n: i64) -> Option[i64] {
  if n > 0 { Some(n) } else { None }
}

fn check_even(n: i64) -> Result[String, String] {
  if n % 2 == 0 {
    Ok("even:{n}")
  } else {
    Err("odd:{n}")
  }
}

fn main() with(Console) {
  // 1. Type-directed get_or / get_or_else / and_then on Option and Result
  let opt_val = parse_pos(10)
    .and_then(|x| parse_pos(x + 5))
    .get_or(0);
  assert(opt_val == 15);

  let opt_short = parse_pos(-3)
    .and_then(|x| {
      Console::println("MUST_NOT_RUN");
      Some(x)
    })
    .get_or_else(|| 99);
  assert(opt_short == 99);

  let res_ok: Result[i64, String] = Ok(4);
  let res_chained = res_ok
    .and_then(|x| check_even(x * 2))
    .get_or_else(|e| "err:{e}");
  assert(res_chained == "even:8");

  let res_err: Result[i64, String] = Err("boom");
  let res_short = res_err
    .and_then(|x| {
      Console::println("MUST_NOT_RUN");
      check_even(x)
    })
    .get_or_else(|e| "caught:{e}");
  assert(res_short == "caught:boom");

  // 2. Type-directed len / is_empty across built-in collections including Grid
  let g = grid::new[i64](4, 3, 1);
  assert(len(g) == 12 && !is_empty(g));

  // 3. Type-directed to_string
  let ts = "{to_string(42)}:{to_string(true)}:{to_string((1, 2))}";
  assert(ts == "42:true:(1, 2)");

  // 4. Type-directed collect into Vec, Set, Map, Deque, and String (from char)
  let v: Vec[i64] = (1..=4).map(|x| x * 2).collect();
  let st: Set[i64] = [1, 2, 2, 3, 3, 3].collect();
  let mp: Map[i64, String] = (1..=3).map(|k| (k, "v{k}")).collect();
  let dq: Deque[i64] = (0..3).collect();
  let chars_str: String = string::chars("a-b-c").filter(|c| c != '-').collect();

  assert(len(v) == 4 && len(st) == 3 && len(mp) == 3 && len(dq) == 3);
  assert(map::get(mp, 2).get_or("") == "v2");
  assert(chars_str == "abc");

  Console::println("{opt_val}:{opt_short}:{res_chained}:{res_short}:{chars_str}");
}
"#;

    let stats = run_wasm_telemetry(src);
    assert_eq!(stats.exit_code, 0);

    // Dedicated zero-leak RC telemetry check for `and_then` / `get_or_else` / `to_string` / `collect`
    // on heap `String`s and built-in scalar-valued containers.
    let rc_src = r#"
use std::collections::deque::Deque;
use std::collections::grid::{self, Grid};
use std::collections::map::Map;
use std::collections::set::Set;
use std::testing::assert;

fn wrap_str(n: i64) -> Result[String, String] {
  if n > 0 { Ok("ok:{n}") } else { Err("bad:{n}") }
}

fn main() {
  let a = Some(10).and_then(|x| Some("v={x}")).get_or_else(|| "none");
  assert(a == "v=10");
  let b = wrap_str(4).and_then(|s| Ok("{s}!")).get_or_else(|e| e);
  assert(b == "ok:4!");
  let c = wrap_str(-2).and_then(|s| Ok("{s}!")).get_or_else(|e| "err:{e}");
  assert(c == "err:bad:-2");
  let s = to_string(12345);
  assert(s == "12345");
  let v: Vec[i64] = (1..=4).map(|x| x * 2).collect();
  let st: Set[i64] = [1, 2, 2, 3].collect();
  let mp: Map[i64, i64] = (1..=3).map(|k| (k, k * 10)).collect();
  let dq: Deque[i64] = (0..3).collect();
  let g = grid::new[i64](3, 2, 0);
  let cs: String = string::chars("a-b-c").filter(|ch| ch != '-').collect();
  assert(len(v) == 4 && len(st) == 3 && len(mp) == 3 && len(dq) == 3 && len(g) == 6 && cs == "abc");
}
"#;
    let rc_stats = run_wasm_telemetry(rc_src);
    assert_eq!(rc_stats.exit_code, 0);
    assert_eq!(
        rc_stats.live_allocs, 0,
        "type-directed static dispatch (and_then/get_or_else/to_string/collect) must leak zero heap objects"
    );

    let output = run_on_wasi_and_native("static_dispatch", src);
    assert_eq!(output, "15:99:even:8:caught:boom:abc");
}
