//! Conditional pure-WebAssembly arbitrary-precision integer (`BigInt`) runtime.
//!
//! Emitted into the Wasm module **only** when `"bigint"` is present in post-DCE
//! `IrModule.required_runtime_features`. When `std.bigint` is unused or eliminated by DCE,
//! 0 bytes of this module are emitted.
//!
//! Memory layout (24 bytes allocated via `RT_ALLOC(24)`):
//! - `+0`: `rc: i32` (initial `1`)
//! - `+4`: `sign: i32` (`-1` negative, `0` zero, `+1` positive)
//! - `+8`: `len: i32` (number of little-endian `u32` limbs; `0` iff `sign == 0`, top limb != 0)
//! - `+12`: `cap: i32` (allocated `u32` limb capacity)
//! - `+16`: `limbs_ptr: i32` (pointer to `cap * 4` bytes, or `0` when `cap == 0`)
//!
//! Because `limbs_ptr` sits at offset `+16`, `RT_RC_DEC(ptr, 1)` (`RcKind::WithDataAt16`)
//! deterministically frees both the limb buffer and the header with zero leaks.

use wasm_encoder::{
    BlockType, CodeSection, Function, FunctionSection, Instruction, TypeSection, ValType,
};

use crate::runtime::{
    RT_ALLOC, RT_FREE, RT_MEMCPY, RT_RC_DEC, RT_STR_DATA_PTR, RT_STR_WITH_CAP, ma,
};

pub const BI_ALLOC: u32 = 0;
pub const BI_NORM: u32 = 1;
pub const BI_CLONE_SIGN: u32 = 2;
pub const BI_CMP_MAG: u32 = 3;
pub const BI_ADD_MAG: u32 = 4;
pub const BI_SUB_MAG: u32 = 5;
pub const BI_FROM_I64: u32 = 6;
pub const BI_FROM_U64: u32 = 7;
pub const BI_TO_I64: u32 = 8;
pub const BI_TO_U64: u32 = 9;
pub const BI_TO_F64: u32 = 10;
pub const BI_ADD: u32 = 11;
pub const BI_SUB: u32 = 12;
pub const BI_MUL: u32 = 13;
pub const BI_DIV_REM_MAG: u32 = 14;
pub const BI_DIV: u32 = 15;
pub const BI_REM: u32 = 16;
pub const BI_NEG: u32 = 17;
pub const BI_ABS: u32 = 18;
pub const BI_POW: u32 = 19;
pub const BI_GCD: u32 = 20;
pub const BI_MOD_POW: u32 = 21;
pub const BI_BIT_LEN: u32 = 22;
pub const BI_SIGNUM: u32 = 23;
pub const BI_IS_ZERO: u32 = 24;
pub const BI_EQ: u32 = 25;
pub const BI_CMP: u32 = 26;
pub const BI_HASH: u32 = 27;
pub const BI_TO_STRING: u32 = 28;
pub const BI_PARSE_RADIX: u32 = 29;

pub const BIGINT_RT_COUNT: u32 = 30;

pub const BIGINT_RT_NAMES: &[&str] = &[
    "__bi_alloc",
    "__bi_norm",
    "__bi_clone_sign",
    "__bi_cmp_mag",
    "__bi_add_mag",
    "__bi_sub_mag",
    "__bi_from_i64",
    "__bi_from_u64",
    "__bi_to_i64",
    "__bi_to_u64",
    "__bi_to_f64",
    "__bi_add",
    "__bi_sub",
    "__bi_mul",
    "__bi_div_rem_mag",
    "__bi_div",
    "__bi_rem",
    "__bi_neg",
    "__bi_abs",
    "__bi_pow",
    "__bi_gcd",
    "__bi_mod_pow",
    "__bi_bit_len",
    "__bi_signum",
    "__bi_is_zero",
    "__bi_eq",
    "__bi_cmp",
    "__bi_hash",
    "__bi_to_string",
    "__bi_parse_radix",
];

