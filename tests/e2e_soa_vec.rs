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

fn extract_outlined_fn<'a>(ll: &'a str, prefix: &str) -> &'a str {
    let fn_start = ll
        .lines()
        .scan(0usize, |off, line| {
            let start = *off;
            *off += line.len() + 1;
            Some((start, line))
        })
        .find(|(_, line)| line.starts_with("define ") && line.contains(prefix))
        .map(|(start, _)| start)
        .unwrap_or_else(|| panic!("expected outlined `{prefix}` function in IR:\n{ll}"));
    let fn_end = fn_start + ll[fn_start..].find("\n}\n").expect("function end");
    &ll[fn_start..fn_end]
}

#[test]
fn soa_vec_fused_same_col_rmw_dedups_noalias_and_vectorizes() {
    let src = r#"
type Particle = (x: f32, vx: f32);

fn step(s: SoaVec[Particle], dt: f32) -> SoaVec[Particle] {
  s.x.zip(s.vx).map(|x, vx| x + vx * dt).write_col(s, s.x)
}

fn main() with(Console) {
  let s0: SoaVec[Particle] = soa::with_capacity[Particle](1024usize);
  let s1 = (0usize..1024usize).fold(s0, |acc, i| {
    acc.push(Particle(i as f32, 2.0))
  });
  let r = step(s1, 0.5);
  println("{soa::len(r)} {r.x[0]} {r.x[1023]}");
}
"#;
    let ast = parse_source("fused_rmw.gob", src).expect("parse ok");
    let typed = check_program("fused_rmw.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let fn_body = extract_outlined_fn(&raw_ll, "__gob_soa_fused_");
    let sig = fn_body.lines().next().expect("signature line");

    assert!(sig.contains("internal fastcc"), "expected internal fastcc:\n{sig}");
    assert_eq!(
        sig.matches("ptr noalias align 32").count(),
        1,
        "read-modify-write column s.x must be deduplicated into ONE `ptr noalias align 32`:\n{sig}"
    );
    assert_eq!(
        sig.matches("ptr noalias readonly align 32").count(),
        1,
        "distinct source column s.vx must be `ptr noalias readonly align 32`:\n{sig}"
    );
    assert!(
        fn_body.contains("add nuw i64"),
        "expected `add nuw i64` induction increment:\n{fn_body}"
    );
    assert!(
        !fn_body.contains("@llvm.trap") && !fn_body.contains("@llvm.uadd.with.overflow"),
        "hot loop body must be free of traps/overflow checks:\n{fn_body}"
    );

    // Wasm fallback must also compile cleanly.
    let _ = gobln::emit_wasm(&ir);

    // Check loop-vectorize remarks.
    let dir = fresh_temp_dir("fused_rmw");
    let ll_path = dir.join("fused_rmw.ll");
    fs::write(&ll_path, &raw_ll).expect("write raw ll");
    let opt_out = Command::new("opt")
        .args([
            "-passes=default<O3>",
            "-mcpu=native",
            "-pass-remarks=loop-vectorize",
            "-disable-output",
        ])
        .arg(&ll_path)
        .output()
        .expect("run opt");
    assert!(
        opt_out.status.success(),
        "opt failed:\n{}",
        String::from_utf8_lossy(&opt_out.stderr)
    );
    let remarks = String::from_utf8_lossy(&opt_out.stderr);
    assert!(
        remarks.contains("vectorized loop (vectorization width:"),
        "expected vectorized loop remark:\n{remarks}"
    );

    // Runtime parity.
    let file = dir.join("fused_rmw.gob");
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
        "1024 1.0 1024.0"
    );
}

#[test]
fn soa_vec_fused_single_col_and_distinct_dst_col() {
    let src = r#"
type Particle = (x: f32, y: f32, vx: f32);

fn double_x(s: SoaVec[Particle]) -> SoaVec[Particle] {
  s.x.map(|x| x * 2.0).write_col(s, s.x)
}

fn integrate_into_y(s: SoaVec[Particle], dt: f32) -> SoaVec[Particle] {
  s.x.zip(s.vx).map(|x, vx| x + vx * dt).write_col(s, s.y)
}

fn main() with(Console) {
  let s0: SoaVec[Particle] = soa::with_capacity[Particle](4usize);
  let s1 = (0usize..4usize).fold(s0, |acc, i| {
    acc.push(Particle(i as f32 + 1.0, 0.0, 10.0))
  });
  let s2 = double_x(s1);
  let s3 = integrate_into_y(s2, 0.5);
  println("{s3.x[0]} {s3.x[3]} {s3.y[0]} {s3.y[3]}");
}
"#;
    let ast = parse_source("fused_distinct.gob", src).expect("parse ok");
    let typed = check_program("fused_distinct.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);

    let fused_fns: Vec<&str> = raw_ll
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("__gob_soa_fused_"))
        .collect();
    assert_eq!(fused_fns.len(), 2, "expected 2 outlined fused loops:\n{raw_ll}");
    assert_eq!(fused_fns[0].matches("ptr noalias align 32").count(), 1);
    assert_eq!(fused_fns[0].matches("ptr noalias readonly align 32").count(), 0);
    assert_eq!(fused_fns[1].matches("ptr noalias align 32").count(), 1);
    assert_eq!(fused_fns[1].matches("ptr noalias readonly align 32").count(), 2);

    let dir = fresh_temp_dir("fused_distinct");
    let file = dir.join("fused_distinct.gob");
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
    // double_x: x = [2, 4, 6, 8]; integrate_into_y: y = x + 10*0.5 = [7, 9, 11, 13]
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "2.0 8.0 7.0 13.0"
    );
}

