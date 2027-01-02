//! End-to-end tests for Step 3 Strymonas-style loop fusion:
//! - `Vec[T]` sources and `write_vec(dst_vec)` sink (no unsound `align 32`)
//! - `Vec[T]` + `Vec[T]` zip + filter + fold/sum with mismatched lengths
//! - `Range` (`start..end`, `i64`, half-open) including empty range (`end <= start`)
//! - Mixed `SoaVec[T]` + `Range` zip
//! - Negative guards (filter into `write_vec`, non-POD `Vec[String]`, effectful closure, escaping stream)

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln::{EmitMode, check_program, emit_llvm_ir, lower_program, parse_source};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_temp_dir(tag: &str) -> PathBuf {
  let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
  let dir = std::env::temp_dir().join(format!("gobln_fusion_vr_{tag}_{}_{id}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).expect("create temp dir");
  dir
}

fn extract_fn<'a>(ll: &'a str, prefix: &str) -> &'a str {
  let fn_start = ll
    .lines()
    .scan(0usize, |off, line| {
      let start = *off;
      *off += line.len() + 1;
      Some((start, line))
    })
    .find(|(_, line)| line.starts_with("define ") && line.contains(prefix))
    .map(|(start, _)| start)
    .unwrap_or_else(|| panic!("expected `{prefix}` function in IR:\n{ll}"));
  let fn_end = fn_start + ll[fn_start..].find("\n}\n").expect("function end");
  &ll[fn_start..fn_end]
}

