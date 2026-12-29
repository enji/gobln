//! End-to-end tests for Task 05:
//! 1. Nominal `type` record constructors (positional, declaration-order named, defaults, generics)
//!    and named-field `enum` variants vs rejected forms (`(x: 1, y: 2)`, `Point { ... }`, out-of-order,
//!    unnamed enum variant labels, regular function labels).
//! 2. First-argument type-directed static dispatch for same-module and selectively imported user
//!    functions (`use math.vec3.{Vec3, scale, add}; use math.vec2.{Vec2, scale, add};`).
//! 3. HTML DSL with `std.html` `enum Attr` and zero-heap stack-allocated `Array[Attr, N]` literals.
//! 4. Closed `Numeric` (`%` on ints & floats) and unified `f32`/`f64` total order (`Eq`/`Ord`/`Hash`,
//!    `Ordering`, `Map[f64, String]`/`Set[f64]`/`SortedMap[f64, String]`, `float.is_nan`/`is_finite`/`ieee_eq`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, format_diagnostics_json, lower_program, parse_source};
use gobln_ir::IrInst;
use gobln_syntax::diagnostic::{
    E0109_FORBIDDEN_CONSTRUCT, E0202_TYPE_MISMATCH, E0204_DUPLICATE_DEFINITION, E0207_INVALID_FIELD,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_task05_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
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

fn run_file_on_wasi_and_native(path: &std::path::Path) -> String {
    let gob = gob_binary();
    let mut outputs = Vec::new();
    for target in ["wasi", "native"] {
        let out = Command::new(gob)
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
    outputs.remove(0)
}

fn run_source_on_wasi_and_native(tag: &str, source: &str) -> String {
    let dir = fresh_temp_dir(tag);
    let path = dir.join(format!("{tag}.gob"));
    fs::write(&path, source).expect("write source");
    let out = run_file_on_wasi_and_native(&path);
    let _ = fs::remove_dir_all(&dir);
    out
}

#[test]
fn nominal_record_constructors_named_variants_and_diagnostics() {
    let src = r#"
use std::testing::assert;

type Vec3 = (x: f64, y: f64, z: f64) derive(Eq, Show);
type ParseErr = (msg: String) derive(Eq, Show);
type OptSpec = (short: Option[char] = None, help: String = "") derive(Eq, Show);
type Pair[A, B] = (first: A, second: B);

enum Command derive(Eq, Show) {
  Move(x: i64, y: i64),
  Quit,
}

fn main() with(Console) {
  // 1. Positional constructors (including 1-field, trailing default omission, and generic)
  let v = Vec3(1.0, 2.0, 3.0);
  let e = ParseErr("invalid");
  let o1 = OptSpec('v');
  let p1 = Pair[i64, String](1, "a");
  let p2 = Pair(2, "b");

  // 2. Declaration-order named constructors (with default omission)
  let v_named = Vec3(x: 1.0, y: 2.0, z: 3.0);
  let o2 = OptSpec(help: "version");
  let p3 = Pair[i64, String](first: 1, second: "a");

  // 3. Expected-type anonymous tuple conversion still works
  let v_tup: Vec3 = (1.0, 2.0, 3.0);

  // 4. Named-field enum variant (both positional and declaration-order named)
  let c1 = Command::Move(3, 4);
  let c2 = Command::Move(x: 3, y: 4);

  assert(v == v_named && v == v_tup);
  assert(e.msg == "invalid");
  assert(o1.short == Some('v') && o1.help == "");
  assert(o2.short == None && o2.help == "version");
  assert(p1.first == p3.first && p1.second == p3.second && p2.first == 2);
  assert(c1 == c2);

  Console::println("{v}|{e.msg}|{o2.help}|{p1.second}|{c2}");
}
"#;

    // Verify uniform raw IR lowering to `IrInst::StructNew` (before pre-RC SROA unboxes non-escaping ones).
    let ast = parse_source("ctors.gob", src)
        .unwrap_or_else(|d| panic!("{}", format_diagnostics_json(&d)));
    let typed = check_program("ctors.gob", src, &ast)
        .unwrap_or_else(|d| panic!("{}", format_diagnostics_json(&d)));
    let ir = gobln_ir::lower_program_raw(&typed);
    let struct_new_count = ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::StructNew { .. }))
        .count();
    assert!(
        struct_new_count >= 9,
        "nominal constructors must lower uniformly to StructNew"
    );

    let output = run_source_on_wasi_and_native("nominal_ctors", src);
    assert_eq!(
        output,
        "Vec3(x: 1.0, y: 2.0, z: 3.0)|invalid|version|a|Command::Move(3, 4)"
    );

    // Parse-time rejections (E0109)
    for bad_syntax in [
        "fn f() -> i64 { let _p = (x: 1, y: 2); 0 }",
        "type Point = (x: i64, y: i64);\nfn f() -> Point { Point { x: 1, y: 2 } }",
        "enum Cmd { Move(x: i64, y: i64) }\nfn f() -> Cmd { Cmd::Move { x: 1, y: 2 } }",
    ] {
        let errs = parse_source("bad_ctor.gob", bad_syntax)
            .expect_err(&format!("must fail parse: {bad_syntax}"));
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0109_FORBIDDEN_CONSTRUCT),
            "expected E0109 for `{bad_syntax}`, got {errs:?}"
        );
    }

    // Type-time rejections (E0207_INVALID_FIELD)
    let bad_field_cases = [
        // Out-of-order named fields
        "type Point = (x: i64, y: i64);\nfn f() -> Point { Point(y: 2, x: 1) }",
        // Unknown field
        "type Point = (x: i64, y: i64);\nfn f() -> Point { Point(x: 1, z: 2) }",
        // Duplicate field
        "type Point = (x: i64, y: i64);\nfn f() -> Point { Point(x: 1, x: 2) }",
        // Mixed positional and named arguments
        "type Point = (x: i64, y: i64);\nfn f() -> Point { Point(1, y: 2) }",
        // Missing required field with no default
        "type Point = (x: i64, y: i64);\nfn f() -> Point { Point(x: 1) }",
        // Named argument on unnamed enum variant
        "fn f() -> Result[i64, String] { Err(err: \"invalid\") }",
        // Out-of-order named field on enum variant
        "enum Cmd { Move(x: i64, y: i64) }\nfn f() -> Cmd { Cmd::Move(y: 2, x: 1) }",
        // Named argument on regular function call
        "fn foo(x: i64) -> i64 { x }\nfn f() -> i64 { foo(x: 1) }",
    ];
    for bad in bad_field_cases {
        let ast = parse_source("bad_field.gob", bad).expect(&format!("must parse: {bad}"));
        let errs = check_program("bad_field.gob", bad, &ast)
            .expect_err(&format!("must fail typeck: {bad}"));
        assert!(
            errs.iter().any(|e| e.error_code == E0207_INVALID_FIELD),
            "expected E0207_INVALID_FIELD for `{bad}`, got {errs:?}"
        );
    }
}

