use std::fmt;

use gobln::{compile_to_wasm, format_diagnostics_json};
use gobln_syntax::diagnostic::{
    E0103_INVALID_LITERAL, E0109_FORBIDDEN_CONSTRUCT, E0110_EMPTY_EFFECT_CLAUSE,
    E0111_NON_CANONICAL_UNIT_PARAM, E0114_NON_CANONICAL_UNIT_RETURN, E0201_EFFECT_MISMATCH,
    E0202_TYPE_MISMATCH, E0205_NON_EXHAUSTIVE_MATCH, E0209_INVALID_CONVERSION, E0501_TYPED_HOLE,
};
use wasmtime::{Caller, Engine, Linker, Module, Store};

#[derive(Debug)]
struct ProcExit(i32);

impl fmt::Display for ProcExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

/// Compiles Gobln (`.gob`) source to `.wasm`, validates with `wasmparser`, runs `_start` under
/// `wasmtime` with a WASI Preview 1 `proc_exit` host function, and returns the exit code.
fn compile_and_run_wasmtime(source: &str) -> i32 {
    let wasm_bytes = compile_to_wasm("test.gob", source).unwrap_or_else(|diags| {
        panic!(
            "compilation failed unexpectedly:\n{}",
            format_diagnostics_json(&diags)
        )
    });

    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("emitted .wasm binary must pass wasmparser validation");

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
            |_caller: Caller<'_, ()>,
             _fd: i32,
             _iovs: i32,
             _iovs_len: i32,
             _nwritten: i32|
             -> i32 { 0 },
        )
        .expect("register fd_write");

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate Wasm module");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start export must exist");

    match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => *code,
            None => panic!("wasmtime execution trapped unexpectedly: {err:?}"),
        },
    }
}

#[test]
fn e2e_shebang_use_bidirectional_tuples_convert_and_match() {
    let src = r#"#!/usr/bin/env -S gob run
    use std::collections::map::Map;
    use std::collections::vec::{collect, fold};
    use std::sys::Sys;
    use net::http::Client as HttpClient;

    type Point = (x: i64, y: i64) derive(Eq, Ord, Show);
    type Velocity = (dx: i64, dy: i64) derive(Eq, Show);

    enum Command derive(Eq, Show) {
      Quit,
      Move(x: i64, y: i64),
      Jump(Point),
    }

    fn origin() -> Point {
      (1, 2)
    }

    fn shift(p: Point, v: Velocity) -> Point {
      (p.x + v.dx, p.y + v.dy)
    }

    fn eval(cmd: Command) -> i64 {
      match cmd {
        Command::Quit -> 0,
        Command::Move(dx, dy) -> dx + dy,
        Command::Jump((x, y)) -> x * 2 + y,
      }
    }

    fn main() with(Sys) {
      let base: Point = (3, 4);
      let vel: Velocity = retag[Velocity](base);
      let moved = shift((10, 5), vel);
      let raw: (i64, i64) = retag[(i64, i64)](moved);
      let o = origin();
      let a = eval(Command::Jump((raw.0, raw.1)));
      let b = eval(Command::Move(o.0, o.1));
      let c = eval(Command::Quit);
      let total = a + b + c + 4;
      match narrow[i32](total) {
        Option::Some(code) -> Sys::exit(code),
        Option::None -> Sys::exit(1),
      }
    }
  "#;
    // base=(3,4) -> vel=(3,4); shift((10,5),(3,4))=(13,9); raw=(13,9);
    // Jump((13,9))=13*2+9=35; Move(1,2)=3; Quit=0; 35 + 3 + 0 + 4 = 42
    assert_eq!(compile_and_run_wasmtime(src), 42);
}

