//! End-to-end tests for `SoaVec[T]` Phase 1: flat-POD-only restriction, runtime correctness
//! (`new`/`len`/`push` with growths/`swap_remove`/column get-set), dual-backend compile parity,
//! and LLVM loop-vectorization quality gates (no traps/overflow checks in the hot loop body,
//! `noalias align 32` column pointers, `add nuw` induction, `opt` vectorized-loop remark).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::{EmitMode, OptLevel, check_program, emit_llvm_ir, lower_program, parse_source};
use gobln_syntax::diagnostic::E0208_INVALID_OPERATION;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "gobln_soa_vec_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// `x[i] = x[i] + vx[i] * dt` over `N = 1024` `f32` particles.
const VECTORIZE_SRC: &str = r#"
type Particle = (x: f32, vx: f32);

fn step(a: SoaVec[Particle], dt: f32) -> SoaVec[Particle] {
  soa::map_col(a, a.x, a.vx, |d, v| d + v * dt)
}

fn main() with(Console) {
  let s0: SoaVec[Particle] = soa::new[Particle]();
  let n: usize = 1024;
  let s1 = (0usize..n).fold(s0, |acc, i| {
    acc.push(Particle(i as f32, 2.0))
  });
  let r = step(s1, 0.5);
  println("{soa::len(r)} {r.x[0]} {r.x[1023]}");
}
"#;

#[test]
fn soa_vec_rejects_non_flat_pod_elements() {
    let cases = [
        (
            "string_field",
            "type Bad = (name: String, x: f32);\nfn main() { let _s: SoaVec[Bad] = soa::new[Bad](); }",
        ),
        (
            "vec_field",
            "type Bad = (v: Vec[i64], x: f32);\nfn main() { let _s: SoaVec[Bad] = soa::new[Bad](); }",
        ),
        (
            "enum_field",
            "enum E { A, B }\ntype Bad = (e: E, x: f32);\nfn main() { let _s: SoaVec[Bad] = soa::new[Bad](); }",
        ),
        (
            "nested_struct_field",
            "type Inner = (x: f32, y: f32);\ntype Bad = (p: Inner, z: f32);\nfn main() { let _s: SoaVec[Bad] = soa::new[Bad](); }",
        ),
        (
            "scalar_element",
            "fn main() { let _s: SoaVec[i64] = soa::new[i64](); }",
        ),
    ];
    for (name, src) in cases {
        let ast = parse_source("neg_soa.gob", src).expect("parse ok");
        let errs = check_program("neg_soa.gob", src, &ast)
            .expect_err(&format!("case `{name}` must fail to typecheck"));
        assert!(
            errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION),
            "case `{name}` expected {E0208_INVALID_OPERATION}, got {errs:?}"
        );
    }
}

