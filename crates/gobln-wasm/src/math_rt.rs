//! Pure-WebAssembly IEEE 754 `f64` and `u128` modular math runtime helpers (`std.math`).
//!
//! Emitted into the Wasm binary alongside `runtime.rs` so `--target wasi` and `--target web`
//! execute identically to `--target native` without requiring external host math imports.

use wasm_encoder::{BlockType, Function, Ieee64, Instruction, ValType};

use crate::runtime::{RT_F64_COS, RT_F64_LN, RT_F64_SIN, RT_STR_DATA_PTR, ma};

fn f64c(v: f64) -> Instruction<'static> {
  Instruction::F64Const(Ieee64::from(v))
}

/// Evaluates `coeffs[0] + x * (coeffs[1] + x * (... + x * coeffs[n-1]))` via Horner's method,
/// pushing the `f64` result onto the Wasm operand stack.
fn emit_horner(f: &mut Function, x_local: u32, coeffs: &[f64]) {
  let mut iter = coeffs.iter().rev();
  let last = *iter.next().expect("non-empty polynomial coefficients");
  f.instruction(&f64c(last));
  for &c in iter {
    f.instruction(&Instruction::LocalGet(x_local));
    f.instruction(&Instruction::F64Mul);
    f.instruction(&f64c(c));
    f.instruction(&Instruction::F64Add);
  }
}

/// Exact unsigned 64-bit modular multiplication `(a * b) % m` without `u64` overflow.
///
/// Uses binary Russian-peasant addition modulo `m` with `m - a` subtraction guard so no
/// intermediate ever exceeds `u64::MAX`. Traps if `m == 0`.
pub fn fn_mul_mod_u64() -> Function {
  // params: 0=a (i64), 1=b (i64), 2=m (i64)
  // locals: 3=res (i64), 4=diff (i64)
  let mut f = Function::new([(2, ValType::I64)]);

  // if m == 0 { trap }
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::I64Eqz);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::Unreachable);
  f.instruction(&Instruction::End);

  // if m == 1 { return 0 }
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::I64Const(1));
  f.instruction(&Instruction::I64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I64Const(0));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // a %= m; b %= m; res = 0
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::I64RemU);
  f.instruction(&Instruction::LocalSet(0));

  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::I64RemU);
  f.instruction(&Instruction::LocalSet(1));

  f.instruction(&Instruction::I64Const(0));
  f.instruction(&Instruction::LocalSet(3));

  f.instruction(&Instruction::Block(BlockType::Empty));
  f.instruction(&Instruction::Loop(BlockType::Empty));
  // break if b == 0
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::I64Eqz);
  f.instruction(&Instruction::BrIf(1));

  // if (b & 1) != 0: res = add_mod(res, a, m)
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::I64Const(1));
  f.instruction(&Instruction::I64And);
  f.instruction(&Instruction::I64Const(0));
  f.instruction(&Instruction::I64Ne);
  f.instruction(&Instruction::If(BlockType::Empty));
  // diff = m - a
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::I64Sub);
  f.instruction(&Instruction::LocalSet(4));
  // if res >= diff { res = res - diff } else { res = res + a }
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::I64GeU);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::I64Sub);
  f.instruction(&Instruction::LocalSet(3));
  f.instruction(&Instruction::Else);
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::I64Add);
  f.instruction(&Instruction::LocalSet(3));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);

  // a = add_mod(a, a, m)
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::I64Sub);
  f.instruction(&Instruction::LocalSet(4));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::I64GeU);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::I64Sub);
  f.instruction(&Instruction::LocalSet(0));
  f.instruction(&Instruction::Else);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::I64Add);
  f.instruction(&Instruction::LocalSet(0));
  f.instruction(&Instruction::End);

  // b >>= 1
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::I64Const(1));
  f.instruction(&Instruction::I64ShrU);
  f.instruction(&Instruction::LocalSet(1));

  f.instruction(&Instruction::Br(0));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);

  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::End);
  f
}

/// IEEE 754 `round(x)` (half-away-from-zero, NOT Wasm `f64.nearest` round-half-to-even).
pub fn fn_f64_round() -> Function {
  // param: 0=x (f64)
  // locals: 1=ax, 2=fl, 3=mag (f64)
  let mut f = Function::new([(3, ValType::F64)]);

  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Abs);
  f.instruction(&Instruction::LocalSet(1));

  // If !(ax < 2^52) (i.e. |x| >= 2^52, Inf, or NaN), return x unchanged.
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(4503599627370496.0));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // fl = floor(ax)
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::F64Floor);
  f.instruction(&Instruction::LocalSet(2));

  // mag = if ax - fl >= 0.5 { fl + 1.0 } else { fl }
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::F64Sub);
  f.instruction(&f64c(0.5));
  f.instruction(&Instruction::F64Ge);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&f64c(1.0));
  f.instruction(&Instruction::F64Add);
  f.instruction(&Instruction::LocalSet(3));
  f.instruction(&Instruction::Else);
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::LocalSet(3));
  f.instruction(&Instruction::End);

  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Copysign);
  f.instruction(&Instruction::End);
  f
}

