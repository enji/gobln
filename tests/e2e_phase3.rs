use std::process::Command;
use std::{fmt, fs};

use gobln::{
    IrModule, check_program, compile_tests_to_wasm, emit_wasm, format_diagnostics_json,
    lower_program, parse_source,
};
use gobln_ir::IrInst;
use gobln_syntax::ast::Item;
use gobln_syntax::diagnostic::{
    E0109_FORBIDDEN_CONSTRUCT, E0112_MISPLACED_DOC_COMMENT, E0113_MISPLACED_USE,
    E0303_UNSATISFIED_TRAIT_BOUND, E0501_TYPED_HOLE,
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

struct RunStats {
    exit_code: i32,
    alloc_count: i32,
    live_allocs: i32,
    ir: IrModule,
    wasm_bytes: Vec<u8>,
}

fn compile_and_run_with_telemetry(source: &str) -> RunStats {
    let ast = parse_source("phase3.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("phase3.gob", source, &ast)
        .unwrap_or_else(|diags| panic!("typeck failed:\n{}", format_diagnostics_json(&diags)));
    let ir = lower_program(&typed);
    let wasm_bytes = emit_wasm(&ir);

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
        .expect("_start export");
    let get_alloc_count = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .expect("__gob_alloc_count export");
    let get_live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs export");

    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => *code,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };

    let alloc_count = get_alloc_count
        .call(&mut store, ())
        .expect("read alloc_count");
    let live_allocs = get_live_allocs
        .call(&mut store, ())
        .expect("read live_allocs");

    RunStats {
        exit_code,
        alloc_count,
        live_allocs,
        ir,
        wasm_bytes,
    }
}

/// E2E 1: `derive(Eq, Ord, Hash, Show, Discriminant)` on `type` and `enum`,
/// and using derived types as keys in `Map` and `SortedMap`.
#[test]
fn e2e_phase3_derive_traits_and_map_sorted_map_keys() {
    let src = r#"#!/usr/bin/env -S gob run
use std::collections::map::Map;
use std::collections::sorted_map::SortedMap;
use std::testing::assert;

/// 2D integer coordinate with full derived element traits.
type Point = (x: i64, y: i64) derive(Eq, Ord, Hash, Show);

/// Zero-payload enum with derived traits and Discriminant.
enum Color derive(Eq, Ord, Hash, Show, Discriminant) {
  Red,
  Green,
  Blue,
}

fn main() {
  let p1: Point = (1, 2);
  let p2: Point = (1, 2);
  let p3: Point = (1, 5);
  let p4: Point = (3, 0);

  // Derived Eq & Ord
  let eq_ok = if p1 == p2 && p1 != p3 { 1 } else { 0 };
  let ord_ok = if p1 < p3 && p3 < p4 && Color::Red < Color::Blue { 2 } else { 0 };

  // Derived Discriminant & Show (`Show::show` and prelude `to_string`)
  let disc = Discriminant::discriminant(Color::Blue); // 2
  let show_ok = if to_string(p1) == "Point(x: 1, y: 2)" && Show::show(Color::Red) == "Color::Red" { 5 } else { 0 };

  // Derived Hash + Eq used as `Map[Point, i64]` key (distinct heap tuple `(1, 2)` must match!)
  let m: Map[Point, i64] = map::new()
    .(map::insert)((1, 2), 10)
    .(map::insert)((3, 0), 20);
  let m_hit = match map::get(m, (1, 2)) {
    Option::Some(v) -> v,
    Option::None -> 0,
  };
  let m_miss = match map::get(m, (9, 9)) {
    Option::Some(_) -> 100,
    Option::None -> 1,
  };

  // Derived Ord used as `SortedMap[Point, i64]` key
  let sm: SortedMap[Point, i64] = sorted_map::new()
    .(sorted_map::insert)((3, 0), 30)
    .(sorted_map::insert)((1, 5), 15)
    .(sorted_map::insert)((1, 2), 12);
  let sm_min = match sorted_map::min_key(sm) {
    Option::Some(min_p) -> min_p.x + min_p.y, // 1 + 2 = 3
    Option::None -> 0,
  };
  let sm_15 = match sorted_map::get(sm, (1, 5)) {
    Option::Some(v) -> v, // 15
    Option::None -> 0,
  };

  // 1 + 2 + 2 + 5 + 10 + 1 + 3 + 15 = 39
  assert(eq_ok + ord_ok + disc + show_ok + m_hit + m_miss + sm_min + sm_15 == 39);
}
"#;
    let stats = compile_and_run_with_telemetry(src);
    assert_eq!(stats.exit_code, 0);
}

/// E2E 2: Closed built-in traits, module-qualified helpers + dot-call chains, and type-directed
/// static dispatch for `collect` (with zero `DictCall` in IR).
#[test]
fn e2e_phase3_static_dispatch_collect_and_zero_dict_calls() {
    let src = r#"
use std::collections::deque::Deque;
use std::collections::map::Map;
use std::collections::set::Set;
use std::iter::{collect, fold};
use std::testing::assert;

/// Recursive binary tree of integers.
enum IntTree derive(Eq, Show) {
  Leaf(i64),
  Branch(IntTree, IntTree),
}

/// Custom collection wrapping a Vec.
type SumBag = (items: Vec[i64]) derive(Eq, Show);

fn tree_append(t: IntTree, out: Vec[i64]) -> Vec[i64] {
  match t {
    IntTree::Leaf(v) -> vec::push(out, v),
    IntTree::Branch(l, r) -> {
      let out1 = tree_append(l, out);
      tree_append(r, out1)
    },
  }
}

fn tree_to_vec(t: IntTree) -> Vec[i64] {
  let empty: Vec[i64] = vec::new();
  tree_append(t, empty)
}

fn bag_weight(b: SumBag) -> i64 {
  fold(b.items, 0, |acc, x| acc + x)
}

fn main() {
  let tree = IntTree::Branch(
    IntTree::Branch(IntTree::Leaf(2), IntTree::Leaf(3)),
    IntTree::Leaf(5),
  );
  // Chain custom helper into built-in `collect` with `guard` and static dispatch into Set/Deque/Map!
  let filtered: Vec[i64] = tree.tree_to_vec().collect(|x| {
    guard x > 2;
    x * 3
  });
  let bag: SumBag = (filtered,);
  let bag2: SumBag = ([1, 2, 3],);
  let s: Set[i64] = [1, 2, 2, 3].collect();
  let dq: Deque[i64] = [10, 20].collect();
  let m: Map[i64, i64] = [1, 2].map(|x| (x, x * 10)).collect();
  // bag_weight(bag) = 9 + 15 = 24; bag_weight(bag2) = 6; len(s) = 3; len(dq) = 2; map::get(m, 2) = 20
  assert(bag_weight(bag) * 2 + bag_weight(bag2) == 54);
  assert(len(s) == 3 && len(dq) == 2 && map::get(m, 2).get_or(0) == 20);
}
"#;
    let stats = compile_and_run_with_telemetry(src);
    assert_eq!(stats.exit_code, 0);

    // Verify concrete derived traits and type-directed dispatch emit ZERO dictionary calls (`DictCall`).
    let has_dict_call = stats.ir.functions.iter().any(|f| {
        f.blocks
            .iter()
            .flat_map(|b| &b.insts)
            .any(|i| matches!(i, IrInst::DictCall { .. }))
    });
    assert!(
        !has_dict_call,
        "closed built-in traits and type-directed static dispatch must emit zero DictCall instructions"
    );
}

/// E2E 3: Single-buffer string interpolation `"..."` (with `\{`/`\}` escapes)
/// and O(N) FBIP in-place `string.with_capacity` + `string.append` + `string.push_char` + `string.join`.
#[test]
fn e2e_phase3_string_interpolation_and_fbip_string_building() {
    // Part A: Interpolation + Show + escapes + string.push_char + string.join
    let src = r#"
use std::testing::assert;

type Item = (id: i64, active: bool) derive(Show);

fn main() {
  let it: Item = (7, true);
  let msg = "Item \{ok\}: {it} score={10 + 5}";
  let expected = "Item \{ok\}: Item(id: 7, active: true) score=15";
  let interp_ok = if msg == expected { 10 } else { 0 };

  let pushed = string::with_capacity(16)
    .(string::push_char)('g')
    .(string::push_char)('o')
    .(string::push_char)('b');
  let push_ok = if pushed == "gob" { 20 } else { 0 };

  let joined = string::join(["a", "b", "c"], "-");
  let std_joined = string::join(["x", "y"], "+");
  let join_ok = if joined == "a-b-c" && std_joined == "x+y" { 30 } else { 0 };

  // 10 + 20 + 30 = 60
  assert(interp_ok + push_ok + join_ok == 60);
}
"#;
    let stats = compile_and_run_with_telemetry(src);
    assert_eq!(stats.exit_code, 0);

    // Part B: Direct FBIP proof for `fold` + `string.with_capacity` + `string.append`!
    // Pre-allocating capacity 64 and appending 10 chunks of "ab" (20 bytes total)
    // MUST perform ONLY 2 total heap allocations (16B header + 64B data buffer) with ZERO realloc/CoW!
    let fbip_str_src = r#"
use std::testing::assert;

fn main() {
  let built = fold(0..10, string::with_capacity(64), |acc, _| string::append(acc, "ab"));
  assert(string::len(built) == 20);
}
"#;
    let fbip_stats = compile_and_run_with_telemetry(fbip_str_src);
    assert_eq!(fbip_stats.exit_code, 0);
    assert_eq!(
        fbip_stats.alloc_count, 2,
        "10 unique string::append calls inside fold must mutate in-place with ONLY 2 total allocs (header + buffer)"
    );
    assert_eq!(
        fbip_stats.live_allocs, 0,
        "dynamic String must be deterministically freed"
    );
}

/// E2E 4: Typed Holes (`?hole`) JSON diagnostics include `expected` and matching `suggestions`.
#[test]
fn e2e_phase3_typed_hole_json_diagnostics() {
    let src = r#"
type Point = (x: i64, y: i64);

fn origin() -> Point {
  (0, 0)
}

fn shift(p: Point, dx: i64) -> Point {
  (p.x + dx, p.y)
}

fn unrelated() -> bool {
  true
}

fn compute(base: Point, n: i64) -> Point {
  let fallback: Point = (1, 1);
  let flag: bool = false;
  ?next_point
}
"#;
    let ast = parse_source("hole.gob", src).expect("parse ok");
    let diags = check_program("hole.gob", src, &ast).expect_err("must report typed hole");
    let json_str = format_diagnostics_json(&diags);
    let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid JSON");
    let first = &parsed[0];
    assert_eq!(first["error_code"], E0501_TYPED_HOLE);
    assert_eq!(first["expected"], "Point");
    let suggestions: Vec<String> = first["suggestions"]
        .as_array()
        .expect("suggestions array present in JSON")
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(
        suggestions.iter().any(|s| s == "base: Point"),
        "got {suggestions:?}"
    );
    assert!(
        suggestions.iter().any(|s| s == "fallback: Point"),
        "got {suggestions:?}"
    );
    assert!(
        suggestions.iter().any(|s| s == "origin() -> Point"),
        "got {suggestions:?}"
    );
    assert!(
        suggestions
            .iter()
            .any(|s| s == "shift(p: Point, dx: i64) -> Point"),
        "got {suggestions:?}"
    );
    assert!(
        !suggestions.iter().any(|s| s.contains("flag")),
        "non-matching var excluded"
    );
    assert!(
        !suggestions.iter().any(|s| s.contains("unrelated")),
        "non-matching fn excluded"
    );
}

/// E2E 5: `gob test` executes in-file `test "..." { ... }` blocks (accessing private fns)
/// AND `gob build` / `lower_program` completely eliminates `test` code via Reachability DCE!
#[test]
fn e2e_phase3_gob_test_cli_and_test_dce_in_build() {
    let src = r#"use std::testing::{assert, assert_eq};

type Counter = (n: i64) derive(Eq, Show);

/// Private helper only used in production and tests.
fn secret_double(x: i64) -> i64 {
  x * 2
}

/// Helper used ONLY by tests (must be pruned from `gob build`!).
fn test_only_helper(x: i64) -> i64 {
  x + 100
}

fn main() {
  assert(secret_double(21) == 42);
}

test "private helper and assert_eq on derived type" {
  let c1: Counter = (secret_double(5),);
  let c2: Counter = (10,);
  assert(c1 == c2);
  assert_eq(c1, c2);
  assert_eq(test_only_helper(7), 107);
}

test "string interpolation assertion" {
  let n = 42;
  assert_eq("answer={n}", "answer=42");
}
"#;

    // 1. Verify production build (`lower_program`) prunes ALL `test` blocks and `test_only_helper`!
    let stats = compile_and_run_with_telemetry(src);
    assert_eq!(stats.exit_code, 0);
    assert!(
        stats.ir.tests.is_empty(),
        "production IR must contain 0 tests"
    );
    let fn_names: Vec<&str> = stats.ir.functions.iter().map(|f| f.name.as_str()).collect();
    assert!(
        !fn_names.iter().any(|n| n.starts_with("__gob_test_")),
        "production IR must not contain test functions: {fn_names:?}"
    );
    assert!(
        !fn_names.contains(&"test_only_helper"),
        "test-only helper must be pruned by Reachability DCE: {fn_names:?}"
    );
    let prod_engine = Engine::default();
    let prod_mod = Module::new(&prod_engine, &stats.wasm_bytes).unwrap();
    assert!(
        !prod_mod
            .exports()
            .any(|e| e.name().starts_with("__gob_test_")),
        "production .wasm must not export test functions"
    );

    // 2. Verify test build (`compile_tests_to_wasm`) exports both tests and validates!
    let (test_ir, test_wasm) = compile_tests_to_wasm("unit.gob", src).expect("test compile ok");
    assert_eq!(test_ir.tests.len(), 2);
    wasmparser::Validator::new()
        .validate_all(&test_wasm)
        .expect("test .wasm must validate");

    // 3. Execute actual `gob test` CLI binary (both passing JSON report and failing assertion)!
    let tmp_dir = std::env::temp_dir().join("gobln_phase3_cli_test");
    let _ = fs::create_dir_all(&tmp_dir);
    let pass_file = tmp_dir.join("pass_suite.gob");
    fs::write(&pass_file, src).expect("write temp gob file");

    let gob_bin = std::env::current_dir().unwrap().join("target/debug/gob");
    // Build `gob` binary if not built yet in this test run
    let build_status = Command::new("cargo")
        .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
        .status()
        .expect("build gob bin");
    assert!(build_status.success());

    let output = Command::new(&gob_bin)
        .args(["test", pass_file.to_str().unwrap(), "--error-format=json"])
        .output()
        .expect("run gob test");
    assert!(
        output.status.success(),
        "gob test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .expect("gob test --error-format=json must output valid JSON");
    assert_eq!(report["passed"], 2);
    assert_eq!(report["failed"], 0);
    assert_eq!(report["target"], "native");

    // Verify failing assertion reports failure and exits non-zero
    let fail_file = tmp_dir.join("fail_suite.gob");
    fs::write(
        &fail_file,
        "use std::testing::{assert_eq};\ntest \"intentional fail\" { assert_eq(1, 2); }\n",
    )
    .expect("write fail file");
    let fail_out = Command::new(&gob_bin)
        .args(["test", fail_file.to_str().unwrap(), "--error-format=json"])
        .output()
        .expect("run failing gob test");
    assert!(
        !fail_out.status.success(),
        "failing test must exit non-zero"
    );
    let fail_report: serde_json::Value =
        serde_json::from_slice(&fail_out.stdout).expect("valid JSON");
    assert_eq!(fail_report["passed"], 0);
    assert_eq!(fail_report["failed"], 1);

    // Verify directory discovery runs `.gob` files and ignores legacy `.gobln` files
    let dir_discover = tmp_dir.join("discover");
    let _ = fs::create_dir_all(&dir_discover);
    fs::write(
        dir_discover.join("ok.gob"),
        "use std::testing::{assert_eq};\ntest \"discovered gob\" { assert_eq(1, 1); }\n",
    )
    .expect("write ok.gob");
    fs::write(
        dir_discover.join("ignored.gobln"),
        "use std::testing::{assert_eq};\ntest \"ignored gobln\" { assert_eq(1, 2); }\n",
    )
    .expect("write ignored.gobln");
    let dir_out = Command::new(&gob_bin)
        .args([
            "test",
            dir_discover.to_str().unwrap(),
            "--error-format=json",
        ])
        .output()
        .expect("run gob test on directory");
    assert!(
        dir_out.status.success(),
        "gob test <dir> must discover `.gob` and ignore `.gobln`:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&dir_out.stdout),
        String::from_utf8_lossy(&dir_out.stderr)
    );
    let dir_report: serde_json::Value =
        serde_json::from_slice(&dir_out.stdout).expect("valid JSON");
    assert_eq!(dir_report["passed"], 1);
    assert_eq!(dir_report["failed"], 0);

    let _ = fs::remove_dir_all(&tmp_dir);
}

/// E2E 6: Strict syntax rules (no `/* */`, no in-block `use`, no reassignment `x = ...`,
/// no `mut`/`var`/`const`, no floating `///`) + trait coherence errors.
#[test]
fn e2e_phase3_strict_syntax_and_coherence_diagnostics() {
    // Valid doc comments attach to AST metadata
    let valid_doc = r#"/// Adds one.
fn inc(x: i64) -> i64 {
  let y = x;
  let y = y + 1;
  y
}
"#;
    let prog =
        parse_source("doc.gob", valid_doc).expect("valid doc comment + shadowing must parse");
    if let Item::Fn(f) = &prog.items[0] {
        assert_eq!(f.doc.as_deref(), Some("Adds one."));
    } else {
        panic!("expected Fn item");
    }

    let parse_error_cases = [
        (
            "/* block comment */ fn f() -> i64 { 0 }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        (
            "fn f() -> i64 { use std::collections::vec::{fold}; 0 }",
            E0113_MISPLACED_USE,
        ),
        (
            "fn f() -> i64 { 0 }\nuse std::collections::vec::{fold};",
            E0113_MISPLACED_USE,
        ),
        (
            "fn f() -> i64 { let x = 1; x = 2; x }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        ("fn f() -> i64 { mut x = 1; x }", E0109_FORBIDDEN_CONSTRUCT),
        (
            "trait Foo { fn bar(x: Self) -> i64; }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        (
            "impl Point { fn f(p: Point) -> i64 { p.x } }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        (
            "fn f() -> i64 { for x in xs { x } }",
            E0109_FORBIDDEN_CONSTRUCT,
        ),
        (
            "/// floating doc\n\nfn f() -> i64 { 0 }",
            E0112_MISPLACED_DOC_COMMENT,
        ),
        (
            "fn f() -> i64 {\n  /// inner doc\n  0\n}",
            E0112_MISPLACED_DOC_COMMENT,
        ),
    ];
    for (src, code) in parse_error_cases {
        let errs =
            parse_source("bad.gob", src).expect_err(&format!("expected parse error for `{src}`"));
        assert!(
            errs.iter().any(|e| e.error_code == code),
            "for `{src}`, expected {code}, got {errs:?}"
        );
    }

    let type_error_cases = [
        (
            "use std::collections::map::Map;\ntype Raw = (x: i64);\nfn f() -> usize { let m: Map[Raw, i64] = map::new(); len(m) }",
            E0303_UNSATISFIED_TRAIT_BOUND,
        ),
        (
            "fn f[T: Iterable](x: T) -> T { x }",
            E0303_UNSATISFIED_TRAIT_BOUND,
        ),
        (
            "impl Eq for i64 { fn eq(a: i64, b: i64) -> bool { a == b } }",
            gobln_syntax::diagnostic::E0306_BUILTIN_IMPL_TARGET,
        ),
    ];
    for (src, code) in type_error_cases {
        let ast = parse_source("bad_ty.gob", src).expect("should parse");
        let errs = check_program("bad_ty.gob", src, &ast)
            .expect_err(&format!("expected type error for `{src}`"));
        assert!(
            errs.iter().any(|e| e.error_code == code),
            "for `{src}`, expected {code}, got {errs:?}"
        );
    }
}
