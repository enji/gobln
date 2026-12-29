//! Unit and end-to-end tests for non-capturing local `fn` declarations inside blocks.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_doc::{SourceFile, extract_stdlib};
use gobln_ir::lower_program;
use gobln_syntax::diagnostic::{
    E0109_FORBIDDEN_CONSTRUCT, E0201_EFFECT_MISMATCH, E0203_UNDEFINED_SYMBOL,
    E0204_DUPLICATE_DEFINITION, E0208_INVALID_OPERATION,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("gobln_local_fn_{tag}_{}_{id}", std::process::id()));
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

#[test]
fn e2e_local_fn_grid_fold_recursion_hoisting_effects_and_rc() {
    let dir = fresh_temp_dir("full_e2e");
    let file = dir.join("app.gob");
    let src = r#"
use std::collections::grid::{self, Grid};
use std::error::{self, catch, Error, ErrorKind};

fn p11_like() -> u64 {
  fn prod4_at(g: Grid[u64], x: usize, y: usize, w: usize, h: usize) -> u64 {
    let right = if x + 3usize < w {
      g.get_or(x, y, 0u64)
        * g.get_or(x + 1usize, y, 0u64)
        * g.get_or(x + 2usize, y, 0u64)
        * g.get_or(x + 3usize, y, 0u64)
    } else {
      0u64
    };
    let down = if y + 3usize < h {
      g.get_or(x, y, 0u64)
        * g.get_or(x, y + 1usize, 0u64)
        * g.get_or(x, y + 2usize, 0u64)
        * g.get_or(x, y + 3usize, 0u64)
    } else {
      0u64
    };
    if right >= down { right } else { down }
  }

  let w = 4usize;
  let h = 4usize;
  let g0 = grid::new[u64](w, h, 1u64);
  let g = g0.set(0usize, 1usize, 2u64).set(1usize, 1usize, 3u64).set(2usize, 1usize, 4u64).set(3usize, 1usize, 5u64);
  (0usize..h).fold(0u64, |best_r, y| {
    (0usize..w).fold(best_r, |best, x| {
      let p = prod4_at(g, x, y, w, h);
      if p > best { p } else { best }
    })
  })
}

fn self_rec_sum(n: usize) -> usize {
  fn go(k: usize, acc: usize) -> usize {
    if k == 0usize {
      acc
    } else {
      go(k - 1usize, acc + k)
    }
  }
  go(n, 0usize)
}

fn hoisting_and_mutual(n: usize) -> bool with(Diverge) {
  let ans = is_even(n);
  let f = forward_pure(3);
  fn forward_pure(x: i64) -> i64 { x + 1 }
  fn is_even(k: usize) -> bool with(Diverge) {
    if k == 0usize { true } else { is_odd(k - 1usize) }
  }
  fn is_odd(k: usize) -> bool with(Diverge) {
    if k == 0usize { false } else { is_even(k - 1usize) }
  }
  if f == 4 { ans } else { false }
}

fn shadow_own_param(x: i64) -> i64 {
  fn double(x: i64) -> i64 {
    x * 2
  }
  double(x + 1)
}

fn disjoint_same_name(flag: bool) -> i64 {
  let a = if flag {
    fn helper(v: i64) -> i64 { v + 10 }
    helper(5)
  } else {
    fn helper(v: i64) -> i64 { v + 100 }
    helper(5)
  };
  a
}

fn other_fn_same_name() -> i64 {
  fn helper(v: i64) -> i64 { v * 7 }
  helper(6)
}

fn rc_and_dot_call() -> String {
  fn shout(s: String, bang: String) -> String {
    s.append(bang)
  }
  "hi".shout("!")
}

fn effectful_local(ok: bool) -> i64 {
  fn checked(flag: bool) -> i64 with(Failed[Error]) {
    if flag {
      42
    } else {
      Failed::fail(error::new(ErrorKind::InvalidInput, "boom"))
    }
  }
  match catch(|| checked(ok)) {
    Ok(v) -> v,
    Err(_) -> -1,
  }
}

fn main() with(Console, Diverge) {
  println("{p11_like()}");
  println("{self_rec_sum(10usize)}");
  println("{hoisting_and_mutual(6usize)}");
  println("{shadow_own_param(4)}");
  println("{disjoint_same_name(true)},{disjoint_same_name(false)},{other_fn_same_name()}");
  println("{rc_and_dot_call()}");
  println("{effectful_local(true)},{effectful_local(false)}");
}
"#;
    fs::write(&file, src).expect("write app.gob");

    let expected = "120\n55\ntrue\n10\n15,105,42\nhi!\n42,-1\n";
    for target in ["wasi", "native"] {
        let (ok, stdout, stderr) = run_gob_target(&file, target);
        assert!(
            ok,
            "target `{target}` failed:\nstdout: {stdout}\nstderr: {stderr}"
        );
        assert_eq!(
            stdout, expected,
            "target `{target}` output mismatch:\nstderr: {stderr}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn local_fn_rejects_capturing_outer_let_and_param() {
    let src_let = r#"
fn compute() -> i64 {
  let outer = 10;
  fn add_outer(x: i64) -> i64 {
    x + outer
  }
  add_outer(5)
}
"#;
    let errs = check_src(src_let).expect_err("expected capture error for outer let");
    assert!(
        errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION
            && d.message.contains("outer")
            && d.message.contains("cannot capture")),
        "unexpected diagnostics: {errs:#?}"
    );
    assert!(
        errs.iter()
            .any(|d| d.hint.as_deref().is_some_and(|h| h.contains("parameter"))),
        "expected parameter hint: {errs:#?}"
    );

    let src_param = r#"
fn f(p: i64) -> i64 {
  fn inner() -> i64 {
    p
  }
  inner()
}
"#;
    let errs = check_src(src_param).expect_err("expected capture error for outer param");
    assert!(
        errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION
            && d.message.contains("`p`")
            && d.message.contains("cannot capture")),
        "unexpected diagnostics: {errs:#?}"
    );
}