#[test]
fn e2e_defaults_option_auto_lift_arrays_and_pipeline() {
    let src = r#"
    use std::sys::Sys;

    type OptSpec = (short: Option[char] = None, weight: i64 = 10);

    fn add(a: i64, b: i64) -> i64 {
      a + b
    }

    fn double(x: i64) -> i64 {
      x * 2
    }

    fn get_or_default(o: Option[i64], fallback: i64) -> i64 {
      match o {
        Option::Some(v) -> v,
        Option::None -> fallback,
      }
    }

    fn main() with(Sys) {
      let s1: OptSpec = ();
      let s2: OptSpec = ('v',);
      let lifted: Option[i64] = 5;
      let arr = [2, 4, 6];
      let vec: Vec[i64] = [1, 3, 5];
      let flag_bonus = match s2.short {
        Some('v') -> 7,
        Some(_) -> 0,
        None -> 0,
      };
      let total = get_or_default(lifted, 0).add(arr[2]).double().add(vec[1]).add(s1.weight).add(flag_bonus);
      match narrow[i32](total) {
        Option::Some(code) -> Sys::exit(code),
        Option::None -> Sys::exit(1),
      }
    }
  "#;
    // lifted=5; 5.add(6) = 11.double() = 22.add(3) = 25.add(10) = 35.add(7) = 42
    assert_eq!(compile_and_run_wasmtime(src), 42);
}

#[test]
fn e2e_widen_and_narrow_primitives() {
    let src = r#"
    use std::sys::Sys;

    fn narrow_i32_or(x: i64, fallback: i32) -> i32 {
      match narrow[i32](x) {
        Option::Some(v) -> v,
        Option::None -> fallback,
      }
    }

    fn narrow_f64_or(x: f64, fallback: i64) -> i64 {
      match narrow[i64](x) {
        Option::Some(v) -> v,
        Option::None -> fallback,
      }
    }

    fn main() with(Sys) {
      let w1: i64 = widen[i64](15i32);
      let w2: f64 = widen[f64](2.5f32) + widen[f64](10i32);
      let ok_i32: i32 = narrow_i32_or(20, 99i32);
      let oob_i32: i32 = narrow_i32_or(5000000000, 7i32);
      let ok_f64: i64 = narrow_f64_or(w2, 0);
      let oob_f64: i64 = narrow_f64_or(1.0e30, 0);
      let res = w1 + widen[i64](ok_i32) + widen[i64](oob_i32) + ok_f64 + oob_f64 - 12;
      Sys::exit(narrow_i32_or(res, 1i32))
    }
  "#;
    // w1=15, w2=12.5 -> ok_f64=12, ok_i32=20, oob_i32=7, oob_f64=0 -> 15+20+7+12+0-12 = 42
    assert_eq!(compile_and_run_wasmtime(src), 42);
}

#[test]
fn e2e_zero_payload_enum_and_ranges() {
    let src = r#"
    use std::sys::Sys;

    enum Direction derive(Eq, Show, Discriminant) {
      North,
      South,
      East,
      West,
    }

    fn step_value(d: Direction) -> i64 {
      match d {
        Direction::North -> 10,
        Direction::South -> 20,
        Direction::East -> 5,
        Direction::West -> 7,
      }
    }

    fn main() with(Sys) {
      let r1 = 0..10;
      let r2 = 1..=5;
      let total = step_value(Direction::North)
        + step_value(Direction::South)
        + step_value(Direction::East)
        + step_value(Direction::West);
      match narrow[i32](total) {
        Option::Some(code) -> Sys::exit(code),
        Option::None -> Sys::exit(1),
      }
    }
  "#;
    assert_eq!(compile_and_run_wasmtime(src), 42);
}

#[test]
fn e2e_recursive_enum_and_f32_f64() {
    let src = r#"
    use std::sys::Sys;

    enum List {
      Cons(head: i64, tail: List),
      Nil,
    }

    fn sum_list(xs: List) -> i64 {
      match xs {
        List::Nil -> 0,
        List::Cons(head, tail) -> head + sum_list(tail),
      }
    }

    fn main() with(Sys) {
      let xs = List::Cons(10, List::Cons(20, List::Cons(12, List::Nil)));
      let s = sum_list(xs);
      let f: f32 = 1.5 + 2.5;
      let d: f64 = widen[f64](f);
      let res = if d == 4.0 && !(s < 0) { s } else { 0 };
      match narrow[i32](res) {
        Option::Some(code) -> Sys::exit(code),
        Option::None -> Sys::exit(1),
      }
    }
  "#;
    assert_eq!(compile_and_run_wasmtime(src), 42);
}