/// Emits the 8 function signatures shared by all 30 BigInt helpers and returns `base_type_idx`.
pub fn emit_bigint_types(types: &mut TypeSection, next_ty_idx: &mut u32) -> u32 {
    let base = *next_ty_idx;
    // +0: (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // +1: (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // +2: (i32, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // +3: (i64) -> i32
    types.ty().function([ValType::I64], [ValType::I32]);
    // +4: (i32) -> f64
    types.ty().function([ValType::I32], [ValType::F64]);
    // +5: (i32) -> i64
    types.ty().function([ValType::I32], [ValType::I64]);
    // +6: (i32, i32) -> i64
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I64]);
    *next_ty_idx += 7;
    base
}

pub fn emit_bigint_func_decls(funcs: &mut FunctionSection, ty_base: u32) {
    let t1_1 = ty_base; // (i32) -> i32
    let t2_1 = ty_base + 1; // (i32, i32) -> i32
    let t3_1 = ty_base + 2; // (i32, i32, i32) -> i32
    let ti64_1 = ty_base + 3; // (i64) -> i32
    let t1_f64 = ty_base + 4; // (i32) -> f64
    let t1_i64 = ty_base + 5; // (i32) -> i64
    let t2_i64 = ty_base + 6; // (i32, i32) -> i64

    let decls = [
        t2_1,   // 0 BI_ALLOC
        t1_1,   // 1 BI_NORM
        t2_1,   // 2 BI_CLONE_SIGN
        t2_1,   // 3 BI_CMP_MAG
        t3_1,   // 4 BI_ADD_MAG
        t3_1,   // 5 BI_SUB_MAG
        ti64_1, // 6 BI_FROM_I64
        ti64_1, // 7 BI_FROM_U64
        t2_1,   // 8 BI_TO_I64
        t2_1,   // 9 BI_TO_U64
        t1_f64, // 10 BI_TO_F64
        t2_1,   // 11 BI_ADD
        t2_1,   // 12 BI_SUB
        t2_1,   // 13 BI_MUL
        t3_1,   // 14 BI_DIV_REM_MAG
        t2_1,   // 15 BI_DIV
        t2_1,   // 16 BI_REM
        t1_1,   // 17 BI_NEG
        t1_1,   // 18 BI_ABS
        t2_1,   // 19 BI_POW
        t2_1,   // 20 BI_GCD
        t3_1,   // 21 BI_MOD_POW
        t1_i64, // 22 BI_BIT_LEN
        t1_1,   // 23 BI_SIGNUM
        t1_1,   // 24 BI_IS_ZERO
        t2_1,   // 25 BI_EQ
        t2_i64, // 26 BI_CMP
        t1_i64, // 27 BI_HASH
        t1_1,   // 28 BI_TO_STRING
        t3_1,   // 29 BI_PARSE_RADIX
    ];
    debug_assert_eq!(decls.len() as u32, BIGINT_RT_COUNT);
    for ty in decls {
        funcs.function(ty);
    }
}

pub fn emit_bigint_bodies(codes: &mut CodeSection, rt_off: u32, bi_base: u32) {
    codes.function(&fn_bi_alloc(rt_off));
    codes.function(&fn_bi_norm(rt_off));
    codes.function(&fn_bi_clone_sign(rt_off, bi_base));
    codes.function(&fn_bi_cmp_mag());
    codes.function(&fn_bi_add_mag(bi_base));
    codes.function(&fn_bi_sub_mag(bi_base));
    codes.function(&fn_bi_from_i64(bi_base));
    codes.function(&fn_bi_from_u64(bi_base));
    codes.function(&fn_bi_to_i64());
    codes.function(&fn_bi_to_u64());
    codes.function(&fn_bi_to_f64());
    codes.function(&fn_bi_add(bi_base));
    codes.function(&fn_bi_sub(bi_base));
    codes.function(&fn_bi_mul(bi_base));
    codes.function(&fn_bi_div_rem_mag(rt_off, bi_base));
    codes.function(&fn_bi_div(rt_off, bi_base));
    codes.function(&fn_bi_rem(rt_off, bi_base));
    codes.function(&fn_bi_neg(bi_base));
    codes.function(&fn_bi_abs(bi_base));
    codes.function(&fn_bi_pow(rt_off, bi_base));
    codes.function(&fn_bi_gcd(rt_off, bi_base));
    codes.function(&fn_bi_mod_pow(rt_off, bi_base));
    codes.function(&fn_bi_bit_len());
    codes.function(&fn_bi_signum());
    codes.function(&fn_bi_is_zero());
    codes.function(&fn_bi_eq(bi_base));
    codes.function(&fn_bi_cmp(bi_base));
    codes.function(&fn_bi_hash());
    codes.function(&fn_bi_to_string(rt_off));
    codes.function(&fn_bi_parse_radix(rt_off, bi_base));
}