#[test]
fn local_fn_effect_isolation_enforced() {
    let pure_calls_effectful = r#"
fn f() {
  fn bad() {
    println("hi");
  }
  bad();
}
"#;
    let errs =
        check_src(pure_calls_effectful).expect_err("pure local fn calling Console should fail");
    assert!(
        errs.iter().any(|d| d.error_code == E0201_EFFECT_MISMATCH),
        "expected E0201_EFFECT_MISMATCH, got: {errs:#?}"
    );

    let outer_pure_calls_eff_local = r#"
fn f() {
  fn noisy() with(Console) {
    println("hi");
  }
  noisy();
}
"#;
    let errs = check_src(outer_pure_calls_eff_local)
        .expect_err("pure outer calling effectful local fn should fail");
    assert!(
        errs.iter().any(|d| d.error_code == E0201_EFFECT_MISMATCH),
        "expected E0201_EFFECT_MISMATCH, got: {errs:#?}"
    );

    let outer_eff_local_pure = r#"
fn f() with(Console) {
  fn bad() {
    println("hi");
  }
  bad();
}
"#;
    let errs =
        check_src(outer_eff_local_pure).expect_err("local fn must not inherit enclosing effects");
    assert!(
        errs.iter().any(|d| d.error_code == E0201_EFFECT_MISMATCH),
        "expected E0201_EFFECT_MISMATCH, got: {errs:#?}"
    );
}

#[test]
fn local_fn_scope_duplicate_generics_value_escape_and_pub() {
    // Out-of-scope call
    let out_of_scope = r#"
fn f() -> i64 {
  let x = {
    fn hidden() -> i64 { 7 }
    hidden()
  };
  x + hidden()
}
"#;
    let errs = check_src(out_of_scope).expect_err("local fn must not leak out of block");
    assert!(
        errs.iter().any(|d| d.error_code == E0203_UNDEFINED_SYMBOL),
        "expected E0203_UNDEFINED_SYMBOL, got: {errs:#?}"
    );

    // Duplicate in same block
    let dup = r#"
fn f() -> i64 {
  fn h() -> i64 { 1 }
  fn h() -> i64 { 2 }
  h()
}
"#;
    let errs = check_src(dup).expect_err("duplicate local fn in same block must fail");
    assert!(
        errs.iter()
            .any(|d| d.error_code == E0204_DUPLICATE_DEFINITION),
        "expected E0204_DUPLICATE_DEFINITION, got: {errs:#?}"
    );

    // Generic local fn deferred
    let gen_local = r#"
fn f() -> i64 {
  fn id[T](x: T) -> T { x }
  id(1)
}
"#;
    let errs = check_src(gen_local).expect_err("generic local fn must be rejected");
    assert!(
        errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION),
        "expected E0208_INVALID_OPERATION, got: {errs:#?}"
    );

    // Outer [T] disallowed inside local fn
    let outer_tp = r#"
fn f[T](x: T) -> T {
  fn inner(y: T) -> T { y }
  inner(x)
}
"#;
    let errs = check_src(outer_tp).expect_err("outer type parameter must not leak into local fn");
    assert!(!errs.is_empty(), "expected error referencing outer T");

    // Value escape disallowed
    let escape = r#"
fn f() -> i64 {
  fn h(x: i64) -> i64 { x }
  let g = h;
  1
}
"#;
    let errs = check_src(escape).expect_err("local fn as first-class value must fail");
    assert!(
        errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION),
        "expected E0208_INVALID_OPERATION, got: {errs:#?}"
    );

    // `pub fn` inside block disallowed
    let pub_local = r#"
fn f() -> i64 {
  pub fn h() -> i64 { 1 }
  h()
}
"#;
    let errs = check_src(pub_local).expect_err("pub fn inside block must fail");
    assert!(
        errs.iter()
            .any(|d| d.error_code == E0109_FORBIDDEN_CONSTRUCT),
        "expected E0109_FORBIDDEN_CONSTRUCT, got: {errs:#?}"
    );
}

#[test]
fn local_fn_dce_and_doc_exclusion() {
    let src = r#"
fn compute() -> i64 {
  fn unused_local() -> i64 { 999 }
  fn used_local(x: i64) -> i64 { x + 1 }
  used_local(41)
}
fn main() with(Console) {
  println("{compute()}");
}
"#;
    let typed = check_src(src).expect("typecheck should succeed");
    let ir = lower_program(&typed);
    assert!(
        !ir.functions.iter().any(|f| f.name.contains("unused_local")),
        "expected unused local fn to be pruned by DCE, found: {:?}",
        ir.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
    );

    let stdlib = extract_stdlib(
        "stdlib",
        &[SourceFile {
            path: "library/std/local_doc_test.gob".to_string(),
            rel: "local_doc_test.gob".to_string(),
            source: src.to_string(),
        }],
    )
    .expect("extract_stdlib");
    let doc_mod = stdlib
        .module("std::local_doc_test")
        .expect("doc module exists");
    assert!(
        doc_mod.items.iter().all(|it| !it.name.contains("local")),
        "local fn must not appear in gob doc output: {:?}",
        doc_mod.items.iter().map(|it| &it.name).collect::<Vec<_>>()
    );
}