/// Overflow/underflow-safe `hypot(x, y) = sqrt(x^2 + y^2)`.
pub fn fn_f64_hypot() -> Function {
  // params: 0=x, 1=y (f64)
  // locals: 2=ax, 3=ay, 4=hi, 5=lo, 6=r (f64)
  let mut f = Function::new([(5, ValType::F64)]);

  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Abs);
  f.instruction(&Instruction::LocalSet(2));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::F64Abs);
  f.instruction(&Instruction::LocalSet(3));

  // IEEE 754: if either |x| or |y| is +Inf, return +Inf (even if the other is NaN).
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::I32Or);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // If either is NaN, return NaN.
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::F64Ne);
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::F64Ne);
  f.instruction(&Instruction::I32Or);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(f64::NAN));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // hi = max(ax, ay), lo = min(ax, ay)
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::F64Gt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::LocalSet(4));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::Else);
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalSet(4));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::End);

  // if hi == 0.0 { return 0.0 }
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // r = lo / hi; return hi * sqrt(1.0 + r * r)
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::LocalSet(6));

  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&f64c(1.0));
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Add);
  f.instruction(&Instruction::F64Sqrt);
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::End);
  f
}

/// Real cube root `cbrt(x)` via Kahan bit-hack initial estimate + 6 Newton iterations.
pub fn fn_f64_cbrt() -> Function {
  // param: 0=x (f64)
  // locals: 1=ax, 2=scale, 3=y (f64); 4=hi32 (i64); 5=iter (i32)
  let mut f = Function::new([(3, ValType::F64), (1, ValType::I64), (1, ValType::I32)]);

  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Abs);
  f.instruction(&Instruction::LocalSet(1));

  // Return x unchanged if x == 0, NaN, or ±Inf.
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::F64Ne);
  f.instruction(&Instruction::I32Or);
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::I32Or);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Normalize subnormals: scale up by 2^54 and remember factor 2^-18.
  f.instruction(&f64c(1.0));
  f.instruction(&Instruction::LocalSet(2));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(2.2250738585072014e-308));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(18014398509481984.0)); // 2^54
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(1));
  f.instruction(&f64c(1.0 / 262144.0)); // 2^-18
  f.instruction(&Instruction::LocalSet(2));
  f.instruction(&Instruction::End);

  // Initial guess: y = f64::from_bits((((ax.to_bits() >> 32) / 3) + 0x2a9f_7893) << 32)
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::I64ReinterpretF64);
  f.instruction(&Instruction::I64Const(32));
  f.instruction(&Instruction::I64ShrU);
  f.instruction(&Instruction::I64Const(3));
  f.instruction(&Instruction::I64DivU);
  f.instruction(&Instruction::I64Const(0x2a9f_7893));
  f.instruction(&Instruction::I64Add);
  f.instruction(&Instruction::I64Const(32));
  f.instruction(&Instruction::I64Shl);
  f.instruction(&Instruction::F64ReinterpretI64);
  f.instruction(&Instruction::LocalSet(3));

  // 6 Newton iterations: y = (2.0 * y + ax / (y * y)) / 3.0
  f.instruction(&Instruction::I32Const(6));
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::Loop(BlockType::Empty));
  f.instruction(&f64c(2.0));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::F64Add);
  f.instruction(&f64c(3.0));
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::LocalSet(3));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Sub);
  f.instruction(&Instruction::LocalTee(5));
  f.instruction(&Instruction::BrIf(0));
  f.instruction(&Instruction::End);

  // return copysign(y * scale, x)
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Copysign);
  f.instruction(&Instruction::End);
  f
}

/// Natural exponential `exp(x)` via Cody-Waite range reduction + degree-13 polynomial.
pub fn fn_f64_exp() -> Function {
  // param: 0=x (f64)
  // locals: 1=kf, 2=r, 3=p, 4=s1, 5=s2 (f64); 6=ki, 7=k1, 8=k2 (i64)
  let mut f = Function::new([(5, ValType::F64), (3, ValType::I64)]);

  // NaN -> NaN
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Ne);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Overflow -> +Inf
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(709.782712893384));
  f.instruction(&Instruction::F64Gt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Underflow -> 0.0
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(-745.1332191019412));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // kf = nearest(x * LOG2_E); ki = trunc(kf)
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(std::f64::consts::LOG2_E));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Nearest);
  f.instruction(&Instruction::LocalTee(1));
  f.instruction(&Instruction::I64TruncF64S);
  f.instruction(&Instruction::LocalSet(6));

  // Cody-Waite: r = (x - kf * LN2_HI) - kf * LN2_LO
  let ln2_hi = f64::from_bits(0x3fe6_2e42_fee0_0000);
  let ln2_lo = f64::from_bits(0x3dea_39ef_3579_3c76);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(ln2_hi));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Sub);
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(ln2_lo));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Sub);
  f.instruction(&Instruction::LocalSet(2));

  // p = sum_{k=0..13} r^k / k!
  const EXP_COEFFS: [f64; 14] = [
    1.0,
    1.0,
    1.0 / 2.0,
    1.0 / 6.0,
    1.0 / 24.0,
    1.0 / 120.0,
    1.0 / 720.0,
    1.0 / 5040.0,
    1.0 / 40320.0,
    1.0 / 362880.0,
    1.0 / 3628800.0,
    1.0 / 39916800.0,
    1.0 / 479001600.0,
    1.0 / 6227020800.0,
  ];
  emit_horner(&mut f, 2, &EXP_COEFFS);
  f.instruction(&Instruction::LocalSet(3));

  // Two-step scaling: k1 = ki >> 1, k2 = ki - k1; result = (p * 2^k1) * 2^k2
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::I64Const(1));
  f.instruction(&Instruction::I64ShrS);
  f.instruction(&Instruction::LocalTee(7));
  f.instruction(&Instruction::I64Const(1023));
  f.instruction(&Instruction::I64Add);
  f.instruction(&Instruction::I64Const(52));
  f.instruction(&Instruction::I64Shl);
  f.instruction(&Instruction::F64ReinterpretI64);
  f.instruction(&Instruction::LocalSet(4));

  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I64Sub);
  f.instruction(&Instruction::I64Const(1023));
  f.instruction(&Instruction::I64Add);
  f.instruction(&Instruction::I64Const(52));
  f.instruction(&Instruction::I64Shl);
  f.instruction(&Instruction::F64ReinterpretI64);
  f.instruction(&Instruction::LocalSet(5));

  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::End);
  f
}