// 0. BI_ALLOC(sign: i32, len: i32) -> ptr
fn fn_bi_alloc(rt_off: u32) -> Function {
    // params: 0=sign, 1=len; locals: 2=hdr, 3=limbs, 4=i
    let mut f = Function::new([(3, ValType::I32)]);
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::Call(rt_off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(2));

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(rt_off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(3));
    // Zero-initialize all `len` limbs.
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Store header: rc=1, sign, len, cap=len, limbs_ptr
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    // Zero trailing word (+20) so shared `RT_RC_DEC` kind == 1 never treats stale free-list bytes as a Vec elem tag.
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(20, 2)));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

// 1. BI_NORM(bi: i32) -> bi
fn fn_bi_norm(rt_off: u32) -> Function {
    // params: 0=bi; locals: 1=len, 2=limbs
    let mut f = Function::new([(2, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(2));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(8, 2)));

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(rt_off + RT_FREE));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::End);
    f
}

// 2. BI_CLONE_SIGN(a: i32, new_sign: i32) -> ptr
fn fn_bi_clone_sign(rt_off: u32, bi_base: u32) -> Function {
    // params: 0=a, 1=new_sign; locals: 2=len, 3=out
    let mut f = Function::new([(2, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(2));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(rt_off + RT_MEMCPY));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

// 3. BI_CMP_MAG(a: i32, b: i32) -> i32 (-1, 0, 1)
fn fn_bi_cmp_mag() -> Function {
    // params: 0=a, 1=b; locals: 2=la, 3=lb, 4=pa, 5=pb, 6=i, 7=da, 8=db
    let mut f = Function::new([(7, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(8));

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::End);
    f
}

// 4. BI_ADD_MAG(a: i32, b: i32, sign: i32) -> ptr
fn fn_bi_add_mag(bi_base: u32) -> Function {
    // params: 0=a, 1=b, 2=sign
    // i32 locals: 3=la, 4=lb, 5=mlen, 6=out, 7=po, 8=pa, 9=pb, 10=i
    // i64 locals: 11=carry, 12=sum
    let mut f = Function::new([(8, ValType::I32), (2, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(9));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(11)); // carry
    // + da
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::I64Add);

    // + db
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalTee(12));

    // out[i] = sum as u32
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    // Need addr before val: store via LocalGet(12)
    f.instruction(&Instruction::Drop);
    f.instruction(&Instruction::Drop);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    // carry = sum >> 32
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::LocalSet(11));

    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // out[mlen] = carry as u32
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::Call(bi_base + BI_NORM));
    f.instruction(&Instruction::End);
    f
}

// 5. BI_SUB_MAG(a: i32, b: i32, sign: i32) -> ptr (precondition: |a| >= |b|)
fn fn_bi_sub_mag(bi_base: u32) -> Function {
    // params: 0=a, 1=b, 2=sign
    // i32 locals: 3=la, 4=lb, 5=out, 6=po, 7=pa, 8=pb, 9=i
    // i64 locals: 10=borrow, 11=diff
    let mut f = Function::new([(7, ValType::I32), (2, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(8));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    // da
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    // - db
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::I64Sub);
    // - borrow
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::LocalSet(11));

    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64Const(1i64 << 32));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalSet(11));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::Call(bi_base + BI_NORM));
    f.instruction(&Instruction::End);
    f
}