#[test]
fn soa_vec_runtime_semantics_match_expected_stdout() {
    let src = r#"
type P = (x: f32, y: f32);

fn main() with(Console) {
  let s: SoaVec[P] = soa::new[P]();
  assert_eq(soa::len(s), 0usize);
  let s = s.push(P(1.0, 10.0));
  let s = s.push(P(2.0, 20.0));
  let s = s.push(P(3.0, 30.0));
  assert_eq(soa::len(s), 3usize);
  assert_eq(soa::get(s.x, 0), 1.0);
  assert_eq(soa::get(s.y, 2), 30.0);
  let s = soa::set(s.x, 1, 9.5);
  assert_eq(soa::get(s.x, 1), 9.5);
  // swap_remove(0): last element (3.0, 30.0) moves into slot 0, len -> 2.
  let s = soa::swap_remove(s, 0);
  assert_eq(soa::len(s), 2usize);
  assert_eq(soa::get(s.x, 0), 3.0);
  assert_eq(soa::get(s.y, 0), 30.0);
  assert_eq(soa::get(s.x, 1), 9.5);
  println("{soa::len(s)} {soa::get(s.x, 0)} {soa::get(s.y, 0)} {soa::get(s.x, 1)}");
}
"#;
    let ast = parse_source("soa_rt.gob", src).expect("parse ok");
    let typed = check_program("soa_rt.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    // Compilation to both backends must succeed (Wasm uses the Unreachable fallback).
    let _ = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = gobln::emit_wasm(&ir);

    let dir = fresh_temp_dir("rt");
    let file = dir.join("soa_rt.gob");
    fs::write(&file, src).expect("write source");
    let gob = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob");
    let out = Command::new(&gob)
        .args(["exec", "--target", "native", file.to_str().unwrap()])
        .output()
        .expect("run gob exec");
    assert!(
        out.status.success(),
        "gob exec failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "2 3.0 30.0 9.5"
    );
}

#[test]
fn soa_vec_map_col_hot_loop_vectorizes_and_preserves_noalias_alignment_and_nuw() {
    let ast = parse_source("soa_vec.gob", VECTORIZE_SRC).expect("parse ok");
    let typed = check_program("soa_vec.gob", VECTORIZE_SRC, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);

    // Locate the outlined loop function definition.
    let fn_start = raw_ll
        .lines()
        .scan(0usize, |off, line| {
            let start = *off;
            *off += line.len() + 1;
            Some((start, line))
        })
        .find(|(_, line)| line.starts_with("define ") && line.contains("__gob_soa_mapcol_"))
        .map(|(start, _)| start)
        .expect("outlined __gob_soa_mapcol_ function definition must be emitted");
    let fn_end = fn_start + raw_ll[fn_start..].find("\n}\n").expect("function end");
    let fn_body = &raw_ll[fn_start..fn_end];

    // Outlined loops keep `internal fastcc` linkage (not exported).
    assert!(
        fn_body.contains("internal fastcc") || fn_body.contains("internal "),
        "outlined loop must be internal linkage:\n{fn_body}"
    );

    // Column pointer params carry `noalias` + `align 32` (read-only source column also `readonly`).
    assert!(
        fn_body.contains("noalias align 32"),
        "expected writable column param to carry `noalias align 32`:\n{fn_body}"
    );
    assert!(
        fn_body.contains("noalias readonly align 32"),
        "expected read-only column param to carry `noalias readonly align 32`:\n{fn_body}"
    );
    // Induction increment is `add nuw i64`.
    assert!(
        fn_body.contains("add nuw i64"),
        "expected `add nuw i64` induction increment:\n{fn_body}"
    );
    // No traps or overflow-check intrinsics inside the outlined loop body (hoisted guard).
    assert!(
        !fn_body.contains("@llvm.trap"),
        "hot loop body must not contain @llvm.trap:\n{fn_body}"
    );
    assert!(
        !fn_body.contains("@llvm.uadd.with.overflow"),
        "hot loop body must not contain uadd.with.overflow:\n{fn_body}"
    );

    // Optimized IR must contain a vectorized loop.
    let opt_ll = gobln::optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("opt -O2");
    assert!(
        opt_ll.contains("vector.body:") && opt_ll.contains("<4 x float>"),
        "expected <4 x float> vectorized loop:\n{opt_ll}"
    );

    // Run `opt -passes=loop-vectorize` and confirm the vectorized-loop remark is reported.
    let dir = fresh_temp_dir("vec");
    let ll_path = dir.join("soa_vec.ll");
    fs::write(&ll_path, &raw_ll).expect("write raw ll");
    let out = Command::new("opt")
        .args([
            "-passes=loop-vectorize",
            "-pass-remarks=loop-vectorize",
            "-pass-remarks-missed=loop-vectorize",
            "-disable-output",
        ])
        .arg(&ll_path)
        .output()
        .expect("run opt");
    assert!(
        out.status.success(),
        "opt failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let remarks = String::from_utf8_lossy(&out.stderr);
    assert!(
        remarks.contains("vectorized loop (vectorization width:"),
        "expected loop-vectorize success remark, got:\n{remarks}"
    );
}

#[test]
fn soa_vec_map_col_runtime_matches_scalar_reference() {
    let dir = fresh_temp_dir("mapcol");
    let file = dir.join("soa_vec.gob");
    fs::write(&file, VECTORIZE_SRC).expect("write source");
    let gob = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob");
    let out = Command::new(&gob)
        .args(["exec", "--target", "native", file.to_str().unwrap()])
        .output()
        .expect("run gob exec");
    assert!(
        out.status.success(),
        "gob exec failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Scalar reference: x[0] = 0 + 2*0.5 = 1.0; x[1023] = 1023 + 2*0.5 = 1024.0.
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "1024 1.0 1024.0"
    );
}

/// Regression: a `SoaPush` inside a loop must not emit a dynamic `alloca [N x i64]` in the
/// loop body (which decrements `%rsp` every iteration and SIGSEGVs past ~250k pushes under
/// the default 8 MB stack). The temporary pack slot is hoisted to the function entry block.
#[test]
fn soa_vec_push_loop_hoists_alloca_to_entry_block_without_stack_overflow() {
    const N: usize = 400_000;
    let last = N - 1;
    let src = format!(
        r#"
type Particle = (x: f32, y: f32, vx: f32, vy: f32, hp: i32);

fn main() with(Console) {{
  let n: usize = {N}usize;
  let empty: SoaVec[Particle] = soa::new[Particle]();
  let s = (0usize..n).fold(empty, |acc, i| {{
    acc.push(Particle(i as f32, 1.0, 2.0, 0.5, 100))
  }});
  println("{{soa::len(s)}} {{s.x[0]}} {{s.x[{last}]}} {{s.hp[0]}}");
}}
"#
    );
    // IR gate: every `alloca [5 x i64]` sits in the entry block, never in a loop block.
    let ast = parse_source("push_loop.gob", &src).expect("parse ok");
    let typed = check_program("push_loop.gob", &src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let mut in_fn = false;
    let mut in_entry = false;
    let mut saw_alloc = false;
    for line in raw_ll.lines() {
        if line.starts_with("define ") {
            in_fn = true;
            in_entry = false;
        } else if in_fn && line == "entry:" {
            in_entry = true;
        } else if in_fn && line.starts_with("bb") && line.ends_with(':') {
            in_entry = false;
        } else if in_fn && line.starts_with('}') {
            in_fn = false;
        } else if in_fn && line.contains("alloca [5 x i64]") {
            assert!(in_entry, "SoaPush scratch alloca must be in entry:\n{line}");
            saw_alloc = true;
        }
    }
    assert!(saw_alloc, "expected a `[5 x i64]` alloca in the emitted IR");

    // Runtime: default 8 MB stack (no ulimit change), must exit 0.
    let dir = fresh_temp_dir("push_loop");
    let file = dir.join("push_loop.gob");
    fs::write(&file, &src).expect("write source");
    let gob = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob");
    let out = Command::new(&gob)
        .args(["exec", "--target", "native", file.to_str().unwrap()])
        .output()
        .expect("run gob exec");
    assert!(
        out.status.success(),
        "push loop crashed (status {:?}):\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("{N} 0.0 {}.0 100", last)
    );
}

#[test]
fn soa_vec_with_capacity_rejects_non_flat_pod_elements() {
    let cases = [
        (
            "string_field",
            "type Bad = (name: String, x: f32);\nfn main() { let _s: SoaVec[Bad] = soa::with_capacity[Bad](1000); }",
        ),
        (
            "vec_field",
            "type Bad = (v: Vec[i64], x: f32);\nfn main() { let _s: SoaVec[Bad] = soa::with_capacity[Bad](1000); }",
        ),
        (
            "enum_field",
            "enum E { A, B }\ntype Bad = (e: E, x: f32);\nfn main() { let _s: SoaVec[Bad] = soa::with_capacity[Bad](1000); }",
        ),
        (
            "nested_struct_field",
            "type Inner = (x: f32, y: f32);\ntype Bad = (p: Inner, z: f32);\nfn main() { let _s: SoaVec[Bad] = soa::with_capacity[Bad](1000); }",
        ),
        (
            "scalar_element",
            "fn main() { let _s: SoaVec[i64] = soa::with_capacity[i64](1000); }",
        ),
    ];
    for (name, src) in cases {
        let ast = parse_source("neg_soa_wc.gob", src).expect("parse ok");
        let errs = check_program("neg_soa_wc.gob", src, &ast)
            .expect_err(&format!("case `{name}` must fail to typecheck"));
        assert!(
            errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION),
            "case `{name}` expected {E0208_INVALID_OPERATION}, got {errs:?}"
        );
    }
}

#[test]
fn soa_vec_with_capacity_preallocates_and_pushes_match_expected() {
    const N: usize = 10_000;
    let last = N - 1;
    let src = format!(
        r#"
type Particle = (x: f32, y: f32, vx: f32, vy: f32, hp: i32);

fn main() with(Console) {{
  let s: SoaVec[Particle] = soa::with_capacity[Particle]({N}usize);
  assert_eq(soa::len(s), 0usize);
  let s = (0usize..{N}usize).fold(s, |acc, i| {{
    acc.push(Particle(i as f32, 1.0, 2.0, 0.5, 100))
  }});
  assert_eq(soa::len(s), {N}usize);
  let t: SoaVec[Particle] = SoaVec::with_capacity[Particle](10usize);
  assert_eq(soa::len(t), 0usize);
  let z: SoaVec[Particle] = soa::with_capacity[Particle](0usize);
  assert_eq(soa::len(z), 0usize);
  println("{{soa::len(s)}} {{s.x[0]}} {{s.x[{last}]}} {{s.hp[0]}}");
}}
"#
    );
    // IR gate: the `SoaWithCapacity` size-table alloca sits in the function entry block.
    let ast = parse_source("with_cap.gob", &src).expect("parse ok");
    let typed = check_program("with_cap.gob", &src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    assert!(
        raw_ll.contains("call ptr @gob_soa_with_capacity(i64 5, ptr"),
        "expected call to @gob_soa_with_capacity"
    );
    let mut in_fn = false;
    let mut in_entry = false;
    let mut saw_with_cap_alloc = false;
    for line in raw_ll.lines() {
        if line.starts_with("define ") {
            in_fn = true;
            in_entry = false;
        } else if in_fn && line == "entry:" {
            in_entry = true;
        } else if in_fn && line.starts_with("bb") && line.ends_with(':') {
            in_entry = false;
        } else if in_fn && line.starts_with('}') {
            in_fn = false;
        } else if in_fn && line.contains("alloca [5 x i64]") {
            assert!(in_entry, "SoaWithCapacity scratch alloca must be in entry:\n{line}");
            saw_with_cap_alloc = true;
        }
    }
    assert!(saw_with_cap_alloc, "expected a `[5 x i64]` alloca in emitted IR");

    // Runtime under default 8 MB stack.
    let dir = fresh_temp_dir("with_cap");
    let file = dir.join("with_cap.gob");
    fs::write(&file, &src).expect("write source");
    let gob = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob");
    let out = Command::new(&gob)
        .args(["exec", "--target", "native", file.to_str().unwrap()])
        .output()
        .expect("run gob exec");
    assert!(
        out.status.success(),
        "gob exec failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("{N} 0.0 {}.0 100", last)
    );
}