/// Natural logarithm `ln(x)` via mantissa reduction to `[sqrt(0.5), sqrt(2)]` + atanh series.
pub fn fn_f64_ln() -> Function {
  // param: 0=x (f64)
  // locals: 1=m, 2=t, 3=s, 4=ln_m, 5=ef (f64); 6=e, 7=bits (i64)
  let mut f = Function::new([(5, ValType::F64), (2, ValType::I64)]);

  // NaN -> NaN
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Ne);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // x < 0 -> NaN
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(f64::NAN));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // x == 0 -> -Inf
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(f64::NEG_INFINITY));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // x == +Inf -> +Inf
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Normalize subnormals
  f.instruction(&Instruction::I64Const(0));
  f.instruction(&Instruction::LocalSet(6));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(2.2250738585072014e-308));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(18014398509481984.0)); // 2^54
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(0));
  f.instruction(&Instruction::I64Const(-54));
  f.instruction(&Instruction::LocalSet(6));
  f.instruction(&Instruction::End);

  // bits = x.to_bits(); e += ((bits >> 52) & 0x7ff) - 1023
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::I64ReinterpretF64);
  f.instruction(&Instruction::LocalTee(7));
  f.instruction(&Instruction::I64Const(52));
  f.instruction(&Instruction::I64ShrU);
  f.instruction(&Instruction::I64Const(0x7ff));
  f.instruction(&Instruction::I64And);
  f.instruction(&Instruction::I64Const(1023));
  f.instruction(&Instruction::I64Sub);
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::I64Add);
  f.instruction(&Instruction::LocalSet(6));

  // m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000)
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I64Const(0x000f_ffff_ffff_ffff));
  f.instruction(&Instruction::I64And);
  f.instruction(&Instruction::I64Const(0x3ff0_0000_0000_0000));
  f.instruction(&Instruction::I64Or);
  f.instruction(&Instruction::F64ReinterpretI64);
  f.instruction(&Instruction::LocalSet(1));

  // If m > sqrt(2), m *= 0.5 and e += 1
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(std::f64::consts::SQRT_2));
  f.instruction(&Instruction::F64Gt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(0.5));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(1));
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::I64Const(1));
  f.instruction(&Instruction::I64Add);
  f.instruction(&Instruction::LocalSet(6));
  f.instruction(&Instruction::End);

  // t = (m - 1.0) / (m + 1.0); s = t * t
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(1.0));
  f.instruction(&Instruction::F64Sub);
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(1.0));
  f.instruction(&Instruction::F64Add);
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::LocalTee(2));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(3));

  // ln_m = 2.0 * t * (1 + s/3 + s^2/5 + ... + s^9/19)
  const LN_COEFFS: [f64; 10] = [
    1.0,
    1.0 / 3.0,
    1.0 / 5.0,
    1.0 / 7.0,
    1.0 / 9.0,
    1.0 / 11.0,
    1.0 / 13.0,
    1.0 / 15.0,
    1.0 / 17.0,
    1.0 / 19.0,
  ];
  f.instruction(&f64c(2.0));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::F64Mul);
  emit_horner(&mut f, 3, &LN_COEFFS);
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(4));

  // return ef * LN2_HI + (ln_m + ef * LN2_LO)
  let ln2_hi = f64::from_bits(0x3fe6_2e42_fee0_0000);
  let ln2_lo = f64::from_bits(0x3dea_39ef_3579_3c76);
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::F64ConvertI64S);
  f.instruction(&Instruction::LocalTee(5));
  f.instruction(&f64c(ln2_hi));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&f64c(ln2_lo));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Add);
  f.instruction(&Instruction::F64Add);
  f.instruction(&Instruction::End);
  f
}