#[test]
fn e2e_json_diagnostics_for_gobln_spec() {
    let forbidden_cases = [
        (
            "enum Color { Red } fn f() -> i64 { Color::Red as i64 }",
            E0209_INVALID_CONVERSION,
        ),
        (
            "fn f() -> i64 { Option.Some(1) }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        ("use std::collections::vec.*;", E0109_FORBIDDEN_CONSTRUCT),
        ("fn f() -> i64 { range(0, 10) }", E0109_FORBIDDEN_CONSTRUCT),
        (
            "type P = (x: i64, y: i64); fn f() -> P { P { x: 1, y: 2 } }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        (
            "fn f() -> i64 { let _p = (x: 1, y: 2); 0 }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        ("enum E { Bad { x: i64 } }", E0109_FORBIDDEN_CONSTRUCT),
        ("fn f() -> i64 with() { 1 }", E0110_EMPTY_EFFECT_CLAUSE),
        (
            "fn f() -> i64 with { Console } { 1 }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        (
            "fn f() -> i64 { while true { 1 } }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        ("fn f() -> i64 { break }", E0109_FORBIDDEN_CONSTRUCT),
        ("fn f(_: ()) -> i64 { 1 }", E0111_NON_CANONICAL_UNIT_PARAM),
        ("fn f() -> () { }", E0114_NON_CANONICAL_UNIT_RETURN),
        ("fn f() -> f64 { 0. }", E0103_INVALID_LITERAL),
        ("fn f() -> f64 { .5 }", E0103_INVALID_LITERAL),
    ];
    for (src, code) in forbidden_cases {
        let errs =
            compile_to_wasm("bad.gob", src).expect_err(&format!("expected error for `{src}`"));
        let json = format_diagnostics_json(&errs);
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(parsed[0]["error_code"], code, "failed on `{src}`");
    }

    // Nominal separation
    let src_nominal = r#"
    type Point = (x: i64, y: i64);
    type Velocity = (dx: i64, dy: i64);
    fn take_v(v: Velocity) -> i64 { v.dx }
    fn check_nom() -> i64 {
      let p: Point = (1, 2);
      take_v(p)
    }
  "#;
    let err_nom = compile_to_wasm("nom.gob", src_nominal).unwrap_err();
    assert_eq!(err_nom[0].error_code, E0202_TYPE_MISMATCH);

    // Invalid retag
    let src_bad_conv = r#"
    type A = (x: i64, y: i64);
    type B = (x: i32, y: i64);
    fn check_conv() -> i64 {
      let a: A = (1, 2);
      let b = retag[B](a);
      b.y
    }
  "#;
    let err_conv = compile_to_wasm("conv.gob", src_bad_conv).unwrap_err();
    assert_eq!(err_conv[0].error_code, E0209_INVALID_CONVERSION);

    // Non-exhaustive Option match
    let src_opt = r#"
    fn f(x: i64) -> i32 {
      match narrow[i32](x) {
        Option::Some(v) -> v,
      }
    }
  "#;
    let err_opt = compile_to_wasm("opt.gob", src_opt).unwrap_err();
    assert_eq!(err_opt[0].error_code, E0205_NON_EXHAUSTIVE_MATCH);
    assert!(err_opt[0].hint.as_deref().unwrap().contains("Option::None"));

    // Typed hole
    let src_hole = r#"
    fn compute(a: i64, b: bool) -> i64 {
      ?todo
    }
  "#;
    let errs_hole = compile_to_wasm("hole.gob", src_hole).unwrap_err();
    assert_eq!(errs_hole[0].error_code, E0501_TYPED_HOLE);
    assert_eq!(errs_hole[0].expected.as_deref(), Some("i64"));
    assert!(errs_hole[0].hint.as_deref().unwrap().contains("a: i64"));

    // Effect mismatch
    let src_eff = r#"
    fn load_user(id: u64) -> u64 with(Database, Failed[i32]) {
      id
    }
    fn pure_fn(id: u64) -> u64 {
      load_user(id)
    }
  "#;
    let err_eff = compile_to_wasm("eff.gob", src_eff).unwrap_err();
    assert_eq!(err_eff[0].error_code, E0201_EFFECT_MISMATCH);
    assert_eq!(
        err_eff[0].ast_path,
        "module/fn:pure_fn/block/call:load_user"
    );
    assert_eq!(
        err_eff[0].actual.as_deref(),
        Some("with(Database, Failed[i32])")
    );
}