// 6. BI_FROM_I64(n: i64) -> ptr
fn fn_bi_from_i64(bi_base: u32) -> Function {
    // params: 0=n (i64); locals: i32: 1=sign, 2=len, 3=out, 4=p, 5=lo, 6=hi; i64: 7=mag
    let mut f = Function::new([(6, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(2));

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

// 7. BI_FROM_U64(n: i64) -> ptr
fn fn_bi_from_u64(bi_base: u32) -> Function {
    // params: 0=n (i64); locals: i32: 1=len, 2=out, 3=p, 4=lo, 5=hi
    let mut f = Function::new([(5, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(1));

    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

// 8. BI_TO_I64(n: i32, out_ptr: i32) -> i32 (1=ok, 0=overflow)
fn fn_bi_to_i64() -> Function {
    // params: 0=n, 1=out_ptr; locals: i32: 2=sign, 3=len, 4=p; i64: 5=mag
    let mut f = Function::new([(3, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I64Load32U(ma(4, 2)));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::I64Or);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I64Const(i64::MAX));
    f.instruction(&Instruction::I64GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // negative: mag <= 0x8000_0000_0000_0000u64 (i64::MIN as u64)
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I64Const(i64::MIN));
    f.instruction(&Instruction::I64GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::End);
    f
}

// 9. BI_TO_U64(n: i32, out_ptr: i32) -> i32 (1=ok, 0=overflow/neg)
fn fn_bi_to_u64() -> Function {
    // params: 0=n, 1=out_ptr; locals: i32: 2=sign, 3=len, 4=p; i64: 5=mag
    let mut f = Function::new([(3, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I64Load32U(ma(4, 2)));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::I64Or);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::End);
    f
}

// 10. BI_TO_F64(n: i32) -> f64
fn fn_bi_to_f64() -> Function {
    // params: 0=n; locals: i32: 1=sign, 2=i, 3=p; f64: 4=acc
    let mut f = Function::new([(3, ValType::I32), (1, ValType::F64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::F64Const(0.0.into()));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(2));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::F64Const(4294967296.0.into()));
    f.instruction(&Instruction::F64Mul);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::F64ConvertI32U);
    f.instruction(&Instruction::F64Add);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::F64Neg);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::End);
    f
}

// 11. BI_ADD(a: i32, b: i32) -> ptr
fn fn_bi_add(bi_base: u32) -> Function {
    // params: 0=a, 1=b; locals: 2=sa, 3=sb, 4=cmp
    let mut f = Function::new([(3, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_CLONE_SIGN));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_CLONE_SIGN));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_ADD_MAG));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(bi_base + BI_CMP_MAG));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_SUB_MAG));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_SUB_MAG));
    f.instruction(&Instruction::End);
    f
}

// 12. BI_SUB(a: i32, b: i32) -> ptr
fn fn_bi_sub(bi_base: u32) -> Function {
    // params: 0=a, 1=b; locals: 2=sa, 3=eff_sb, 4=cmp
    let mut f = Function::new([(3, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_CLONE_SIGN));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_CLONE_SIGN));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_ADD_MAG));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(bi_base + BI_CMP_MAG));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_SUB_MAG));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_SUB_MAG));
    f.instruction(&Instruction::End);
    f
}

// 13. BI_MUL(a: i32, b: i32) -> ptr
fn fn_bi_mul(bi_base: u32) -> Function {
    // params: 0=a, 1=b
    // i32 locals: 2=sa, 3=sb, 4=la, 5=lb, 6=out, 7=po, 8=pa, 9=pb, 10=i, 11=j, 12=addr
    // i64 locals: 13=da, 14=carry, 15=cur
    let mut f = Function::new([(11, ValType::I32), (3, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(9));

    // for i in 0..la
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(13));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(14));

    // for j in 0..lb
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(11));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    // addr = po + (i + j) * 4
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(12));

    // cur = out[i+j] + da * b[j] + carry
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(13));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalGet(14));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalSet(15));

    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::LocalGet(15));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(15));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::LocalSet(14));

    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(11));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // out[i + lb] += carry (out[i + lb] was 0 before this outer iteration)
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(14));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::Call(bi_base + BI_NORM));
    f.instruction(&Instruction::End);
    f
}

