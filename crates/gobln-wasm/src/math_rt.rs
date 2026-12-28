//! Pure-WebAssembly IEEE 754 `f64` and `u128` modular math runtime helpers (`std.math`).
//!
//! Emitted into the Wasm binary alongside `runtime.rs` so `--target wasi` and `--target web`
//! execute identically to `--target native` without requiring external host math imports.

use wasm_encoder::{BlockType, Function, Ieee64, Instruction, ValType};

use crate::runtime::{
    GLOBAL_STACK_PTR, RT_F64_COS, RT_F64_LN, RT_F64_SIN, RT_MEMCPY, RT_STACK_ALLOC,
    RT_STR_DATA_PTR, RT_STR_WITH_CAP, ma,
};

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

/// Helper: emits a heap-allocated `String` containing literal ASCII `bytes` (<= 8 bytes).
fn emit_alloc_ascii_lit(f: &mut Function, off: u32, str_local: u32, ptr_local: u32, bytes: &[u8]) {
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_STR_WITH_CAP));
    f.instruction(&Instruction::LocalTee(str_local));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(ptr_local));
    for (i, &b) in bytes.iter().enumerate() {
        f.instruction(&Instruction::LocalGet(ptr_local));
        f.instruction(&Instruction::I32Const(b as i32));
        f.instruction(&Instruction::I32Store8(ma(i as u32, 0)));
    }
    f.instruction(&Instruction::LocalGet(str_local));
    f.instruction(&Instruction::I32Const(bytes.len() as i32));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(str_local));
    f.instruction(&Instruction::Return);
}

/// Decodes IEEE 754 `f64` bits from `val_param` and returns early for `NaN` / `"-inf"` / `"inf"`
/// before any shadow-stack frame is allocated.
#[allow(clippy::too_many_arguments)]
fn emit_decode_f64_bits_and_specials(
    f: &mut Function,
    off: u32,
    val_param: u32,
    bits: u32,
    sign: u32,
    exp_bits: u32,
    frac_bits: u32,
    str_ptr: u32,
    data_ptr: u32,
) {
    f.instruction(&Instruction::LocalGet(val_param));
    f.instruction(&Instruction::I64ReinterpretF64);
    f.instruction(&Instruction::LocalTee(bits));
    f.instruction(&Instruction::I64Const(63));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(sign));

    f.instruction(&Instruction::LocalGet(bits));
    f.instruction(&Instruction::I64Const(52));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I64Const(0x7ff));
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(exp_bits));

    f.instruction(&Instruction::LocalGet(bits));
    f.instruction(&Instruction::I64Const(0x000f_ffff_ffff_ffff));
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::LocalSet(frac_bits));

    // Special values (NaN / -inf / inf) — no stack allocated yet.
    f.instruction(&Instruction::LocalGet(exp_bits));
    f.instruction(&Instruction::I32Const(0x7ff));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(frac_bits));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_alloc_ascii_lit(f, off, str_ptr, data_ptr, b"NaN");
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(sign));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_alloc_ascii_lit(f, off, str_ptr, data_ptr, b"-inf");
    f.instruction(&Instruction::Else);
    emit_alloc_ascii_lit(f, off, str_ptr, data_ptr, b"inf");
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

/// Decodes a non-zero finite IEEE 754 `f64` into `(m, e)` where `|val| = m * 2^e`.
fn emit_decode_nonzero_me(f: &mut Function, exp_bits: u32, frac_bits: u32, m: u32, e: u32) {
    f.instruction(&Instruction::LocalGet(exp_bits));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(frac_bits));
    f.instruction(&Instruction::LocalSet(m));
    f.instruction(&Instruction::I32Const(-1074));
    f.instruction(&Instruction::LocalSet(e));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(frac_bits));
    f.instruction(&Instruction::I64Const(1i64 << 52));
    f.instruction(&Instruction::I64Or);
    f.instruction(&Instruction::LocalSet(m));
    f.instruction(&Instruction::LocalGet(exp_bits));
    f.instruction(&Instruction::I32Const(1075));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(e));
    f.instruction(&Instruction::End);
}