#[test]
fn soa_vec_fused_cross_vec_zip_uses_min_len_and_safe_alias_attrs() {
    let src = r#"
type Particle = (x: f32, vx: f32);

fn add_from(a: SoaVec[Particle], b: SoaVec[Particle]) -> SoaVec[Particle] {
  a.x.zip(b.vx).map(|x, vx| x + vx).write_col(a, a.x)
}

fn main() with(Console) {
  let a0: SoaVec[Particle] = soa::with_capacity[Particle](6usize);
  let a = (0usize..6usize).fold(a0, |acc, i| acc.push(Particle(i as f32, 0.0)));
  let b0: SoaVec[Particle] = soa::with_capacity[Particle](3usize);
  let b = (0usize..3usize).fold(b0, |acc, _i| acc.push(Particle(0.0, 100.0)));
  let r = add_from(a, b);
  println("{r.x[0]} {r.x[2]} {r.x[3]} {r.x[5]}");
}
"#;
    let ast = parse_source("fused_cross.gob", src).expect("parse ok");
    let typed = check_program("fused_cross.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let sig = extract_outlined_fn(&raw_ll, "__gob_soa_fused_")
        .lines()
        .next()
        .expect("sig");
    assert_eq!(sig.matches("ptr noalias align 32").count(), 1, "{sig}");
    assert_eq!(sig.matches("ptr readonly align 32").count(), 1, "{sig}");
    assert!(
        raw_ll.contains("icmp slt i64") && raw_ll.contains("select i1"),
        "expected preheader min(len_a, len_b) trip count:\n{raw_ll}"
    );

    let dir = fresh_temp_dir("fused_cross");
    let file = dir.join("fused_cross.gob");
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
    // Slots 0..3 updated (+100); slots 3..6 untouched.
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "100.0 102.0 3.0 5.0"
    );
}

#[test]
fn soa_vec_fused_multi_col_zip_3_and_4_cols() {
    let src = r#"
type Particle = (x: f32, y: f32, vx: f32, ax: f32);

fn step3(s: SoaVec[Particle]) -> SoaVec[Particle] {
  s.x.zip(s.vx).zip(s.ax).map(|x, vx, ax| x + vx + ax).write_col(s, s.x)
}

fn step4(s: SoaVec[Particle]) -> SoaVec[Particle] {
  s.x.zip(s.y).zip(s.vx).zip(s.ax).map(|x, y, vx, ax| x + y + vx + ax).write_col(s, s.y)
}

fn main() with(Console) {
  let s0: SoaVec[Particle] = soa::with_capacity[Particle](4usize);
  let s = (0usize..4usize).fold(s0, |acc, i| {
    acc.push(Particle(i as f32, 10.0, 2.0, 0.5))
  });
  let s = step3(s);
  let s = step4(s);
  println("{s.x[0]} {s.x[3]} {s.y[0]} {s.y[3]}");
}
"#;
    let ast = parse_source("fused_multi.gob", src).expect("parse ok");
    let typed = check_program("fused_multi.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let fused_count = raw_ll
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("__gob_soa_fused_"))
        .count();
    assert_eq!(fused_count, 2, "expected 2 single-loop fused kernels");

    let dir = fresh_temp_dir("fused_multi");
    let file = dir.join("fused_multi.gob");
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
    // step3: x = [2.5, 3.5, 4.5, 5.5]
    // step4: y = x + 10 + 2 + 0.5 = [15.0, 16.0, 17.0, 18.0]
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "2.5 5.5 15.0 18.0"
    );
}

#[test]
fn soa_vec_fused_guards_reject_effects_escaping_and_over_4_cols() {
    let cases = [
        (
            "effectful_map",
            r#"
type P = (x: f32, vx: f32);
fn main() with(Console) {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.zip(s.vx).map(|x, vx| { println("{x}"); x + vx }).write_col(s, s.x);
}
"#,
        ),
        (
            "escaping_stream_let",
            r#"
type P = (x: f32, vx: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _st = s.x.zip(s.vx);
}
"#,
        ),
        (
            "over_4_columns",
            r#"
type P = (a: f32, b: f32, c: f32, d: f32, e: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.a.zip(s.b).zip(s.c).zip(s.d).zip(s.e).map(|a, b, c, d, e| a + b + c + d + e).write_col(s, s.a);
}
"#,
        ),
        (
            "mismatched_dst_col",
            r#"
type P = (x: f32, vx: f32);
fn main() {
  let a: SoaVec[P] = soa::new[P]();
  let b: SoaVec[P] = soa::new[P]();
  let _r = a.x.zip(a.vx).map(|x, vx| x + vx).write_col(a, b.x);
}
"#,
        ),
    ];
    for (name, src) in cases {
        let ast = parse_source("neg_fused.gob", src).expect("parse ok");
        let errs = check_program("neg_fused.gob", src, &ast)
            .expect_err(&format!("case `{name}` must fail typeck"));
        assert!(
            !errs.is_empty(),
            "case `{name}` must emit at least one diagnostic"
        );
    }
}