// 14. BI_DIV_REM_MAG(a: i32, b: i32, out_rem_ptr: i32) -> q (positive/zero)
// Bitwise binary long division over |a| / |b| (precondition: b != 0).
fn fn_bi_div_rem_mag(rt_off: u32, bi_base: u32) -> Function {
    // params: 0=a, 1=b, 2=out_rem_ptr
    // i32 locals:
    //   3=cmp, 4=la, 5=lb, 6=q, 7=pq, 8=r, 9=pr, 10=pa, 11=pb,
    //   12=rlen, 13=widx, 14=bidx, 15=abit, 16=carry, 17=k, 18=cur_limb, 19=ge
    // i64 locals: 20=bit, 21=borrow, 22=diff
    let mut f = Function::new([(17, ValType::I32), (3, ValType::I64)]);
    let _ = rt_off;

    // Fast path: if |a| < |b|, q = 0, r = |a|
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(bi_base + BI_CMP_MAG));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(bi_base + BI_CLONE_SIGN));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Fast path: if |a| == |b|, q = 1, r = 0
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::Call(bi_base + BI_FROM_I64));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(11));

    // q = alloc(+1, la), r = alloc(+1, lb + 1)
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(9));

    // rlen = 0; bit = bit_len(a)
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(bi_base + BI_BIT_LEN));
    f.instruction(&Instruction::LocalSet(20));

    // while bit > 0 { bit -= 1; ... }
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(20));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64LeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(20));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::LocalSet(20));

    // widx = (bit >> 5) as i32, bidx = (bit & 31) as i32
    f.instruction(&Instruction::LocalGet(20));
    f.instruction(&Instruction::I64Const(5));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(13));
    f.instruction(&Instruction::LocalGet(20));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(31));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(14));

    // abit = (pa[widx] >> bidx) & 1
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(13));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(14));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(15));

    // Shift r left by 1 bit and feed abit into bit 0:
    // carry = abit; for k in 0..rlen { next_carry = pr[k] >> 31; pr[k] = (pr[k] << 1) | carry; carry = next_carry; }
    // if carry != 0 { pr[rlen] = carry; rlen += 1; }
    f.instruction(&Instruction::LocalGet(15));
    f.instruction(&Instruction::LocalSet(16));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(17));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(18));

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(18));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalGet(16));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(18));
    f.instruction(&Instruction::I32Const(31));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalSet(16));

    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(17));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(16));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(16));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::End);

    // Check if r >= |b| -> local 19 (ge)
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(19));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(19));
    f.instruction(&Instruction::Else);
    // rlen == lb: compare limbs from lb-1 down to 0
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(19));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(17));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(17));

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(18)); // r[k]

    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(16)); // b[k]

    f.instruction(&Instruction::LocalGet(18));
    f.instruction(&Instruction::LocalGet(16));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(19));
    f.instruction(&Instruction::Br(2));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(18));
    f.instruction(&Instruction::LocalGet(16));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(19));
    f.instruction(&Instruction::Br(2));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // If ge != 0: r -= b in-place, trim rlen, and set q[widx] |= (1 << bidx)
    f.instruction(&Instruction::LocalGet(19));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(21)); // borrow = 0
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(17)); // k = 0
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    // diff = pr[k] - (k < lb ? pb[k] : 0) - borrow
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::LocalGet(21));
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::LocalSet(22));

    f.instruction(&Instruction::LocalGet(22));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(22));
    f.instruction(&Instruction::I64Const(1i64 << 32));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalSet(22));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::LocalSet(21));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(21));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(22));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(17));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Trim trailing zero limbs from rlen
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Set bit in q: pq[widx] |= (1 << bidx)
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(13));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(13));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(14));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End); // end if ge

    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Store rlen into r and normalize both r and q.
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::Call(bi_base + BI_NORM));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::Call(bi_base + BI_NORM));
    f.instruction(&Instruction::End);
    f
}

// 15. BI_DIV(a: i32, b: i32) -> ptr (traps if b == 0)
fn fn_bi_div(rt_off: u32, bi_base: u32) -> Function {
    // params: 0=a, 1=b; locals: 2=sa, 3=sb, 4=slot, 5=q, 6=r
    let mut f = Function::new([(5, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::Call(rt_off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Call(bi_base + BI_DIV_REM_MAG));
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Call(rt_off + RT_FREE));

    // If q != 0, set sign = sa * sb
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::End);
    f
}

// 16. BI_REM(a: i32, b: i32) -> ptr (traps if b == 0)
fn fn_bi_rem(rt_off: u32, bi_base: u32) -> Function {
    // params: 0=a, 1=b; locals: 2=sa, 3=slot, 4=q, 5=r
    let mut f = Function::new([(4, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::Call(rt_off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_DIV_REM_MAG));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(rt_off + RT_FREE));

    // If r != 0, set sign = sa
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::End);
    f
}

// 17. BI_NEG(a: i32) -> ptr
fn fn_bi_neg(bi_base: u32) -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::Call(bi_base + BI_CLONE_SIGN));
    f.instruction(&Instruction::End);
    f
}