#[test]
fn first_arg_static_dispatch_selective_imports_and_diagnostics() {
    let dir = fresh_temp_dir("first_arg_dispatch");
    let math_dir = dir.join("math");
    fs::create_dir_all(&math_dir).expect("create math dir");

    fs::write(
        math_dir.join("vec3.gob"),
        r#"
type Vec3 = (x: f64, y: f64, z: f64) derive(Eq, Show);

fn scale(v: Vec3, s: f64) -> Vec3 {
  Vec3(v.x * s, v.y * s, v.z * s)
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
  Vec3(a.x + b.x, a.y + b.y, a.z + b.z)
}
"#,
    )
    .expect("write vec3.gob");

    fs::write(
        math_dir.join("vec2.gob"),
        r#"
type Vec2 = (x: f64, y: f64) derive(Eq, Show);

fn scale(v: Vec2, s: f64) -> Vec2 {
  Vec2(v.x * s, v.y * s)
}

fn add(a: Vec2, b: Vec2) -> Vec2 {
  Vec2(a.x + b.x, a.y + b.y)
}
"#,
    )
    .expect("write vec2.gob");

    let main_src = r#"
use math::vec3::{Vec3, scale, add};
use math::vec2::{Vec2, scale, add};
use std::testing::assert;

fn main() with(Console) {
  let r3 = Vec3(1.0, 2.0, 3.0).scale(2.0).add(Vec3(0.0, 1.0, 0.0));
  let r2 = Vec2(1.0, 2.0).scale(3.0).add(Vec2(4.0, 5.0));
  let q3 = Vec3::scale(Vec3(2.0, 3.0, 4.0), 0.5);

  assert(r3 == Vec3(2.0, 5.0, 6.0));
  assert(r2 == Vec2(7.0, 11.0));
  assert(q3 == Vec3(1.0, 1.5, 2.0));
  Console::println("{r3}|{r2}|{q3}");
}
"#;
    let main_path = dir.join("main.gob");
    fs::write(&main_path, main_src).expect("write main.gob");

    // Verify IR uses direct `IrInst::Call` with zero `DictCall`.
    let ast = parse_source(main_path.to_str().unwrap(), main_src).unwrap();
    let typed = check_program(main_path.to_str().unwrap(), main_src, &ast)
        .unwrap_or_else(|d| panic!("{}", format_diagnostics_json(&d)));
    let ir = lower_program(&typed);
    let has_dict_call = ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .any(|i| matches!(i, IrInst::DictCall { .. }));
    assert!(
        !has_dict_call,
        "first-argument static dispatch must emit zero DictCall"
    );

    let output = run_file_on_wasi_and_native(&main_path);
    assert_eq!(
        output,
        "Vec3(x: 2.0, y: 5.0, z: 6.0)|Vec2(x: 7.0, y: 11.0)|Vec3(x: 1.0, y: 1.5, z: 2.0)"
    );
    let _ = fs::remove_dir_all(&dir);

    // Overlapping first-argument types must fail with E0204_DUPLICATE_DEFINITION.
    let overlap_src = r#"
    type A = (x: i64);
    fn f(a: A) -> i64 { a.x }
    fn f(a: A, y: i64) -> i64 { a.x + y }
  "#;
    let ast = parse_source("ov.gob", overlap_src).unwrap();
    let errs =
        check_program("ov.gob", overlap_src, &ast).expect_err("overlapping first arg must fail");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0204_DUPLICATE_DEFINITION),
        "expected E0204_DUPLICATE_DEFINITION, got {errs:?}"
    );

    // Unmatched first-argument type must fail with E0202_TYPE_MISMATCH listing candidates.
    let unmatched_src = r#"
    type A = (x: i64);
    type B = (x: i64);
    fn f(a: A) -> i64 { a.x }
    fn f(b: B) -> i64 { b.x }
    fn main() { let _ = f(42); }
  "#;
    let ast = parse_source("unmatched.gob", unmatched_src).unwrap();
    let errs = check_program("unmatched.gob", unmatched_src, &ast)
        .expect_err("unmatched overload must fail");
    assert!(
        errs.iter().any(|e| e.error_code == E0202_TYPE_MISMATCH),
        "expected E0202_TYPE_MISMATCH, got {errs:?}"
    );
}