/// Base-2 logarithm `log2(x)` — exact on powers of 2 via exponent split + `RT_F64_LN`.
pub fn fn_f64_log2(off: u32) -> Function {
  // param: 0=x (f64)
  // locals: 1=m (f64); 2=e, 3=bits (i64)
  let mut f = Function::new([(1, ValType::F64), (2, ValType::I64)]);

  // Non-positive, NaN, or +Inf -> delegate to ln(x) which produces identical NaN/-Inf/+Inf.
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Gt);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::I32And);
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Call(off + RT_F64_LN));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Normalize subnormals
  f.instruction(&Instruction::I64Const(0));
  f.instruction(&Instruction::LocalSet(2));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(2.2250738585072014e-308));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(18014398509481984.0));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(0));
  f.instruction(&Instruction::I64Const(-54));
  f.instruction(&Instruction::LocalSet(2));
  f.instruction(&Instruction::End);

  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::I64ReinterpretF64);
  f.instruction(&Instruction::LocalTee(3));
  f.instruction(&Instruction::I64Const(52));
  f.instruction(&Instruction::I64ShrU);
  f.instruction(&Instruction::I64Const(0x7ff));
  f.instruction(&Instruction::I64And);
  f.instruction(&Instruction::I64Const(1023));
  f.instruction(&Instruction::I64Sub);
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::I64Add);
  f.instruction(&Instruction::LocalSet(2));

  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::I64Const(0x000f_ffff_ffff_ffff));
  f.instruction(&Instruction::I64And);
  f.instruction(&Instruction::I64Const(0x3ff0_0000_0000_0000));
  f.instruction(&Instruction::I64Or);
  f.instruction(&Instruction::F64ReinterpretI64);
  f.instruction(&Instruction::LocalSet(1));

  // return e + ln(m) * LOG2_E
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::F64ConvertI64S);
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::Call(off + RT_F64_LN));
  f.instruction(&f64c(std::f64::consts::LOG2_E));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Add);
  f.instruction(&Instruction::End);
  f
}

/// Base-10 logarithm `log10(x) = ln(x) / ln(10)`.
pub fn fn_f64_log10(off: u32) -> Function {
  let mut f = Function::new([]);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Call(off + RT_F64_LN));
  f.instruction(&f64c(std::f64::consts::LN_10));
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::End);
  f
}

/// Shared trig helper: emits either `sin(x)` (`is_cos = false`) or `cos(x)` (`is_cos = true`)
/// using Cody-Waite quadrant reduction by `pi/2` and degree-17/16 kernel polynomials.
fn fn_f64_sin_or_cos(is_cos: bool) -> Function {
  // param: 0=x (f64)
  // locals: 1=qf, 2=r, 3=r2, 4=res (f64); 5=quad (i64)
  let mut f = Function::new([(4, ValType::F64), (1, ValType::I64)]);

  // NaN or ±Inf -> NaN
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Ne);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Abs);
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::I32Or);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(f64::NAN));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // qf = nearest(x * (2 / PI))
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(std::f64::consts::FRAC_2_PI));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Nearest);
  f.instruction(&Instruction::LocalSet(1));

  // quad = (trunc(qf) + (1 if is_cos else 0)) & 3
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::I64TruncF64S);
  if is_cos {
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64Add);
  }
  f.instruction(&Instruction::I64Const(3));
  f.instruction(&Instruction::I64And);
  f.instruction(&Instruction::LocalSet(5));

  // Three-part Cody-Waite subtraction: r = ((x - qf * PIO2_1) - qf * PIO2_2) - qf * PIO2_3
  let pio2_1 = f64::from_bits(0x3ff9_21fb_5440_0000);
  let pio2_2 = f64::from_bits(0x3dd0_b461_1a60_0000);
  let pio2_3 = f64::from_bits(0x3ba3_198a_2e03_7073);

  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(pio2_1));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Sub);
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(pio2_2));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Sub);
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(pio2_3));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Sub);
  f.instruction(&Instruction::LocalTee(2));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(3));

  const SIN_COEFFS: [f64; 9] = [
    1.0,
    -1.0 / 6.0,
    1.0 / 120.0,
    -1.0 / 5040.0,
    1.0 / 362880.0,
    -1.0 / 39916800.0,
    1.0 / 6227020800.0,
    -1.0 / 1307674368000.0,
    1.0 / 355687428096000.0,
  ];
  const COS_COEFFS: [f64; 9] = [
    1.0,
    -1.0 / 2.0,
    1.0 / 24.0,
    -1.0 / 720.0,
    1.0 / 40320.0,
    -1.0 / 3628800.0,
    1.0 / 479001600.0,
    -1.0 / 87178291200.0,
    1.0 / 20922789888000.0,
  ];

  // if (quad & 1) == 0 { res = sin_k(r) } else { res = cos_k(r) }
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I64Const(1));
  f.instruction(&Instruction::I64And);
  f.instruction(&Instruction::I64Eqz);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(2));
  emit_horner(&mut f, 3, &SIN_COEFFS);
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(4));
  f.instruction(&Instruction::Else);
  emit_horner(&mut f, 3, &COS_COEFFS);
  f.instruction(&Instruction::LocalSet(4));
  f.instruction(&Instruction::End);

  // if (quad & 2) != 0 { res = -res }
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I64Const(2));
  f.instruction(&Instruction::I64And);
  f.instruction(&Instruction::I64Const(0));
  f.instruction(&Instruction::I64Ne);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::F64Neg);
  f.instruction(&Instruction::LocalSet(4));
  f.instruction(&Instruction::End);

  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::End);
  f
}