#[test]
fn soa_vec_fused_sum_and_fold_f32_and_i64_no_ensure_unique() {
    let src = r#"
type Particle = (x: f32, vx: f32, score: i64);

fn total_step(s: SoaVec[Particle], dt: f32) -> f32 {
  s.x.zip(s.vx).map(|x, vx| x + vx * dt).sum()
}

fn energy(s: SoaVec[Particle]) -> f32 {
  s.vx.map(|v| v * v).fold(0.0f32, |acc, v2| acc + v2)
}

fn total_score(s: SoaVec[Particle]) -> i64 {
  s.score.map(|sc| sc + 1i64).sum()
}

fn main() with(Console) {
  let s0: SoaVec[Particle] = soa::with_capacity[Particle](4usize);
  let s = (0usize..4usize).fold(s0, |acc, i| {
    acc.push(Particle(i as f32 + 1.0, 2.0, (i as i64) * 10i64))
  });
  let t = total_step(s, 0.5);
  let e = energy(s);
  let sc = total_score(s);
  println("{t} {e} {sc}");
}
"#;
    let ast = parse_source("fused_fold.gob", src).expect("parse ok");
    let typed = check_program("fused_fold.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);

    let fold_fns: Vec<&str> = raw_ll
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("__gob_soa_fused_fold_"))
        .collect();
    assert_eq!(fold_fns.len(), 3, "expected 3 outlined fold loops:\n{raw_ll}");
    for sig in &fold_fns {
        assert!(sig.contains("internal fastcc"), "expected internal fastcc:\n{sig}");
        assert!(sig.contains("noalias readonly align 32"), "expected noalias readonly align 32:\n{sig}");
    }
    // Verify no `call ptr @gob_soa_ensure_unique` anywhere in emitted IR (all folds are read-only).
    assert!(
        !raw_ll.contains("call ptr @gob_soa_ensure_unique"),
        "read-only folds must not call gob_soa_ensure_unique:\n{raw_ll}"
    );
    // Verify strict IEEE 754 (no fast-math / reassoc) and header phi + add nuw i64.
    let f32_fold = extract_outlined_fn(&raw_ll, "__gob_soa_fused_fold_");
    assert!(f32_fold.contains("phi float"), "expected float accumulator phi:\n{f32_fold}");
    assert!(f32_fold.contains("add nuw i64"), "expected add nuw i64:\n{f32_fold}");
    assert!(!f32_fold.contains("reassoc"), "floating-point sum must not use reassoc:\n{f32_fold}");
    assert!(!f32_fold.contains("fast "), "floating-point sum must not use fast-math:\n{f32_fold}");

    // Wasm fallback must compile cleanly.
    let _ = gobln::emit_wasm(&ir);

    let dir = fresh_temp_dir("fused_fold");
    let file = dir.join("fused_fold.gob");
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
    // x = [1, 2, 3, 4], vx = [2, 2, 2, 2], dt = 0.5 -> total_step = 2+3+4+5 = 14.0
    // energy = 4 * (2*2) = 16.0
    // score = [0, 10, 20, 30] -> +1 each -> 1+11+21+31 = 64
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "14.0 16.0 64"
    );
}

#[test]
fn soa_vec_fused_filter_map_sum_and_edge_cases() {
    let src = r#"
type Particle = (x: f32, vx: f32);

fn pos_sum(s: SoaVec[Particle], dt: f32) -> f32 {
  s.x.zip(s.vx).filter(|x, _vx| x > 0.0).map(|x, vx| x + vx * dt).sum()
}

fn filtered_fold(s: SoaVec[Particle], threshold: f32) -> f32 {
  s.x.filter(|x| x > threshold).fold(100.0f32, |acc, x| acc + x)
}

fn main() with(Console) {
  let s0: SoaVec[Particle] = soa::with_capacity[Particle](4usize);
  let s = s0
    .push(Particle(-5.0, 2.0))
    .push(Particle(0.0, 2.0))
    .push(Particle(1.0, 2.0))
    .push(Particle(3.0, 4.0));
  let a = pos_sum(s, 0.5);
  let none_pass = filtered_fold(s, 99.0);
  let all_pass = filtered_fold(s, -100.0);
  println("{a} {none_pass} {all_pass}");
}
"#;
    let ast = parse_source("fused_filter.gob", src).expect("parse ok");
    let typed = check_program("fused_filter.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let fn_body = extract_outlined_fn(&raw_ll, "__gob_soa_fused_fold_");
    let sig = fn_body.lines().next().expect("sig");
    assert!(sig.contains("internal fastcc"), "{sig}");
    assert!(sig.contains("readonly align 32"), "{sig}");
    assert!(fn_body.contains("add nuw i64"), "{fn_body}");
    assert!(!fn_body.contains("@llvm.trap"), "{fn_body}");
    assert!(
        !raw_ll.contains("call ptr @gob_soa_ensure_unique"),
        "read-only filter+sum must not call gob_soa_ensure_unique"
    );

    let dir = fresh_temp_dir("fused_filter");
    let file = dir.join("fused_filter.gob");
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
    // pos_sum: (1 + 2*0.5) + (3 + 4*0.5) = 2 + 5 = 7.0
    // none_pass: init = 100.0
    // all_pass: 100 + (-5 + 0 + 1 + 3) = 99.0
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "7.0 100.0 99.0"
    );
}

#[test]
fn soa_vec_fused_cross_vec_zip_filter_fold_uses_min_len() {
    let src = r#"
type Particle = (x: f32, vx: f32);

fn sum_pair(a: SoaVec[Particle], b: SoaVec[Particle]) -> f32 {
  a.x.zip(b.vx).filter(|x, _vx| x >= 1.0).map(|x, vx| x + vx).fold(0.0f32, |acc, v| acc + v)
}

fn main() with(Console) {
  let a0: SoaVec[Particle] = soa::with_capacity[Particle](5usize);
  let a = (0usize..5usize).fold(a0, |acc, i| acc.push(Particle(i as f32, 0.0)));
  let b0: SoaVec[Particle] = soa::with_capacity[Particle](3usize);
  let b = (0usize..3usize).fold(b0, |acc, _i| acc.push(Particle(0.0, 10.0)));
  let r = sum_pair(a, b);
  println("{r}");
}
"#;
    let ast = parse_source("fused_cross_fold.gob", src).expect("parse ok");
    let typed = check_program("fused_cross_fold.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let sig = extract_outlined_fn(&raw_ll, "__gob_soa_fused_fold_")
        .lines()
        .next()
        .expect("sig");
    assert_eq!(sig.matches("ptr readonly align 32").count(), 2, "{sig}");
    assert!(raw_ll.contains("icmp slt i64") && raw_ll.contains("select i1"), "{raw_ll}");

    let dir = fresh_temp_dir("fused_cross_fold");
    let file = dir.join("fused_cross_fold.gob");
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
    // min(5, 3) = 3 -> pairs (0,10), (1,10), (2,10); filter x>=1 keeps (1,10) and (2,10) -> 11 + 12 = 23.0
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "23.0");
}

