//! Unit and end-to-end tests for inline child-module declarations (`mod name { ... }`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_doc::{SourceFile, extract_stdlib};
use gobln_syntax::diagnostic::E0204_DUPLICATE_DEFINITION;

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_inline_mod_{tag}_{}_{id}",
        std::process::id()
    ));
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

fn check_file(
    path: &PathBuf,
) -> Result<gobln::TypedProgram, Vec<gobln_syntax::diagnostic::Diagnostic>> {
    let src = fs::read_to_string(path).expect("read source file");
    let display = path.display().to_string();
    let prog = parse_source(&display, &src)?;
    check_program(&display, &src, &prog)
}

#[test]
fn e2e_inline_mod_same_file_dot_calls_qualified_types_and_nested() {
    let dir = fresh_temp_dir("same_file");
    let file = dir.join("app.gob");
    let src = r#"
use std::testing::assert_eq;

mod helper {
  type Pair = (left: i64, right: i64) derive(Eq, Show);

  fn make(a: i64, b: i64) -> Pair {
    Pair(left: a, right: b)
  }

  fn sum(p: Pair) -> i64 {
    p.left + p.right
  }

  fn double(x: i64) -> i64 {
    x * 2
  }
}

mod outer {
  mod inner {
    fn triple(x: i64) -> i64 {
      x * 3
    }
  }
}

fn unwrap_pair_sum(opt: Option[helper::Pair]) -> i64 {
  match opt {
    Some(p) -> helper::sum(p),
    None -> 0,
  }
}

test "same-file inline mod dot calls, nested mods, and qualified types" {
  let p: helper::Pair = helper::make(3, 4);
  assert_eq(p.left, 3);
  assert_eq(p.right, 4);
  assert_eq(helper::sum(p), 7);
  assert_eq(p.(helper::sum)(), 7);
  assert_eq(helper::double(5), 10);
  assert_eq(5.(helper::double)(), 10);
  assert_eq(outer::inner::triple(4), 12);
  assert_eq(4.(outer::inner::triple)(), 12);
  assert_eq(unwrap_pair_sum(Some(p)), 7);
  assert_eq(unwrap_pair_sum(None), 0);
}
"#;
    fs::write(&file, src).expect("write app.gob");

    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args(["test", file.to_str().unwrap(), "--target", target])
            .output()
            .expect("run gob test");
        assert!(
            out.status.success(),
            "gob test --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_inline_mod_cross_file_imports_and_use_self() {
    let dir = fresh_temp_dir("cross_file");
    let app = dir.join("app.gob");
    let app_src = r#"
mod helper {
  type Pair = (left: i64, right: i64) derive(Eq, Show);

  fn make(a: i64, b: i64) -> Pair {
    Pair(left: a, right: b)
  }

  fn sum(p: Pair) -> i64 {
    p.left + p.right
  }

  fn add_one(x: i64) -> i64 {
    x + 1
  }
}
"#;
    fs::write(&app, app_src).expect("write app.gob");

    // 1. `use app.helper;` + `use app.helper.add_one;` + `use app.helper.Pair;`
    let main1 = dir.join("main1.gob");
    fs::write(
        &main1,
        r#"
use app::helper;
use app::helper::add_one;
use app::helper::Pair;
use std::testing::assert_eq;

test "cross-file inline mod qualified + item imports" {
  let p: Pair = helper::make(10, 20);
  let p2: helper::Pair = Pair(left: 1, right: 2);
  assert_eq(helper::sum(p), 30);
  assert_eq(p2.(helper::sum)(), 3);
  assert_eq(add_one(41), 42);
}
"#,
    )
    .expect("write main1.gob");

    // 2. `use app.helper.{self, Pair};`
    let main2 = dir.join("main2.gob");
    fs::write(
        &main2,
        r#"
use app::helper::{self, Pair};
use std::testing::assert_eq;

test "cross-file inline mod use with contextual self" {
  let p: Pair = helper::make(5, 6);
  assert_eq(p.(helper::sum)(), 11);
}
"#,
    )
    .expect("write main2.gob");

    // 3. `use app.helper.{make, sum};`
    let main3 = dir.join("main3.gob");
    fs::write(
        &main3,
        r#"
use app::helper::{make, sum};
use std::testing::assert_eq;

test "cross-file inline mod braced item imports" {
  let p = make(7, 8);
  assert_eq(sum(p), 15);
}
"#,
    )
    .expect("write main3.gob");

    for f in [&main1, &main2, &main3] {
        let out = Command::new(gob_binary())
            .args(["test", f.to_str().unwrap(), "--target", "wasi"])
            .output()
            .expect("run gob test");
        assert!(
            out.status.success(),
            "gob test {} failed:\nstdout: {}\nstderr: {}",
            f.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_inline_mod_lexical_inheritance_shadowing_and_mutual_calls() {
    let dir = fresh_temp_dir("lexical");
    let file = dir.join("app.gob");
    let src = r#"
use std::math;
use std::testing::assert_eq;

type Tag = (code: i64);

fn base_value() -> i64 {
  10
}

fn val() -> i64 {
  1
}

fn call_child() -> i64 {
  helper::from_parent() + 5
}

mod other {
  fn bonus() -> i64 {
    100
  }
}

mod helper {
  fn from_parent() -> i64 {
    base_value() + other::bonus() + math::gcd(12, 18) as i64
  }

  fn wrap_tag(c: i64) -> Tag {
    Tag(code: c)
  }

  fn val() -> i64 {
    2
  }

  fn inner_val() -> i64 {
    val()
  }
}

test "lexical inheritance, shadowing, and parent-child mutual calls" {
  assert_eq(val(), 1);
  assert_eq(helper::val(), 2);
  assert_eq(helper::inner_val(), 2);
  assert_eq(call_child(), 121);
  let t: Tag = helper::wrap_tag(7);
  assert_eq(t.code, 7);
}
"#;
    fs::write(&file, src).expect("write app.gob");
    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args(["test", file.to_str().unwrap(), "--target", target])
            .output()
            .expect("run gob test");
        assert!(
            out.status.success(),
            "gob test --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_inline_mod_symbol_uniqueness_and_entrypoint_safety() {
    let dir = fresh_temp_dir("mangling");
    let file = dir.join("app.gob");
    let src = r#"
mod a {
  type Item = (val: i64) derive(Eq, Show);

  fn new(v: i64) -> Item {
    Item(val: v)
  }
}

mod b {
  type Item = (val: i64) derive(Eq, Show);

  fn new(v: i64) -> Item {
    Item(val: v * 10)
  }
}

mod inner {
  fn main() -> i64 {
    99
  }
}

fn main() with(Console) {
  let ia: a::Item = a::new(3);
  let ib: b::Item = b::new(4);
  let total = ia.val + ib.val + inner::main();
  println(total.to_string());
}
"#;
    fs::write(&file, src).expect("write app.gob");

    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args(["exec", file.to_str().unwrap(), "--target", target])
            .output()
            .expect("run gob run");
        assert!(
            out.status.success(),
            "gob run --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "142",
            "target={target}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_inline_mod_custom_impl_and_no_use_leak() {
    let dir = fresh_temp_dir("impl_leak");

    // 1. Sibling inline modules with same type name and independent manual `impl Show`.
    let file = dir.join("impls.gob");
    fs::write(
        &file,
        r#"
use std::testing::assert_eq;

mod a {
  type Item = (val: i64);
  impl Show for Item {
    fn show(x: Item) -> String {
      "a:{x.val}"
    }
  }
  fn make(v: i64) -> Item {
    Item(val: v)
  }
}

mod b {
  type Item = (val: i64);
  impl Show for Item {
    fn show(x: Item) -> String {
      "b:{x.val}"
    }
  }
  fn make(v: i64) -> Item {
    Item(val: v)
  }
}

test "independent manual impl Show in sibling inline modules" {
  let x: a::Item = a::make(1);
  let y: b::Item = b::make(2);
  assert_eq(x.to_string(), "a:1");
  assert_eq(y.to_string(), "b:2");
}
"#,
    )
    .unwrap();
    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args(["test", file.to_str().unwrap(), "--target", target])
            .output()
            .expect("run gob test");
        assert!(
            out.status.success(),
            "gob test --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 2. Inner `use std.math as m;` must NOT leak into outer parent scope.
    let leak = dir.join("leak.gob");
    fs::write(
        &leak,
        r#"
mod inner {
  use std::math as m;
  fn ok() -> u64 {
    m.gcd(12, 18)
  }
}

fn bad() -> u64 {
  m.gcd(12, 18)
}
"#,
    )
    .unwrap();
    let errs =
        check_file(&leak).expect_err("inner `use std::math as m;` must not leak to outer scope");
    assert!(
        !errs.is_empty(),
        "expected error when accessing leaked alias `m`"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn inline_mod_collisions_and_foo_self_child_ok() {
    let dir = fresh_temp_dir("collisions");

    // 1. Duplicate inline `mod helper` in same parent -> E0204.
    let dup = dir.join("dup.gob");
    fs::write(
        &dup,
        "mod helper { fn a() -> i64 { 1 } }\nmod helper { fn b() -> i64 { 2 } }\n",
    )
    .unwrap();
    let errs = check_file(&dup).expect_err("duplicate inline mod must error");
    assert!(
        errs.iter()
            .any(|e| e.error_code == E0204_DUPLICATE_DEFINITION),
        "expected E0204 for duplicate inline mod, got {errs:?}"
    );

    // 2. Bidirectional collision: `app.gob` inline `mod helper` AND `app/helper.gob`.
    let app = dir.join("app.gob");
    fs::create_dir_all(dir.join("app")).unwrap();
    let ext_helper = dir.join("app/helper.gob");
    fs::write(&app, "mod helper { fn f() -> i64 { 1 } }\n").unwrap();
    fs::write(&ext_helper, "fn f() -> i64 { 2 }\n").unwrap();
    let errs_self =
        check_file(&app).expect_err("compiling app.gob with colliding app/helper.gob must error");
    assert!(
    errs_self.iter().any(|e| e.error_code == E0204_DUPLICATE_DEFINITION
      && e.message.contains("helper.gob")),
    "expected E0204 referencing helper.gob, got {errs_self:?}"
  );

    let consumer = dir.join("main.gob");
    fs::write(
        &consumer,
        "use app::helper;\nfn main() { let _ = helper::f(); }\n",
    )
    .unwrap();
    let errs_consumer =
        check_file(&consumer).expect_err("importing colliding app.helper must error");
    assert!(
        errs_consumer
            .iter()
            .any(|e| e.error_code == E0204_DUPLICATE_DEFINITION
                && e.message.contains("helper.gob")
                && e.message.contains("app.gob")),
        "expected E0204 referencing both app.gob and helper.gob, got {errs_consumer:?}"
    );

    // 3. Collision between inline `mod helper` and explicit `use other.helper;`.
    let other = dir.join("other.gob");
    let clash_use = dir.join("clash_use.gob");
    fs::write(&other, "fn g() -> i64 { 1 }\n").unwrap();
    fs::write(
        &clash_use,
        "use other::helper;\nmod helper { fn f() -> i64 { 1 } }\n",
    )
    .unwrap();
    let errs_use =
        check_file(&clash_use).expect_err("inline mod colliding with use binding must error");
    assert!(
        errs_use
            .iter()
            .any(|e| e.error_code == E0204_DUPLICATE_DEFINITION),
        "expected E0204 for mod/use collision, got {errs_use:?}"
    );

    // 4. `foo.gob` containing `mod foo {}` is ALLOWED when `foo/foo.gob` does NOT exist.
    let foo = dir.join("foo.gob");
    fs::write(
        &foo,
        "mod foo { fn ok() -> i64 { 42 } }\nfn check() -> i64 { foo::ok() }\n",
    )
    .unwrap();
    check_file(&foo).expect("foo.gob containing mod foo must succeed when foo/foo.gob is absent");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn gob_doc_extracts_inline_child_module_under_canonical_path() {
    let files = vec![SourceFile {
        path: "library/std/sample.gob".to_string(),
        rel: "sample.gob".to_string(),
        source: r#"//! Sample top-level module.

/// Inline child module outer doc.
mod helper {
  //! Helper inline module inner doc.

  /// Doubles `x`.
  fn double(x: i64) -> i64 {
    x * 2
  }
}
"#
        .to_string(),
    }];
    let stdlib = extract_stdlib("stdlib", &files).expect("extract_stdlib must succeed");
    let child = stdlib
        .module("std::sample::helper")
        .expect("expected std::sample::helper DocModule");
    assert_eq!(
        child.module_doc.as_deref(),
        Some("Helper inline module inner doc.")
    );
    assert!(
        child
            .items
            .iter()
            .any(|it| it.name == "double" && it.doc.as_deref() == Some("Doubles `x`.")),
        "expected `double` in std::sample::helper items, got {:?}",
        child.items
    );
}
