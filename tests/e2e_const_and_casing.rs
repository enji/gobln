//! Unit and end-to-end tests for top-level `const` (replacing top-level `let`),
//! case-independent local `let`/params/dot-calls, `match` Rule M2 (with guards),
//! and forbidden shadowing of types, traits, effects, `const`, and enum variants.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_doc::{DocItemKind, SourceFile, extract_stdlib, render_ai_markdown};
use gobln_syntax::diagnostic::{
    E0101_UNEXPECTED_TOKEN, E0109_FORBIDDEN_CONSTRUCT, E0201_EFFECT_MISMATCH,
    E0204_DUPLICATE_DEFINITION, E0205_NON_EXHAUSTIVE_MATCH, E0208_INVALID_OPERATION,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_const_casing_{tag}_{}_{id}",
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

fn check_src(src: &str) -> Result<gobln::TypedProgram, Vec<gobln_syntax::diagnostic::Diagnostic>> {
    let ast = parse_source("test.gob", src)?;
    check_program("test.gob", src, &ast)
}

#[test]
fn e2e_const_casing_dot_calls_and_match_m2_wasm_and_llvm() {
    let dir = fresh_temp_dir("main");
    let file = dir.join("const_casing.gob");
    let src = r#"
use std::math::{self, floor};
use std::path;
use std::testing::{assert, assert_eq};

const A_BASE: Path = path::new("a");
const FWD: i64 = BASE_NUM + 2;
const BASE_NUM: i64 = 40;
const LIMIT: i64 = 10;

mod cfg {
  const ROOT: Path = path::new("cfg");
  const TAG: String = "v1";
}

fn inc_upper(X: i64) -> i64 {
  X + 1
}

fn match_guard_const(v: i64) -> String {
  match v {
    x if x == LIMIT -> "limit",
    x if x > LIMIT -> "over",
    _ -> "under",
  }
}

fn match_m2_bind_upper(v: i64) -> i64 {
  match v {
    Val -> Val + 1,
  }
}

fn match_m2_outer_local_rebind(v: i64) -> i64 {
  let Val = 99;
  let _ = Val;
  match v {
    Val -> Val + 1,
  }
}

test "const, pure heap const RC, forward ref, inline mod const, and math.PI.floor()" {
  assert_eq(A_BASE.join("b").to_string(), "a/b");
  assert_eq(A_BASE.join("c").to_string(), "a/c");
  assert_eq(FWD, 42);
  assert_eq(cfg::ROOT.join("app.toml").to_string(), "cfg/app.toml");
  assert_eq(cfg::TAG, "v1");
  assert_eq(math::PI.floor(), 3.0);
  assert_eq(math::TAU.floor(), 6.0);
  assert_eq(math::E.floor(), 2.0);
}

test "case-independent local let, params, closures, rebinding, and lowercase mod shadow" {
  let A: Path = path::new("a");
  let b = A.join("b");
  assert_eq(b.to_string(), "a/b");
  assert_eq(A.raw, "a");

  let X: i64 = 10;
  let Y = X.max(20);
  assert_eq(Y, 20);
  assert_eq(inc_upper(5), 6);

  // Uppercase local-to-local rebinding allowed
  let M = 1;
  let M = M + 4;
  assert_eq(M, 5);

  // Uppercase closure param allowed
  let out = [1, 2, 3].map(|Item| Item * 2);
  assert_eq(out, [2, 4, 6]);

  // Lowercase module name shadowed by value binding: value wins on LHS of `.`
  let path = path::new("local");
  assert_eq(path.join("sub").to_string(), "local/sub");

  // Qualified calls still work unchanged
  assert_eq(Ord::max(1, 2), 2);
  let opt: Option[i64] = Option::Some(7);
  assert_eq(match opt { None -> 0, Some(v) -> v }, 7);
  assert_eq(match opt { Option::None -> 0, Option::Some(v) -> v }, 7);
}

test "match Rule M2 with guards and uppercase variable bindings" {
  assert_eq(match_guard_const(10), "limit");
  assert_eq(match_guard_const(11), "over");
  assert_eq(match_guard_const(9), "under");
  assert_eq(match_m2_bind_upper(5), 6);
  assert_eq(match_m2_outer_local_rebind(5), 6);
}
"#;
    fs::write(&file, src).expect("write const_casing.gob");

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
fn const_and_top_level_let_diagnostics() {
    // Top-level `let` rejected with hint pointing to `const`
    let errs = check_src("let X: i64 = 1;").expect_err("top-level let must fail");
    assert!(
        errs.iter()
            .any(|d| d.error_code == E0109_FORBIDDEN_CONSTRUCT && d.message.contains("const")),
        "expected E0109 pointing to const, got {errs:#?}"
    );

    // Local `const` inside block rejected
    let errs =
        check_src("fn f() -> i64 { const X: i64 = 1; X }").expect_err("local const must fail");
    assert!(
        errs.iter()
            .any(|d| d.error_code == E0109_FORBIDDEN_CONSTRUCT),
        "expected E0109 for local const, got {errs:#?}"
    );

    // Missing type annotation on `const`
    let errs = check_src("const X = 1;").expect_err("const without type must fail");
    assert!(
        errs.iter().any(
            |d| d.error_code == E0101_UNEXPECTED_TOKEN && d.message.contains("type annotation")
        ),
        "expected E0101 type annotation error, got {errs:#?}"
    );

    // Effectful `const` rejected
    let errs = check_src(r#"const S: Result[String, IoError] = Fs::read_to_string("a");"#)
        .expect_err("effectful const must fail");
    assert!(
        errs.iter().any(|d| d.error_code == E0201_EFFECT_MISMATCH),
        "expected E0201_EFFECT_MISMATCH, got {errs:#?}"
    );

    // Cyclic `const` (direct & indirect)
    let errs_self = check_src("const A: i64 = A;").expect_err("self-cyclic const must fail");
    assert!(
        errs_self
            .iter()
            .any(|d| d.error_code == E0208_INVALID_OPERATION && d.message.contains("cyclic")),
        "expected cyclic error, got {errs_self:#?}"
    );
    let errs_ind = check_src("const A: i64 = B + 1; const B: i64 = A + 1;")
        .expect_err("indirect cycle must fail");
    assert!(
        errs_ind
            .iter()
            .any(|d| d.error_code == E0208_INVALID_OPERATION && d.message.contains("cyclic")),
        "expected cyclic error, got {errs_ind:#?}"
    );

    // Duplicate `const`
    let errs_dup =
        check_src("const A: i64 = 1; const A: i64 = 2;").expect_err("duplicate const must fail");
    assert!(
        errs_dup
            .iter()
            .any(|d| d.error_code == E0204_DUPLICATE_DEFINITION),
        "expected E0204_DUPLICATE_DEFINITION, got {errs_dup:#?}"
    );
}

#[test]
fn shadowing_prohibition_and_match_m2_guard_hint() {
    // match against `const` emits shadowing error with guard hint
    let src_match_const = r#"
const LIMIT: i64 = 10;
fn f(x: i64) -> i64 {
  match x {
    LIMIT -> 1,
    _ -> 0,
  }
}
"#;
    let errs = check_src(src_match_const).expect_err("match on const must fail");
    assert!(
        errs.iter()
            .any(|d| d.error_code == E0204_DUPLICATE_DEFINITION
                && d.message.contains("const LIMIT")
                && d.hint
                    .as_deref()
                    .is_some_and(|h| h.contains("v if v == LIMIT"))),
        "expected const shadow error with guard hint, got {errs:#?}"
    );

    // Guarded catch-all alone is NOT exhaustive
    let src_guard_exh = r#"
const LIMIT: i64 = 10;
fn f(x: i64) -> i64 {
  match x {
    v if v == LIMIT -> 1,
  }
}
"#;
    let errs = check_src(src_guard_exh).expect_err("guarded-only match must be non-exhaustive");
    assert!(
        errs.iter()
            .any(|d| d.error_code == E0205_NON_EXHAUSTIVE_MATCH),
        "expected E0205_NON_EXHAUSTIVE_MATCH, got {errs:#?}"
    );

    // Shadowing type, trait, effect, const, and enum variants
    for (label, bad) in [
        ("let shadows type", "fn f() -> i64 { let Path = 1; Path }"),
        ("const shadows type", "const Path: i64 = 1;"),
        ("let shadows trait", "fn f() -> i64 { let Ord = 1; Ord }"),
        ("param shadows trait", "fn f(Eq: i64) -> i64 { Eq }"),
        ("let shadows effect", "fn f() -> i64 { let Fs = 1; Fs }"),
        (
            "param shadows effect",
            "fn f(Console: i64) -> i64 { Console }",
        ),
        (
            "let shadows const",
            "const A: i64 = 1; fn f() -> i64 { let A = 2; A }",
        ),
        (
            "param shadows const",
            "const A: i64 = 1; fn f(A: i64) -> i64 { A }",
        ),
        (
            "closure shadows const",
            "const A: i64 = 1; fn f() -> Vec[i64] { [1].map(|A| A) }",
        ),
        (
            "let shadows variant None",
            "fn f() -> i64 { let None = 1; None }",
        ),
        (
            "let shadows variant Some",
            "fn f() -> i64 { let Some = 1; Some }",
        ),
    ] {
        let errs = check_src(bad).expect_err(&format!("{label} must fail"));
        assert!(
            errs.iter()
                .any(|d| d.error_code == E0204_DUPLICATE_DEFINITION),
            "{label}: expected E0204_DUPLICATE_DEFINITION, got {errs:#?}"
        );
    }
}

#[test]
fn gob_doc_renders_const_with_type() {
    let src = "/// Answer constant.\nconst ANSWER: i64 = 42;\n";
    let stdlib = extract_stdlib(
        "stdlib",
        &[SourceFile {
            path: "library/std/sample_const.gob".to_string(),
            rel: "sample_const.gob".to_string(),
            source: src.to_string(),
        }],
    )
    .expect("extract_stdlib");
    let m = stdlib.module("std::sample_const").expect("module present");
    let item = m
        .items
        .iter()
        .find(|it| it.name == "ANSWER")
        .expect("ANSWER present");
    assert_eq!(item.kind, DocItemKind::Const);
    assert_eq!(item.signature, "ANSWER: i64");
    let ai_md = render_ai_markdown(&stdlib);
    assert!(
        ai_md.contains("- `const ANSWER: i64` — Answer constant."),
        "expected rendered const declaration in ai_md, got:\n{ai_md}"
    );
}