#[test]
fn soa_vec_fused_int_sum_vectorizes_under_o3_native() {
    let src = r#"
type Item = (a: i64, b: i64);

fn sum_items(s: SoaVec[Item]) -> i64 {
  s.a.zip(s.b).map(|a, b| a + b).sum()
}

fn main() with(Console) {
  let s0: SoaVec[Item] = soa::with_capacity[Item](1024usize);
  let s = (0usize..1024usize).fold(s0, |acc, i| acc.push(Item(i as i64, 1i64)));
  let r = sum_items(s);
  println("{r}");
}
"#;
    let ast = parse_source("fused_int_sum.gob", src).expect("parse ok");
    let typed = check_program("fused_int_sum.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let dir = fresh_temp_dir("fused_int_sum");
    let ll_path = dir.join("fused_int_sum.ll");
    fs::write(&ll_path, &raw_ll).expect("write raw ll");

    let opt_out = Command::new("opt")
        .args([
            "-passes=default<O3>",
            "-mcpu=native",
            "-pass-remarks=loop-vectorize",
            "-disable-output",
        ])
        .arg(&ll_path)
        .output()
        .expect("run opt");
    assert!(
        opt_out.status.success(),
        "opt failed:\n{}",
        String::from_utf8_lossy(&opt_out.stderr)
    );
    let remarks = String::from_utf8_lossy(&opt_out.stderr);
    assert!(
        remarks.contains("vectorized loop (vectorization width:"),
        "expected integer sum loop to vectorize:\n{remarks}"
    );

    let file = dir.join("fused_int_sum.gob");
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
    // sum_{i=0}^{1023} (i + 1) = 1024 * 1025 / 2 = 524800
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "524800");
}

#[test]
fn soa_vec_fused_step2_guards_reject_invalid_chains() {
    let cases = [
        (
            "filter_into_write_col",
            r#"
type P = (x: f32, vx: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.filter(|x| x > 0.0).map(|x| x * 2.0).write_col(s, s.x);
}
"#,
        ),
        (
            "effectful_filter",
            r#"
type P = (x: f32);
fn main() with(Console) {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.filter(|x| { println("{x}"); x > 0.0 }).sum();
}
"#,
        ),
        (
            "effectful_fold",
            r#"
type P = (x: f32);
fn main() with(Console) {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.fold(0.0f32, |acc, x| { println("{x}"); acc + x });
}
"#,
        ),
        (
            "non_bool_filter",
            r#"
type P = (x: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.filter(|x| x + 1.0).sum();
}
"#,
        ),
        (
            "arity2_into_sum",
            r#"
type P = (x: f32, vx: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.zip(s.vx).sum();
}
"#,
        ),
        (
            "arity2_into_fold",
            r#"
type P = (x: f32, vx: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _r = s.x.zip(s.vx).fold(0.0f32, |acc, x| acc + x);
}
"#,
        ),
    ];
    for (name, src) in cases {
        let ast = parse_source("neg_fused2.gob", src).expect("parse ok");
        let errs = check_program("neg_fused2.gob", src, &ast)
            .expect_err(&format!("case `{name}` must fail typeck"));
        assert!(
            !errs.is_empty(),
            "case `{name}` must emit at least one diagnostic"
        );
    }
}

#[test]
fn fma_strict_single_rounding_differs_from_mul_add() {
    // Classic IEEE 754 f64 cancellation:
    //   x = 1.0 + 2^-27, a = 1.0 + 2^-27, b = -(1.0 + 2^-26)
    //   exact x*a + b = 2^-54 (nonzero!)
    //   mul+add rounds x*a to 1.0 + 2^-26, then subtracts 1.0 + 2^-26 -> 0.0!
    //   fma rounds once -> 2^-54 = 5.551115123125783e-17
    let src = r#"
fn check_pair(x: f64, a: f64, b: f64) -> (bool, bool) {
  let fused = x.fma(a, b);
  let unfused = x * a + b;
  (fused == 0.0f64, unfused == 0.0f64)
}

fn main() with(Console) {
  let eps: f64 = 7.450580596923828e-9f64;
  let (eq_zero_fused, eq_zero_unfused) = check_pair(1.0f64 + eps, 1.0f64 + eps, -(1.0f64 + 2.0f64 * eps));
  println("{eq_zero_fused} {eq_zero_unfused}");
}
"#;
    let ast = parse_source("fma_prec.gob", src).expect("parse ok");
    let typed = check_program("fma_prec.gob", src, &ast).expect("typeck ok");
    let raw_ir = gobln_ir::lower_program_raw(&typed);
    let pre_opt_ll = emit_llvm_ir(&raw_ir, EmitMode::Executable);
    assert!(
        pre_opt_ll.contains("call double @llvm.fma.f64("),
        "expected @llvm.fma.f64:\n{pre_opt_ll}"
    );
    assert!(
        pre_opt_ll.contains("fmul double") && pre_opt_ll.contains("fadd double"),
        "regular x * a + b must stay separate fmul + fadd:\n{pre_opt_ll}"
    );
    assert!(
        !pre_opt_ll.contains(" reassoc ") && !pre_opt_ll.contains(" contract "),
        "must not emit reassoc or contract flags:\n{pre_opt_ll}"
    );

    let dir = fresh_temp_dir("fma_prec");
    let file = dir.join("fma_prec.gob");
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
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "false true");
}

