use std::path::PathBuf;
use std::process::Command;

use gobln::{EmitMode, check_program, emit_llvm_ir, lower_program, parse_source};

fn fresh_temp_dir(tag: &str) -> PathBuf {
  let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_nanos();
  let dir = std::env::temp_dir().join(format!("gobln_simd_{tag}_{}_{nanos}", std::process::id()));
  std::fs::create_dir_all(&dir).expect("mkdir");
  dir
}

fn gob_bin() -> PathBuf {
  PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gob")
}

fn run_native(tag: &str, src: &str) -> String {
  let dir = fresh_temp_dir(tag);
  let file = dir.join("main.gob");
  std::fs::write(&file, src).expect("write src");
  let out = Command::new(gob_bin())
    .args(["exec", "--target", "native", file.to_str().unwrap()])
    .output()
    .expect("run gob exec --target native");
  let _ = std::fs::remove_dir_all(&dir);
  assert!(
    out.status.success(),
    "gob exec failed:\nstdout:\n{}\nstderr:\n{}",
    String::from_utf8_lossy(&out.stdout),
    String::from_utf8_lossy(&out.stderr)
  );
  String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn run_wasi_raw(tag: &str, src: &str) -> std::process::Output {
  let dir = fresh_temp_dir(tag);
  let file = dir.join("main.gob");
  std::fs::write(&file, src).expect("write src");
  let out = Command::new(gob_bin())
    .args(["exec", "--target", "wasi", file.to_str().unwrap()])
    .output()
    .expect("run gob exec --target wasi");
  let _ = std::fs::remove_dir_all(&dir);
  out
}

fn run_wasi(tag: &str, src: &str) -> String {
  let out = run_wasi_raw(tag, src);
  assert!(
    out.status.success(),
    "gob exec --target wasi failed:\nstdout:\n{}\nstderr:\n{}",
    String::from_utf8_lossy(&out.stdout),
    String::from_utf8_lossy(&out.stderr)
  );
  String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn simd_f32x4_and_f64x2_ops_args_returns_and_ieee_semantics() {
  let src = r#"
fn add_f32x4(a: f32x4, b: f32x4) -> f32x4 { a + b }
fn sub_f32x4(a: f32x4, b: f32x4) -> f32x4 { a - b }
fn mul_f32x4(a: f32x4, b: f32x4) -> f32x4 { a * b }
fn div_f32x4(a: f32x4, b: f32x4) -> f32x4 { a / b }
fn fma_f32x4(x: f32x4, a: f32x4, b: f32x4) -> f32x4 { x.fma(a, b) }
fn sqrt_f32x4(v: f32x4) -> f32x4 { v.sqrt() }
fn rsqrt_f32x4(v: f32x4) -> f32x4 { v.rsqrt_approx() }
fn min_f32x4(a: f32x4, b: f32x4) -> f32x4 { a.min(b) }
fn max_f32x4(a: f32x4, b: f32x4) -> f32x4 { a.max(b) }
fn sum_f32x4_strict(v: f32x4) -> f32 { v.sum() }
fn sum_f32x4_reassoc(v: f32x4) -> f32 { v.sum_reassoc() }

fn add_f64x2(a: f64x2, b: f64x2) -> f64x2 { a + b }
fn fma_f64x2(x: f64x2, a: f64x2, b: f64x2) -> f64x2 { x.fma(a, b) }
fn sqrt_f64x2(v: f64x2) -> f64x2 { v.sqrt() }
fn rsqrt_f64x2(v: f64x2) -> f64x2 { v.rsqrt_approx() }
fn min_f64x2(a: f64x2, b: f64x2) -> f64x2 { a.min(b) }
fn max_f64x2(a: f64x2, b: f64x2) -> f64x2 { a.max(b) }
fn sum_f64x2_strict(v: f64x2) -> f64 { v.sum() }
fn sum_f64x2_reassoc(v: f64x2) -> f64 { v.sum_reassoc() }

fn main() with(Console) {
  let a = f32x4::new(1.0f32, 4.0f32, 9.0f32, 16.0f32);
  let b = f32x4::splat(2.0f32);
  let c = add_f32x4(a, b);
  let d = sub_f32x4(a, b);
  let e = mul_f32x4(a, b);
  let f = div_f32x4(a, b);
  let g = fma_f32x4(a, b, f32x4::splat(1.0f32));
  let s = sqrt_f32x4(a);
  let r = rsqrt_f32x4(f32x4::splat(4.0f32));
  let mn = min_f32x4(a, f32x4::new(3.0f32, 2.0f32, 10.0f32, 8.0f32));
  let mx = max_f32x4(a, f32x4::new(3.0f32, 2.0f32, 10.0f32, 8.0f32));

  // Strict left-to-right sum order: ((1e16 + 1.0) - 1e16) + 1.0 == 1.0
  let order = f64x2::new(1.0e16f64, 1.0f64);
  let big_f32 = f32x4::new(1.0e8f32, 1.0f32, -1.0e8f32, 1.0f32);
  let s32_strict = sum_f32x4_strict(big_f32);
  let s32_re = sum_f32x4_reassoc(f32x4::new(1.0f32, 2.0f32, 3.0f32, 4.0f32));

  let da = f64x2::new(4.0f64, 9.0f64);
  let db = f64x2::splat(2.0f64);
  let dc = add_f64x2(da, db);
  let dg = fma_f64x2(da, db, f64x2::splat(0.5f64));
  let ds = sqrt_f64x2(da);
  let dr = rsqrt_f64x2(f64x2::splat(4.0f64));
  let dmn = min_f64x2(da, f64x2::new(5.0f64, 7.0f64));
  let dmx = max_f64x2(da, f64x2::new(5.0f64, 7.0f64));
  let dsum = sum_f64x2_strict(da);
  let dsum_re = sum_f64x2_reassoc(da);

  // IEEE 754-2019 minimum/maximum: NaN propagates and -0.0 < +0.0.
  let nan = 0.0f64 / 0.0f64;
  let mn_nan = min_f64x2(f64x2::new(nan, -0.0f64), f64x2::new(1.0f64, 0.0f64));
  let mx_nan = max_f64x2(f64x2::new(1.0f64, -0.0f64), f64x2::new(nan, 0.0f64));
  let nan_ok = Float::is_nan(mn_nan.lane(0)) && Float::is_nan(mx_nan.lane(0));
  let neg_zero_ok = (1.0f64 / mn_nan.lane(1)) < 0.0f64 && (1.0f64 / mx_nan.lane(1)) > 0.0f64;
  let order_sum = sum_f64x2_strict(order);

  println("{c.lane(0)} {c.lane(3)} | {d.lane(1)} {e.lane(2)} {f.lane(3)} | {g.lane(0)} {g.lane(3)} | {s.lane(0)} {s.lane(1)} {s.lane(2)} {s.lane(3)} | {r.lane(0)} | {mn.lane(0)} {mn.lane(1)} {mx.lane(2)} {mx.lane(3)} | {s32_strict} {s32_re} | {dc.lane(0)} {dc.lane(1)} {dg.lane(0)} {dg.lane(1)} {ds.lane(0)} {ds.lane(1)} {dr.lane(0)} {dmn.lane(0)} {dmn.lane(1)} {dmx.lane(0)} {dmx.lane(1)} {dsum} {dsum_re} | {nan_ok} {neg_zero_ok} {order_sum}");
}
"#;
  let ast = parse_source("simd.gob", src).expect("parse ok");
  let typed = check_program("simd.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let ll = emit_llvm_ir(&ir, EmitMode::Executable);

  assert!(ll.contains("fadd <4 x float>"));
  assert!(ll.contains("fsub <4 x float>"));
  assert!(ll.contains("fmul <4 x float>"));
  assert!(ll.contains("fdiv <4 x float>"));
  assert!(ll.contains("call <4 x float> @llvm.fma.v4f32("));
  assert!(ll.contains("call <4 x float> @llvm.sqrt.v4f32("));
  assert!(ll.contains("fdiv arcp afn <4 x float>"));
  assert!(ll.contains("call <4 x float> @llvm.minimum.v4f32("));
  assert!(ll.contains("call <4 x float> @llvm.maximum.v4f32("));

  assert!(
    ll.contains("extractelement <4 x float>") && !ll.contains("fadd reassoc float"),
    "strict f32x4 sum must use extractelement + fadd without reassoc"
  );
  assert_eq!(
    ll.matches("call reassoc float @llvm.vector.reduce.fadd.v4f32(").count(),
    1,
    "expected exactly 1 reassoc vector.reduce.fadd.v4f32"
  );

  assert!(ll.contains("fadd <2 x double>"));
  assert!(ll.contains("call <2 x double> @llvm.fma.v2f64("));
  assert!(ll.contains("call <2 x double> @llvm.sqrt.v2f64("));
  assert!(ll.contains("call <2 x double> @llvm.minimum.v2f64("));
  assert!(ll.contains("call <2 x double> @llvm.maximum.v2f64("));
  assert!(
    ll.contains("extractelement <2 x double>") && !ll.contains("fadd reassoc double"),
    "strict f64x2 sum must not use reassoc"
  );
  assert_eq!(
    ll.matches("call reassoc double @llvm.vector.reduce.fadd.v2f64(").count(),
    1,
    "expected exactly 1 reassoc vector.reduce.fadd.v2f64"
  );
  assert_eq!(
    ll.matches("call reassoc").count(),
    2,
    "only the 2 explicit sum_reassoc() calls may emit `call reassoc`"
  );

  let _ = gobln::emit_wasm(&ir);

  let expected = "3.0 18.0 | 2.0 18.0 8.0 | 3.0 33.0 | 1.0 2.0 3.0 4.0 | 0.5 | 1.0 2.0 10.0 16.0 | 1.0 10.0 | 6.0 11.0 8.5 18.5 2.0 3.0 0.5 4.0 7.0 5.0 9.0 13.0 13.0 | true true 10000000000000000.0";
  let out = run_native("simd_native", src);
  assert_eq!(out, expected);
}

#[test]
fn simd_rejects_invalid_lanes_and_scalar_mismatches() {
  let cases = [
    (
      "f32x4 lane(4) out of range",
      "fn main() { let v = f32x4::splat(1.0f32); let _ = v.lane(4); }",
    ),
    (
      "f64x2 lane(2) out of range",
      "fn main() { let v = f64x2::splat(1.0f64); let _ = v.lane(2); }",
    ),
    ("non-constant lane index", "fn bad(v: f32x4, i: i32) -> f32 { v.lane(i) }"),
    ("f32x4 + f32 mismatch", "fn bad(a: f32x4, b: f32) -> f32x4 { a + b }"),
    ("f32x4 % f32x4 unsupported", "fn bad(a: f32x4, b: f32x4) -> f32x4 { a % b }"),
  ];
  for (label, src) in cases {
    let ast = parse_source("simd_err.gob", src).expect("parse ok");
    let err = check_program("simd_err.gob", src, &ast);
    assert!(err.is_err(), "expected type error for `{label}`:\n{src}");
  }
}

#[test]
fn simd_wasm_parity_f32x4_and_f64x2() {
  let src = r#"
fn add_f32x4(a: f32x4, b: f32x4) -> f32x4 { a + b }
fn sub_f32x4(a: f32x4, b: f32x4) -> f32x4 { a - b }
fn mul_f32x4(a: f32x4, b: f32x4) -> f32x4 { a * b }
fn div_f32x4(a: f32x4, b: f32x4) -> f32x4 { a / b }
fn sqrt_f32x4(v: f32x4) -> f32x4 { v.sqrt() }
fn rsqrt_f32x4(v: f32x4) -> f32x4 { v.rsqrt_approx() }
fn min_f32x4(a: f32x4, b: f32x4) -> f32x4 { a.min(b) }
fn max_f32x4(a: f32x4, b: f32x4) -> f32x4 { a.max(b) }
fn sum_f32x4_strict(v: f32x4) -> f32 { v.sum() }
fn sum_f32x4_reassoc(v: f32x4) -> f32 { v.sum_reassoc() }

fn add_f64x2(a: f64x2, b: f64x2) -> f64x2 { a + b }
fn sub_f64x2(a: f64x2, b: f64x2) -> f64x2 { a - b }
fn mul_f64x2(a: f64x2, b: f64x2) -> f64x2 { a * b }
fn div_f64x2(a: f64x2, b: f64x2) -> f64x2 { a / b }
fn sqrt_f64x2(v: f64x2) -> f64x2 { v.sqrt() }
fn rsqrt_f64x2(v: f64x2) -> f64x2 { v.rsqrt_approx() }
fn min_f64x2(a: f64x2, b: f64x2) -> f64x2 { a.min(b) }
fn max_f64x2(a: f64x2, b: f64x2) -> f64x2 { a.max(b) }
fn sum_f64x2_strict(v: f64x2) -> f64 { v.sum() }
fn sum_f64x2_reassoc(v: f64x2) -> f64 { v.sum_reassoc() }

fn main() with(Console) {
  let a = f32x4::new(1.0f32, 4.0f32, 9.0f32, 16.0f32);
  let b = f32x4::splat(2.0f32);
  let c = add_f32x4(a, b);
  let d = sub_f32x4(a, b);
  let e = mul_f32x4(a, b);
  let f = div_f32x4(a, b);
  let s = sqrt_f32x4(a);
  let r = rsqrt_f32x4(f32x4::new(4.0f32, 16.0f32, 4.0f32, 16.0f32));
  let mn = min_f32x4(a, f32x4::new(3.0f32, 2.0f32, 10.0f32, 8.0f32));
  let mx = max_f32x4(a, f32x4::new(3.0f32, 2.0f32, 10.0f32, 8.0f32));
  let big_f32 = f32x4::new(1.0e8f32, 1.0f32, -1.0e8f32, 1.0f32);
  let s32_strict = sum_f32x4_strict(big_f32);
  let s32_re = sum_f32x4_reassoc(f32x4::new(1.0f32, 2.0f32, 3.0f32, 4.0f32));

  let nan32 = 0.0f32 / 0.0f32;
  let mn32_nan = min_f32x4(f32x4::new(nan32, -0.0f32, 1.0f32, 2.0f32), f32x4::new(1.0f32, 0.0f32, 0.0f32, 3.0f32));
  let mx32_nan = max_f32x4(f32x4::new(1.0f32, -0.0f32, 1.0f32, 2.0f32), f32x4::new(nan32, 0.0f32, 0.0f32, 3.0f32));
  let nan32_ok = Float::is_nan(mn32_nan.lane(0)) && Float::is_nan(mx32_nan.lane(0));
  let nz32_ok = (1.0f32 / mn32_nan.lane(1)) < 0.0f32 && (1.0f32 / mx32_nan.lane(1)) > 0.0f32;

  let da = f64x2::new(4.0f64, 16.0f64);
  let db = f64x2::splat(2.0f64);
  let dc = add_f64x2(da, db);
  let dd = sub_f64x2(da, db);
  let de = mul_f64x2(da, db);
  let df = div_f64x2(da, db);
  let ds = sqrt_f64x2(da);
  let dr = rsqrt_f64x2(da);
  let dmn = min_f64x2(da, f64x2::new(5.0f64, 7.0f64));
  let dmx = max_f64x2(da, f64x2::new(5.0f64, 7.0f64));
  let dsum = sum_f64x2_strict(da);
  let dsum_re = sum_f64x2_reassoc(da);

  let nan64 = 0.0f64 / 0.0f64;
  let mn64_nan = min_f64x2(f64x2::new(nan64, -0.0f64), f64x2::new(1.0f64, 0.0f64));
  let mx64_nan = max_f64x2(f64x2::new(1.0f64, -0.0f64), f64x2::new(nan64, 0.0f64));
  let nan64_ok = Float::is_nan(mn64_nan.lane(0)) && Float::is_nan(mx64_nan.lane(0));
  let nz64_ok = (1.0f64 / mn64_nan.lane(1)) < 0.0f64 && (1.0f64 / mx64_nan.lane(1)) > 0.0f64;

  println("{c.lane(0)} {c.lane(3)} | {d.lane(1)} {e.lane(2)} {f.lane(3)} | {s.lane(0)} {s.lane(1)} {s.lane(2)} {s.lane(3)} | {r.lane(0)} {r.lane(1)} | {mn.lane(0)} {mn.lane(1)} {mx.lane(2)} {mx.lane(3)} | {s32_strict} {s32_re} | {nan32_ok} {nz32_ok} | {dc.lane(0)} {dc.lane(1)} {dd.lane(0)} {de.lane(1)} {df.lane(1)} | {ds.lane(0)} {ds.lane(1)} | {dr.lane(0)} {dr.lane(1)} | {dmn.lane(0)} {dmn.lane(1)} {dmx.lane(0)} {dmx.lane(1)} | {dsum} {dsum_re} | {nan64_ok} {nz64_ok}");
}
"#;
  let ast = parse_source("simd_wasm.gob", src).expect("parse ok");
  let typed = check_program("simd_wasm.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let wasm_bytes = gobln::emit_wasm(&ir);
  wasmparser::validate(&wasm_bytes).expect("wasmparser validates SIMD module");

  let native = run_native("simd_parity_native", src);
  let wasi = run_wasi("simd_parity_wasi", src);
  assert_eq!(native, wasi);
  assert_eq!(
    wasi,
    "3.0 18.0 | 2.0 18.0 8.0 | 1.0 2.0 3.0 4.0 | 0.5 0.25 | 1.0 2.0 10.0 16.0 | 1.0 10.0 | true true | 6.0 18.0 2.0 32.0 8.0 | 2.0 4.0 | 0.5 0.25 | 4.0 7.0 5.0 16.0 | 20.0 20.0 | true true"
  );
}

#[test]
fn simd_fma_traps_on_wasm() {
  for src in [
    r#"
fn main() with(Console) {
  let a = f32x4::splat(2.0f32);
  let r = a.fma(a, a);
  println("{r.lane(0)}");
}
"#,
    r#"
fn main() with(Console) {
  let a = f64x2::splat(2.0f64);
  let r = a.fma(a, a);
  println("{r.lane(0)}");
}
"#,
  ] {
    let out = run_wasi_raw("simd_fma_trap", src);
    assert!(!out.status.success(), "expected Wasm unreachable trap for SimdFma:\n{src}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
      stderr.contains("unreachable"),
      "expected `unreachable` trap message, got:\n{stderr}"
    );
  }
}

fn run_native_raw(tag: &str, src: &str) -> std::process::Output {
  let dir = fresh_temp_dir(tag);
  let file = dir.join("main.gob");
  std::fs::write(&file, src).expect("write src");
  let out = Command::new(gob_bin())
    .args(["exec", "--target", "native", file.to_str().unwrap()])
    .output()
    .expect("run gob exec --target native");
  let _ = std::fs::remove_dir_all(&dir);
  out
}

#[test]
fn soa_col_load_store_simd_aligned_unaligned_and_cow() {
  let src = r#"
type Elem = (x: f32, y: f64);

fn main() with(Console) {
  let s0: SoaVec[Elem] = soa::with_capacity[Elem](8usize);
  let s = (0usize..8usize).fold(s0, |acc, i| {
    acc.push(Elem(i as f32, (i * 10usize) as f64))
  });

  // Aligned & unaligned loads.
  let f0 = s.col_load_f32x4(s.x, 0usize);
  let f1 = s.col_load_f32x4(s.x, 1usize);
  let f3 = s.col_load_f32x4(s.x, 3usize);
  let f4 = s.col_load_f32x4(s.x, 4usize);

  let d0 = s.col_load_f64x2(s.y, 0usize);
  let d1 = s.col_load_f64x2(s.y, 1usize);
  let d2 = s.col_load_f64x2(s.y, 2usize);
  let d3 = s.col_load_f64x2(s.y, 3usize);

  // CoW stores on shared `s` (rc > 1) at unaligned indices must NOT mutate `s`.
  let s_f = s.col_store_f32x4(s.x, 1usize, f32x4::new(100.0f32, 101.0f32, 102.0f32, 103.0f32));
  let s_d = s_f.col_store_f64x2(s_f.y, 3usize, f64x2::new(300.0f64, 301.0f64));
  let s_a = s_d.col_store_f32x4(s_d.x, 4usize, f32x4::splat(77.0f32));
  let s_b = s_a.col_store_f64x2(s_a.y, 0usize, f64x2::new(-5.0f64, -6.0f64));

  // Confirm `s` is untouched (CoW).
  let orig_f = s.col_load_f32x4(s.x, 1usize);
  let orig_d = s.col_load_f64x2(s.y, 3usize);

  println("{f0.lane(0)} {f0.lane(3)} {f1.lane(0)} {f1.lane(3)} {f3.lane(0)} {f4.lane(3)} | {d0.lane(0)} {d0.lane(1)} {d1.lane(0)} {d2.lane(1)} {d3.lane(0)} {d3.lane(1)} | {orig_f.lane(0)} {orig_f.lane(3)} {orig_d.lane(0)} {orig_d.lane(1)} | {s_b.x[0]} {s_b.x[1]} {s_b.x[3]} {s_b.x[4]} {s_b.x[7]} | {s_b.y[0]} {s_b.y[1]} {s_b.y[3]} {s_b.y[4]}");
}
"#;
  let ir_src = r#"
type Elem = (x: f32, y: f64);
fn ld_f32(s: SoaVec[Elem], i: usize) -> f32x4 { s.col_load_f32x4(s.x, i) }
fn st_f32(s: SoaVec[Elem], i: usize, v: f32x4) -> SoaVec[Elem] { s.col_store_f32x4(s.x, i, v) }
fn ld_f64(s: SoaVec[Elem], i: usize) -> f64x2 { s.col_load_f64x2(s.y, i) }
fn st_f64(s: SoaVec[Elem], i: usize, v: f64x2) -> SoaVec[Elem] { s.col_store_f64x2(s.y, i, v) }
fn main() {
  let s: SoaVec[Elem] = soa::with_capacity[Elem](8usize);
  let s1 = st_f32(s, 1usize, ld_f32(s, 0usize));
  let _ = st_f64(s1, 1usize, ld_f64(s1, 0usize));
}
"#;
  let ast = parse_source("soa_simd.gob", ir_src).expect("parse ok");
  let typed = check_program("soa_simd.gob", ir_src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let ll = emit_llvm_ir(&ir, EmitMode::Executable);

  assert!(
    ll.contains("alloca <4 x float>, align 16"),
    "SIMD stack local must be 16-byte aligned"
  );
  assert!(
    ll.contains("alloca <2 x double>, align 16"),
    "SIMD stack local must be 16-byte aligned"
  );
  assert!(ll.contains("getelementptr float, ptr"), "missing float GEP");
  assert!(
    ll.contains("load <4 x float>, ptr") && ll.contains(", align 4"),
    "missing align 4 f32x4 load"
  );
  assert!(
    ll.contains("store <4 x float>") && ll.contains(", align 4"),
    "missing align 4 f32x4 store"
  );
  assert!(ll.contains("getelementptr double, ptr"), "missing double GEP");
  assert!(
    ll.contains("load <2 x double>, ptr") && ll.contains(", align 8"),
    "missing align 8 f64x2 load"
  );
  assert!(
    ll.contains("store <2 x double>") && ll.contains(", align 8"),
    "missing align 8 f64x2 store"
  );
  assert!(
    !ll.contains("call i64 @gob_soa_col_get(") && !ll.contains("call ptr @gob_soa_col_set("),
    "SIMD SoaVec ops must bypass 64-bit gob_soa_col_get/set"
  );
  assert!(!ll.contains("pack_to_i64"), "unexpected pack_to_i64 in LLVM IR");
  assert!(
    !ll.contains("call ptr @gob_soa_push_value("),
    "SIMD SoaVec ops must not call gob_soa_push_value"
  );

  let expected = "0.0 3.0 1.0 4.0 3.0 7.0 | 0.0 10.0 10.0 30.0 30.0 40.0 | 1.0 4.0 30.0 40.0 | 0.0 100.0 102.0 77.0 77.0 | -5.0 -6.0 300.0 301.0";
  assert_eq!(run_native("soa_simd_native", src), expected);
}

#[test]
fn soa_col_simd_oob_traps() {
  for (tag, src) in [
    (
      "f32x4_load_oob",
      r#"
type Elem = (x: f32, y: f64);
fn main() with(Console) {
  let s0: SoaVec[Elem] = soa::with_capacity[Elem](4usize);
  let s = (0usize..4usize).fold(s0, |acc, i| acc.push(Elem(i as f32, i as f64)));
  let v = s.col_load_f32x4(s.x, 1usize);
  println("{v.lane(0)}");
}
"#,
    ),
    (
      "f32x4_store_oob",
      r#"
type Elem = (x: f32, y: f64);
fn main() with(Console) {
  let s0: SoaVec[Elem] = soa::with_capacity[Elem](4usize);
  let s = (0usize..4usize).fold(s0, |acc, i| acc.push(Elem(i as f32, i as f64)));
  let s2 = s.col_store_f32x4(s.x, 1usize, f32x4::splat(1.0f32));
  println("{s2.x[0]}");
}
"#,
    ),
    (
      "f64x2_load_oob",
      r#"
type Elem = (x: f32, y: f64);
fn main() with(Console) {
  let s0: SoaVec[Elem] = soa::with_capacity[Elem](4usize);
  let s = (0usize..4usize).fold(s0, |acc, i| acc.push(Elem(i as f32, i as f64)));
  let v = s.col_load_f64x2(s.y, 3usize);
  println("{v.lane(0)}");
}
"#,
    ),
    (
      "f64x2_store_oob",
      r#"
type Elem = (x: f32, y: f64);
fn main() with(Console) {
  let s0: SoaVec[Elem] = soa::with_capacity[Elem](4usize);
  let s = (0usize..4usize).fold(s0, |acc, i| acc.push(Elem(i as f32, i as f64)));
  let s2 = s.col_store_f64x2(s.y, 3usize, f64x2::splat(1.0f64));
  println("{s2.y[0]}");
}
"#,
    ),
    (
      "empty_load_oob",
      r#"
type Elem = (x: f32, y: f64);
fn main() with(Console) {
  let s: SoaVec[Elem] = soa::with_capacity[Elem](0usize);
  let v = s.col_load_f32x4(s.x, 0usize);
  println("{v.lane(0)}");
}
"#,
    ),
  ] {
    let out = run_native_raw(tag, src);
    assert!(!out.status.success(), "expected OOB trap for `{tag}`");
  }
}

#[test]
fn soa_col_simd_rejects_mismatched_col_and_receiver() {
  let cases = [
    (
      "col_load_f32x4 on f64 col",
      r#"
type Elem = (x: f32, y: f64);
fn bad(s: SoaVec[Elem]) -> f32x4 { s.col_load_f32x4(s.y, 0usize) }
"#,
    ),
    (
      "col_load_f64x2 on f32 col",
      r#"
type Elem = (x: f32, y: f64);
fn bad(s: SoaVec[Elem]) -> f64x2 { s.col_load_f64x2(s.x, 0usize) }
"#,
    ),
    (
      "col_store_f32x4 on f64 col",
      r#"
type Elem = (x: f32, y: f64);
fn bad(s: SoaVec[Elem], v: f32x4) -> SoaVec[Elem] { s.col_store_f32x4(s.y, 0usize, v) }
"#,
    ),
    (
      "col from different SoaVec",
      r#"
type Elem = (x: f32, y: f64);
fn bad(a: SoaVec[Elem], b: SoaVec[Elem]) -> f32x4 { a.col_load_f32x4(b.x, 0usize) }
"#,
    ),
  ];
  for (label, src) in cases {
    let ast = parse_source("soa_simd_err.gob", src).expect("parse ok");
    let err = check_program("soa_simd_err.gob", src, &ast);
    assert!(err.is_err(), "expected type error for `{label}`:\n{src}");
  }
}

#[test]
fn simd_cmp_and_select_native_wasm_parity_and_llvm_ir() {
  let src = r#"
fn mask_gt_f32(a: f32x4, b: f32x4) -> boolx4 { a.gt(b) }
fn mask_gt_f64(a: f64x2, b: f64x2) -> boolx2 { a.gt(b) }

fn main() with(Console) {
  let t = f32x4::splat(1.0f32);
  let f = f32x4::splat(0.0f32);
  let nan32 = 0.0f32 / 0.0f32;
  let a = f32x4::new(1.0f32, 2.0f32, -0.0f32, nan32);
  let b = f32x4::new(1.0f32, 1.0f32, 0.0f32, 1.0f32);

  let eq = f32x4::select(a.eq(b), t, f);
  let ne = f32x4::select(a.ne(b), t, f);
  let lt = f32x4::select(a.lt(b), t, f);
  let le = f32x4::select(a.le(b), t, f);
  let gt = f32x4::select(mask_gt_f32(a, b), t, f);
  let ge = f32x4::select(a.ge(b), t, f);

  // Branchless guard pattern matching `gob-simd.gob`:
  let eps = f32x4::splat(0.0001f32);
  let r2 = f32x4::new(0.0001f32, 4.0f32, 0.0f32, 16.0f32);
  let inv_r = f32x4::select(r2.gt(eps), r2.rsqrt_approx(), f32x4::splat(0.0f32));

  let dt = f64x2::splat(1.0f64);
  let df = f64x2::splat(0.0f64);
  let nan64 = 0.0f64 / 0.0f64;
  let da = f64x2::new(-0.0f64, nan64);
  let db = f64x2::new(0.0f64, 1.0f64);
  let deq = f64x2::select(da.eq(db), dt, df);
  let dne = f64x2::select(da.ne(db), dt, df);
  let dlt = f64x2::select(da.lt(db), dt, df);
  let dle = f64x2::select(da.le(db), dt, df);
  let dgt = f64x2::select(mask_gt_f64(da, db), dt, df);
  let dge = f64x2::select(da.ge(db), dt, df);

  println("{eq.lane(0)} {eq.lane(1)} {eq.lane(2)} {eq.lane(3)} | {ne.lane(0)} {ne.lane(1)} {ne.lane(2)} {ne.lane(3)} | {lt.lane(0)} {lt.lane(2)} {lt.lane(3)} | {le.lane(0)} {le.lane(1)} {le.lane(2)} {le.lane(3)} | {gt.lane(0)} {gt.lane(1)} {gt.lane(2)} {gt.lane(3)} | {ge.lane(0)} {ge.lane(2)} {ge.lane(3)} | {inv_r.lane(0)} {inv_r.lane(1)} {inv_r.lane(2)} {inv_r.lane(3)} | {deq.lane(0)} {deq.lane(1)} {dne.lane(0)} {dne.lane(1)} {dlt.lane(0)} {dlt.lane(1)} {dle.lane(0)} {dle.lane(1)} {dgt.lane(0)} {dgt.lane(1)} {dge.lane(0)} {dge.lane(1)}");
}
"#;
  let ast = parse_source("simd_cmp.gob", src).expect("parse ok");
  let typed = check_program("simd_cmp.gob", src, &ast).expect("typeck ok");
  let ir = lower_program(&typed);
  let ll = emit_llvm_ir(&ir, EmitMode::Executable);
  assert!(ll.contains("fcmp oeq <4 x float>"));
  assert!(ll.contains("fcmp une <4 x float>"));
  assert!(ll.contains("fcmp olt <4 x float>"));
  assert!(ll.contains("fcmp ole <4 x float>"));
  assert!(ll.contains("fcmp ogt <4 x float>"));
  assert!(ll.contains("fcmp oge <4 x float>"));
  assert!(ll.contains("select <4 x i1>"));
  assert!(ll.contains("fcmp ogt <2 x double>"));
  assert!(ll.contains("select <2 x i1>"));

  let wasm_bytes = gobln::emit_wasm(&ir);
  wasmparser::validate(&wasm_bytes).expect("wasmparser validates SIMD cmp/select");

  let native = run_native("simd_cmp_native", src);
  let wasi = run_wasi("simd_cmp_wasi", src);
  assert_eq!(native, wasi);
  assert_eq!(
    wasi,
    "1.0 0.0 1.0 0.0 | 0.0 1.0 0.0 1.0 | 0.0 0.0 0.0 | 1.0 0.0 1.0 0.0 | 0.0 1.0 0.0 0.0 | 1.0 1.0 0.0 | 0.0 0.5 0.0 0.25 | 1.0 0.0 0.0 1.0 0.0 0.0 1.0 0.0 0.0 0.0 1.0 0.0"
  );
}

#[test]
fn simd_cmp_and_select_reject_mismatched_types() {
  for (label, src) in [
    (
      "f32x4::select with boolx2 mask",
      "fn bad(m: boolx2, a: f32x4, b: f32x4) -> f32x4 { f32x4::select(m, a, b) }",
    ),
    (
      "f64x2::select with boolx4 mask",
      "fn bad(m: boolx4, a: f64x2, b: f64x2) -> f64x2 { f64x2::select(m, a, b) }",
    ),
    ("f32x4.gt(f64x2)", "fn bad(a: f32x4, b: f64x2) -> boolx4 { a.gt(b) }"),
    (
      "f32x4::select with f64x2 branches",
      "fn bad(m: boolx4, a: f64x2, b: f64x2) -> f32x4 { f32x4::select(m, a, b) }",
    ),
  ] {
    let ast = parse_source("simd_cmp_err.gob", src).expect("parse ok");
    let err = check_program("simd_cmp_err.gob", src, &ast);
    assert!(err.is_err(), "expected type error for `{label}`:\n{src}");
  }
}

#[test]
fn simd_f32x8_ops_cmp_select_and_llvm_ir() {
  let src = r#"
fn add8(a: f32x8, b: f32x8) -> f32x8 { a + b }
fn sub8(a: f32x8, b: f32x8) -> f32x8 { a - b }
fn mul8(a: f32x8, b: f32x8) -> f32x8 { a * b }
fn div8(a: f32x8, b: f32x8) -> f32x8 { a / b }
fn fma8(x: f32x8, a: f32x8, b: f32x8) -> f32x8 { x.fma(a, b) }
fn sqrt8(v: f32x8) -> f32x8 { v.sqrt() }
fn rsqrt8(v: f32x8) -> f32x8 { v.rsqrt_approx() }
fn min8(a: f32x8, b: f32x8) -> f32x8 { a.min(b) }
fn max8(a: f32x8, b: f32x8) -> f32x8 { a.max(b) }
fn sum8_strict(v: f32x8) -> f32 { v.sum() }
fn sum8_reassoc(v: f32x8) -> f32 { v.sum_reassoc() }
fn mask_gt8(a: f32x8, b: f32x8) -> boolx8 { a.gt(b) }
fn sel8(m: boolx8, a: f32x8, b: f32x8) -> f32x8 { f32x8::select(m, a, b) }

fn main() with(Console) {
  let a = f32x8::new(1.0f32, 4.0f32, 9.0f32, 16.0f32, 25.0f32, 36.0f32, 49.0f32, 64.0f32);
  let b = f32x8::splat(2.0f32);
  let c = add8(a, b);
  let d = sub8(a, b);
  let e = mul8(a, b);
  let f = div8(a, b);
  let g = fma8(a, b, f32x8::splat(1.0f32));
  let s = sqrt8(a);
  let r = rsqrt8(f32x8::splat(4.0f32));
  let mn = min8(a, f32x8::new(3.0f32, 2.0f32, 10.0f32, 8.0f32, 30.0f32, 20.0f32, 50.0f32, 60.0f32));
  let mx = max8(a, f32x8::new(3.0f32, 2.0f32, 10.0f32, 8.0f32, 30.0f32, 20.0f32, 50.0f32, 60.0f32));
  let big = f32x8::new(1.0e8f32, 1.0f32, -1.0e8f32, 1.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
  let s_strict = sum8_strict(big);
  let s_re = sum8_reassoc(f32x8::new(1.0f32, 2.0f32, 3.0f32, 4.0f32, 5.0f32, 6.0f32, 7.0f32, 8.0f32));

  let t = f32x8::splat(1.0f32);
  let z = f32x8::splat(0.0f32);
  let nan = 0.0f32 / 0.0f32;
  let ca = f32x8::new(1.0f32, 2.0f32, -0.0f32, nan, 5.0f32, 4.0f32, 7.0f32, 8.0f32);
  let cb = f32x8::new(1.0f32, 1.0f32, 0.0f32, 1.0f32, 6.0f32, 4.0f32, 6.0f32, 9.0f32);
  let eq = sel8(ca.eq(cb), t, z);
  let ne = sel8(ca.ne(cb), t, z);
  let lt = sel8(ca.lt(cb), t, z);
  let le = sel8(ca.le(cb), t, z);
  let gt = sel8(mask_gt8(ca, cb), t, z);
  let ge = sel8(ca.ge(cb), t, z);

  println("{c.lane(0)} {c.lane(7)} {d.lane(7)} {e.lane(7)} {f.lane(7)} {g.lane(7)} {s.lane(7)} {r.lane(0)} {mn.lane(0)} {mn.lane(7)} {mx.lane(0)} {mx.lane(7)} {s_strict} {s_re}");
  println("{eq.lane(0)} {eq.lane(2)} {eq.lane(3)} {ne.lane(1)} {ne.lane(3)} {lt.lane(3)} {lt.lane(4)} {le.lane(0)} {le.lane(3)} {gt.lane(1)} {gt.lane(3)} {ge.lane(5)} {ge.lane(3)}");
}
"#;
  let out = run_native("f32x8_ops", src);
  let lines: Vec<&str> = out.trim().lines().collect();
  assert_eq!(lines.len(), 2, "unexpected stdout: {out}");
  assert_eq!(lines[0], "3.0 66.0 62.0 128.0 32.0 129.0 8.0 0.5 1.0 60.0 3.0 64.0 1.0 36.0");
  assert_eq!(lines[1], "1.0 1.0 0.0 1.0 1.0 0.0 1.0 1.0 0.0 1.0 0.0 1.0 0.0");

  let ast = parse_source("f32x8_ir.gob", src).expect("parse ok");
  let typed = check_program("f32x8_ir.gob", src, &ast).expect("typecheck ok");
  let ir = lower_program(&typed);
  let ll = emit_llvm_ir(&ir, EmitMode::Executable);
  assert!(
    ll.contains("alloca <8 x float>, align 32"),
    "missing align 32 alloca for f32x8"
  );
  assert!(ll.contains("fcmp ogt <8 x float>"), "missing fcmp ogt <8 x float>");
  assert!(ll.contains("select <8 x i1>"), "missing select <8 x i1>");
  assert!(ll.contains("@llvm.fma.v8f32"), "missing @llvm.fma.v8f32");
  assert!(
    ll.contains("@llvm.vector.reduce.fadd.v8f32"),
    "missing vector.reduce.fadd.v8f32"
  );
  assert!(
    ll.contains("extractelement <8 x float>"),
    "strict sum8 must use extractelement"
  );
}

#[test]
fn soa_col_load_store_f32x8_aligned_unaligned_cow_and_oob() {
  let src = r#"
type Elem = (x: f32, y: f64);

fn ld8(s: SoaVec[Elem], i: usize) -> f32x8 { s.col_load_f32x8(s.x, i) }
fn st8(s: SoaVec[Elem], i: usize, v: f32x8) -> SoaVec[Elem] { s.col_store_f32x8(s.x, i, v) }

fn main() with(Console) {
  let s0: SoaVec[Elem] = soa::with_capacity[Elem](16usize);
  let s = (0usize..16usize).fold(s0, |acc, i| {
    acc.push(Elem(i as f32, (i as f64) * 10.0))
  });
  let v0 = ld8(s, 0usize);
  let v1 = ld8(s, 1usize);
  let v3 = ld8(s, 3usize);
  let v8 = ld8(s, 8usize);
  let s_mod = st8(s, 1usize, f32x8::new(100.0f32, 101.0f32, 102.0f32, 103.0f32, 104.0f32, 105.0f32, 106.0f32, 107.0f32));
  let s_mod2 = st8(s_mod, 8usize, f32x8::splat(77.0f32));
  let orig_1 = ld8(s, 1usize);
  let mod_1 = ld8(s_mod2, 1usize);
  let mod_8 = ld8(s_mod2, 8usize);
  println("{v0.lane(0)} {v0.lane(7)} {v1.lane(0)} {v3.lane(7)} {v8.lane(0)} {v8.lane(7)} {orig_1.lane(0)} {mod_1.lane(0)} {mod_1.lane(6)} {mod_8.lane(0)} {mod_8.lane(7)}");
}
"#;
  let out = run_native("soa_f32x8", src);
  assert_eq!(out.trim(), "0.0 7.0 1.0 10.0 8.0 15.0 1.0 100.0 106.0 77.0 77.0");

  let ast = parse_source("soa_f32x8_ir.gob", src).expect("parse ok");
  let typed = check_program("soa_f32x8_ir.gob", src, &ast).expect("typecheck ok");
  let ir = lower_program(&typed);
  let ll = emit_llvm_ir(&ir, EmitMode::Executable);
  assert!(
    ll.contains("load <8 x float>, ptr") && ll.contains(", align 4"),
    "missing align 4 f32x8 load"
  );
  assert!(
    ll.contains("store <8 x float>") && ll.contains(", align 4"),
    "missing align 4 f32x8 store"
  );

  // OOB trap: len = 10, idx = 3 = len - 7 (needs 8 elements).
  let oob_src = r#"
type Elem = (x: f32, y: f64);
fn main() with(Console) {
  let s0: SoaVec[Elem] = soa::with_capacity[Elem](10usize);
  let s = (0usize..10usize).fold(s0, |acc, i| acc.push(Elem(i as f32, 0.0)));
  let v = s.col_load_f32x8(s.x, 3usize);
  println("{v.lane(0)}");
}
"#;
  let dir = fresh_temp_dir("soa_f32x8_oob");
  let file = dir.join("main.gob");
  std::fs::write(&file, oob_src).expect("write src");
  let oob_out = Command::new(gob_bin())
    .args(["exec", "--target", "native", file.to_str().unwrap()])
    .output()
    .expect("run gob exec");
  let _ = std::fs::remove_dir_all(&dir);
  assert!(!oob_out.status.success(), "expected OOB trap for col_load_f32x8 at len-7");
}

#[test]
fn simd_f32x8_rejects_invalid_types_and_lanes() {
  for (label, src) in [
    (
      "f32x8 lane(8) out of range",
      "fn main() { let v = f32x8::splat(1.0f32); let _ = v.lane(8); }",
    ),
    (
      "f32x8::select with boolx4 mask",
      "fn bad(m: boolx4, a: f32x8, b: f32x8) -> f32x8 { f32x8::select(m, a, b) }",
    ),
    (
      "col_load_f32x8 on f64 col",
      "type Elem = (x: f32, y: f64);\nfn bad(s: SoaVec[Elem]) -> f32x8 { s.col_load_f32x8(s.y, 0usize) }",
    ),
  ] {
    let ast = parse_source("f32x8_err.gob", src).expect("parse ok");
    let err = check_program("f32x8_err.gob", src, &ast);
    assert!(err.is_err(), "expected type error for `{label}`:\n{src}");
  }
}

#[test]
fn simd_f32x8_wasm_parity_ops_cmp_select_and_sret_loop() {
  let src = r#"
fn add8(a: f32x8, b: f32x8) -> f32x8 { a + b }
fn sub8(a: f32x8, b: f32x8) -> f32x8 { a - b }
fn mul8(a: f32x8, b: f32x8) -> f32x8 { a * b }
fn div8(a: f32x8, b: f32x8) -> f32x8 { a / b }
fn sqrt8(v: f32x8) -> f32x8 { v.sqrt() }
fn rsqrt8(v: f32x8) -> f32x8 { v.rsqrt_approx() }
fn min8(a: f32x8, b: f32x8) -> f32x8 { a.min(b) }
fn max8(a: f32x8, b: f32x8) -> f32x8 { a.max(b) }
fn sum8_strict(v: f32x8) -> f32 { v.sum() }
fn sum8_reassoc(v: f32x8) -> f32 { v.sum_reassoc() }
fn mask_gt8(a: f32x8, b: f32x8) -> boolx8 { a.gt(b) }
fn sel8(m: boolx8, a: f32x8, b: f32x8) -> f32x8 { f32x8::select(m, a, b) }
fn step8(acc: f32x8, inc: f32x8) -> f32x8 {
  let next = acc + inc;
  let m = next.gt(f32x8::splat(100000.0f32));
  f32x8::select(m, acc, next)
}

fn main() with(Console) {
  let a = f32x8::new(1.0f32, 4.0f32, 9.0f32, 16.0f32, 25.0f32, 36.0f32, 49.0f32, 64.0f32);
  let b = f32x8::splat(2.0f32);
  let c = add8(a, b);
  let d = sub8(a, b);
  let e = mul8(a, b);
  let f = div8(a, b);
  let s = sqrt8(a);
  let r = rsqrt8(f32x8::new(4.0f32, 16.0f32, 4.0f32, 16.0f32, 4.0f32, 16.0f32, 4.0f32, 16.0f32));
  let mn = min8(a, f32x8::new(3.0f32, 2.0f32, 10.0f32, 8.0f32, 30.0f32, 20.0f32, 50.0f32, 60.0f32));
  let mx = max8(a, f32x8::new(3.0f32, 2.0f32, 10.0f32, 8.0f32, 30.0f32, 20.0f32, 50.0f32, 60.0f32));
  let big = f32x8::new(1.0e8f32, 1.0f32, -1.0e8f32, 1.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
  let s_strict = sum8_strict(big);
  let s_re = sum8_reassoc(f32x8::new(1.0f32, 2.0f32, 3.0f32, 4.0f32, 5.0f32, 6.0f32, 7.0f32, 8.0f32));

  let t = f32x8::splat(1.0f32);
  let z = f32x8::splat(0.0f32);
  let nan = 0.0f32 / 0.0f32;
  let ca = f32x8::new(1.0f32, 2.0f32, -0.0f32, nan, 5.0f32, 4.0f32, 7.0f32, 8.0f32);
  let cb = f32x8::new(1.0f32, 1.0f32, 0.0f32, 1.0f32, 6.0f32, 4.0f32, 6.0f32, 9.0f32);
  let eq = sel8(ca.eq(cb), t, z);
  let ne = sel8(ca.ne(cb), t, z);
  let lt = sel8(ca.lt(cb), t, z);
  let le = sel8(ca.le(cb), t, z);
  let gt = sel8(mask_gt8(ca, cb), t, z);
  let ge = sel8(ca.ge(cb), t, z);

  // Guard pattern matching gob-simd.gob.
  let eps = f32x8::splat(0.0001f32);
  let r2 = f32x8::new(0.0001f32, 4.0f32, 0.0f32, 16.0f32, 0.00001f32, 4.0f32, -1.0f32, 16.0f32);
  let inv_r = f32x8::select(r2.gt(eps), r2.rsqrt_approx(), z);

  // sret inside a 2500-iteration loop (2500 * >32 B would blow the 64 KB shadow stack if leaked).
  let inc = f32x8::new(1.0f32, 2.0f32, 3.0f32, 4.0f32, 5.0f32, 6.0f32, 7.0f32, 8.0f32);
  let acc = (0usize..2500usize).fold(z, |v, _i| step8(v, inc));

  println("{c.lane(0)} {c.lane(1)} {c.lane(4)} {c.lane(7)} {d.lane(7)} {e.lane(7)} {f.lane(7)} {s.lane(0)} {s.lane(7)} {r.lane(0)} {r.lane(7)} {mn.lane(0)} {mn.lane(7)} {mx.lane(0)} {mx.lane(7)} {s_strict} {s_re}");
  println("{eq.lane(0)} {eq.lane(2)} {eq.lane(3)} {ne.lane(1)} {ne.lane(3)} {lt.lane(3)} {lt.lane(4)} {le.lane(0)} {le.lane(3)} {gt.lane(1)} {gt.lane(3)} {ge.lane(5)} {ge.lane(3)}");
  println("{inv_r.lane(0)} {inv_r.lane(1)} {inv_r.lane(2)} {inv_r.lane(3)} {inv_r.lane(4)} {inv_r.lane(5)} {inv_r.lane(6)} {inv_r.lane(7)}");
  println("{acc.lane(0)} {acc.lane(3)} {acc.lane(4)} {acc.lane(7)}");
}
"#;
  let ast = parse_source("f32x8_wasm.gob", src).expect("parse ok");
  let typed = check_program("f32x8_wasm.gob", src, &ast).expect("typecheck ok");
  let ir = lower_program(&typed);
  let wasm_bytes = gobln::emit_wasm(&ir);
  wasmparser::validate(&wasm_bytes).expect("wasmparser validates f32x8 module");

  let native_out = run_native("f32x8_wasm_nat", src);
  let wasm_out = run_wasi("f32x8_wasm_wasi", src);
  assert_eq!(
    wasm_out, native_out,
    "f32x8 native vs wasi mismatch:\nnative:\n{native_out}\nwasi:\n{wasm_out}"
  );
  let lines: Vec<&str> = native_out.lines().collect();
  assert_eq!(lines.len(), 4);
  assert_eq!(
    lines[0],
    "3.0 6.0 27.0 66.0 62.0 128.0 32.0 1.0 8.0 0.5 0.25 1.0 60.0 3.0 64.0 1.0 36.0"
  );
  assert_eq!(lines[1], "1.0 1.0 0.0 1.0 1.0 0.0 1.0 1.0 0.0 1.0 0.0 1.0 0.0");
  assert_eq!(lines[2], "0.0 0.5 0.0 0.25 0.0 0.5 0.0 0.25");
  assert_eq!(lines[3], "2500.0 10000.0 12500.0 20000.0");
}

#[test]
fn simd_f32x8_fma_traps_on_wasm() {
  let src = r#"
fn main() with(Console) {
  let a = f32x8::splat(2.0f32);
  let b = f32x8::splat(3.0f32);
  let c = f32x8::splat(1.0f32);
  let r = a.fma(b, c);
  println("{r.lane(0)}");
}
"#;
  let out = run_wasi_raw("f32x8_fma_trap", src);
  assert!(!out.status.success(), "expected Wasm trap for f32x8 fma");
}

#[test]
fn soa_col_simd_hoisted_align32_and_alias_scope_ir() {
  let src = r#"
type Body = (x: f32, y: f32, vx: f32);

fn step(s: SoaVec[Body]) -> SoaVec[Body] {
  let chunks = soa::len(s) / 8usize;
  (0usize..chunks).fold(s, |acc, ci| {
    let idx = ci * 8usize;
    let x = acc.col_load_f32x8(acc.x, idx);
    let y = acc.col_load_f32x8(acc.y, idx);
    let vx = acc.col_load_f32x8(acc.vx, idx);
    acc.col_store_f32x8(acc.vx, idx, vx + x + y)
  })
}

fn main() with(Console) {
  let s0: SoaVec[Body] = soa::with_capacity[Body](16usize);
  let s = (0usize..16usize).fold(s0, |acc, i| acc.push(Body(i as f32, 1.0f32, 0.0f32)));
  let s2 = step(s);
  println("{s2.vx[0]} {s2.vx[7]} {s2.vx[15]}");
}
"#;
  let out = run_native("soa_align32_noalias", src);
  assert_eq!(out.trim(), "1.0 8.0 16.0");

  let ast = parse_source("soa_align32_ir.gob", src).expect("parse ok");
  let typed = check_program("soa_align32_ir.gob", src, &ast).expect("typecheck ok");
  let ir = lower_program(&typed);
  let ll = emit_llvm_ir(&ir, EmitMode::Executable);
  assert!(
    ll.contains("load <8 x float>, ptr") && ll.contains(", align 32, !alias.scope !"),
    "expected align 32 + !alias.scope on counted f32x8 SoaColLoadSimd:\n{ll}"
  );
  assert!(
    ll.contains("store <8 x float>") && ll.contains(", align 32, !alias.scope !"),
    "expected align 32 + !alias.scope on counted f32x8 SoaColStoreSimd"
  );
  assert!(ll.contains(", !noalias !"), "expected !noalias metadata on distinct columns");
  assert!(ll.contains("distinct !{"), "expected distinct alias domain/scope nodes");
}

#[test]
fn f32x8_rsqrt_approx_native_cpu_and_baseline_masked_edge_cases() {
  let src = r#"
fn main() with(Console) {
  let eps = f32x8::splat(0.0001f32);
  let z = f32x8::splat(0.0f32);
  let nan = 0.0f32 / 0.0f32;
  let r_pos = f32x8::new(1.0f32, 4.0f32, 16.0f32, 64.0f32, 0.25f32, 9.0f32, 100.0f32, 256.0f32);
  let inv = r_pos.rsqrt_approx();
  let r_edge = f32x8::new(0.0f32, -1.0f32, nan, 0.0001f32, 4.0f32, 16.0f32, 0.00001f32, 1.0f32);
  let guarded = f32x8::select(r_edge.gt(eps), r_edge.rsqrt_approx(), z);
  println("{inv.lane(0)} {inv.lane(1)} {inv.lane(2)} {inv.lane(3)} {inv.lane(4)} {inv.lane(6)} {inv.lane(7)}");
  println("{guarded.lane(0)} {guarded.lane(1)} {guarded.lane(2)} {guarded.lane(3)} {guarded.lane(4)} {guarded.lane(5)} {guarded.lane(6)} {guarded.lane(7)}");
}
"#;
  let def_out = run_native("rsqrt_var_a_def", src);
  assert_eq!(
    def_out,
    "1.0 0.5 0.25 0.125 2.0 0.10000000149011612 0.0625\n0.0 0.0 0.0 0.0 0.5 0.25 0.0 1.0"
  );

  // Also run under `--target-cpu native` (exercises AVX+FMA `var_a` path on AVX/FMA hosts).
  let dir = fresh_temp_dir("rsqrt_var_a_nat");
  let file = dir.join("main.gob");
  let bin = dir.join("main_bin");
  std::fs::write(&file, src).expect("write src");
  let b = Command::new(gob_bin())
    .args([
      "build",
      "--target",
      "native",
      "--opt-level",
      "O3",
      "--target-cpu",
      "native",
      file.to_str().unwrap(),
      "-o",
      bin.to_str().unwrap(),
    ])
    .output()
    .expect("build native");
  assert!(
    b.status.success(),
    "gob build failed:\n{}",
    String::from_utf8_lossy(&b.stderr)
  );
  let run = Command::new(&bin).output().expect("run native");
  let _ = std::fs::remove_dir_all(&dir);
  assert!(run.status.success(), "native binary failed");
  let nat_out = String::from_utf8_lossy(&run.stdout).trim().to_string();
  let lines: Vec<&str> = nat_out.lines().collect();
  assert_eq!(lines.len(), 2, "unexpected stdout:\n{nat_out}");
  let vals: Vec<f32> = lines[0].split_whitespace().map(|s| s.parse().unwrap()).collect();
  let expected = [1.0f32, 0.5, 0.25, 0.125, 2.0, 0.1, 0.0625];
  for (got, exp) in vals.iter().zip(expected.iter()) {
    assert!(
      (got - exp).abs() <= 1e-6 * exp.max(1.0),
      "rsqrt mismatch: got {got}, expected {exp}"
    );
  }
  assert_eq!(lines[1], "0.0 0.0 0.0 0.0 0.5 0.25 0.0 1.0");
}

#[test]
fn f32x8_var_b_folded_pattern_native_cpu_edge_cases() {
  let src = r#"
fn step_dt(r2: f32x8, x: f32x8, acc: f32x8, dt: f32) -> f32x8 {
  let eps = f32x8::splat(1.0e-12f32);
  let zero = f32x8::splat(0.0f32);
  let inv_r = f32x8::select(r2.gt(eps), r2.rsqrt_approx(), zero);
  let inv_r2 = inv_r * inv_r;
  let inv_r3 = inv_r2 * inv_r;
  let k = f32x8::splat(-1.0f32);
  let f = k * x * inv_r3;
  f.fma(f32x8::splat(dt), acc)
}

fn step_const_dt(r2: f32x8, x: f32x8, acc: f32x8) -> f32x8 {
  let eps = f32x8::splat(1.0e-12f32);
  let zero = f32x8::splat(0.0f32);
  let dt_v = f32x8::splat(0.01f32);
  let inv_r = f32x8::select(r2.gt(eps), r2.rsqrt_approx(), zero);
  let inv_r2 = inv_r * inv_r;
  let inv_r3 = inv_r2 * inv_r;
  let f = (f32x8::splat(-1.0f32) * x) * inv_r3;
  f.fma(dt_v, acc)
}

fn step_neg_zero_dt(r2: f32x8, x: f32x8, acc: f32x8) -> f32x8 {
  let eps = f32x8::splat(1.0e-12f32);
  let zero = f32x8::splat(0.0f32);
  let dt_v = f32x8::splat(-0.0f32);
  let inv_r = f32x8::select(r2.gt(eps), r2.rsqrt_approx(), zero);
  let inv_r2 = inv_r * inv_r;
  let inv_r3 = inv_r2 * inv_r;
  let f = (f32x8::splat(-1.0f32) * x) * inv_r3;
  f.fma(dt_v, acc)
}

fn main() with(Console) {
  let nan = 0.0f32 / 0.0f32;
  let r2 = f32x8::new(0.0f32, -1.0f32, 1.0e-12f32, 1.0e-13f32, nan, 4.0f32, 16.0f32, 1.0f32);
  let x = f32x8::new(2.0f32, 3.0f32, 4.0f32, 5.0f32, 6.0f32, 8.0f32, 64.0f32, 10.0f32);
  let acc = f32x8::new(1.0f32, 2.0f32, 3.0f32, 4.0f32, 5.0f32, 6.0f32, 7.0f32, 8.0f32);
  let out_c = step_const_dt(r2, x, acc);
  let out_n = step_neg_zero_dt(r2, x, acc);
  let out_d = step_dt(r2, x, acc, 0.01f32);
  println("{out_c.lane(0)} {out_c.lane(1)} {out_c.lane(2)} {out_c.lane(3)} {out_c.lane(4)} {out_c.lane(5)} {out_c.lane(6)} {out_c.lane(7)}");
  println("{out_n.lane(0)} {out_n.lane(1)} {out_n.lane(2)} {out_n.lane(3)} {out_n.lane(4)} {out_n.lane(5)} {out_n.lane(6)} {out_n.lane(7)}");
  println("{out_d.lane(0)} {out_d.lane(1)} {out_d.lane(2)} {out_d.lane(3)} {out_d.lane(4)} {out_d.lane(5)} {out_d.lane(6)} {out_d.lane(7)}");
}
"#;

  let dir = fresh_temp_dir("rsqrt_var_b_nat");
  let file = dir.join("main.gob");
  let bin = dir.join("main_bin");
  std::fs::write(&file, src).expect("write src");

  let ll_b = Command::new(gob_bin())
    .args([
      "build",
      "--target",
      "native",
      "--opt-level",
      "O3",
      "--target-cpu",
      "native",
      "--emit-llvm",
      file.to_str().unwrap(),
      "-o",
      bin.to_str().unwrap(),
    ])
    .output()
    .expect("build native");
  assert!(
    ll_b.status.success(),
    "gob build failed:\n{}",
    String::from_utf8_lossy(&ll_b.stderr)
  );
  let run = Command::new(&bin).output().expect("run native");
  let def_out = run_native("rsqrt_var_b_def", src);
  let _ = std::fs::remove_dir_all(&dir);
  assert!(run.status.success(), "native binary failed");

  let nat_out = String::from_utf8_lossy(&run.stdout).trim().to_string();
  let nat_lines: Vec<&str> = nat_out.lines().collect();
  let def_lines: Vec<&str> = def_out.lines().collect();
  assert_eq!(nat_lines.len(), 3, "unexpected nat stdout:\n{nat_out}");
  assert_eq!(def_lines.len(), 3, "unexpected def stdout:\n{def_out}");
  // Masked lanes (0..=4) must be exact `acc`; active lanes (5..=7) must match closely.
  let exp_c = [1.0f32, 2.0, 3.0, 4.0, 5.0, 5.99, 6.99, 7.9];
  let got_c: Vec<f32> = nat_lines[0].split_whitespace().map(|s| s.parse().unwrap()).collect();
  let def_c: Vec<f32> = def_lines[0].split_whitespace().map(|s| s.parse().unwrap()).collect();
  for i in 0..8 {
    if i < 5 {
      assert_eq!(got_c[i], exp_c[i], "masked lane {i} must equal acc");
      assert_eq!(def_c[i], exp_c[i], "baseline masked lane {i} must equal acc");
    } else {
      assert!(
        (got_c[i] - exp_c[i]).abs() <= 1e-5 * exp_c[i].abs().max(1.0),
        "lane {i}: got {}, exp {}",
        got_c[i],
        exp_c[i]
      );
      assert!(
        (got_c[i] - def_c[i]).abs() <= 1e-5 * def_c[i].abs().max(1.0),
        "lane {i} nat vs def mismatch: {} vs {}",
        got_c[i],
        def_c[i]
      );
    }
  }
  assert_eq!(nat_lines[1], "1.0 2.0 3.0 4.0 5.0 6.0 7.0 8.0");
  assert_eq!(def_lines[1], "1.0 2.0 3.0 4.0 5.0 6.0 7.0 8.0");
  assert_eq!(nat_lines[2], nat_lines[0]);
}

#[test]
fn f32x4_rsqrt_approx_native_cpu_and_baseline_masked_edge_cases() {
  let src = r#"
fn main() with(Console) {
  let eps = f32x4::splat(0.0001f32);
  let z = f32x4::splat(0.0f32);
  let nan = 0.0f32 / 0.0f32;
  let neg_zero = -0.0f32;
  let r_pos = f32x4::new(1.0f32, 4.0f32, 16.0f32, 0.25f32);
  let inv = r_pos.rsqrt_approx();
  let r_edge_a = f32x4::new(0.0f32, neg_zero, -1.0f32, nan);
  let r_edge_b = f32x4::new(0.0001f32, 0.00001f32, 4.0f32, 16.0f32);
  let ga = f32x4::select(r_edge_a.gt(eps), r_edge_a.rsqrt_approx(), z);
  let gb = f32x4::select(r_edge_b.gt(eps), r_edge_b.rsqrt_approx(), z);
  println("{inv.lane(0)} {inv.lane(1)} {inv.lane(2)} {inv.lane(3)}");
  println("{ga.lane(0)} {ga.lane(1)} {ga.lane(2)} {ga.lane(3)}");
  println("{gb.lane(0)} {gb.lane(1)} {gb.lane(2)} {gb.lane(3)}");
}
"#;
  let def_out = run_native("rsqrt4_var_a_def", src);
  assert_eq!(
    def_out,
    "1.0 0.5 0.25 2.0\n0.0 0.0 0.0 0.0\n0.0 0.0 0.5 0.25"
  );

  let dir = fresh_temp_dir("rsqrt4_var_a_nat");
  let file = dir.join("main.gob");
  let bin = dir.join("main_bin");
  std::fs::write(&file, src).expect("write src");
  let b = Command::new(gob_bin())
    .args([
      "build",
      "--target",
      "native",
      "--opt-level",
      "O3",
      "--target-cpu",
      "native",
      file.to_str().unwrap(),
      "-o",
      bin.to_str().unwrap(),
    ])
    .output()
    .expect("build native");
  assert!(
    b.status.success(),
    "gob build failed:\n{}",
    String::from_utf8_lossy(&b.stderr)
  );
  let run = Command::new(&bin).output().expect("run native");
  let _ = std::fs::remove_dir_all(&dir);
  assert!(run.status.success(), "native binary failed");
  let nat_out = String::from_utf8_lossy(&run.stdout).trim().to_string();
  let lines: Vec<&str> = nat_out.lines().collect();
  assert_eq!(lines.len(), 3, "unexpected stdout:\n{nat_out}");
  let vals: Vec<f32> = lines[0].split_whitespace().map(|s| s.parse().unwrap()).collect();
  let expected = [1.0f32, 0.5, 0.25, 2.0];
  for (got, exp) in vals.iter().zip(expected.iter()) {
    assert!(
      (got - exp).abs() <= 1e-6 * exp.max(1.0),
      "f32x4 rsqrt mismatch: got {got}, expected {exp}"
    );
  }
  assert_eq!(lines[1], "0.0 0.0 0.0 0.0");
  assert_eq!(lines[2], "0.0 0.0 0.5 0.25");
}