/// Formats `val_i64` (`u64`) in decimal into `out[2..int_end]` using `tmp_off` for reversal.
fn emit_u64_to_decimal_out(
    f: &mut Function,
    val_i64: u32,
    base: u32,
    int_end: u32,
    total64: u32,
    tlen: u32,
    tmp_off: u32,
) {
    f.instruction(&Instruction::LocalGet(val_i64));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(2, 0)));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::LocalSet(int_end));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(val_i64));
    f.instruction(&Instruction::LocalSet(total64));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(tlen));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64RemU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(tmp_off, 0)));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64DivU);
    f.instruction(&Instruction::LocalSet(total64));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(tlen));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(tlen));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(tmp_off, 0)));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(int_end));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

/// Computes exact `m << e` (`e >= 0`) in base `10^9` (35 `u32` limbs) and writes decimal ASCII to `out[2..int_end]`.
#[allow(clippy::too_many_arguments)]
fn emit_large_int_base10_9(
    f: &mut Function,
    m: u32,
    e: u32,
    base: u32,
    int_end: u32,
    total64: u32,
    carry64: u32,
    n_limbs: u32,
    rem_e: u32,
    s: u32,
    i: u32,
    j: u32,
    v32: u32,
    tlen: u32,
    addr: u32,
    limbs_off: u32,
    tmp_off: u32,
) {
    const BASE: i64 = 1_000_000_000;
    // limbs[0] = m % 1e9; hi = m / 1e9; n_limbs = if hi != 0 { limbs[1] = hi; 2 } else { 1 }
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(m));
    f.instruction(&Instruction::I64Const(BASE));
    f.instruction(&Instruction::I64RemU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(limbs_off, 2)));

    f.instruction(&Instruction::LocalGet(m));
    f.instruction(&Instruction::I64Const(BASE));
    f.instruction(&Instruction::I64DivU);
    f.instruction(&Instruction::LocalTee(total64));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(limbs_off + 4, 2)));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::LocalSet(n_limbs));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(n_limbs));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(e));
    f.instruction(&Instruction::LocalSet(rem_e));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(rem_e));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));

    // s = min(rem_e, 29)
    f.instruction(&Instruction::LocalGet(rem_e));
    f.instruction(&Instruction::I32Const(29));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::LocalGet(rem_e));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(29));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(s));

    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(carry64));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::LocalGet(n_limbs));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(limbs_off as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::LocalGet(s));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalTee(total64));
    f.instruction(&Instruction::I64Const(BASE));
    f.instruction(&Instruction::I64RemU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Const(BASE));
    f.instruction(&Instruction::I64DivU);
    f.instruction(&Instruction::LocalSet(carry64));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // while carry64 > 0
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(limbs_off as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(n_limbs));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Const(BASE));
    f.instruction(&Instruction::I64RemU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Const(BASE));
    f.instruction(&Instruction::I64DivU);
    f.instruction(&Instruction::LocalSet(carry64));
    f.instruction(&Instruction::LocalGet(n_limbs));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(n_limbs));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(rem_e));
    f.instruction(&Instruction::LocalGet(s));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(rem_e));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Emit most-significant limb without leading zeros.
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(limbs_off as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(n_limbs));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(v32));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(2, 0)));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::LocalSet(int_end));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(tlen));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::I32Const(10));
    f.instruction(&Instruction::I32RemU);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(tmp_off, 0)));
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::I32Const(10));
    f.instruction(&Instruction::I32DivU);
    f.instruction(&Instruction::LocalSet(v32));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(tlen));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(tlen));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(tlen));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(tmp_off, 0)));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(int_end));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Emit remaining limbs zero-padded to 9 digits.
    f.instruction(&Instruction::LocalGet(n_limbs));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(limbs_off as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(v32));
    f.instruction(&Instruction::I32Const(9));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::I32Const(10));
    f.instruction(&Instruction::I32RemU);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::I32Const(10));
    f.instruction(&Instruction::I32DivU);
    f.instruction(&Instruction::LocalSet(v32));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Const(9));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(int_end));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