// 18. BI_ABS(a: i32) -> ptr
fn fn_bi_abs(bi_base: u32) -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Call(bi_base + BI_CLONE_SIGN));
    f.instruction(&Instruction::End);
    f
}

// 19. BI_POW(base: i32, exp: i32) -> ptr
fn fn_bi_pow(rt_off: u32, bi_base: u32) -> Function {
    // params: 0=base, 1=exp (u32); locals: 2=res, 3=cur, 4=e, 5=tmp
    let mut f = Function::new([(4, ValType::I32)]);
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::Call(bi_base + BI_FROM_I64));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::Call(bi_base + BI_CLONE_SIGN));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_MUL));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalTee(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_MUL));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

// 20. BI_GCD(a: i32, b: i32) -> ptr
fn fn_bi_gcd(rt_off: u32, bi_base: u32) -> Function {
    // params: 0=a, 1=b; locals: 2=x, 3=y, 4=r
    let mut f = Function::new([(3, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(bi_base + BI_ABS));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(bi_base + BI_ABS));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_REM));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

// 21. BI_MOD_POW(base: i32, exp: i32, modulus: i32) -> ptr
// Traps if exp < 0 or modulus <= 0.
fn fn_bi_mod_pow(rt_off: u32, bi_base: u32) -> Function {
    // params: 0=base, 1=exp, 2=modulus
    // i32 locals: 3=r, 4=res, 5=tmp, 6=p, 7=pe, 8=widx, 9=bidx
    // i64 locals: 10=bit, 11=nbits
    let mut f = Function::new([(7, ValType::I32), (2, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    // r = base % modulus; if r < 0 { r += modulus }
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_REM));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_ADD));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::End);

    // res = 1 % modulus
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::Call(bi_base + BI_FROM_I64));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_REM));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(bi_base + BI_BIT_LEN));
    f.instruction(&Instruction::LocalSet(11));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(10));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64GeS);
    f.instruction(&Instruction::BrIf(1));

    // Check bit `bit` of exp
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I64Const(5));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(31));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(9));

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_MUL));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_REM));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalTee(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(bi_base + BI_MUL));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(bi_base + BI_REM));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::End);
    f
}

// 22. BI_BIT_LEN(n: i32) -> i64
fn fn_bi_bit_len() -> Function {
    // params: 0=n; locals: 1=len, 2=top
    let mut f = Function::new([(2, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalTee(1));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(2));

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::I32Const(32));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Clz);
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::End);
    f
}

// 23. BI_SIGNUM(n: i32) -> i32
fn fn_bi_signum() -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::End);
    f
}

// 24. BI_IS_ZERO(n: i32) -> i32
fn fn_bi_is_zero() -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::End);
    f
}

// 25. BI_EQ(a: i32, b: i32) -> i32
fn fn_bi_eq(bi_base: u32) -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(bi_base + BI_CMP_MAG));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::End);
    f
}

// 26. BI_CMP(a: i32, b: i32) -> i64
fn fn_bi_cmp(bi_base: u32) -> Function {
    // params: 0=a, 1=b; locals: 2=sa, 3=sb
    let mut f = Function::new([(2, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(-1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(bi_base + BI_CMP_MAG));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I64ExtendI32S);
    f.instruction(&Instruction::End);
    f
}

// 27. BI_HASH(n: i32) -> i64 (identical FNV-1a to native gob_bigint_hash)
fn fn_bi_hash() -> Function {
    const FNV_OFFSET: i64 = 0xcbf2_9ce4_8422_2325u64 as i64;
    const FNV_PRIME: i64 = 0x0000_0100_0000_01b3u64 as i64;
    // params: 0=n; i32 locals: 1=sign, 2=len, 3=p, 4=i, 5=limb, 6=b; i64 locals: 7=h
    let mut f = Function::new([(6, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(3));

    // sign_byte: 0 if zero, 1 if +1, 2 if -1
    f.instruction(&Instruction::I64Const(FNV_OFFSET));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::I64Const(2));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::I64Xor);
    f.instruction(&Instruction::I64Const(FNV_PRIME));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(5));

    // Hash 4 little-endian bytes of limb
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(0xFF));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Xor);
    f.instruction(&Instruction::I64Const(FNV_PRIME));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::End);
    f
}

