//! Tests for deferred integer literal inference (`TyVarOrigin::IntLit`).
//!
//! Covers contextual `usize` unification, closure-param back-propagation,
//! cross-statement `let`, nested range arithmetic, deferred `Show`/interpolation,
//! union-find positive/negative bound merging, signed MIN folding (Core Wasm safe),
//! deterministic `i64` defaulting, negative-on-unsigned rejection, non-integer
//! unification rejection, mixed concrete rejection, `as` casts, and WASI/Native
//! dual-backend zero-leak parity.

use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, emit_wasm, format_diagnostics_json, lower_program, parse_source};
use gobln_syntax::diagnostic::{
    E0103_INVALID_LITERAL, E0109_FORBIDDEN_CONSTRUCT, E0202_TYPE_MISMATCH,
};
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_intlit_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gobln-runtime");
        assert!(rt.success());
        let cli = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gob");
        assert!(cli.success());
        manifest_dir.join("target/debug/gob")
    })
}

fn check_ok(src: &str) {
    let ast =
        parse_source("ok.gob", src).unwrap_or_else(|e| panic!("parse failed for:\n{src}\n{e:?}"));
    let typed = check_program("ok.gob", src, &ast)
        .unwrap_or_else(|e| panic!("typeck failed for:\n{src}\n{}", format_diagnostics_json(&e)));
    // Sanity: ensure zero `Ty::Var` leaked anywhere into TypedProgram by lowering to IR.
    let _ir = lower_program(&typed);
}

fn expect_err(src: &str, expected_code: &str) {
    let ast = match parse_source("bad.gob", src) {
        Ok(a) => a,
        Err(diags) => {
            assert!(
                diags.iter().any(|d| d.error_code == expected_code),
                "expected `{expected_code}` from parser for:\n{src}\ngot:\n{}",
                format_diagnostics_json(&diags)
            );
            return;
        }
    };
    let diags = check_program("bad.gob", src, &ast).expect_err(&format!(
        "expected `{expected_code}` from typeck for:\n{src}"
    ));
    assert!(
        diags.iter().any(|d| d.error_code == expected_code),
        "expected `{expected_code}` for:\n{src}\ngot:\n{}",
        format_diagnostics_json(&diags)
    );
}

#[derive(Debug)]
struct ProcExit(i32);

impl fmt::Display for ProcExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

fn run_wasm_zero_leaks(source: &str) -> i32 {
    let ast = parse_source("wasm.gob", source).expect("parse ok");
    let typed = check_program("wasm.gob", source, &ast)
        .unwrap_or_else(|d| panic!("{}", format_diagnostics_json(&d)));
    let ir = lower_program(&typed);
    let wasm_bytes = emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("valid wasm");

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("load wasm");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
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
        .expect("fd_write");

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let get_live = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => *code,
            None => panic!("wasm trapped: {err:?}"),
        },
    };
    let live = get_live.call(&mut store, ()).expect("live_allocs");
    assert_eq!(live, 0, "expected zero RC leaks, found {live}");
    assert_eq!(exit_code, 0);
    exit_code
}