/// Prepends `'-'` when `sign != 0`, allocates one owned `GobString`, copies `out[start..end]`,
/// restores `GLOBAL_STACK_PTR = saved_sp`, and returns the string pointer.
#[allow(clippy::too_many_arguments)]
fn emit_finish_string(
    f: &mut Function,
    off: u32,
    base: u32,
    saved_sp: u32,
    sign: u32,
    start: u32,
    int_end: u32,
    frac_len: u32,
    end: u32,
    out_len: u32,
    str_ptr: u32,
) {
    f.instruction(&Instruction::LocalGet(sign));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(start));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalTee(start));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'-' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalTee(end));
    f.instruction(&Instruction::LocalGet(start));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalTee(out_len));

    f.instruction(&Instruction::Call(off + RT_STR_WITH_CAP));
    f.instruction(&Instruction::LocalTee(str_ptr));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(out_len));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));

    f.instruction(&Instruction::LocalGet(str_ptr));
    f.instruction(&Instruction::LocalGet(out_len));
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    f.instruction(&Instruction::LocalGet(saved_sp));
    f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));

    f.instruction(&Instruction::LocalGet(str_ptr));
    f.instruction(&Instruction::End);
}

/// Exact fixed-point decimal formatting `$str_format_fixed_f64(val: f64, digits: i64) -> i32`.
///
/// Mirrors `gob_str_format_fixed_f64` in `gobln-runtime`:
/// - Traps (unsigned `digits > 1024`) before touching `GLOBAL_STACK_PTR`.
/// - Normalizes all `NaN`s to `"NaN"`, emits `"inf"` / `"-inf"` for `±Inf`.
/// - Uses IEEE sign bit (`bits >> 63`) so `-0.0` and `-0.0001` (at `digits = 2`) emit `"-0.00"`.
/// - Exact division-free shift-and-multiply binary-to-decimal with round-half-to-even.
/// - Always restores `GLOBAL_STACK_PTR` on every exit after stack allocation.
pub fn fn_str_format_fixed_f64(off: u32) -> Function {
    const MAX_FIXED_DIGITS: i64 = 1024;
    const FRAME_SIZE: i32 = 1728;
    const LIMBS_OFF: u32 = 1408; // 35 * 4 = 140B
    const REM_OFF: u32 = 1552; // 34 * 4 = 136B
    const TMP_OFF: u32 = 1696; // 24B

    // Params: 0=val(f64), 1=digits(i64)
    // i64 locals: 2=bits, 3=frac_bits, 4=m, 5=carry64, 6=total64, 7=int_part, 8=init64
    // i32 locals: 9=p, 10=sign, 11=exp_bits, 12=e, 13=saved_sp, 14=base,
    //             15=int_end, 16=start, 17=end, 18=out_len, 19=str_ptr, 20=data_ptr,
    //             21=i, 22=j, 23=n_limbs, 24=rem_e, 25=s, 26=k, 27=word_count,
    //             28=last, 29=top_bits, 30=frac_start, 31=round_up, 32=carry_b,
    //             33=v32, 34=tlen, 35=half_mask, 36=digit, 37=addr
    let mut f = Function::new([(7, ValType::I64), (29, ValType::I32)]);

    let bits = 2u32;
    let frac_bits = 3u32;
    let m = 4u32;
    let carry64 = 5u32;
    let total64 = 6u32;
    let int_part = 7u32;
    let init64 = 8u32;

    let p = 9u32;
    let sign = 10u32;
    let exp_bits = 11u32;
    let e = 12u32;
    let saved_sp = 13u32;
    let base = 14u32;
    let int_end = 15u32;
    let start = 16u32;
    let end = 17u32;
    let out_len = 18u32;
    let str_ptr = 19u32;
    let data_ptr = 20u32;
    let i = 21u32;
    let j = 22u32;
    let n_limbs = 23u32;
    let rem_e = 24u32;
    let s = 25u32;
    let k = 26u32;
    let word_count = 27u32;
    let last = 28u32;
    let top_bits = 29u32;
    let frac_start = 30u32;
    let round_up = 31u32;
    let carry_b = 32u32;
    let v32 = 33u32;
    let tlen = 34u32;
    let half_mask = 35u32;
    let digit = 36u32;
    let addr = 37u32;

    // 1. Guard BEFORE touching GLOBAL_STACK_PTR: unsigned digits > 1024 traps.
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Const(MAX_FIXED_DIGITS));
    f.instruction(&Instruction::I64GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(p));

    // 2. Decode IEEE 754 f64 bits and return early for NaN / -inf / inf.
    emit_decode_f64_bits_and_specials(
        &mut f, off, 0, bits, sign, exp_bits, frac_bits, str_ptr, data_ptr,
    );

    // 3. Allocate single shadow-stack frame (always restored at function tail).
    f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
    f.instruction(&Instruction::LocalSet(saved_sp));
    f.instruction(&Instruction::I32Const(FRAME_SIZE));
    f.instruction(&Instruction::Call(off + RT_STACK_ALLOC));
    f.instruction(&Instruction::LocalSet(base));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::LocalSet(start));

    // Check +/-0.0
    f.instruction(&Instruction::LocalGet(exp_bits));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::LocalGet(frac_bits));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    // out[2] = '0'; int_end = 3; if p > 0 { out[3] = '.'; fill p '0' at out[4..] }
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(2, 0)));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::LocalSet(int_end));
    f.instruction(&Instruction::LocalGet(p));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(b'.' as i32));
    f.instruction(&Instruction::I32Store8(ma(3, 0)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::LocalGet(p));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(4, 0)));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);

    // Non-zero finite: decode (m, e).
    emit_decode_nonzero_me(&mut f, exp_bits, frac_bits, m, e);

    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::LocalSet(int_end));

    // Branch on e >= 0 vs e < 0
    f.instruction(&Instruction::LocalGet(e));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_large_int_base10_9(
        &mut f, m, e, base, int_end, total64, carry64, n_limbs, rem_e, s, i, j, v32, tlen, addr,
        LIMBS_OFF, TMP_OFF,
    );

    // Exact integer: append '.' + p '0's when p > 0.
    f.instruction(&Instruction::LocalGet(p));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'.' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::LocalGet(p));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(1, 0)));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Else);
    // ---- e < 0: k = -e (1..=1074) ----
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(e));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(k));

    // int_part = if k >= 53 { 0 } else { m >> k }
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I32Const(53));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(m));
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(int_part));

    // Format int_part into out[2..int_end]
    emit_u64_to_decimal_out(&mut f, int_part, base, int_end, total64, tlen, TMP_OFF);

    // frac_start = int_end + 1; if p > 0 { out[int_end] = '.' }
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(frac_start));
    f.instruction(&Instruction::LocalGet(p));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'.' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::End);

    // word_count = (k + 31) / 32; last = word_count - 1; top_bits = k - 32 * last
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I32Const(31));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(5));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalTee(word_count));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(last));
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32Const(5));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(top_bits));

    // Zero rem[0..word_count]
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::LocalGet(word_count));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(REM_OFF as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // init64 = if k >= 53 { m } else { m & ((1u64 << k) - 1) }
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I32Const(53));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(m));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(m));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(init64));

    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(init64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(REM_OFF, 2)));
    f.instruction(&Instruction::LocalGet(word_count));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(init64));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(REM_OFF + 4, 2)));
    f.instruction(&Instruction::End);

    // Emit p fractional digits
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::LocalGet(p));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(carry64));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(REM_OFF as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalTee(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::LocalSet(carry64));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Word `last` (guard top_bits == 32 so Wasm shift never wraps mod 32!)
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(REM_OFF as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalSet(total64));

    f.instruction(&Instruction::LocalGet(top_bits));
    f.instruction(&Instruction::I32Const(32));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(digit));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(top_bits));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::LocalGet(top_bits));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(digit));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(frac_start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::LocalGet(digit));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));

    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Round-half-to-even against 2^(k - 1).
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(round_up));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(31));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalSet(half_mask));

    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(REM_OFF as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(v32));
    f.instruction(&Instruction::LocalGet(half_mask));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    // greater = (v32 & (half_mask - 1)) != 0
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::LocalGet(half_mask));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::LocalSet(round_up));
    // Check lower words rem[0..last]
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(round_up));
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(REM_OFF as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(round_up));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    // If exact tie, round up iff last emitted digit is odd
    f.instruction(&Instruction::LocalGet(round_up));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(p));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(frac_start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(p));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(int_part));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(round_up));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Propagate carry if round_up != 0
    f.instruction(&Instruction::LocalGet(round_up));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(carry_b));
    // Fractional carry right-to-left
    f.instruction(&Instruction::LocalGet(p));
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(carry_b));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(frac_start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalTee(v32));
    f.instruction(&Instruction::I32Const(b'9' as i32));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(carry_b));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Integer carry right-to-left (indices int_end - 1 down to 2)
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(carry_b));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32LeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalTee(v32));
    f.instruction(&Instruction::I32Const(b'9' as i32));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(carry_b));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Use `start` temporarily to record carry overflow out of integer part (1 = overflow, 2 = normal).
    f.instruction(&Instruction::LocalGet(carry_b));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(b'1' as i32));
    f.instruction(&Instruction::I32Store8(ma(1, 0)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(start));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::LocalSet(start));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::LocalSet(start));
    f.instruction(&Instruction::End);

    // End e < 0
    f.instruction(&Instruction::End);
    // End non-zero finite
    f.instruction(&Instruction::End);

    // Prepend sign if needed, allocate final GobString once, restore shadow stack.
    emit_finish_string(
        &mut f, off, base, saved_sp, sign, start, int_end, p, end, out_len, str_ptr,
    );
    f
}