#[test]
fn html_dsl_enum_attr_stack_array_wasi_and_native() {
    let src = r#"
use std::html::{Attr, Class, Data, Html, OnClick, div, h2, text};

fn render_card(title: String) with(Html) {
  div([Class("card"), Data("id", "1"), OnClick(|| text("click"))], || {
    h2([], || text(title))
  })
}

fn main() with(Console) {
  handle { render_card("Hello") } {
    Html::open_tag(tag) -> {
      Console::print("<{tag}");
      resume(())
    },
    Html::attr(a) -> {
      match a {
        Attr::Class(c) -> Console::print(" class={c}"),
        Attr::Data(k, v) -> Console::print(" data-{k}={v}"),
        Attr::OnClick(_) -> Console::print(" onclick=fn"),
        _ -> (),
      };
      resume(())
    },
    Html::close_tag(tag) -> {
      Console::print("</{tag}>");
      resume(())
    },
    Html::text(s) -> {
      Console::print(">{s}");
      resume(())
    },
  };
  Console::println("");
}
"#;

    // Verify `[Class("card"), Data("id", "1"), OnClick(...)]` lowers to stack-allocated `InlineArrayNew`
    // with ZERO `VecFromElems`.
    let ast =
        parse_source("html.gob", src).unwrap_or_else(|d| panic!("{}", format_diagnostics_json(&d)));
    let typed = check_program("html.gob", src, &ast)
        .unwrap_or_else(|d| panic!("{}", format_diagnostics_json(&d)));
    let ir = lower_program(&typed);
    let has_inline_array = ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .any(|i| matches!(i, IrInst::InlineArrayNew { .. }));
    let has_vec_from_elems = ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .any(|i| matches!(i, IrInst::VecFromElems { .. }));
    assert!(
        has_inline_array,
        "non-empty HTML attrs literal must lower to InlineArrayNew (Array[Attr, N])"
    );
    assert!(
        !has_vec_from_elems,
        "HTML attrs literal must not heap-allocate a Vec"
    );

    let output = run_source_on_wasi_and_native("html_dsl", src);
    assert_eq!(
        output,
        "<div class=card data-id=1 onclick=fn<h2>Hello</h2></div>"
    );
}