fn run_native(tag: &str, src: &str) -> String {
  let dir = fresh_temp_dir(tag);
  let file = dir.join("prog.gob");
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
  String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn run_wasi(tag: &str, src: &str) -> String {
  let dir = fresh_temp_dir(tag);
  let file = dir.join("prog.gob");
  fs::write(&file, src).expect("write source");
  let gob = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob");
  let out = Command::new(&gob)
    .args(["exec", "--target", "wasi", file.to_str().unwrap()])
    .output()
    .expect("run gob exec wasi");
  assert!(
    out.status.success(),
    "gob exec --target wasi failed:\n{}",
    String::from_utf8_lossy(&out.stderr)
  );
  String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn vec_inplace_map_write_vec_dedups_noalias_and_avoids_align32() {
  let src = r#"
fn scale_in_place(v: Vec[f32]) -> Vec[f32] {
  v.map(|x| x * 2.0f32).write_vec(v)
}

fn main() with(Console) {
  let v: Vec[f32] = [1.0f32, 2.5f32, -3.0f32, 4.0f32];
  let r = scale_in_place(v);
  println("{r[0]} {r[1]} {r[2]} {r[3]}");
}
"#;
  let ast = parse_source("vec_rmw.gob", src).expect("parse ok");
  let typed = check_program("vec_rmw.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  let fn_body = extract_fn(&raw_ll, "__gob_soa_fused_");
  let sig = fn_body.lines().next().expect("sig");

  assert!(sig.contains("internal fastcc"), "expected internal fastcc:\n{sig}");
  assert_eq!(
    sig.matches("ptr noalias").count(),
    1,
    "in-place Vec must be deduplicated into ONE `ptr noalias` param:\n{sig}"
  );
  assert!(
    !sig.contains("align 32"),
    "Vec buffer is 16B-aligned; must NOT emit unsound `align 32`:\n{sig}"
  );
  assert!(fn_body.contains("add nuw i64"), "{fn_body}");
  assert!(!fn_body.contains("@llvm.trap"), "{fn_body}");
  let _ = gobln::emit_wasm(&ir);

  assert_eq!(run_native("vec_rmw", src), "2.0 5.0 -6.0 8.0");
}

#[test]
fn vec_bool_inplace_write_vec_uses_4byte_slots() {
  let src = r#"
fn main() with(Console) {
  let v: Vec[bool] = [true, false, true, false];
  let r = v.map(|b| !b).write_vec(v);
  println("{r[0]} {r[1]} {r[2]} {r[3]}");
}
"#;
  assert_eq!(run_native("vec_bool", src), "false true false true");
}

#[test]
fn vec_zip_filter_map_sum_uses_min_len_and_no_ensure_unique() {
  let src = r#"
fn diff_pos(a: Vec[i64], b: Vec[i64]) -> i64 {
  a.zip(b).filter(|x, y| x > y).map(|x, y| x - y).sum()
}

fn main() with(Console) {
  let a: Vec[i64] = [10i64, 2i64, 8i64, 100i64, 200i64];
  let b: Vec[i64] = [4i64, 5i64, 3i64];
  println("{diff_pos(a, b)}");
}
"#;
  let ast = parse_source("vec_zip_sum.gob", src).expect("parse ok");
  let typed = check_program("vec_zip_sum.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  let sig = extract_fn(&raw_ll, "__gob_soa_fused_fold_").lines().next().expect("sig");
  assert!(sig.contains("internal fastcc"), "{sig}");
  assert_eq!(sig.matches("ptr readonly").count(), 2, "{sig}");
  assert!(!sig.contains("align 32"), "VecBuf must not carry align 32:\n{sig}");
  assert!(
    !raw_ll.contains("call ptr @gob_vec_ensure_unique") && !raw_ll.contains("call ptr @gob_soa_ensure_unique"),
    "read-only Vec zip+filter+sum must not call ensure_unique:\n{raw_ll}"
  );
  assert!(raw_ll.contains("icmp slt i64") && raw_ll.contains("select i1"), "{raw_ll}");

  // min(5, 3) = 3 -> (10,4)=+6, (2,5)=skip, (8,3)=+5 -> 11
  assert_eq!(run_native("vec_zip_sum", src), "11");
}

#[test]
fn range_map_sum_and_empty_range() {
  let src = r#"
fn gauss_sq(start: i64, end: i64) -> i64 {
  (start..end).map(|i| i * i).sum()
}

fn main() with(Console) {
  let g = gauss_sq(0i64, 10i64);
  let off = gauss_sq(2i64, 5i64);
  let empty1 = gauss_sq(5i64, 5i64);
  let empty2 = gauss_sq(10i64, 3i64);
  println("{g} {off} {empty1} {empty2}");
}
"#;
  let ast = parse_source("range_sum.gob", src).expect("parse ok");
  let typed = check_program("range_sum.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  let fn_body = extract_fn(&raw_ll, "__gob_soa_fused_fold_");
  let sig = fn_body.lines().next().expect("sig");
  assert!(sig.contains("internal fastcc"), "{sig}");
  assert!(!sig.contains("ptr"), "Range-only fold takes no pointer params:\n{sig}");
  assert!(
    fn_body.contains("call void @llvm.trap()"),
    "signed i64 range sum must emit overflow trap:\n{fn_body}"
  );
  assert!(fn_body.contains("add nuw i64"), "{fn_body}");
  // Checked signed `i64` sum splits the loop body (so raw IR uses allocas + `@llvm.trap()`),
  // and `mem2reg` lifts the accumulator and induction variable directly to `phi i64`.
  let mut opt_cmd = Command::new("opt")
    .args(["-passes=mem2reg", "-S", "-"])
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .spawn()
    .expect("spawn opt -passes=mem2reg");
  std::io::Write::write_all(opt_cmd.stdin.as_mut().unwrap(), raw_ll.as_bytes()).expect("write raw_ll");
  drop(opt_cmd.stdin.take());
  let opt_out = opt_cmd.wait_with_output().expect("opt output");
  assert!(opt_out.status.success(), "opt -passes=mem2reg failed");
  let opt_ll = String::from_utf8(opt_out.stdout).expect("utf8 opt ll");
  let opt_fn_body = extract_fn(&opt_ll, "__gob_soa_fused_fold_");
  assert!(opt_fn_body.contains("phi i64"), "{opt_fn_body}");

  // 0^2+..+9^2 = 285; 2^2+3^2+4^2 = 4+9+16 = 29; empty = 0
  assert_eq!(run_native("range_sum", src), "285 29 0 0");
}

#[test]
fn mixed_soa_vec_and_range_zip_write_col() {
  let src = r#"
type Particle = (x: f32, vx: f32);

fn drift(s: SoaVec[Particle], n: i64, dt: f32) -> SoaVec[Particle] {
  s.x.zip(0i64..n).map(|x, i| x + (i as f32) * dt).write_col(s, s.x)
}

fn main() with(Console) {
  let s0: SoaVec[Particle] = soa::with_capacity[Particle](5usize);
  let s = (0usize..5usize).fold(s0, |acc, _i| acc.push(Particle(10.0f32, 0.0f32)));
  let r = drift(s, 3i64, 0.5f32);
  println("{r.x[0]} {r.x[1]} {r.x[2]} {r.x[3]} {r.x[4]}");
}
"#;
  let ast = parse_source("soa_range.gob", src).expect("parse ok");
  let typed = check_program("soa_range.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  let fn_body = extract_fn(&raw_ll, "__gob_soa_fused_");
  let sig = fn_body.lines().next().expect("sig");
  assert!(sig.contains("internal fastcc"), "{sig}");
  assert_eq!(
    sig.matches("ptr noalias align 32").count(),
    1,
    "SoaCol retains `ptr noalias align 32`:\n{sig}"
  );
  assert!(fn_body.contains("add nuw i64"), "{fn_body}");
  assert!(raw_ll.contains("icmp sgt i64") && raw_ll.contains("select i1"), "{raw_ll}");

  // n=3 updates indices 0,1,2 -> 10.0, 10.5, 11.0; indices 3,4 stay 10.0
  assert_eq!(run_native("soa_range", src), "10.0 10.5 11.0 10.0 10.0");
}

#[test]
fn step3_guards_reject_invalid_vec_and_range_chains() {
  let cases = [
    (
      "filter_into_write_vec",
      r#"
fn main() {
  let v: Vec[i64] = [1i64, 2i64, 3i64];
  let _r = v.filter(|x| x > 1i64).map(|x| x * 2i64).write_vec(v);
}
"#,
    ),
    (
      "non_pod_vec_write_vec",
      r#"
fn main() {
  let v: Vec[String] = ["a", "b"];
  let _r = v.map(|s| s).write_vec(v);
}
"#,
    ),
    (
      "effectful_vec_write_vec",
      r#"
fn main() with(Console) {
  let v: Vec[i64] = [1i64, 2i64];
  let _r = v.map(|x| { println("{x}"); x }).write_vec(v);
}
"#,
    ),
    (
      "effectful_range_sum",
      r#"
fn main() with(Console) {
  let _r = (0i64..5i64).map(|i| { println("{i}"); i }).sum();
}
"#,
    ),
    (
      "escaping_mixed_stream",
      r#"
type P = (x: f32);
fn main() {
  let s: SoaVec[P] = soa::new[P]();
  let _st = s.x.zip(0i64..5i64);
}
"#,
    ),
  ];
  for (name, src) in cases {
    let ast = parse_source("neg_step3.gob", src).expect("parse ok");
    let errs = check_program("neg_step3.gob", src, &ast).expect_err(&format!("case `{name}` must fail typeck"));
    assert!(!errs.is_empty(), "case `{name}` must emit at least one diagnostic");
  }
}

#[test]
fn i32_range_exclusive_inclusive_negative_and_empty_fuse() {
  let src = r#"
fn sum_excl(start: i32, end: i32) -> i32 {
  (start..end).map(|i| i).sum()
}

fn sum_incl(start: i32, end: i32) -> i32 {
  (start..=end).map(|i| i).sum()
}

fn main() with(Console) {
  let a = sum_excl(0i32, 5i32);
  let b = sum_incl(0i32, 4i32);
  let c = sum_excl(5i32, 2i32);
  let d = sum_incl(5i32, 2i32);
  let e = sum_incl(-2i32, 2i32);
  let f = sum_incl(3i32, 3i32);
  let g = sum_incl(-2147483648i32, -2147483648i32);
  println("{a} {b} {c} {d} {e} {f} {g}");
}
"#;
  let ast = parse_source("range_i32.gob", src).expect("parse ok");
  let typed = check_program("range_i32.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  assert!(raw_ll.contains("__gob_soa_fused_fold_"), "expected fused fold:\n{raw_ll}");
  assert!(raw_ll.contains("sext i32") && raw_ll.contains("trunc i64"), "{raw_ll}");
  assert!(raw_ll.contains("icmp sge i64") && raw_ll.contains("icmp sgt i64"), "{raw_ll}");

  assert_eq!(run_native("range_i32", src), "10 10 0 0 0 3 -2147483648");
}

#[test]
fn usize_range_exclusive_inclusive_and_empty_fuse() {
  let src = r#"
fn sum_u_excl(start: usize, end: usize) -> usize {
  (start..end).map(|i| i).sum()
}

fn fold_u_incl(start: usize, end: usize) -> usize {
  (start..=end).map(|i| i * 2usize).fold(0usize, |acc, x| acc + x)
}

fn main() with(Console) {
  let a = sum_u_excl(0usize, 5usize);
  let b = fold_u_incl(0usize, 4usize);
  let c = sum_u_excl(5usize, 2usize);
  let d = fold_u_incl(5usize, 2usize);
  let e = fold_u_incl(3usize, 3usize);
  println("{a} {b} {c} {d} {e}");
}
"#;
  let ast = parse_source("range_usize.gob", src).expect("parse ok");
  let typed = check_program("range_usize.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  assert!(raw_ll.contains("__gob_soa_fused_fold_"), "expected fused fold:\n{raw_ll}");
  assert!(
    raw_ll.contains("zext i64") && raw_ll.contains("icmp uge i128") && raw_ll.contains("icmp ugt i128"),
    "{raw_ll}"
  );

  assert_eq!(run_native("range_usize", src), "10 20 0 0 6");
}

#[test]
fn i64_inclusive_range_in_fold_write_vec_write_col_and_max_boundary() {
  let src = r#"
type Slot = (v: i64);

fn fill_vec(dst: Vec[i64], start: i64, end: i64) -> Vec[i64] {
  (start..=end).map(|i| i * 10i64).write_vec(dst)
}

fn fill_col(s: SoaVec[Slot], start: i64, end: i64) -> SoaVec[Slot] {
  (start..=end).map(|i| i + 100i64).write_col(s, s.v)
}

fn main() with(Console) {
  let v0: Vec[i64] = [0i64, 0i64, 0i64, 0i64, 0i64];
  let v1 = fill_vec(v0, 0i64, 4i64);
  let s0: SoaVec[Slot] = soa::with_capacity[Slot](5usize);
  let s1 = (0usize..5usize).fold(s0, |acc, _i| acc.push(Slot(0i64)));
  let s2 = fill_col(s1, 0i64, 4i64);
  let max_one = (9223372036854775807i64..=9223372036854775807i64).map(|i| i).fold(0i64, |_a, x| x);
  let f = (0i64..=4i64).map(|i| i).sum();
  println("{v1[0]} {v1[4]} {s2.v[0]} {s2.v[4]} {f} {max_one}");
}
"#;
  let ast = parse_source("range_i64_incl.gob", src).expect("parse ok");
  let typed = check_program("range_i64_incl.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  assert!(raw_ll.contains("__gob_soa_fused_"), "expected fused write:\n{raw_ll}");
  assert!(raw_ll.contains("__gob_soa_fused_fold_"), "expected fused fold:\n{raw_ll}");
  assert!(raw_ll.contains("sext i64") && raw_ll.contains("icmp sge i128"), "{raw_ll}");

  assert_eq!(run_native("range_i64_incl", src), "0 40 100 104 10 9223372036854775807");
}

#[test]
fn pure_if_else_inside_fused_map_still_fuses() {
  let src = r#"
fn piecewise(start: i64, end: i64) -> i64 {
  (start..=end).map(|i| {
    if i % 2i64 == 0i64 { i * 2i64 } else { i + 10i64 }
  }).sum()
}

fn main() with(Console) {
  println("{piecewise(0i64, 4i64)}");
}
"#;
  let ast = parse_source("piecewise.gob", src).expect("parse ok");
  let typed = check_program("piecewise.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  assert!(raw_ll.contains("__gob_soa_fused_fold_"), "expected fused fold:\n{raw_ll}");

  // 0->0, 1->11, 2->4, 3->13, 4->8 => 36
  assert_eq!(run_native("piecewise", src), "36");
}

#[test]
fn wasm_parity_vec_write_vec_i32_f64_bool_empty_and_cow() {
  let src = r#"
fn scale_i32(v: Vec[i32]) -> Vec[i32] {
  v.map(|x| x * 3i32 + 1i32).write_vec(v)
}

fn scale_f64(v: Vec[f64]) -> Vec[f64] {
  v.map(|x| x * 0.5).write_vec(v)
}

fn flip_bool(v: Vec[bool]) -> Vec[bool] {
  v.map(|b| !b).write_vec(v)
}

fn main() with(Console) {
  let empty: Vec[i32] = [];
  let e_out = scale_i32(empty);
  let orig: Vec[i32] = [1i32, -2i32, 4i32];
  let upd = scale_i32(orig);
  let vf: Vec[f64] = [2.0, -5.0, 8.0];
  let rf = scale_f64(vf);
  let vb: Vec[bool] = [true, false, true];
  let rb = flip_bool(vb);
  let sum_r = vf.sum_reassoc();
  println("{e_out.len()} | {orig[0]} {orig[1]} {orig[2]} | {upd[0]} {upd[1]} {upd[2]} | {rf[0]} {rf[1]} {rf[2]} | {rb[0]} {rb[1]} {rb[2]} | {sum_r}");
}
"#;
  let expected = "0 | 1 -2 4 | 4 -5 13 | 1.0 -2.5 4.0 | false true false | 5.0";
  assert_eq!(run_native("wasm_vec_native", src), expected);
  assert_eq!(run_wasi("wasm_vec_wasi", src), expected);
}

#[test]
fn wasm_parity_range_i32_i64_usize_filter_fold_and_boundaries() {
  let src = r#"
fn piecewise(start: i64, end: i64) -> i64 {
  (start..=end).map(|i| {
    if i % 2i64 == 0i64 { i * 2i64 } else { i + 10i64 }
  }).sum()
}

fn main() with(Console) {
  let s_i32_ex = (0i32..5i32).map(|i| i).sum();
  let s_i32_in = (-2i32..=2i32).filter(|i| i > 0i32).map(|i| i * 10i32).sum();
  let s_i32_min = (-2147483648i32..=-2147483648i32).map(|i| i).fold(0i32, |_a, x| x);
  let s_i32_empty = (5i32..=2i32).map(|i| i).fold(77i32, |a, x| a + x);
  let s_i64_max = (9223372036854775807i64..=9223372036854775807i64).map(|i| i).fold(0i64, |_a, x| x);
  let s_u_ex = (0usize..5usize).map(|i| i).sum();
  let s_u_in = (0usize..=4usize).filter(|i| i % 2usize == 0usize).map(|i| i * 3usize).fold(0usize, |a, x| a + x);
  let s_u_empty = (5usize..=2usize).map(|i| i).fold(99usize, |a, x| a + x);
  let pw = piecewise(0i64, 4i64);
  let v: Vec[i64] = [0i64, 0i64, 0i64];
  let vr = (1i64..=3i64).zip(v).map(|i, _x| i * 10i64).write_vec(v);
  println("{s_i32_ex} {s_i32_in} {s_i32_min} {s_i32_empty} {s_i64_max} {s_u_ex} {s_u_in} {s_u_empty} {pw} {vr[0]} {vr[1]} {vr[2]}");
}
"#;
  let expected = "10 30 -2147483648 77 9223372036854775807 10 18 99 36 10 20 30";
  assert_eq!(run_native("wasm_rng_native", src), expected);
  assert_eq!(run_wasi("wasm_rng_wasi", src), expected);
}

#[test]
fn bare_vec_sum_routes_to_strict_soa_fused_fold_and_matches_wasm() {
  let src = r#"
fn sum_i32(v: Vec[i32]) -> i32 { v.sum() }
fn sum_i64(v: Vec[i64]) -> i64 { v.sum() }
fn sum_f32(v: Vec[f32]) -> f32 { v.sum() }
fn sum_f64(v: Vec[f64]) -> f64 { v.sum() }
fn sum_u8(v: Vec[u8]) -> u8 { v.sum() }
fn sum_u16(v: Vec[u16]) -> u16 { v.sum() }
fn sum_u32(v: Vec[u32]) -> u32 { v.sum() }
fn sum_u64(v: Vec[u64]) -> u64 { v.sum() }
fn sum_usize(v: Vec[usize]) -> usize { v.sum() }
fn bump_u16(v: Vec[u16]) -> Vec[u16] { v.map(|x| x + 1u16).write_vec(v) }

fn main() with(Console) {
  let vi32: Vec[i32] = [-2i32, 5i32, 7i32];
  let vi64: Vec[i64] = [10i64, -3i64, 8i64];
  let vf32: Vec[f32] = [1.5f32, 2.25f32, -0.75f32];
  let vf64: Vec[f64] = [1.25f64, 2.5f64, -0.25f64];
  let vu8: Vec[u8] = [1u8, 2u8, 200u8];
  let vu16: Vec[u16] = [300u16, 400u16, 500u16];
  let vu32: Vec[u32] = [1000u32, 2000u32, 3000u32];
  let vu64: Vec[u64] = [10000u64, 20000u64, 30000u64];
  let vusize: Vec[usize] = [11usize, 22usize, 33usize];

  let ei32: Vec[i32] = [];
  let ei64: Vec[i64] = [];
  let ef32: Vec[f32] = [];
  let ef64: Vec[f64] = [];
  let eu8: Vec[u8] = [];
  let eu16: Vec[u16] = [];
  let eu32: Vec[u32] = [];
  let eu64: Vec[u64] = [];
  let eusize: Vec[usize] = [];

  let bu16 = bump_u16(vu16);
  println("{sum_i32(vi32)} {sum_i64(vi64)} {sum_f32(vf32)} {sum_f64(vf64)} {sum_u8(vu8)} {sum_u16(vu16)} {sum_u32(vu32)} {sum_u64(vu64)} {sum_usize(vusize)} | {sum_i32(ei32)} {sum_i64(ei64)} {sum_f32(ef32)} {sum_f64(ef64)} {sum_u8(eu8)} {sum_u16(eu16)} {sum_u32(eu32)} {sum_u64(eu64)} {sum_usize(eusize)} | {bu16[0]} {bu16[1]} {bu16[2]}");
}
"#;
  let ast = parse_source("bare_vec_sum.gob", src).expect("parse ok");
  let typed = check_program("bare_vec_sum.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
  let fused_count = raw_ll.matches("define internal fastcc").count();
  let fold_defs: Vec<&str> = raw_ll
    .split("define ")
    .filter(|chunk| chunk.lines().next().is_some_and(|sig| sig.contains("__gob_soa_fused_fold_")))
    .collect();
  assert!(
    fold_defs.len() >= 9,
    "expected all 9 bare vec.sum() calls to emit __gob_soa_fused_fold_ (got {}, internal fastcc={fused_count})",
    fold_defs.len()
  );
  for def in &fold_defs {
    assert!(
      !def.contains(" reassoc "),
      "bare vec.sum() must stay strict IEEE 754 without `reassoc`:\n{def}"
    );
  }
  assert!(
    raw_ll.contains("getelementptr i32, ptr") && raw_ll.contains("trunc i32") && raw_ll.contains("zext i16"),
    "expected 4-byte i32 slot lowering for Vec[u16] SoaColLoad/Store"
  );
  let _ = gobln::emit_wasm(&ir);

  let expected = "10 15 3.0 3.5 203 1200 6000 60000 66 | 0 0 0.0 0.0 0 0 0 0 0 | 301 401 501";
  assert_eq!(run_native("bare_vec_sum_native", src), expected);
  assert_eq!(run_wasi("bare_vec_sum_wasi", src), expected);
}

#[test]
fn bare_vec_sum_non_numeric_preserves_e0303() {
  for src in [
    r#"
fn main() with(Console) {
  let vs: Vec[String] = ["a", "b"];
  println("{vs.sum()}");
}
"#,
    r#"
fn main() with(Console) {
  let vb: Vec[bool] = [true, false];
  println("{vb.sum()}");
}
"#,
  ] {
    let ast = parse_source("vec_sum_err.gob", src).expect("parse ok");
    let errs = check_program("vec_sum_err.gob", src, &ast).expect_err("expected E0303");
    assert!(
      errs.iter().any(|d| d.error_code == "E0303_UNSATISFIED_TRAIT_BOUND"),
      "expected E0303_UNSATISFIED_TRAIT_BOUND for:\n{src}\ngot: {errs:?}"
    );
  }
}