#[test]
fn fma_and_select_inside_fused_soa_map_and_fold_vectorize() {
    let src = r#"
type Particle = (x: f32, vx: f32);

fn step_fma(s: SoaVec[Particle], dt: f32) -> SoaVec[Particle] {
  s.x.zip(s.vx).map(|x, vx| vx.fma(dt, x)).write_col(s, s.x)
}

fn step_fma_select(s: SoaVec[Particle], dt: f32) -> SoaVec[Particle] {
  s.x.zip(s.vx).map(|x, vx| (x > 0.0).select(vx.fma(dt, x), 0.0)).write_col(s, s.x)
}

fn pos_vel_sum(s: SoaVec[Particle]) -> f32 {
  s.x.zip(s.vx).map(|x, vx| (x > 0.0).select(vx, 0.0)).sum()
}

fn main() with(Console) {
  let s0: SoaVec[Particle] = soa::with_capacity[Particle](1024usize);
  let s1 = (0usize..1024usize).fold(s0, |acc, i| {
    acc.push(Particle((i as f32) - 2.0f32, 2.0f32))
  });
  let r1 = step_fma(s1, 0.5f32);
  let r2 = step_fma_select(s1, 0.5f32);
  let ps = pos_vel_sum(s1);
  println("{r1.x[0]} {r1.x[1023]} {r2.x[0]} {r2.x[2]} {r2.x[3]} {ps}");
}
"#;
    let ast = parse_source("fused_fma_sel.gob", src).expect("parse ok");
    let typed = check_program("fused_fma_sel.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);

    let fma_fn = extract_outlined_fn(&raw_ll, "__gob_soa_fused_");
    let fma_sig = fma_fn.lines().next().expect("sig");
    assert!(fma_sig.contains("internal fastcc"), "{fma_sig}");
    assert_eq!(fma_sig.matches("ptr noalias align 32").count(), 1, "{fma_sig}");
    assert_eq!(fma_sig.matches("ptr noalias readonly align 32").count(), 1, "{fma_sig}");
    assert!(fma_fn.contains("call float @llvm.fma.f32("), "{fma_fn}");
    assert!(fma_fn.contains("add nuw i64"), "{fma_fn}");
    assert!(
        !raw_ll.contains(" reassoc ") && !raw_ll.contains(" contract "),
        "must not emit reassoc or contract flags"
    );
    assert!(
        raw_ll.contains("select i1 "),
        "expected `select i1` in emitted IR:\n{raw_ll}"
    );

    let dir = fresh_temp_dir("fused_fma_sel");
    let ll_path = dir.join("fused_fma_sel.ll");
    fs::write(&ll_path, &raw_ll).expect("write raw ll");
    let opt_out = Command::new("opt")
        .args([
            "-passes=default<O3>",
            "-mcpu=native",
            "-pass-remarks=loop-vectorize",
            "-disable-output",
        ])
        .arg(&ll_path)
        .output()
        .expect("run opt");
    assert!(opt_out.status.success(), "{}", String::from_utf8_lossy(&opt_out.stderr));
    let remarks = String::from_utf8_lossy(&opt_out.stderr);
    assert!(
        remarks.contains("vectorized loop (vectorization width:"),
        "expected fused fma loop to vectorize:\n{remarks}"
    );

    let file = dir.join("fused_fma_sel.gob");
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
    // x[i] = i - 2, vx = 2, dt = 0.5 -> vx*dt + x = x + 1
    // r1.x[0] = -1.0, r1.x[1023] = 1022.0
    // r2.x[0] = 0.0 (-2 <= 0), r2.x[2] = 0.0 (0 <= 0), r2.x[3] = 2.0 (1 > 0)
    // pos_vel_sum: indices 3..1024 -> 1021 * 2.0 = 2042.0
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "-1.0 1022.0 0.0 0.0 2.0 2042.0"
    );
}

#[test]
fn standalone_fma_select_and_guards() {
    let src = r#"
fn main() with(Console) {
  let a: f32 = 2.0f32.fma(3.0f32, 4.0f32);
  let b: f64 = 2.0f64.fma(5.0f64, -1.0f64);
  let c: i64 = true.select(10i64, 20i64);
  let d: i64 = false.select(10i64, 20i64);
  let e: bool = true.select(false, true);
  println("{a} {b} {c} {d} {e}");
}
"#;
    let ast = parse_source("standalone_fs.gob", src).expect("parse ok");
    let typed = check_program("standalone_fs.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    // Wasm must also lower Select cleanly (Fma emits Unreachable fallback).
    let _ = gobln::emit_wasm(&ir);

    let dir = fresh_temp_dir("standalone_fs");
    let file = dir.join("standalone_fs.gob");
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
        "10.0 9.0 10 20 false"
    );

    let neg_cases = [
        ("int_fma", "fn main() { let _x = 2i64.fma(3i64, 4i64); }"),
        ("mixed_float_fma", "fn main() { let _x = 2.0f32.fma(3.0f64, 4.0f64); }"),
        ("non_bool_select", "fn main() { let _x = 1i64.select(2i64, 3i64); }"),
        ("mismatched_select", "fn main() { let _x = true.select(1i32, 2i64); }"),
    ];
    for (name, nsrc) in neg_cases {
        let nast = parse_source("neg_fs.gob", nsrc).expect("parse ok");
        let errs = check_program("neg_fs.gob", nsrc, &nast)
            .expect_err(&format!("case `{name}` must fail typeck"));
        assert!(!errs.is_empty(), "case `{name}` must emit a diagnostic");
    }
}