fn run_both_targets(tag: &str, source: &str) -> String {
    let dir = fresh_temp_dir(tag);
    let path = dir.join(format!("{tag}.gob"));
    fs::write(&path, source).expect("write source");
    let gob = gob_binary();
    let mut outs = Vec::new();
    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args([
                "exec",
                "--no-cache",
                "--target",
                target,
                path.to_str().unwrap(),
            ])
            .output()
            .expect("run gob");
        assert!(
            out.status.success(),
            "target {target} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        outs.push(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    assert_eq!(outs[0], outs[1], "wasi and native outputs must match");
    let _ = fs::remove_dir_all(&dir);
    outs.remove(0)
}

#[test]
fn positive_intlit_contextual_inference_cases() {
    // 1. Contextual usize, closure back-prop, cross-statement `let`, nested range arithmetic.
    check_ok(
        r#"
    type Body = (mass: f64);

    fn f(bodies: Vec[Body], xs: Vec[f64]) -> f64 {
      let a = (0..bodies.len()).fold(0.0, |acc, i| acc + bodies[i].mass);
      let b = (0..5).fold(0.0, |acc, i| acc + bodies[i].mass);
      let n = 5;
      let c = (0..n).fold(0.0, |acc, i| match vec::get(xs, i) {
        Option::Some(v) -> acc + v,
        Option::None -> acc,
      });
      let m = len(bodies);
      let d = (0..m).fold(0.0, |e0, i| {
        ((i + 1)..m).fold(e0, |e1, j| e1 + bodies[i].mass + bodies[j].mass)
      });
      a + b + c + d
    }
    "#,
    );

    // 2. Default i64 determinism + signed negative range + `as` cast + merged in-range i64.
    check_ok(
        r#"
    use std::collections::map::Map;

    fn defaults(c: bool) -> i64 {
      let _mv: Map[String, Vec[i64]] =
        (0..25).fold(map::new[String, Vec[i64]](), |m, i| map::insert(m, "vk_{i}", [i, i + 1]));
      let x = 0;
      let _s = to_string(x);
      let neg_sum = ((-5)..5).sum();
      let merged_ok = if c { 300 } else { 10 };
      let _f: f64 = 5 as f64;
      let y = 5;
      let _f2: f64 = y as f64;
      neg_sum + merged_ok
    }
    "#,
    );

    // 3. No premature Show/interpolation lock, plus `-0` non-negative allowed for unsigned.
    check_ok(
        r#"
    type Body = (mass: f64);

    fn show_and_idx(bodies: Vec[Body]) -> String {
      let _z: usize = -0;
      (0..5).fold("", |acc, i| "{acc}{i}:{bodies[i].mass}")
    }
    "#,
    );

    // 4. Unbound `IntLit` vars merged inside branches stay i64 cleanly, and `UnaryOp::Neg` preserves MIN.
    check_ok(
        r#"
    fn mins() -> (i32, i64) {
      let a = -2147483648;
      let b: i32 = a;
      let c = -9223372036854775808;
      let d: i64 = c;
      (b, d)
    }
    "#,
    );
}

#[test]
fn negative_intlit_bounds_and_type_mismatch_cases() {
    // Merged bounds: both branch orders must catch `300` overflowing `u8`.
    expect_err(
        "fn f(c: bool) -> u8 { let a = 300; let b = 10; if c { a } else { b } }",
        E0103_INVALID_LITERAL,
    );
    expect_err(
        "fn f(c: bool) -> u8 { let a = 10; let b = 300; if c { a } else { b } }",
        E0103_INVALID_LITERAL,
    );
    expect_err(
        "fn f(c: bool) -> u8 { if c { 300 } else { 10 } }",
        E0103_INVALID_LITERAL,
    );
    expect_err(
        "fn f(c: bool) -> u8 { if c { 10 } else { 300 } }",
        E0103_INVALID_LITERAL,
    );
    expect_err(
        "fn f(c: bool) -> i32 { let a = -2147483649; let b = 1; if c { a } else { b } }",
        E0103_INVALID_LITERAL,
    );
    expect_err(
        "fn f(c: bool) -> i32 { if c { -2147483649 } else { 1 } }",
        E0103_INVALID_LITERAL,
    );

    // Negative literal unified with unsigned / `usize` must fail.
    expect_err(
        "fn f(bodies: Vec[f64]) -> usize { ((-1)..bodies.len()).sum() }",
        E0103_INVALID_LITERAL,
    );
    expect_err(
        "fn f(c: bool, bodies: Vec[f64]) -> f64 { let a = if c { -1 } else { 5 }; (0..a).fold(0.0, |acc, i| acc + bodies[i]) }",
        E0103_INVALID_LITERAL,
    );

    // Non-integer unification rejected with E0202.
    expect_err(
        "fn f() -> bool { let x = 5; let b: bool = x; b }",
        E0202_TYPE_MISMATCH,
    );

    // Mixed concrete types still rejected with E0202.
    expect_err(
        "fn f() { let a: i64 = 0; let b: usize = 5; let _ = a..b; }",
        E0202_TYPE_MISMATCH,
    );
    expect_err(
        "fn f(xs: Vec[i64]) -> i64 { let k: i64 = 1; xs[k] }",
        E0202_TYPE_MISMATCH,
    );

    // Forbidden `range(0, 5)` stays rejected.
    expect_err("fn f() { let _ = range(0, 5); }", E0109_FORBIDDEN_CONSTRUCT);
}

#[test]
fn dual_backend_intlit_interp_min_values_and_zero_leaks() {
    let src = r#"
    use std::io::Console;
    use std::testing::assert_eq;

    type Body = (mass: f64);

    fn main() with(Console) {
      let bodies: Vec[Body] = [Body(1.0), Body(2.0), Body(3.0), Body(4.0), Body(5.0)];
      let rendered = (0..5).fold("", |acc, i| "{acc}{i}:{bodies[i].mass};");
      let neg_sum = ((-5)..5).sum();

      let a = -2147483648;
      let imin32: i32 = a;
      let c = -9223372036854775808;
      let imin64: i64 = c;

      let xs: Vec[i64] = [10, 20, 30, 40, 50];
      let n = 5;
      let xsum = (0..n).fold(0, |acc, i| match vec::get(xs, i) {
        Option::Some(v) -> acc + v,
        Option::None -> acc,
      });

      assert_eq(neg_sum, -5);
      assert_eq(xsum, 150);
      Console::println("{rendered}|{neg_sum}|{imin32}|{imin64}|{xsum}");
    }
  "#;
    let out = run_both_targets("intlit_runtime", src);
    assert_eq!(
        out,
        "0:1.0;1:2.0;2:3.0;3:4.0;4:5.0;|-5|-2147483648|-9223372036854775808|150"
    );
    run_wasm_zero_leaks(src);
}