#[test]
fn numeric_rem_and_float_total_order_map_set_wasi_and_native() {
    let src = r#"
use std::collections::map::Map;
use std::collections::set::Set;
use std::collections::sorted_map::SortedMap;
use std::float::Float;
use std::testing::assert;

fn rem_num[T: Numeric](a: T, b: T) -> T {
  a % b
}

fn main() with(Console) {
  // 1. Numeric `%` on integers and floats (including generic `[T: Numeric]`)
  assert(rem_num(17, 5) == 2);
  assert(rem_num(7.5, 2.0) == 1.5);
  assert(rem_num(5.5f32, 2.0f32) == 1.5f32);

  // 2. Signed zero normalization & distinct NaN payloads via bitcast
  let neg_zero: f64 = bitcast[f64](0x8000_0000_0000_0000u64);
  let pos_zero: f64 = 0.0;
  let neg_inf: f64 = -1.0 / 0.0;
  let pos_inf: f64 = 1.0 / 0.0;
  let nan1: f64 = bitcast[f64](0x7ff8_0000_0000_0001u64);
  let nan2: f64 = bitcast[f64](0x7ff8_0000_0000_0042u64);

  assert(neg_zero == pos_zero);
  assert(Ord::cmp(neg_zero, pos_zero) == Ordering::Equal);
  assert(Hash::hash(neg_zero) == Hash::hash(pos_zero));

  assert(nan1 == nan2);
  assert(!(nan1 != nan2));
  assert(Ord::cmp(nan1, nan2) == Ordering::Equal);
  assert(Hash::hash(nan1) == Hash::hash(nan2));

  // Total order: -Inf < -1.0 < -0.0 == +0.0 < 1.0 < +Inf < NaN
  assert(neg_inf < -1.0);
  assert(-1.0 < neg_zero);
  assert(pos_zero < 1.0);
  assert(1.0 < pos_inf);
  assert(pos_inf < nan1);
  assert(nan1 > pos_inf);
  assert(Ord::cmp(pos_inf, nan1) == Ordering::Less);
  assert(Ord::cmp(nan1, pos_inf) == Ordering::Greater);

  // Same total order on f32
  let f32_nz: f32 = bitcast[f32](0x8000_0000u32);
  let f32_nan1: f32 = bitcast[f32](0x7fc0_0001u32);
  let f32_nan2: f32 = bitcast[f32](0x7fc0_0099u32);
  let f32_inf: f32 = 1.0f32 / 0.0f32;
  assert(f32_nz == 0.0f32 && Ord::cmp(f32_nz, 0.0f32) == Ordering::Equal);
  assert(f32_nan1 == f32_nan2 && Hash::hash(f32_nan1) == Hash::hash(f32_nan2));
  assert(f32_inf < f32_nan1);

  // 3. Explicit IEEE 754 helpers in `std::float`
  assert(float::is_nan(nan1) && !float::is_nan(pos_inf) && !float::is_nan(0.0));
  assert(float::is_finite(1.5) && float::is_finite(neg_zero) && !float::is_finite(pos_inf) && !float::is_finite(nan1));
  assert(float::ieee_eq(neg_zero, pos_zero));
  assert(!float::ieee_eq(nan1, nan2));

  // 4. Map[f64, String], Set[f64], and SortedMap[f64, String] consistency
  let m: Map[f64, String] = map::new()
    .(map::insert)(neg_zero, "zero")
    .(map::insert)(nan1, "not-a-number");
  assert(map::get(m, pos_zero).get_or("") == "zero");
  assert(map::get(m, nan2).get_or("") == "not-a-number");
  assert(len(m) == 2);

  let s: Set[f64] = set::new()
    .(set::insert)(neg_zero)
    .(set::insert)(pos_zero)
    .(set::insert)(nan1)
    .(set::insert)(nan2);
  assert(len(s) == 2);
  assert(set::contains(s, pos_zero) && set::contains(s, nan2));

  let sm: SortedMap[f64, String] = sorted_map::new()
    .(sorted_map::insert)(nan1, "nan")
    .(sorted_map::insert)(pos_inf, "inf")
    .(sorted_map::insert)(neg_inf, "ninf")
    .(sorted_map::insert)(pos_zero, "zero");
  let min_k = sorted_map::min_key(sm).get_or(0.0);
  assert(min_k == neg_inf);
  assert(sorted_map::get(sm, neg_zero).get_or("") == "zero");
  assert(sorted_map::get(sm, nan2).get_or("") == "nan");

  Console::println("float_total_order_ok");
}
"#;

    let output = run_source_on_wasi_and_native("float_total_order", src);
    assert_eq!(output, "float_total_order_ok");
}