#[test]
fn rsqrt_approx_standalone_accuracy_and_wasm_parity() {
    let src = r#"
fn approx_err_f32(x: f32) -> bool {
  let r = x.rsqrt_approx();
  let d = (x * r * r) - 1.0f32;
  let ad = (d < 0.0f32).select(-d, d);
  r > 0.0f32 && ad <= 1.0e-5f32
}

fn approx_err_f64(x: f64) -> bool {
  let r = x.rsqrt_approx();
  let d = (x * r * r) - 1.0f64;
  let ad = (d < 0.0f64).select(-d, d);
  r > 0.0f64 && ad <= 1.0e-12f64
}

fn main() with(Console) {
  let ok32 = approx_err_f32(1.0f32) && approx_err_f32(4.0f32) && approx_err_f32(2.0f32) && approx_err_f32(100.0f32);
  let ok64 = approx_err_f64(1.0f64) && approx_err_f64(4.0f64) && approx_err_f64(2.0f64) && approx_err_f64(100.0f64);
  let inv4 = 4.0f32.rsqrt_approx();
  println("{ok32} {ok64} {inv4}");
}
"#;
    let ast = parse_source("rsqrt_acc.gob", src).expect("parse ok");
    let typed = check_program("rsqrt_acc.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let _ = gobln::emit_wasm(&ir);

    let dir = fresh_temp_dir("rsqrt_acc");
    let file = dir.join("rsqrt_acc.gob");
    fs::write(&file, src).expect("write source");
    let gob = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob");
    let out_native = Command::new(&gob)
        .args(["exec", "--target", "native", file.to_str().unwrap()])
        .output()
        .expect("run native");
    assert!(
        out_native.status.success(),
        "native failed:\n{}",
        String::from_utf8_lossy(&out_native.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_native.stdout).trim(),
        "true true 0.5"
    );

    let out_wasi = Command::new(&gob)
        .args(["exec", "--target", "wasi", file.to_str().unwrap()])
        .output()
        .expect("run wasi");
    assert!(
        out_wasi.status.success(),
        "wasi failed:\n{}",
        String::from_utf8_lossy(&out_wasi.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_wasi.stdout).trim(),
        "true true 0.5"
    );
}

#[test]
fn rsqrt_approx_inside_fused_soa_map_and_sum_vectorizes() {
    let src = r#"
type Vec3 = (x: f32, y: f32, z: f32);

fn inv_len(s: SoaVec[Vec3]) -> SoaVec[Vec3] {
  s.x.zip(s.y).map(|x, y| x.fma(x, y * y).rsqrt_approx()).write_col(s, s.z)
}

fn sum_inv_x(s: SoaVec[Vec3]) -> f32 {
  s.x.map(|x| x.rsqrt_approx()).sum()
}

fn main() with(Console) {
  let s0: SoaVec[Vec3] = soa::with_capacity[Vec3](1024usize);
  let s = (0usize..1024usize).fold(s0, |acc, _i| {
    acc.push(Vec3(4.0f32, 3.0f32, 0.0f32))
  });
  let r = inv_len(s);
  let sm = sum_inv_x(s);
  // x=4, y=3 -> 1/sqrt(25) = 0.2; sum_inv_x = 1024 * (1/sqrt(4)) = 512.0
  println("{r.z[0]} {r.z[1023]} {sm}");
}
"#;
    let ast = parse_source("fused_rsqrt.gob", src).expect("parse ok");
    let typed = check_program("fused_rsqrt.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);

    let map_fn = extract_outlined_fn(&raw_ll, "__gob_soa_fused_");
    let map_sig = map_fn.lines().next().expect("sig");
    assert!(map_sig.contains("internal fastcc"), "{map_sig}");
    assert_eq!(map_sig.matches("ptr noalias align 32").count(), 1, "{map_sig}");
    assert_eq!(map_sig.matches("ptr noalias readonly align 32").count(), 2, "{map_sig}");
    assert!(map_fn.contains("call float @llvm.sqrt.f32("), "{map_fn}");
    let expect_x86_64 = gobln_llvm::host_target_header()
        .and_then(|hdr| {
            hdr.lines()
                .find_map(|l| l.strip_prefix("target triple = "))
                .map(|t| t.trim_matches('"').starts_with("x86_64"))
        })
        .unwrap_or(false);
    if expect_x86_64 {
        assert!(map_fn.contains("fdiv arcp afn float 1.0, "), "{map_fn}");
    } else {
        assert!(map_fn.contains("fdiv float 1.0, "), "{map_fn}");
    }
    assert!(map_fn.contains("add nuw i64"), "{map_fn}");
    assert!(
        !raw_ll.contains(" reassoc ") && !raw_ll.contains(" contract "),
        "must not emit reassoc or contract flags"
    );

    let sum_fn = extract_outlined_fn(&raw_ll, "__gob_soa_fused_fold_");
    assert!(sum_fn.lines().next().unwrap().contains("internal fastcc"));
    assert!(sum_fn.contains("call float @llvm.sqrt.f32("), "{sum_fn}");
    assert!(
        raw_ll.matches("call ptr @gob_soa_ensure_unique(").count() == 1,
        "only inv_len (write_col) should call gob_soa_ensure_unique, not sum_inv_x"
    );

    let dir = fresh_temp_dir("fused_rsqrt");
    let ll_path = dir.join("fused_rsqrt.ll");
    fs::write(&ll_path, &raw_ll).expect("write raw ll");
    let opt_out = Command::new("opt")
        .args([
            "-passes=default<O3>",
            "-mcpu=native",
            "-pass-remarks=loop-vectorize",
            "-disable-output",
        ])
        .arg(&ll_path)
        .output()
        .expect("run opt");
    assert!(opt_out.status.success(), "{}", String::from_utf8_lossy(&opt_out.stderr));
    let remarks = String::from_utf8_lossy(&opt_out.stderr);
    assert!(
        remarks.contains("vectorized loop (vectorization width:"),
        "expected fused rsqrt loop to vectorize:\n{remarks}"
    );

    let file = dir.join("fused_rsqrt.gob");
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
        "0.20000000298023224 0.20000000298023224 512.0"
    );

    let neg_cases = [
        ("int_rsqrt", "fn main() { let _x = 4i64.rsqrt_approx(); }"),
        ("extra_arg_rsqrt", "fn main() { let _x = 4.0f32.rsqrt_approx(1.0f32); }"),
    ];
    for (name, nsrc) in neg_cases {
        let nast = parse_source("neg_rsqrt.gob", nsrc).expect("parse ok");
        let errs = check_program("neg_rsqrt.gob", nsrc, &nast)
            .expect_err(&format!("case `{name}` must fail typeck"));
        assert!(!errs.is_empty(), "case `{name}` must emit a diagnostic");
    }
}

#[test]
fn sum_reassoc_f32_vectorizes_with_local_reassoc_only() {
    let src = r#"
type Body = (x: f32, vx: f32);

fn sum_euler_reassoc(s: SoaVec[Body], dt: f32) -> f32 {
  s.x.zip(s.vx).map(|x, vx| x + vx * dt).sum_reassoc()
}

fn sum_euler_strict(s: SoaVec[Body], dt: f32) -> f32 {
  s.x.zip(s.vx).map(|x, vx| x + vx * dt).sum()
}

fn main() with(Console) {
  let s0: SoaVec[Body] = soa::with_capacity[Body](1024usize);
  let s = (0usize..1024usize).fold(s0, |acc, i| {
    let fi = i as f32;
    acc.push(Body(fi * 0.25f32, fi * 0.1f32 + 1.0f32))
  });
  let r = sum_euler_reassoc(s, 0.5f32);
  let st = sum_euler_strict(s, 0.5f32);
  let d = r - st;
  let ad = if d < 0.0f32 { 0.0f32 - d } else { d };
  let ast = if st < 0.0f32 { 0.0f32 - st } else { st };
  let ok = ad <= ast * 0.00001f32;
  println("{ok} {r} {st}");
}
"#;
    let ast = parse_source("sum_reassoc_f32.gob", src).expect("parse ok");
    let typed = check_program("sum_reassoc_f32.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);

    let mut fold_fns: Vec<&str> = Vec::new();
    let mut rest = raw_ll.as_str();
    while let Some(pos) = rest.find("__gob_soa_fused_fold_") {
        let line_start = rest[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        if rest[line_start..].starts_with("define ") {
            let after = &rest[line_start..];
            let end = after.find("\n}\n").expect("closing brace") + 3;
            fold_fns.push(&after[..end]);
            rest = &after[end..];
        } else {
            rest = &rest[pos + 1..];
        }
    }
    assert_eq!(fold_fns.len(), 2, "expected 2 outlined fold fns, got {}", fold_fns.len());
    let (r_fn, s_fn) = if fold_fns[0].contains("fadd reassoc float") {
        (fold_fns[0], fold_fns[1])
    } else {
        (fold_fns[1], fold_fns[0])
    };

    let r_sig = r_fn.lines().next().expect("sig");
    assert!(r_sig.contains("internal fastcc"), "{r_sig}");
    assert_eq!(r_sig.matches("ptr noalias readonly align 32").count(), 2, "{r_sig}");
    assert!(r_fn.contains("add nuw i64"), "{r_fn}");
    assert_eq!(
        r_fn.matches("fadd reassoc float").count(),
        1,
        "expected exactly one `fadd reassoc float` on reduction step:\n{r_fn}"
    );
    assert_eq!(
        r_fn.matches("fadd float").count(),
        1,
        "expected map `fadd float` to remain unflagged:\n{r_fn}"
    );
    assert!(
        r_fn.contains("fmul float ") && !r_fn.contains("fmul reassoc"),
        "expected map `fmul float` to remain unflagged:\n{r_fn}"
    );
    for forbidden in [" contract ", " fast ", " nnan ", " ninf ", " nsz ", " arcp ", " afn "] {
        assert!(!r_fn.contains(forbidden), "unexpected flag {forbidden} in:\n{r_fn}");
    }
    assert!(
        !s_fn.contains(" reassoc "),
        "strict `.sum()` must remain unflagged:\n{s_fn}"
    );
    assert!(
        !raw_ll.contains("call ptr @gob_soa_ensure_unique("),
        "read-only reductions must not call gob_soa_ensure_unique"
    );

    let dir = fresh_temp_dir("sum_reassoc_f32");
    let ll_path = dir.join("sum_reassoc_f32.ll");
    fs::write(&ll_path, &raw_ll).expect("write raw ll");
    let opt_out = Command::new("opt")
        .args([
            "-passes=default<O3>",
            "-mcpu=native",
            "-pass-remarks=loop-vectorize",
            "-disable-output",
        ])
        .arg(&ll_path)
        .output()
        .expect("run opt");
    assert!(opt_out.status.success(), "{}", String::from_utf8_lossy(&opt_out.stderr));
    let remarks = String::from_utf8_lossy(&opt_out.stderr);
    assert!(
        remarks.contains("vectorized loop (vectorization width:"),
        "expected `.sum_reassoc()` f32 loop to vectorize:\n{remarks}"
    );

    let file = dir.join("sum_reassoc_f32.gob");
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
    assert!(
        String::from_utf8_lossy(&out.stdout).trim().starts_with("true "),
        "expected rel_err <= 1e-5, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn sum_reassoc_f64_vectorizes_and_matches_strict_sum() {
    let src = r#"
type BodyD = (x: f64, vx: f64);

fn sum_euler_reassoc(s: SoaVec[BodyD], dt: f64) -> f64 {
  s.x.zip(s.vx).map(|x, vx| x + vx * dt).sum_reassoc()
}

fn sum_euler_strict(s: SoaVec[BodyD], dt: f64) -> f64 {
  s.x.zip(s.vx).map(|x, vx| x + vx * dt).sum()
}

fn main() with(Console) {
  let s0: SoaVec[BodyD] = soa::with_capacity[BodyD](1024usize);
  let s = (0usize..1024usize).fold(s0, |acc, i| {
    let fi = i as f64;
    acc.push(BodyD(fi * 0.25, fi * 0.1 + 1.0))
  });
  let r = sum_euler_reassoc(s, 0.5);
  let st = sum_euler_strict(s, 0.5);
  let d = r - st;
  let ad = if d < 0.0 { 0.0 - d } else { d };
  let ast = if st < 0.0 { 0.0 - st } else { st };
  let ok = ad <= ast * 0.000000000001;
  println("{ok} {r} {st}");
}
"#;
    let ast = parse_source("sum_reassoc_f64.gob", src).expect("parse ok");
    let typed = check_program("sum_reassoc_f64.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);

    assert_eq!(
        raw_ll.matches("fadd reassoc double").count(),
        1,
        "expected exactly one `fadd reassoc double` in entire module"
    );
    for forbidden in [" contract ", " fast ", " nnan ", " ninf ", " nsz ", " arcp ", " afn "] {
        assert!(!raw_ll.contains(forbidden), "unexpected flag {forbidden}");
    }

    let dir = fresh_temp_dir("sum_reassoc_f64");
    let ll_path = dir.join("sum_reassoc_f64.ll");
    fs::write(&ll_path, &raw_ll).expect("write raw ll");
    let opt_out = Command::new("opt")
        .args([
            "-passes=default<O3>",
            "-mcpu=native",
            "-pass-remarks=loop-vectorize",
            "-disable-output",
        ])
        .arg(&ll_path)
        .output()
        .expect("run opt");
    assert!(opt_out.status.success(), "{}", String::from_utf8_lossy(&opt_out.stderr));
    let remarks = String::from_utf8_lossy(&opt_out.stderr);
    assert!(
        remarks.contains("vectorized loop (vectorization width:"),
        "expected `.sum_reassoc()` f64 loop to vectorize:\n{remarks}"
    );

    let file = dir.join("sum_reassoc_f64.gob");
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
    assert!(
        String::from_utf8_lossy(&out.stdout).trim().starts_with("true "),
        "expected rel_err <= 1e-12, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn sum_reassoc_filtered_fma_vec_and_negative_guards() {
    let src = r#"
type Body = (x: f32, vx: f32);

fn pos_sum(s: SoaVec[Body], dt: f32) -> f32 {
  s.x.zip(s.vx).filter(|x, _vx| x > 0.0f32).map(|x, vx| vx.fma(dt, x)).sum_reassoc()
}

fn pos_sum_strict(s: SoaVec[Body], dt: f32) -> f32 {
  s.x.zip(s.vx).filter(|x, _vx| x > 0.0f32).map(|x, vx| vx.fma(dt, x)).sum()
}

fn vec_sum_reassoc(v: Vec[f32]) -> f32 {
  v.sum_reassoc()
}

fn main() with(Console) {
  let s0: SoaVec[Body] = soa::with_capacity[Body](1024usize);
  let s = (0usize..1024usize).fold(s0, |acc, i| {
    let fi = (i as f32) - 512.0f32;
    acc.push(Body(fi * 0.5f32, 2.0f32))
  });
  let r = pos_sum(s, 0.25f32);
  let st = pos_sum_strict(s, 0.25f32);
  let d = r - st;
  let ad = if d < 0.0f32 { 0.0f32 - d } else { d };
  let ast = if st < 0.0f32 { 0.0f32 - st } else { st };
  let ok_soa = ad <= ast * 0.00001f32;

  let v: Vec[f32] = [1.0f32, 2.0f32, 3.0f32, 4.0f32];
  let vs = vec_sum_reassoc(v);
  println("{ok_soa} {vs}");
}
"#;
    let ast = parse_source("sum_reassoc_filtered.gob", src).expect("parse ok");
    let typed = check_program("sum_reassoc_filtered.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);

    // One for pos_sum, one for vec_sum_reassoc; pos_sum_strict must have none.
    assert_eq!(
        raw_ll.matches("fadd reassoc float").count(),
        2,
        "expected exactly two `fadd reassoc float` instructions in module:\n{raw_ll}"
    );
    assert!(raw_ll.contains("call float @llvm.fma.f32("), "expected fma intrinsic");
    assert!(!raw_ll.contains("call reassoc float @llvm.fma"), "fma must not get reassoc");
    for forbidden in [" contract ", " fast ", " nnan ", " ninf ", " nsz ", " arcp ", " afn "] {
        assert!(!raw_ll.contains(forbidden), "unexpected flag {forbidden}");
    }

    let dir = fresh_temp_dir("sum_reassoc_filtered");
    let file = dir.join("sum_reassoc_filtered.gob");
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
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "true 10.0");

    let neg_cases = [
        (
            "int_i32_col",
            "type S = (i: i32); fn f(s: SoaVec[S]) -> i32 { s.i.sum_reassoc() }",
        ),
        (
            "int_i64_col",
            "type S = (i: i64); fn f(s: SoaVec[S]) -> i64 { s.i.sum_reassoc() }",
        ),
        (
            "bool_col",
            "type S = (b: bool); fn f(s: SoaVec[S]) -> bool { s.b.sum_reassoc() }",
        ),
        (
            "int_vec",
            "fn f(v: Vec[i64]) -> i64 { v.sum_reassoc() }",
        ),
        (
            "arity_2_zip",
            "type S = (x: f32, vx: f32); fn f(s: SoaVec[S]) -> f32 { s.x.zip(s.vx).sum_reassoc() }",
        ),
        (
            "extra_arg",
            "type S = (x: f32); fn f(s: SoaVec[S]) -> f32 { s.x.sum_reassoc(0.0f32) }",
        ),
    ];
    for (name, nsrc) in neg_cases {
        let nast = parse_source("neg_sum_reassoc.gob", nsrc).expect("parse ok");
        let errs = check_program("neg_sum_reassoc.gob", nsrc, &nast)
            .expect_err(&format!("case `{name}` must fail typeck"));
        assert!(!errs.is_empty(), "case `{name}` must emit a diagnostic");
    }
}