/// Exact shortest round-trip decimal formatting `$str_from_f64(val: f64) -> i32` (Dragon4, table-free).
///
/// Matches Native `gob_str_from_f64` (`format!("{val:.1}")` when `val.fract() == 0.0 && val.is_finite()`,
/// else `format!("{val}")`) byte-for-byte without scientific notation, libc, or host imports.
/// Always restores `GLOBAL_STACK_PTR` on every exit after stack allocation.
pub fn fn_str_from_f64(off: u32) -> Function {
    const FRAME_SIZE: i32 = 1536;
    const LIMBS_OFF: u32 = 960; // 35 * 4 = 140B
    const R_OFF: u32 = 1104; // 34 * 4 = 136B
    const MP_OFF: u32 = 1240; // 34 * 4 = 136B
    const MM_OFF: u32 = 1376; // 34 * 4 = 136B
    const TMP_OFF: u32 = 1512; // 24B

    // Param 0: val(f64)
    // i64 locals: 1..=8
    // i32 locals: 9..=45
    let mut f = Function::new([(8, ValType::I64), (37, ValType::I32)]);

    let bits = 1u32;
    let frac_bits = 2u32;
    let m = 3u32;
    let carry64 = 4u32;
    let total64 = 5u32;
    let int_part = 6u32;
    let init64 = 7u32;
    let overflow64 = 8u32;

    let sign = 9u32;
    let exp_bits = 10u32;
    let e = 11u32;
    let unequal = 12u32;
    let even = 13u32;
    let saved_sp = 14u32;
    let base = 15u32;
    let int_end = 16u32;
    let start = 17u32;
    let end = 18u32;
    let out_len = 19u32;
    let str_ptr = 20u32;
    let data_ptr = 21u32;
    let i = 22u32;
    let j = 23u32;
    let n_limbs = 24u32;
    let rem_e = 25u32;
    let s = 26u32;
    let k = 27u32;
    let shift = 28u32;
    let word_count = 29u32;
    let last = 30u32;
    let top_bits = 31u32;
    let frac_start = 32u32;
    let frac_len = 33u32;
    let mp_ge_s = 34u32;
    let mm_ge_s = 35u32;
    let low = 36u32;
    let high = 37u32;
    let digit = 38u32;
    let v32 = 39u32;
    let tlen = 40u32;
    let addr = 41u32;
    let cmp = 42u32;
    let half_mask = 43u32;
    let carry_b = 44u32;
    let sum_nz = 45u32;

    // 1. Decode IEEE 754 f64 bits and return early for NaN / -inf / inf (before stack alloc).
    emit_decode_f64_bits_and_specials(
        &mut f, off, 0, bits, sign, exp_bits, frac_bits, str_ptr, data_ptr,
    );

    // +/- 0.0 -> "-0.0" / "0.0" (before stack alloc).
    f.instruction(&Instruction::LocalGet(exp_bits));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::LocalGet(frac_bits));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(sign));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_alloc_ascii_lit(&mut f, off, str_ptr, data_ptr, b"-0.0");
    f.instruction(&Instruction::Else);
    emit_alloc_ascii_lit(&mut f, off, str_ptr, data_ptr, b"0.0");
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // 2. Allocate single shadow-stack frame (always restored by emit_finish_string).
    f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
    f.instruction(&Instruction::LocalSet(saved_sp));
    f.instruction(&Instruction::I32Const(FRAME_SIZE));
    f.instruction(&Instruction::Call(off + RT_STACK_ALLOC));
    f.instruction(&Instruction::LocalSet(base));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::LocalSet(start));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::LocalSet(int_end));

    // Decode non-zero finite (m, e) and `unequal = (exp_bits > 1 && frac_bits == 0)`.
    emit_decode_nonzero_me(&mut f, exp_bits, frac_bits, m, e);
    f.instruction(&Instruction::LocalGet(exp_bits));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::LocalGet(frac_bits));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(unequal));

    // Branch on e >= 0 vs e < 0
    f.instruction(&Instruction::LocalGet(e));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    // Exact integer `m << e` + ".0"
    emit_large_int_base10_9(
        &mut f, m, e, base, int_end, total64, carry64, n_limbs, rem_e, s, i, j, v32, tlen, addr,
        LIMBS_OFF, TMP_OFF,
    );
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'.' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(1, 0)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(frac_len));
    f.instruction(&Instruction::Else);

    // ---- e < 0: k = -e (1..=1074) ----
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(e));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(k));

    // int_part = if k >= 53 { 0 } else { m >> k }
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I32Const(53));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(m));
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(int_part));

    emit_u64_to_decimal_out(&mut f, int_part, base, int_end, total64, tlen, TMP_OFF);

    // Write '.' at out[int_end]; frac_start = int_end + 1
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'.' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(frac_start));

    // init64 = if k >= 53 { m } else { m & ((1u64 << k) - 1) }
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I32Const(53));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(m));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(m));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalTee(init64));

    // Exact integer check (`init64 == 0`, e.g. 1.0, 2.0, 100.0): emit ".0".
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(frac_start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(frac_len));
    f.instruction(&Instruction::Else);

    // Set up Dragon4 buffers: shift = k + (unequal ? 2 : 1) (2..=1075).
    f.instruction(&Instruction::LocalGet(unequal));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(shift));
    f.instruction(&Instruction::LocalGet(init64));
    f.instruction(&Instruction::I64Const(2));
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::LocalSet(init64));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(k));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(shift));
    f.instruction(&Instruction::LocalGet(init64));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::LocalSet(init64));
    f.instruction(&Instruction::End);

    // word_count = (shift + 31) / 32; last = word_count - 1; top_bits = shift - 32 * last
    f.instruction(&Instruction::LocalGet(shift));
    f.instruction(&Instruction::I32Const(31));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(5));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalTee(word_count));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(last));
    f.instruction(&Instruction::LocalGet(shift));
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32Const(5));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(top_bits));

    // Zero r, mp, mm [0..word_count]
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::LocalGet(word_count));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    for off_arr in [R_OFF, MP_OFF, MM_OFF] {
        f.instruction(&Instruction::LocalGet(base));
        f.instruction(&Instruction::I32Const(off_arr as i32));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalGet(j));
        f.instruction(&Instruction::I32Const(2));
        f.instruction(&Instruction::I32Shl);
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
    }
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Store initial r, mp, mm
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(init64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(R_OFF, 2)));
    f.instruction(&Instruction::LocalGet(word_count));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(init64));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(R_OFF + 4, 2)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(unequal));
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::I32Store(ma(MP_OFF, 2)));

    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(MM_OFF, 2)));

    // even = (m & 1) == 0
    f.instruction(&Instruction::LocalGet(m));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::LocalSet(even));

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(mp_ge_s));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(mm_ge_s));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(frac_len));

    // Dragon4 fractional loop
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));

    // Step 1: r = (r * 10) mod s; digit = floor(r * 10 / s)
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(carry64));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(R_OFF as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalTee(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::LocalSet(carry64));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Word `last` of r (explicit top_bits == 32 branch!)
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(R_OFF as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalSet(total64));

    f.instruction(&Instruction::LocalGet(top_bits));
    f.instruction(&Instruction::I32Const(32));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(digit));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(top_bits));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::LocalGet(top_bits));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(digit));
    f.instruction(&Instruction::End);

    // Steps 2 & 3: multiply mp and mm by 10, tracking overflow >= s.
    for (arr_off, ge_s) in [(MP_OFF, mp_ge_s), (MM_OFF, mm_ge_s)] {
        f.instruction(&Instruction::LocalGet(ge_s));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::I64Const(0));
        f.instruction(&Instruction::LocalSet(carry64));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(j));
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(j));
        f.instruction(&Instruction::LocalGet(last));
        f.instruction(&Instruction::I32GeU);
        f.instruction(&Instruction::BrIf(1));
        f.instruction(&Instruction::LocalGet(base));
        f.instruction(&Instruction::I32Const(arr_off as i32));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalGet(j));
        f.instruction(&Instruction::I32Const(2));
        f.instruction(&Instruction::I32Shl);
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalTee(addr));
        f.instruction(&Instruction::LocalGet(addr));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::I64ExtendI32U);
        f.instruction(&Instruction::I64Const(10));
        f.instruction(&Instruction::I64Mul);
        f.instruction(&Instruction::LocalGet(carry64));
        f.instruction(&Instruction::I64Add);
        f.instruction(&Instruction::LocalTee(total64));
        f.instruction(&Instruction::I32WrapI64);
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(total64));
        f.instruction(&Instruction::I64Const(32));
        f.instruction(&Instruction::I64ShrU);
        f.instruction(&Instruction::LocalSet(carry64));
        f.instruction(&Instruction::LocalGet(j));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(j));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::LocalGet(base));
        f.instruction(&Instruction::I32Const(arr_off as i32));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalGet(last));
        f.instruction(&Instruction::I32Const(2));
        f.instruction(&Instruction::I32Shl);
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalTee(addr));
        f.instruction(&Instruction::LocalGet(addr));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::I64ExtendI32U);
        f.instruction(&Instruction::I64Const(10));
        f.instruction(&Instruction::I64Mul);
        f.instruction(&Instruction::LocalGet(carry64));
        f.instruction(&Instruction::I64Add);
        f.instruction(&Instruction::LocalTee(total64));
        f.instruction(&Instruction::I32WrapI64);
        f.instruction(&Instruction::I32Store(ma(0, 2)));

        f.instruction(&Instruction::LocalGet(total64));
        f.instruction(&Instruction::LocalGet(top_bits));
        f.instruction(&Instruction::I64ExtendI32U);
        f.instruction(&Instruction::I64ShrU);
        f.instruction(&Instruction::I64Const(0));
        f.instruction(&Instruction::I64Ne);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::LocalSet(ge_s));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
    }

    // Step 4: low = mm_ge_s || (cmp(r, mm) < 0) || (even && cmp(r, mm) == 0)
    f.instruction(&Instruction::LocalGet(mm_ge_s));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(low));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(cmp));
    f.instruction(&Instruction::LocalGet(word_count));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(cmp));
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalTee(j));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    // Load r[j] into v32 and compare against mm[j]
    f.instruction(&Instruction::I32Load(ma(R_OFF, 2)));
    f.instruction(&Instruction::LocalTee(v32));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Load(ma(MM_OFF, 2)));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::LocalSet(cmp));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Load(ma(MM_OFF, 2)));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(cmp));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(cmp));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::LocalGet(even));
    f.instruction(&Instruction::LocalGet(cmp));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalSet(low));
    f.instruction(&Instruction::End);

    // Step 5: high = mp_ge_s || (r + mp > s) || (even && r + mp == s)
    f.instruction(&Instruction::LocalGet(mp_ge_s));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(high));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(carry64));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(sum_nz));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::I32Load(ma(R_OFF, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Load(ma(MP_OFF, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalTee(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::LocalGet(sum_nz));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalSet(sum_nz));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::LocalSet(carry64));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Word `last` of r + mp
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::I32Load(ma(R_OFF, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Load(ma(MP_OFF, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalGet(carry64));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalSet(total64));

    f.instruction(&Instruction::LocalGet(top_bits));
    f.instruction(&Instruction::I32Const(32));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::LocalSet(overflow64));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::LocalGet(sum_nz));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalSet(sum_nz));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::LocalGet(top_bits));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::LocalSet(overflow64));
    f.instruction(&Instruction::LocalGet(total64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(top_bits));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::LocalGet(sum_nz));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalSet(sum_nz));
    f.instruction(&Instruction::End);

    // high = (overflow64 > 1) || (overflow64 == 1 && (sum_nz != 0 || even))
    f.instruction(&Instruction::LocalGet(overflow64));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64GtU);
    f.instruction(&Instruction::LocalGet(overflow64));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64Eq);
    f.instruction(&Instruction::LocalGet(sum_nz));
    f.instruction(&Instruction::LocalGet(even));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalSet(high));
    f.instruction(&Instruction::End);

    // Step 6: decide final digit if low || high, else store digit and continue.
    f.instruction(&Instruction::LocalGet(low));
    f.instruction(&Instruction::LocalGet(high));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    // Both low && high: compare r against half = 2^(shift - 1) (equivalent to 2*r vs s).
    f.instruction(&Instruction::LocalGet(low));
    f.instruction(&Instruction::LocalGet(high));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(shift));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(31));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalSet(half_mask));

    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(R_OFF as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(v32));
    f.instruction(&Instruction::LocalGet(half_mask));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    // r >= half: check if strictly greater (bits below half_mask or any lower word != 0).
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::LocalGet(half_mask));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::LocalSet(sum_nz));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(sum_nz));
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::LocalGet(last));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(R_OFF as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(sum_nz));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(j));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(j));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    // If strictly greater, digit += 1; else exact tie -> digit += (digit & 1).
    f.instruction(&Instruction::LocalGet(sum_nz));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(digit));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(digit));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(digit));
    f.instruction(&Instruction::LocalGet(digit));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(digit));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    // Only one of low / high: if high, digit += 1.
    f.instruction(&Instruction::LocalGet(high));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(digit));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(digit));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Store final digit (handle rare carry if digit == 10).
    f.instruction(&Instruction::LocalGet(digit));
    f.instruction(&Instruction::I32Const(10));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(frac_start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(carry_b));
    // Propagate carry right-to-left across previous frac digits
    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(carry_b));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(frac_start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalTee(v32));
    f.instruction(&Instruction::I32Const(b'9' as i32));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(carry_b));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    // Propagate into int digits if needed
    f.instruction(&Instruction::LocalGet(int_end));
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(carry_b));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32LeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(addr));
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalTee(v32));
    f.instruction(&Instruction::I32Const(b'9' as i32));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::LocalGet(v32));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(carry_b));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(addr));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(carry_b));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::I32Const(b'1' as i32));
    f.instruction(&Instruction::I32Store8(ma(1, 0)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(start));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(frac_start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::LocalGet(digit));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(frac_len));
    f.instruction(&Instruction::Br(2)); // exit loop (0=If, 1=Loop, 2=Block)!
    f.instruction(&Instruction::End);

    // Neither low nor high: emit digit and continue loop.
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(frac_start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::LocalGet(digit));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(frac_len));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Trim trailing '0's down to at least 1 fractional digit.
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32LeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(base));
    f.instruction(&Instruction::LocalGet(frac_start));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(frac_len));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(frac_len));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // End non-exact-integer else
    f.instruction(&Instruction::End);
    // End e < 0 else
    f.instruction(&Instruction::End);

    emit_finish_string(
        &mut f, off, base, saved_sp, sign, start, int_end, frac_len, end, out_len, str_ptr,
    );
    f
}