// 28. BI_TO_STRING(n: i32) -> Gobln String ptr
fn fn_bi_to_string(rt_off: u32) -> Function {
    // params: 0=n
    // i32 locals: 1=sign, 2=wlen, 3=work, 4=digits, 5=dlen, 6=dcap, 7=i, 8=str_hdr, 9=str_data
    // i64 locals: 10=rem, 11=cur
    let mut f = Function::new([(9, ValType::I32), (2, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(1));

    // Zero fast path: allocate "0"
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(rt_off + RT_STR_WITH_CAP));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(2));

    // Copy limbs into scratch `work` buffer
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(rt_off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(rt_off + RT_MEMCPY));

    // Allocate reverse-digit buffer: max decimal digits <= wlen * 10 + 2
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(10));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::Call(rt_off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(5));

    // Repeatedly divide `work[0..wlen]` by 10 in-place
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(10)); // rem = 0
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalSet(7)); // i = wlen
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::I64Or);
    f.instruction(&Instruction::LocalSet(11));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64DivU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64RemU);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // digits[dlen++] = '0' + rem
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));

    // Trim trailing zero limbs from wlen
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // If sign < 0, append '-'
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'-' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::End);

    // Allocate output Gobln String of length `dlen` and reverse-copy bytes
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::Call(rt_off + RT_STR_WITH_CAP));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(9));

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(rt_off + RT_FREE));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Call(rt_off + RT_FREE));

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::End);
    f
}

// 29. BI_PARSE_RADIX(s: i32, radix: i32, out_val_ptr: i32) -> i32
// Returns -1 on success (writing owned BigInt ptr to *out_val_ptr), or ParseError tag:
// 0=Empty, 1=InvalidDigit, 3=InvalidRadix.
fn fn_bi_parse_radix(rt_off: u32, bi_base: u32) -> Function {
    // params: 0=s, 1=radix, 2=out_val_ptr
    // i32 locals:
    //   3=slen, 4=data, 5=pos, 6=neg, 7=ch, 8=digit, 9=buf, 10=len, 11=cap, 12=k, 13=new_buf, 14=out
    // i64 locals: 15=carry, 16=cur, 17=rad64
    let mut f = Function::new([(12, ValType::I32), (3, ValType::I64)]);
    // Always initialize *out_val_ptr = 0 so error paths have a safe null pointer.
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    // Check radix in 2..=36
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(36));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(rt_off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(6));

    // Optional single leading '+' or '-'
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalTee(7));
    f.instruction(&Instruction::I32Const(b'-' as i32));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'+' as i32));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Must have at least 1 digit after sign
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Growable u32 limb buffer: initial cap = 4
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::LocalSet(11));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(rt_off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::LocalSet(17));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    // Decode ASCII digit -> local 8 (or 99 if invalid)
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'9' as i32));
    f.instruction(&Instruction::I32LeU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'a' as i32));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'z' as i32));
    f.instruction(&Instruction::I32LeU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'a' as i32 - 10));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'A' as i32));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'Z' as i32));
    f.instruction(&Instruction::I32LeU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'A' as i32 - 10));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(99));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // If digit >= radix: free buf and return 1 (InvalidDigit)
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::Call(rt_off + RT_FREE));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Multiply-add in place: carry = digit; for k in 0..len { cur = buf[k] * radix + carry; buf[k] = cur; carry = cur >> 32; }
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::LocalSet(15));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load32U(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(17));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::LocalGet(15));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalSet(16));

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(16));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(16));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::LocalSet(15));

    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // If carry != 0: grow if len == cap, push carry
    f.instruction(&Instruction::LocalGet(15));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalSet(11));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(rt_off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(13));
    f.instruction(&Instruction::LocalGet(13));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(rt_off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::Call(rt_off + RT_FREE));
    f.instruction(&Instruction::LocalGet(13));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(15));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Construct final BigInt handle: if len == 0 -> zero (free buf), else alloc & copy limbs
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::Call(rt_off + RT_FREE));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // sign = neg ? -1 : 1
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::Call(bi_base + BI_ALLOC));
    f.instruction(&Instruction::LocalSet(14));

    f.instruction(&Instruction::LocalGet(14));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(rt_off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::Call(rt_off + RT_FREE));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(14));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::End);
    f
}