pub fn fn_f64_sin() -> Function {
  fn_f64_sin_or_cos(false)
}

pub fn fn_f64_cos() -> Function {
  fn_f64_sin_or_cos(true)
}

/// Tangent `tan(x) = sin(x) / cos(x)`.
pub fn fn_f64_tan(off: u32) -> Function {
  let mut f = Function::new([]);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Call(off + RT_F64_SIN));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Call(off + RT_F64_COS));
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::End);
  f
}

/// Four-quadrant arctangent `atan2(y, x)` with full IEEE 754 special-case handling.
pub fn fn_f64_atan2() -> Function {
  // params: 0=y, 1=x (f64)
  // locals: 2=ax, 3=ay, 4=z, 5=t, 6=s, 7=offset, 8=a (f64); 9=swap (i32)
  let mut f = Function::new([(7, ValType::F64), (1, ValType::I32)]);

  // NaN check
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Ne);
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::F64Ne);
  f.instruction(&Instruction::I32Or);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(f64::NAN));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::F64Abs);
  f.instruction(&Instruction::LocalSet(2)); // ax
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Abs);
  f.instruction(&Instruction::LocalSet(3)); // ay

  // x == 0
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Gt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(std::f64::consts::FRAC_PI_2));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(-std::f64::consts::FRAC_PI_2));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);
  // Both 0: check signbit of x
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::I64ReinterpretF64);
  f.instruction(&Instruction::I64Const(0));
  f.instruction(&Instruction::I64LtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(std::f64::consts::PI));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Copysign);
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // y == 0 (x != 0)
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(std::f64::consts::PI));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Copysign);
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Infinite cases
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Gt);
  f.instruction(&Instruction::If(BlockType::Result(ValType::F64)));
  f.instruction(&f64c(std::f64::consts::FRAC_PI_4));
  f.instruction(&Instruction::Else);
  f.instruction(&f64c(3.0 * std::f64::consts::FRAC_PI_4));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Copysign);
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);
  f.instruction(&f64c(std::f64::consts::FRAC_PI_2));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Copysign);
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Gt);
  f.instruction(&Instruction::If(BlockType::Result(ValType::F64)));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::Else);
  f.instruction(&f64c(std::f64::consts::PI));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Copysign);
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Finite nonzero (x, y): swap = (ay > ax); z = min(ax, ay) / max(ax, ay) in (0, 1]
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::F64Gt);
  f.instruction(&Instruction::LocalTee(9));
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::LocalSet(4));
  f.instruction(&Instruction::Else);
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::LocalSet(4));
  f.instruction(&Instruction::End);

  // Reduce z in (0, 1] to |t| <= tan(pi/12) = 2 - sqrt(3) ≈ 0.2679491924311227
  let tan_pi_12 = 0.2679491924311227_f64;
  let sqrt3 = 1.7320508075688772_f64;
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&f64c(tan_pi_12));
  f.instruction(&Instruction::F64Gt);
  f.instruction(&Instruction::If(BlockType::Empty));
  // t = (z * sqrt(3) - 1) / (z + sqrt(3)), offset = pi/6
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&f64c(sqrt3));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&f64c(1.0));
  f.instruction(&Instruction::F64Sub);
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&f64c(sqrt3));
  f.instruction(&Instruction::F64Add);
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&f64c(std::f64::consts::FRAC_PI_6));
  f.instruction(&Instruction::LocalSet(7));
  f.instruction(&Instruction::Else);
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::LocalSet(7));
  f.instruction(&Instruction::End);

  // s = t * t
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(6));

  // a = offset + t * (1 - s/3 + s^2/5 - ... - s^13/27)
  const ATAN_COEFFS: [f64; 14] = [
    1.0,
    -1.0 / 3.0,
    1.0 / 5.0,
    -1.0 / 7.0,
    1.0 / 9.0,
    -1.0 / 11.0,
    1.0 / 13.0,
    -1.0 / 15.0,
    1.0 / 17.0,
    -1.0 / 19.0,
    1.0 / 21.0,
    -1.0 / 23.0,
    1.0 / 25.0,
    -1.0 / 27.0,
  ];
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::LocalGet(5));
  emit_horner(&mut f, 6, &ATAN_COEFFS);
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::F64Add);
  f.instruction(&Instruction::LocalSet(8));

  // if swap { a = pi/2 - a }
  f.instruction(&Instruction::LocalGet(9));
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(std::f64::consts::FRAC_PI_2));
  f.instruction(&Instruction::LocalGet(8));
  f.instruction(&Instruction::F64Sub);
  f.instruction(&Instruction::LocalSet(8));
  f.instruction(&Instruction::End);

  // if x < 0 { a = pi - a }
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::F64Lt);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&f64c(std::f64::consts::PI));
  f.instruction(&Instruction::LocalGet(8));
  f.instruction(&Instruction::F64Sub);
  f.instruction(&Instruction::LocalSet(8));
  f.instruction(&Instruction::End);

  // return copysign(a, y)
  f.instruction(&Instruction::LocalGet(8));
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::F64Copysign);
  f.instruction(&Instruction::End);
  f
}

/// Strict UTF-8 decimal/IEEE-754 float parser for Wasm:
/// `__rt_str_parse_f64(s: i32, out_ptr: i32, is_f32: i32) -> i32`.
///
/// Returns `-1` on `Ok` (writing the parsed `f64` to `*out_ptr`), or a `ParseError` tag:
/// `0 = Empty`, `1 = InvalidDigit`, `2 = Overflow`.
pub fn fn_str_parse_f64(off: u32) -> Function {
  // params: 0=s, 1=out_ptr, 2=is_f32
  // locals (i32): 3=len, 4=data, 5=pos, 6=neg, 7=b, 8=has_digit, 9=seen_dot, 10=dec_exp,
  //               11=sig_digits, 12=exp_neg, 13=exp_val, 14=exp_digits, 15=total_exp, 16=k
  // locals (i64): 17=sig
  // locals (f64): 18=val, 19=base10, 20=pow10
  let mut f = Function::new([(14, ValType::I32), (1, ValType::I64), (3, ValType::F64)]);

  // len = [s + 4]
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::I32Load(ma(4, 2)));
  f.instruction(&Instruction::LocalTee(3));
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(0)); // ParseError.Empty
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // data = RT_STR_DATA_PTR(s)
  f.instruction(&Instruction::LocalGet(0));
  f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
  f.instruction(&Instruction::LocalSet(4));

  // Optional leading '+' or '-'
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::I32Load8U(ma(0, 0)));
  f.instruction(&Instruction::LocalTee(7));
  f.instruction(&Instruction::I32Const(b'+' as i32));
  f.instruction(&Instruction::I32Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::Else);
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I32Const(b'-' as i32));
  f.instruction(&Instruction::I32Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::LocalSet(6)); // neg = 1
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);

  // If pos == len -> InvalidDigit
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::I32GeU);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Helper closure: checks if bytes[pos..len] case-insensitively equals `lit`.
  let emit_match_ci = |f: &mut Function, lit: &[u8]| {
    // Leaves i32 (1 if matches, 0 otherwise) on stack.
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(lit.len() as i32));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    for (idx, &ch) in lit.iter().enumerate() {
      f.instruction(&Instruction::LocalGet(4));
      f.instruction(&Instruction::LocalGet(5));
      f.instruction(&Instruction::I32Add);
      f.instruction(&Instruction::I32Load8U(ma(idx as u32, 0)));
      f.instruction(&Instruction::I32Const(0x20));
      f.instruction(&Instruction::I32Or);
      f.instruction(&Instruction::I32Const(ch as i32));
      f.instruction(&Instruction::I32Eq);
      if idx > 0 {
        f.instruction(&Instruction::I32And);
      }
    }
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::End);
  };

  // Special values: "inf", "infinity", "nan" (case-insensitive)
  emit_match_ci(&mut f, b"inf");
  emit_match_ci(&mut f, b"infinity");
  f.instruction(&Instruction::I32Or);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::If(BlockType::Result(ValType::F64)));
  f.instruction(&f64c(f64::NEG_INFINITY));
  f.instruction(&Instruction::Else);
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::F64Store(ma(0, 3)));
  f.instruction(&Instruction::I32Const(-1));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  emit_match_ci(&mut f, b"nan");
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&f64c(f64::NAN));
  f.instruction(&Instruction::F64Store(ma(0, 3)));
  f.instruction(&Instruction::I32Const(-1));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Parse significand digits + optional single '.'
  f.instruction(&Instruction::Block(BlockType::Empty));
  f.instruction(&Instruction::Loop(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::I32GeU);
  f.instruction(&Instruction::BrIf(1));

  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::I32Load8U(ma(0, 0)));
  f.instruction(&Instruction::LocalSet(7));

  // Is ASCII digit?
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I32Const(b'0' as i32));
  f.instruction(&Instruction::I32GeU);
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I32Const(b'9' as i32));
  f.instruction(&Instruction::I32LeU);
  f.instruction(&Instruction::I32And);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::LocalSet(8)); // has_digit = 1
  // Accumulate up to 18 significant digits in sig (i64); ignore extra trailing digits
  // (adjusting dec_exp if before decimal point).
  f.instruction(&Instruction::LocalGet(11));
  f.instruction(&Instruction::I32Const(18));
  f.instruction(&Instruction::I32LtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  // sig = sig * 10 + (b - '0')
  f.instruction(&Instruction::LocalGet(17));
  f.instruction(&Instruction::I64Const(10));
  f.instruction(&Instruction::I64Mul);
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I32Const(b'0' as i32));
  f.instruction(&Instruction::I32Sub);
  f.instruction(&Instruction::I64ExtendI32U);
  f.instruction(&Instruction::I64Add);
  f.instruction(&Instruction::LocalSet(17));
  // Only count significant digits once sig != 0
  f.instruction(&Instruction::LocalGet(17));
  f.instruction(&Instruction::I64Const(0));
  f.instruction(&Instruction::I64Ne);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(11));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(11));
  f.instruction(&Instruction::End);
  // If seen_dot: dec_exp -= 1
  f.instruction(&Instruction::LocalGet(9));
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(10));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Sub);
  f.instruction(&Instruction::LocalSet(10));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::Else);
  // Beyond 18 significant digits: if !seen_dot, dec_exp += 1 (clamped)
  f.instruction(&Instruction::LocalGet(9));
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(10));
  f.instruction(&Instruction::I32Const(10000));
  f.instruction(&Instruction::I32LtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(10));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(10));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::Br(1));
  f.instruction(&Instruction::End);

  // Is '.' and !seen_dot?
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I32Const(b'.' as i32));
  f.instruction(&Instruction::I32Eq);
  f.instruction(&Instruction::LocalGet(9));
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::I32And);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::LocalSet(9));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::Br(1));
  f.instruction(&Instruction::End);

  // Otherwise break out to exponent / EOF check
  f.instruction(&Instruction::Br(1));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);

  // Must have at least 1 significand digit
  f.instruction(&Instruction::LocalGet(8));
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // Optional exponent: (e|E)[+|-]digits
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::I32LtU);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::I32Load8U(ma(0, 0)));
  f.instruction(&Instruction::LocalTee(7));
  f.instruction(&Instruction::I32Const(b'e' as i32));
  f.instruction(&Instruction::I32Eq);
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I32Const(b'E' as i32));
  f.instruction(&Instruction::I32Eq);
  f.instruction(&Instruction::I32Or);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(5));

  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::I32LtU);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::I32Load8U(ma(0, 0)));
  f.instruction(&Instruction::LocalTee(7));
  f.instruction(&Instruction::I32Const(b'+' as i32));
  f.instruction(&Instruction::I32Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::Else);
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I32Const(b'-' as i32));
  f.instruction(&Instruction::I32Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::LocalSet(12)); // exp_neg = 1
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);

  // Exponent digits loop
  f.instruction(&Instruction::Block(BlockType::Empty));
  f.instruction(&Instruction::Loop(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::I32GeU);
  f.instruction(&Instruction::BrIf(1));
  f.instruction(&Instruction::LocalGet(4));
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::I32Load8U(ma(0, 0)));
  f.instruction(&Instruction::LocalTee(7));
  f.instruction(&Instruction::I32Const(b'0' as i32));
  f.instruction(&Instruction::I32GeU);
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I32Const(b'9' as i32));
  f.instruction(&Instruction::I32LeU);
  f.instruction(&Instruction::I32And);
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::BrIf(1));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::LocalSet(14)); // exp_digits = 1
  f.instruction(&Instruction::LocalGet(13));
  f.instruction(&Instruction::I32Const(10000));
  f.instruction(&Instruction::I32LtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(13));
  f.instruction(&Instruction::I32Const(10));
  f.instruction(&Instruction::I32Mul);
  f.instruction(&Instruction::LocalGet(7));
  f.instruction(&Instruction::I32Const(b'0' as i32));
  f.instruction(&Instruction::I32Sub);
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(13));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(5));
  f.instruction(&Instruction::Br(0));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);

  // Must have at least 1 exponent digit
  f.instruction(&Instruction::LocalGet(14));
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);

  // Must have consumed entire input string (strict: no trailing chars or whitespace)
  f.instruction(&Instruction::LocalGet(5));
  f.instruction(&Instruction::LocalGet(3));
  f.instruction(&Instruction::I32Ne);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // If sig == 0 -> signed zero
  f.instruction(&Instruction::LocalGet(17));
  f.instruction(&Instruction::I64Eqz);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::If(BlockType::Result(ValType::F64)));
  f.instruction(&f64c(-0.0));
  f.instruction(&Instruction::Else);
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::F64Store(ma(0, 3)));
  f.instruction(&Instruction::I32Const(-1));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // total_exp = dec_exp + (exp_neg ? -exp_val : exp_val)
  f.instruction(&Instruction::LocalGet(10));
  f.instruction(&Instruction::LocalGet(12));
  f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
  f.instruction(&Instruction::I32Const(0));
  f.instruction(&Instruction::LocalGet(13));
  f.instruction(&Instruction::I32Sub);
  f.instruction(&Instruction::Else);
  f.instruction(&Instruction::LocalGet(13));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::I32Add);
  f.instruction(&Instruction::LocalSet(15));

  // Fast overflow / underflow guard: `val = sig * 10^total_exp`
  f.instruction(&Instruction::LocalGet(15));
  f.instruction(&Instruction::I32Const(310));
  f.instruction(&Instruction::I32GtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(2)); // Overflow
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  f.instruction(&Instruction::LocalGet(15));
  f.instruction(&Instruction::I32Const(-360));
  f.instruction(&Instruction::I32LtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::If(BlockType::Result(ValType::F64)));
  f.instruction(&f64c(-0.0));
  f.instruction(&Instruction::Else);
  f.instruction(&f64c(0.0));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::F64Store(ma(0, 3)));
  f.instruction(&Instruction::I32Const(-1));
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  // val = f64::from(sig)
  f.instruction(&Instruction::LocalGet(17));
  f.instruction(&Instruction::F64ConvertI64U);
  f.instruction(&Instruction::LocalSet(18));

  // Scale val by 10^total_exp using binary exponentiation (splitting |total_exp| > 300)
  f.instruction(&Instruction::LocalGet(15));
  f.instruction(&Instruction::I32Const(0));
  f.instruction(&Instruction::I32GtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  // Positive exponent
  f.instruction(&Instruction::LocalGet(15));
  f.instruction(&Instruction::LocalSet(16));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Const(300));
  f.instruction(&Instruction::I32GtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(18));
  f.instruction(&f64c(1.0e300));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(18));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Const(300));
  f.instruction(&Instruction::I32Sub);
  f.instruction(&Instruction::LocalSet(16));
  f.instruction(&Instruction::End);
  // pow10 = 10^k
  f.instruction(&f64c(1.0));
  f.instruction(&Instruction::LocalSet(20));
  f.instruction(&f64c(10.0));
  f.instruction(&Instruction::LocalSet(19));
  f.instruction(&Instruction::Block(BlockType::Empty));
  f.instruction(&Instruction::Loop(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::BrIf(1));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32And);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(20));
  f.instruction(&Instruction::LocalGet(19));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(20));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(19));
  f.instruction(&Instruction::LocalGet(19));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(19));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32ShrU);
  f.instruction(&Instruction::LocalSet(16));
  f.instruction(&Instruction::Br(0));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(18));
  f.instruction(&Instruction::LocalGet(20));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(18));
  f.instruction(&Instruction::Else);
  // Negative exponent: k = -total_exp
  f.instruction(&Instruction::LocalGet(15));
  f.instruction(&Instruction::I32Const(0));
  f.instruction(&Instruction::I32LtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(0));
  f.instruction(&Instruction::LocalGet(15));
  f.instruction(&Instruction::I32Sub);
  f.instruction(&Instruction::LocalSet(16));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Const(300));
  f.instruction(&Instruction::I32GtS);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(18));
  f.instruction(&f64c(1.0e300));
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::LocalSet(18));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Const(300));
  f.instruction(&Instruction::I32Sub);
  f.instruction(&Instruction::LocalSet(16));
  f.instruction(&Instruction::End);
  f.instruction(&f64c(1.0));
  f.instruction(&Instruction::LocalSet(20));
  f.instruction(&f64c(10.0));
  f.instruction(&Instruction::LocalSet(19));
  f.instruction(&Instruction::Block(BlockType::Empty));
  f.instruction(&Instruction::Loop(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Eqz);
  f.instruction(&Instruction::BrIf(1));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32And);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(20));
  f.instruction(&Instruction::LocalGet(19));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(20));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(19));
  f.instruction(&Instruction::LocalGet(19));
  f.instruction(&Instruction::F64Mul);
  f.instruction(&Instruction::LocalSet(19));
  f.instruction(&Instruction::LocalGet(16));
  f.instruction(&Instruction::I32Const(1));
  f.instruction(&Instruction::I32ShrU);
  f.instruction(&Instruction::LocalSet(16));
  f.instruction(&Instruction::Br(0));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::LocalGet(18));
  f.instruction(&Instruction::LocalGet(20));
  f.instruction(&Instruction::F64Div);
  f.instruction(&Instruction::LocalSet(18));
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);

  // Finite overflow check for f64 (and f32 when is_f32 != 0)
  f.instruction(&Instruction::LocalGet(18));
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(2)); // Overflow
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);

  f.instruction(&Instruction::LocalGet(2));
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(18));
  f.instruction(&Instruction::F32DemoteF64);
  f.instruction(&Instruction::F64PromoteF32);
  f.instruction(&f64c(f64::INFINITY));
  f.instruction(&Instruction::F64Eq);
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::I32Const(2)); // f32 Overflow
  f.instruction(&Instruction::Return);
  f.instruction(&Instruction::End);
  f.instruction(&Instruction::End);

  // Apply sign
  f.instruction(&Instruction::LocalGet(6));
  f.instruction(&Instruction::If(BlockType::Empty));
  f.instruction(&Instruction::LocalGet(18));
  f.instruction(&Instruction::F64Neg);
  f.instruction(&Instruction::LocalSet(18));
  f.instruction(&Instruction::End);

  // Store result and return -1 (Ok)
  f.instruction(&Instruction::LocalGet(1));
  f.instruction(&Instruction::LocalGet(18));
  f.instruction(&Instruction::F64Store(ma(0, 3)));
  f.instruction(&Instruction::I32Const(-1));
  f.instruction(&Instruction::End);
  f
}
