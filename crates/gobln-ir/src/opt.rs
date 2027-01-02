//! Pre-RC IR optimization pipeline (Phases 1 & 2).
//!
//! Runs strictly **after** IR lowering and **before** Perceus borrow/RC insertion
//! (`borrow.rs` / `rc.rs`) so both Core Wasm and LLVM share identical optimized IR:
//! 1. `compute_fn_effect_flags` (bottom-up SCC + fixed point)
//! 2. Up to `max_rounds` (default 3, early exit on no change):
//!    - `copy_prop` + `const_fold` (including constant `Branch`/`Switch` folding)
//!    - `inline` (bounded, non-recursive, single-evaluation argument binding, multi-exit join)
//!    - `copy_prop` + `const_fold`
//!    - `sroa` (non-escaping `StructNew`/`EnumNew` unboxing into typed scalar locals)
//!    - `copy_prop` + `const_fold` (folds constant-tag matches and scalar aliases)
//!    - `dce` (dead pure values/allocations + unreachable block pruning)
//! 3. Final `compute_fn_effect_flags` recomputation.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::effects::{
  CallGraphSccs, FnEffectFlags, compute_fn_effect_flags, inst_defs, inst_effect_flags, inst_uses, term_successors,
  visit_inst_locals_mut, visit_term_targets_mut, visit_term_uses_mut,
};
use crate::ir::{
  BasicBlock, BlockId, FuncId, IrBinOp, IrFunction, IrInst, IrModule, IrType, IrUnOp, LocalId, StringId, Terminator,
};

/// Tunable configuration for the pre-RC IR optimization pipeline (Phases 1 & 2).
#[derive(Debug, Clone)]
pub struct OptOptions {
  pub inline: bool,
  pub const_fold: bool,
  pub copy_prop: bool,
  pub sroa: bool,
  pub dce: bool,
  pub max_rounds: usize,
  pub inline_max_ops: usize,
  pub inline_max_depth: usize,
  pub inline_max_caller_ops: usize,
  pub sroa_max_fields: usize,
  pub sroa_max_variants: usize,
  pub sroa_max_payload_slots: usize,
}

impl Default for OptOptions {
  fn default() -> Self {
    Self {
      inline: true,
      const_fold: true,
      copy_prop: true,
      sroa: true,
      dce: true,
      max_rounds: 3,
      inline_max_ops: 32,
      inline_max_depth: 3,
      inline_max_caller_ops: 512,
      sroa_max_fields: 8,
      sroa_max_variants: 4,
      sroa_max_payload_slots: 8,
    }
  }
}

impl OptOptions {
  /// Disables all pre-RC optimizations (useful for before/after IR unit tests).
  pub fn none() -> Self {
    Self {
      inline: false,
      const_fold: false,
      copy_prop: false,
      sroa: false,
      dce: false,
      max_rounds: 0,
      inline_max_ops: 0,
      inline_max_depth: 0,
      inline_max_caller_ops: 0,
      sroa_max_fields: 0,
      sroa_max_variants: 0,
      sroa_max_payload_slots: 0,
    }
  }
}

/// Counts total IR instructions across all basic blocks of `func`.
pub fn total_ir_ops(func: &IrFunction) -> usize {
  func.blocks.iter().map(|b| b.insts.len()).sum()
}

/// Runs the pre-RC optimization pipeline (Phases 1 & 2) on `module`.
pub fn optimize_pre_rc(module: &mut IrModule, opts: &OptOptions) {
  let _ = compute_fn_effect_flags(module);
  if opts.max_rounds == 0 || (!opts.inline && !opts.const_fold && !opts.copy_prop && !opts.sroa && !opts.dce) {
    return;
  }

  for _round in 0..opts.max_rounds {
    let mut changed = false;
    if opts.copy_prop || opts.const_fold {
      changed |= run_copy_prop_and_const_fold(module, opts);
    }
    if opts.inline {
      let sccs = compute_fn_effect_flags(module);
      changed |= run_inliner(module, opts, &sccs);
    }
    if opts.copy_prop || opts.const_fold {
      changed |= run_copy_prop_and_const_fold(module, opts);
    }
    if opts.sroa {
      changed |= crate::sroa::run_sroa(module, opts);
    }
    if opts.copy_prop || opts.const_fold {
      changed |= run_copy_prop_and_const_fold(module, opts);
    }
    if opts.dce {
      let _ = compute_fn_effect_flags(module);
      changed |= run_intra_dce(module);
    }
    if !changed {
      break;
    }
  }

  crate::unbox_tuple_ret::unbox_direct_2tuple_returns(module);
  if hoist_soa_simd_out_of_loops(module) {
    let _ = run_copy_prop_and_const_fold(module, opts);
    if opts.dce {
      let _ = compute_fn_effect_flags(module);
      let _ = run_intra_dce(module);
    }
  }
  let _ = compute_fn_effect_flags(module);
}

// ============================================================================
// Scalar Constant Representation & Folding
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq)]
enum ConstVal {
  I32(i32),
  I64(i64),
  U8(u8),
  U16(u16),
  U32(u32),
  U64(u64),
  Usize(u64),
  F32(f32),
  F64(f64),
  Bool(bool),
}

impl ConstVal {
  fn from_inst(inst: &IrInst) -> Option<(LocalId, Self)> {
    match *inst {
      IrInst::ConstI32 { dst, val } => Some((dst, Self::I32(val))),
      IrInst::ConstI64 { dst, val } => Some((dst, Self::I64(val))),
      IrInst::ConstU8 { dst, val } => Some((dst, Self::U8(val))),
      IrInst::ConstU16 { dst, val } => Some((dst, Self::U16(val))),
      IrInst::ConstU32 { dst, val } => Some((dst, Self::U32(val))),
      IrInst::ConstU64 { dst, val } => Some((dst, Self::U64(val))),
      IrInst::ConstUsize { dst, val } => Some((dst, Self::Usize(val))),
      IrInst::ConstF32 { dst, val } => Some((dst, Self::F32(val))),
      IrInst::ConstF64 { dst, val } => Some((dst, Self::F64(val))),
      IrInst::ConstBool { dst, val } => Some((dst, Self::Bool(val))),
      _ => None,
    }
  }

  fn into_inst(self, dst: LocalId) -> IrInst {
    match self {
      Self::I32(val) => IrInst::ConstI32 { dst, val },
      Self::I64(val) => IrInst::ConstI64 { dst, val },
      Self::U8(val) => IrInst::ConstU8 { dst, val },
      Self::U16(val) => IrInst::ConstU16 { dst, val },
      Self::U32(val) => IrInst::ConstU32 { dst, val },
      Self::U64(val) => IrInst::ConstU64 { dst, val },
      Self::Usize(val) => IrInst::ConstUsize { dst, val },
      Self::F32(val) => IrInst::ConstF32 { dst, val },
      Self::F64(val) => IrInst::ConstF64 { dst, val },
      Self::Bool(val) => IrInst::ConstBool { dst, val },
    }
  }

  fn is_zero(self) -> bool {
    match self {
      Self::I32(0) | Self::I64(0) | Self::U8(0) | Self::U16(0) | Self::U32(0) | Self::U64(0) | Self::Usize(0) => true,
      _ => false,
    }
  }

  fn is_one(self) -> bool {
    match self {
      Self::I32(1) | Self::I64(1) | Self::U8(1) | Self::U16(1) | Self::U32(1) | Self::U64(1) | Self::Usize(1) => true,
      _ => false,
    }
  }

  fn as_switch_i64(self) -> Option<i64> {
    match self {
      Self::I32(v) => Some(v as i64),
      Self::I64(v) => Some(v),
      Self::U8(v) => Some(v as i64),
      Self::U16(v) => Some(v as i64),
      Self::U32(v) => Some(v as i64),
      Self::U64(v) => i64::try_from(v).ok(),
      Self::Usize(v) => (v <= i32::MAX as u64).then_some(v as i64),
      Self::Bool(b) => Some(i64::from(b)),
      Self::F32(_) | Self::F64(_) => None,
    }
  }
}

fn fold_binop_consts(op: IrBinOp, operand_ty: IrType, lhs: ConstVal, rhs: ConstVal) -> Option<ConstVal> {
  match (operand_ty, lhs, rhs) {
    (IrType::I32, ConstVal::I32(l), ConstVal::I32(r)) => match op {
      IrBinOp::Add => Some(ConstVal::I32(l.wrapping_add(r))),
      IrBinOp::Sub => Some(ConstVal::I32(l.wrapping_sub(r))),
      IrBinOp::Mul => Some(ConstVal::I32(l.wrapping_mul(r))),
      IrBinOp::Div if r != 0 && !(l == i32::MIN && r == -1) => Some(ConstVal::I32(l / r)),
      IrBinOp::Rem if r != 0 && !(l == i32::MIN && r == -1) => Some(ConstVal::I32(l % r)),
      IrBinOp::BitAnd => Some(ConstVal::I32(l & r)),
      IrBinOp::BitOr => Some(ConstVal::I32(l | r)),
      IrBinOp::BitXor => Some(ConstVal::I32(l ^ r)),
      IrBinOp::Shl if (0..32).contains(&r) => Some(ConstVal::I32(l.wrapping_shl(r as u32))),
      IrBinOp::Shr if (0..32).contains(&r) => Some(ConstVal::I32(l.wrapping_shr(r as u32))),
      IrBinOp::Eq => Some(ConstVal::Bool(l == r)),
      IrBinOp::Ne => Some(ConstVal::Bool(l != r)),
      IrBinOp::Lt => Some(ConstVal::Bool(l < r)),
      IrBinOp::Le => Some(ConstVal::Bool(l <= r)),
      IrBinOp::Gt => Some(ConstVal::Bool(l > r)),
      IrBinOp::Ge => Some(ConstVal::Bool(l >= r)),
      _ => None,
    },
    (IrType::I64, ConstVal::I64(l), ConstVal::I64(r)) => match op {
      IrBinOp::Add => Some(ConstVal::I64(l.wrapping_add(r))),
      IrBinOp::Sub => Some(ConstVal::I64(l.wrapping_sub(r))),
      IrBinOp::Mul => Some(ConstVal::I64(l.wrapping_mul(r))),
      IrBinOp::Div if r != 0 && !(l == i64::MIN && r == -1) => Some(ConstVal::I64(l / r)),
      IrBinOp::Rem if r != 0 && !(l == i64::MIN && r == -1) => Some(ConstVal::I64(l % r)),
      IrBinOp::BitAnd => Some(ConstVal::I64(l & r)),
      IrBinOp::BitOr => Some(ConstVal::I64(l | r)),
      IrBinOp::BitXor => Some(ConstVal::I64(l ^ r)),
      IrBinOp::Shl if (0..64).contains(&r) => Some(ConstVal::I64(l.wrapping_shl(r as u32))),
      IrBinOp::Shr if (0..64).contains(&r) => Some(ConstVal::I64(l.wrapping_shr(r as u32))),
      IrBinOp::Eq => Some(ConstVal::Bool(l == r)),
      IrBinOp::Ne => Some(ConstVal::Bool(l != r)),
      IrBinOp::Lt => Some(ConstVal::Bool(l < r)),
      IrBinOp::Le => Some(ConstVal::Bool(l <= r)),
      IrBinOp::Gt => Some(ConstVal::Bool(l > r)),
      IrBinOp::Ge => Some(ConstVal::Bool(l >= r)),
      _ => None,
    },
    (IrType::U8, ConstVal::U8(l), ConstVal::U8(r)) => fold_unsigned_u64(op, l as u64, r as u64, 8).map(|c| match c {
      ConstVal::U64(v) => ConstVal::U8(v as u8),
      other => other,
    }),
    (IrType::U16, ConstVal::U16(l), ConstVal::U16(r)) => fold_unsigned_u64(op, l as u64, r as u64, 16).map(|c| match c {
      ConstVal::U64(v) => ConstVal::U16(v as u16),
      other => other,
    }),
    (IrType::U32, ConstVal::U32(l), ConstVal::U32(r)) => fold_unsigned_u64(op, l as u64, r as u64, 32).map(|c| match c {
      ConstVal::U64(v) => ConstVal::U32(v as u32),
      other => other,
    }),
    (IrType::U64, ConstVal::U64(l), ConstVal::U64(r)) => fold_unsigned_u64(op, l, r, 64),
    // Portable `usize` folding (safe across both 32-bit `wasm32` and 64-bit LLVM):
    // only fold values fitting in `0..=i32::MAX` with non-overflowing results.
    (IrType::Usize, ConstVal::Usize(l), ConstVal::Usize(r)) if l <= i32::MAX as u64 && r <= i32::MAX as u64 => {
      let max31 = i32::MAX as u64;
      match op {
        IrBinOp::Add => l.checked_add(r).filter(|&v| v <= max31).map(ConstVal::Usize),
        IrBinOp::Sub => l.checked_sub(r).map(ConstVal::Usize),
        IrBinOp::Mul => l.checked_mul(r).filter(|&v| v <= max31).map(ConstVal::Usize),
        IrBinOp::Div | IrBinOp::Udiv if r != 0 => Some(ConstVal::Usize(l / r)),
        IrBinOp::Rem | IrBinOp::Urem if r != 0 => Some(ConstVal::Usize(l % r)),
        IrBinOp::BitAnd => Some(ConstVal::Usize(l & r)),
        IrBinOp::BitOr => Some(ConstVal::Usize(l | r)),
        IrBinOp::BitXor => Some(ConstVal::Usize(l ^ r)),
        IrBinOp::Shl if r < 31 => l.checked_shl(r as u32).filter(|&v| v <= max31).map(ConstVal::Usize),
        IrBinOp::Lshr | IrBinOp::Shr if r < 32 => Some(ConstVal::Usize(l >> r)),
        IrBinOp::Eq => Some(ConstVal::Bool(l == r)),
        IrBinOp::Ne => Some(ConstVal::Bool(l != r)),
        IrBinOp::Lt | IrBinOp::Ult => Some(ConstVal::Bool(l < r)),
        IrBinOp::Le | IrBinOp::Ule => Some(ConstVal::Bool(l <= r)),
        IrBinOp::Gt | IrBinOp::Ugt => Some(ConstVal::Bool(l > r)),
        IrBinOp::Ge | IrBinOp::Uge => Some(ConstVal::Bool(l >= r)),
        _ => None,
      }
    }
    (IrType::Bool, ConstVal::Bool(l), ConstVal::Bool(r)) => match op {
      IrBinOp::BitAnd => Some(ConstVal::Bool(l & r)),
      IrBinOp::BitOr => Some(ConstVal::Bool(l | r)),
      IrBinOp::BitXor => Some(ConstVal::Bool(l ^ r)),
      IrBinOp::Eq => Some(ConstVal::Bool(l == r)),
      IrBinOp::Ne => Some(ConstVal::Bool(l != r)),
      _ => None,
    },
    // Strict IEEE 754 float folding: only fold finite non-zero operands whose result
    // is finite (never fold NaN, Inf, or signed-zero edge cases, and never fold float
    // total-order comparisons on NaN / -0.0).
    (IrType::F32, ConstVal::F32(l), ConstVal::F32(r)) if l.is_finite() && r.is_finite() && l != 0.0 && r != 0.0 => {
      let res = match op {
        IrBinOp::Add => Some(l + r),
        IrBinOp::Sub => Some(l - r),
        IrBinOp::Mul => Some(l * r),
        IrBinOp::Div => Some(l / r),
        _ => None,
      };
      res.filter(|v| v.is_finite() && *v != 0.0).map(ConstVal::F32)
    }
    (IrType::F64, ConstVal::F64(l), ConstVal::F64(r)) if l.is_finite() && r.is_finite() && l != 0.0 && r != 0.0 => {
      let res = match op {
        IrBinOp::Add => Some(l + r),
        IrBinOp::Sub => Some(l - r),
        IrBinOp::Mul => Some(l * r),
        IrBinOp::Div => Some(l / r),
        _ => None,
      };
      res.filter(|v| v.is_finite() && *v != 0.0).map(ConstVal::F64)
    }
    _ => None,
  }
}

fn fold_unsigned_u64(op: IrBinOp, l: u64, r: u64, bits: u32) -> Option<ConstVal> {
  let max = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
  match op {
    // Unsigned Add/Sub/Mul trap on overflow/underflow in both Wasm and LLVM: only fold when in-range.
    IrBinOp::Add => l.checked_add(r).filter(|&v| v <= max).map(ConstVal::U64),
    IrBinOp::Sub => l.checked_sub(r).map(ConstVal::U64),
    IrBinOp::Mul => l.checked_mul(r).filter(|&v| v <= max).map(ConstVal::U64),
    IrBinOp::Div | IrBinOp::Udiv if r != 0 => Some(ConstVal::U64(l / r)),
    IrBinOp::Rem | IrBinOp::Urem if r != 0 => Some(ConstVal::U64(l % r)),
    IrBinOp::BitAnd => Some(ConstVal::U64(l & r)),
    IrBinOp::BitOr => Some(ConstVal::U64(l | r)),
    IrBinOp::BitXor => Some(ConstVal::U64(l ^ r)),
    IrBinOp::Shl if r < bits as u64 => Some(ConstVal::U64((l << r) & max)),
    IrBinOp::Lshr | IrBinOp::Shr if r < bits as u64 => Some(ConstVal::U64(l >> r)),
    IrBinOp::Eq => Some(ConstVal::Bool(l == r)),
    IrBinOp::Ne => Some(ConstVal::Bool(l != r)),
    IrBinOp::Lt | IrBinOp::Ult => Some(ConstVal::Bool(l < r)),
    IrBinOp::Le | IrBinOp::Ule => Some(ConstVal::Bool(l <= r)),
    IrBinOp::Gt | IrBinOp::Ugt => Some(ConstVal::Bool(l > r)),
    IrBinOp::Ge | IrBinOp::Uge => Some(ConstVal::Bool(l >= r)),
    _ => None,
  }
}

fn fold_unop_const(op: IrUnOp, operand_ty: IrType, val: ConstVal) -> Option<ConstVal> {
  match (op, operand_ty, val) {
    (IrUnOp::Not, IrType::Bool, ConstVal::Bool(b)) => Some(ConstVal::Bool(!b)),
    (IrUnOp::Neg, IrType::I32, ConstVal::I32(v)) if v != i32::MIN => Some(ConstVal::I32(-v)),
    (IrUnOp::Neg, IrType::I64, ConstVal::I64(v)) if v != i64::MIN => Some(ConstVal::I64(-v)),
    (IrUnOp::BitNot, IrType::I32, ConstVal::I32(v)) => Some(ConstVal::I32(!v)),
    (IrUnOp::BitNot, IrType::I64, ConstVal::I64(v)) => Some(ConstVal::I64(!v)),
    (IrUnOp::BitNot, IrType::U8, ConstVal::U8(v)) => Some(ConstVal::U8(!v)),
    (IrUnOp::BitNot, IrType::U16, ConstVal::U16(v)) => Some(ConstVal::U16(!v)),
    (IrUnOp::BitNot, IrType::U32, ConstVal::U32(v)) => Some(ConstVal::U32(!v)),
    (IrUnOp::BitNot, IrType::U64, ConstVal::U64(v)) => Some(ConstVal::U64(!v)),
    (IrUnOp::Neg, IrType::F32, ConstVal::F32(v)) if v.is_finite() => Some(ConstVal::F32(-v)),
    (IrUnOp::Neg, IrType::F64, ConstVal::F64(v)) if v.is_finite() => Some(ConstVal::F64(-v)),
    _ => None,
  }
}

fn fold_widen_const(from_ty: IrType, to_ty: IrType, val: ConstVal) -> Option<ConstVal> {
  match (from_ty, to_ty, val) {
    // Unsigned -> wider unsigned (zext)
    (IrType::U8, IrType::U16, ConstVal::U8(v)) => Some(ConstVal::U16(u16::from(v))),
    (IrType::U8, IrType::U32, ConstVal::U8(v)) => Some(ConstVal::U32(u32::from(v))),
    (IrType::U8, IrType::U64, ConstVal::U8(v)) => Some(ConstVal::U64(u64::from(v))),
    (IrType::U8, IrType::Usize, ConstVal::U8(v)) => Some(ConstVal::Usize(u64::from(v))),
    (IrType::U16, IrType::U32, ConstVal::U16(v)) => Some(ConstVal::U32(u32::from(v))),
    (IrType::U16, IrType::U64, ConstVal::U16(v)) => Some(ConstVal::U64(u64::from(v))),
    (IrType::U16, IrType::Usize, ConstVal::U16(v)) => Some(ConstVal::Usize(u64::from(v))),
    (IrType::U32, IrType::U64, ConstVal::U32(v)) => Some(ConstVal::U64(u64::from(v))),
    (IrType::U32, IrType::Usize, ConstVal::U32(v)) => Some(ConstVal::Usize(u64::from(v))),
    (IrType::Usize, IrType::U64, ConstVal::Usize(v)) => Some(ConstVal::U64(v)),
    // Signed -> wider signed (sext)
    (IrType::I32, IrType::I64, ConstVal::I32(v)) => Some(ConstVal::I64(i64::from(v))),
    // Unsigned -> strictly wider signed (zext)
    (IrType::U8, IrType::I32, ConstVal::U8(v)) => Some(ConstVal::I32(i32::from(v))),
    (IrType::U8, IrType::I64, ConstVal::U8(v)) => Some(ConstVal::I64(i64::from(v))),
    (IrType::U16, IrType::I32, ConstVal::U16(v)) => Some(ConstVal::I32(i32::from(v))),
    (IrType::U16, IrType::I64, ConstVal::U16(v)) => Some(ConstVal::I64(i64::from(v))),
    (IrType::U32, IrType::I64, ConstVal::U32(v)) => Some(ConstVal::I64(i64::from(v))),
    // Exact integer -> IEEE 754 float
    (IrType::U8, IrType::F32, ConstVal::U8(v)) => Some(ConstVal::F32(f32::from(v))),
    (IrType::U16, IrType::F32, ConstVal::U16(v)) => Some(ConstVal::F32(f32::from(v))),
    (IrType::U8, IrType::F64, ConstVal::U8(v)) => Some(ConstVal::F64(f64::from(v))),
    (IrType::U16, IrType::F64, ConstVal::U16(v)) => Some(ConstVal::F64(f64::from(v))),
    (IrType::U32, IrType::F64, ConstVal::U32(v)) => Some(ConstVal::F64(f64::from(v))),
    (IrType::I32, IrType::F64, ConstVal::I32(v)) => Some(ConstVal::F64(f64::from(v))),
    // Float -> wider float (fpext)
    (IrType::F32, IrType::F64, ConstVal::F32(v)) => Some(ConstVal::F64(f64::from(v))),
    _ => None,
  }
}

/// Safe algebraic identity for integer/bool `BinOp` with non-trapping semantics.
/// Never applies algebraic identities to floats!
fn simplify_algebraic_binop(
  dst: LocalId,
  op: IrBinOp,
  operand_ty: IrType,
  lhs: LocalId,
  rhs: LocalId,
  lc: Option<ConstVal>,
  rc: Option<ConstVal>,
) -> Option<IrInst> {
  let is_int = matches!(
    operand_ty,
    IrType::I32 | IrType::I64 | IrType::U8 | IrType::U16 | IrType::U32 | IrType::U64 | IrType::Usize
  );
  if is_int {
    let zero_const = || match operand_ty {
      IrType::I32 => ConstVal::I32(0),
      IrType::I64 => ConstVal::I64(0),
      IrType::U8 => ConstVal::U8(0),
      IrType::U16 => ConstVal::U16(0),
      IrType::U32 => ConstVal::U32(0),
      IrType::U64 => ConstVal::U64(0),
      IrType::Usize => ConstVal::Usize(0),
      _ => unreachable!(),
    };
    match op {
      IrBinOp::Add => {
        if rc.is_some_and(ConstVal::is_zero) {
          return Some(IrInst::Copy { dst, src: lhs });
        }
        if lc.is_some_and(ConstVal::is_zero) {
          return Some(IrInst::Copy { dst, src: rhs });
        }
      }
      IrBinOp::Sub => {
        if rc.is_some_and(ConstVal::is_zero) {
          return Some(IrInst::Copy { dst, src: lhs });
        }
      }
      IrBinOp::Mul => {
        if rc.is_some_and(ConstVal::is_one) {
          return Some(IrInst::Copy { dst, src: lhs });
        }
        if lc.is_some_and(ConstVal::is_one) {
          return Some(IrInst::Copy { dst, src: rhs });
        }
        if rc.is_some_and(ConstVal::is_zero) || lc.is_some_and(ConstVal::is_zero) {
          return Some(zero_const().into_inst(dst));
        }
      }
      IrBinOp::BitAnd => {
        if rc.is_some_and(ConstVal::is_zero) || lc.is_some_and(ConstVal::is_zero) {
          return Some(zero_const().into_inst(dst));
        }
      }
      IrBinOp::BitOr | IrBinOp::BitXor => {
        if rc.is_some_and(ConstVal::is_zero) {
          return Some(IrInst::Copy { dst, src: lhs });
        }
        if lc.is_some_and(ConstVal::is_zero) {
          return Some(IrInst::Copy { dst, src: rhs });
        }
      }
      _ => {}
    }
  } else if operand_ty == IrType::Bool {
    match op {
      IrBinOp::BitAnd => {
        if matches!(rc, Some(ConstVal::Bool(true))) {
          return Some(IrInst::Copy { dst, src: lhs });
        }
        if matches!(lc, Some(ConstVal::Bool(true))) {
          return Some(IrInst::Copy { dst, src: rhs });
        }
        if matches!(rc, Some(ConstVal::Bool(false))) || matches!(lc, Some(ConstVal::Bool(false))) {
          return Some(ConstVal::Bool(false).into_inst(dst));
        }
      }
      IrBinOp::BitOr => {
        if matches!(rc, Some(ConstVal::Bool(false))) {
          return Some(IrInst::Copy { dst, src: lhs });
        }
        if matches!(lc, Some(ConstVal::Bool(false))) {
          return Some(IrInst::Copy { dst, src: rhs });
        }
        if matches!(rc, Some(ConstVal::Bool(true))) || matches!(lc, Some(ConstVal::Bool(true))) {
          return Some(ConstVal::Bool(true).into_inst(dst));
        }
      }
      _ => {}
    }
  }
  None
}

// ============================================================================
// Copy Propagation & Constant Folding Pass
// ============================================================================

fn run_copy_prop_and_const_fold(module: &mut IrModule, opts: &OptOptions) -> bool {
  let mut any_changed = false;
  for func in &mut module.functions {
    any_changed |= copy_prop_and_fold_fn(func, opts);
  }
  any_changed
}

fn copy_prop_and_fold_fn(func: &mut IrFunction, opts: &OptOptions) -> bool {
  let mut changed = false;
  let num_blocks = func.blocks.len();
  if num_blocks == 0 {
    return false;
  }

  // Count definitions per local so multi-def locals (loop counters/accumulators) are
  // never propagated across block boundaries.
  let mut def_count: HashMap<LocalId, usize> = HashMap::new();
  for (pid, _, _) in &func.params {
    *def_count.entry(*pid).or_insert(0) += 1;
  }
  for bb in &func.blocks {
    for inst in &bb.insts {
      for d in inst_defs(inst) {
        *def_count.entry(d).or_insert(0) += 1;
      }
    }
  }

  // Build predecessor lists so we only propagate forward across safe single-predecessor
  // non-backedge edges (conservatively clearing at merge points and loop headers).
  let mut preds: Vec<Vec<usize>> = vec![Vec::new(); num_blocks];
  for (bi, bb) in func.blocks.iter().enumerate() {
    for succ in term_successors(&bb.term) {
      let si = succ.0 as usize;
      if si < num_blocks && !preds[si].contains(&bi) {
        preds[si].push(bi);
      }
    }
  }

  let mut out_aliases: Vec<HashMap<LocalId, LocalId>> = vec![HashMap::new(); num_blocks];
  let mut out_consts: Vec<HashMap<LocalId, ConstVal>> = vec![HashMap::new(); num_blocks];
  let mut out_not_of: Vec<HashMap<LocalId, LocalId>> = vec![HashMap::new(); num_blocks];

  let invalidate = |d: LocalId,
                    aliases: &mut HashMap<LocalId, LocalId>,
                    consts: &mut HashMap<LocalId, ConstVal>,
                    not_of: &mut HashMap<LocalId, LocalId>| {
    aliases.remove(&d);
    consts.remove(&d);
    not_of.remove(&d);
    aliases.retain(|_, &mut v| v != d);
    not_of.retain(|_, &mut v| v != d);
  };

  for bi in 0..num_blocks {
    let (mut aliases, mut consts, mut not_of) = if bi > 0 && preds[bi].len() == 1 && preds[bi][0] < bi {
      let p = preds[bi][0];
      // Carry forward only single-def mappings whose values are also single-def.
      let a: HashMap<LocalId, LocalId> = out_aliases[p]
        .iter()
        .filter(|(k, v)| def_count.get(k).copied().unwrap_or(0) == 1 && def_count.get(v).copied().unwrap_or(0) == 1)
        .map(|(&k, &v)| (k, v))
        .collect();
      let c: HashMap<LocalId, ConstVal> = out_consts[p]
        .iter()
        .filter(|(k, _)| def_count.get(k).copied().unwrap_or(0) == 1)
        .map(|(&k, &v)| (k, v))
        .collect();
      let n: HashMap<LocalId, LocalId> = out_not_of[p]
        .iter()
        .filter(|(k, v)| def_count.get(k).copied().unwrap_or(0) == 1 && def_count.get(v).copied().unwrap_or(0) == 1)
        .map(|(&k, &v)| (k, v))
        .collect();
      (a, c, n)
    } else {
      (HashMap::new(), HashMap::new(), HashMap::new())
    };

    let bb = &mut func.blocks[bi];
    for inst in &mut bb.insts {
      // 1. Apply copy propagation to all read operands of `inst`.
      // Soundness guard for Perceus `rc.rs`: never fold a heap-RC alias `old_acc = acc` into an
      // instruction that overwrites `acc` itself (e.g. `BigIntBinary { dst: acc, lhs: old_acc }`),
      // because `rc.rs` relies on `old_acc` remaining distinct to `RcDec` the overwritten value.
      if opts.copy_prop {
        let defs_here = inst_defs(inst);
        visit_inst_locals_mut(inst, |id, is_def| {
          if !is_def
            && let Some(&canon) = aliases.get(id)
            && canon != *id
            && func.locals.get(canon.0 as usize) == func.locals.get(id.0 as usize)
            && !(defs_here.contains(&canon) && func.locals.get(canon.0 as usize).copied().is_some_and(IrType::is_heap_rc))
          {
            *id = canon;
            changed = true;
          }
        });
      }

      // 2. Try constant folding & safe algebraic simplification.
      let mut replacement: Option<IrInst> = None;
      if opts.const_fold {
        match *inst {
          IrInst::Copy { dst, src } => {
            if let Some(&cv) = consts.get(&src)
              && func.locals.get(dst.0 as usize) == func.locals.get(src.0 as usize)
            {
              // Replace copy of scalar constant with the constant itself (keeps copy_prop + DCE crisp).
              replacement = Some(cv.into_inst(dst));
            }
          }
          IrInst::BinOp {
            dst,
            op,
            operand_ty,
            lhs,
            rhs,
          } => {
            let lc = consts.get(&lhs).copied();
            let rc = consts.get(&rhs).copied();
            if let (Some(l), Some(r)) = (lc, rc)
              && let Some(folded) = fold_binop_consts(op, operand_ty, l, r)
            {
              replacement = Some(folded.into_inst(dst));
            } else {
              replacement = simplify_algebraic_binop(dst, op, operand_ty, lhs, rhs, lc, rc);
            }
          }
          IrInst::UnOp {
            dst,
            op,
            operand_ty,
            operand,
          } => {
            if let Some(&cv) = consts.get(&operand)
              && let Some(folded) = fold_unop_const(op, operand_ty, cv)
            {
              replacement = Some(folded.into_inst(dst));
            } else if op == IrUnOp::Not
              && operand_ty == IrType::Bool
              && let Some(&inner) = not_of.get(&operand)
            {
              replacement = Some(IrInst::Copy { dst, src: inner });
            }
          }
          IrInst::Widen {
            dst,
            src,
            from_ty,
            to_ty,
          } => {
            if let Some(&cv) = consts.get(&src)
              && let Some(folded) = fold_widen_const(from_ty, to_ty, cv)
            {
              replacement = Some(folded.into_inst(dst));
            }
          }
          _ => {}
        }
      }

      if let Some(new_inst) = replacement {
        *inst = new_inst;
        changed = true;
      }

      // 3. Invalidate redefined locals and record new facts.
      let defs = inst_defs(inst);
      for d in &defs {
        invalidate(*d, &mut aliases, &mut consts, &mut not_of);
      }
      if let Some((dst, cv)) = ConstVal::from_inst(inst) {
        consts.insert(dst, cv);
      } else if let IrInst::Copy { dst, src } = *inst {
        if dst != src && func.locals.get(dst.0 as usize) == func.locals.get(src.0 as usize) {
          let canon = aliases.get(&src).copied().unwrap_or(src);
          aliases.insert(dst, canon);
        }
      } else if let IrInst::UnOp {
        dst,
        op: IrUnOp::Not,
        operand_ty: IrType::Bool,
        operand,
      } = *inst
      {
        not_of.insert(dst, operand);
      }
    }

    // 4. Propagate aliases into terminator uses and fold constant Branch / Switch.
    if opts.copy_prop {
      visit_term_uses_mut(&mut bb.term, |id| {
        if let Some(&canon) = aliases.get(id)
          && canon != *id
          && func.locals.get(canon.0 as usize) == func.locals.get(id.0 as usize)
        {
          *id = canon;
          changed = true;
        }
      });
    }
    if opts.const_fold {
      let new_term = match &bb.term {
        Terminator::Branch { cond, then_bb, else_bb } => match consts.get(cond) {
          Some(ConstVal::Bool(true)) => Some(Terminator::Jump { target: *then_bb }),
          Some(ConstVal::Bool(false)) => Some(Terminator::Jump { target: *else_bb }),
          _ => None,
        },
        Terminator::Switch {
          scrutinee,
          cases,
          default,
          ..
        } => consts.get(scrutinee).copied().and_then(ConstVal::as_switch_i64).map(|sv| {
          let target = cases.iter().find(|(cv, _)| *cv == sv).map(|(_, b)| *b).unwrap_or(*default);
          Terminator::Jump { target }
        }),
        _ => None,
      };
      if let Some(nt) = new_term {
        bb.term = nt;
        changed = true;
      }
    }

    out_aliases[bi] = aliases;
    out_consts[bi] = consts;
    out_not_of[bi] = not_of;
  }

  changed
}

// ============================================================================
// Bounded Pre-RC Inliner
// ============================================================================

fn callee_has_forbidden_inline_op(callee: &IrFunction) -> bool {
  for bb in &callee.blocks {
    for inst in &bb.insts {
      if matches!(
        inst,
        IrInst::EffectCall { .. }
          | IrInst::DictCall { .. }
          | IrInst::EffectDictNew { .. }
          | IrInst::HostCall { .. }
          | IrInst::ExternCall { .. }
          | IrInst::AsyncOffloadCall { .. }
          | IrInst::AsyncAllCall { .. }
          | IrInst::AsyncRaceCall { .. }
          | IrInst::AsyncTimeoutCall { .. }
          | IrInst::RcInc { .. }
          | IrInst::RcDec { .. }
      ) {
        return true;
      }
    }
  }
  false
}

fn run_inliner(module: &mut IrModule, opts: &OptOptions, sccs: &CallGraphSccs) -> bool {
  let mut id_to_idx: HashMap<FuncId, usize> = HashMap::new();
  for (i, f) in module.functions.iter().enumerate() {
    id_to_idx.insert(f.id, i);
  }

  // Snapshot eligible callee bodies so each caller can inline cleanly with zero borrow conflicts.
  let eligible: HashMap<FuncId, IrFunction> = module
    .functions
    .iter()
    .filter(|f| {
      !f.blocks.is_empty()
        && !sccs.is_recursive(f.id)
        && total_ir_ops(f) <= opts.inline_max_ops
        && !callee_has_forbidden_inline_op(f)
    })
    .map(|f| (f.id, f.clone()))
    .collect();

  if eligible.is_empty() {
    return false;
  }

  let mut any_changed = false;
  let num_fns = module.functions.len();
  // Track inline expansion depth per function across rounds (bounded by `inline_max_depth`).
  for fidx in 0..num_fns {
    let caller_id = module.functions[fidx].id;
    let mut depth = 0usize;
    let mut func_changed = false;

    while depth < opts.inline_max_depth {
      let mut caller_ops = total_ir_ops(&module.functions[fidx]);
      let mut inlined_this_pass = false;
      let num_blocks = module.functions[fidx].blocks.len();

      for bi in 0..num_blocks {
        let Some(call_pos) = module.functions[fidx].blocks[bi].insts.iter().position(|inst| {
          if let IrInst::Call { func: callee_id, .. } = inst
            && *callee_id != caller_id
            && !sccs.in_same_scc(caller_id, *callee_id)
            && let Some(callee) = eligible.get(callee_id)
          {
            let callee_ops = total_ir_ops(callee);
            caller_ops + callee_ops <= opts.inline_max_caller_ops
          } else {
            false
          }
        }) else {
          continue;
        };

        let call_inst = module.functions[fidx].blocks[bi].insts[call_pos].clone();
        let call_loc = module.functions[fidx].blocks[bi].inst_loc(call_pos);
        let IrInst::Call {
          dst,
          func: callee_id,
          args,
        } = call_inst
        else {
          unreachable!();
        };
        let callee = eligible[&callee_id].clone();
        let callee_ops = total_ir_ops(&callee);

        // Guard against type/arity mismatch if any malformed synthetic call exists.
        let non_unit_params: Vec<(LocalId, IrType)> = callee
          .params
          .iter()
          .filter(|(_, ty, _)| *ty != IrType::Unit)
          .map(|(id, ty, _)| (*id, *ty))
          .collect();
        if non_unit_params.len() != args.len() {
          continue;
        }
        if let Some(d) = dst
          && module.functions[fidx].locals.get(d.0 as usize).copied() != Some(callee.ret_type)
        {
          continue;
        }

        // Split caller block `bi` into `prefix` -> remapped callee blocks -> `cont_bb` (`suffix`).
        let caller = &mut module.functions[fidx];
        let orig_term = caller.blocks[bi].term.clone();
        let suffix_insts = caller.blocks[bi].insts.split_off(call_pos + 1);
        let suffix_locs = if caller.blocks[bi].inst_locs.len() > call_pos + 1 {
          caller.blocks[bi].inst_locs.split_off(call_pos + 1)
        } else {
          Vec::new()
        };
        // Pop the `Call` instruction itself.
        caller.blocks[bi].insts.pop();
        if !caller.blocks[bi].inst_locs.is_empty() {
          caller.blocks[bi].inst_locs.pop();
        }

        // Allocate fresh LocalIds for every local in the callee.
        let local_base = caller.locals.len() as u32;
        caller.locals.extend(callee.locals.iter().copied());
        let map_local = |l: LocalId| LocalId(local_base + l.0);

        // Single-evaluation argument binding: bind each caller arg into the remapped param once,
        // left-to-right, before jumping into the callee entry block.
        for ((param_id, _), arg_local) in non_unit_params.iter().zip(args.iter()) {
          caller.blocks[bi].insts.push(IrInst::Copy {
            dst: map_local(*param_id),
            src: *arg_local,
          });
          caller.blocks[bi].inst_locs.push(call_loc);
        }

        // Allocate fresh BlockIds for every callee block and a fresh join block `cont_bb`.
        let block_base = caller.blocks.len() as u32;
        let map_block = |b: BlockId| BlockId(block_base + b.0);
        let cont_bb = BlockId(block_base + callee.blocks.len() as u32);
        caller.blocks[bi].term = Terminator::Jump {
          target: map_block(BlockId(0)),
        };

        for cbb in &callee.blocks {
          let new_id = map_block(cbb.id);
          let mut new_insts = Vec::with_capacity(cbb.insts.len() + 1);
          let mut new_locs = Vec::with_capacity(cbb.insts.len() + 1);
          for (idx, inst) in cbb.insts.iter().enumerate() {
            let mut remapped = inst.clone();
            visit_inst_locals_mut(&mut remapped, |l, _| *l = map_local(*l));
            new_insts.push(remapped);
            new_locs.push(cbb.inst_loc(idx).or(call_loc));
          }
          let new_term = match &cbb.term {
            Terminator::Return { value } => {
              if let (Some(d), Some(v)) = (dst, value) {
                new_insts.push(IrInst::Copy {
                  dst: d,
                  src: map_local(*v),
                });
                new_locs.push(call_loc);
              }
              Terminator::Jump { target: cont_bb }
            }
            other => {
              let mut t = other.clone();
              visit_term_uses_mut(&mut t, |l| *l = map_local(*l));
              visit_term_targets_mut(&mut t, |b| *b = map_block(*b));
              t
            }
          };
          caller.blocks.push(BasicBlock {
            id: new_id,
            insts: new_insts,
            inst_locs: new_locs,
            term: new_term,
          });
        }

        caller.blocks.push(BasicBlock {
          id: cont_bb,
          insts: suffix_insts,
          inst_locs: suffix_locs,
          term: orig_term,
        });

        caller_ops += callee_ops;
        inlined_this_pass = true;
        func_changed = true;
        break; // Re-scan blocks safely after splitting
      }

      if !inlined_this_pass {
        break;
      }
      depth += 1;
    }

    any_changed |= func_changed;
  }

  any_changed
}

// ============================================================================
// Intra-Procedural Pre-RC Dead Code Elimination (DCE)
// ============================================================================

fn run_intra_dce(module: &mut IrModule) -> bool {
  let fn_flags: HashMap<FuncId, FnEffectFlags> = module.functions.iter().map(|f| (f.id, f.effects)).collect();
  let mut any_changed = false;
  for func in &mut module.functions {
    any_changed |= prune_unreachable_blocks(func);
    any_changed |= eliminate_dead_pure_insts(func, &fn_flags);
  }
  any_changed
}

fn prune_unreachable_blocks(func: &mut IrFunction) -> bool {
  let n = func.blocks.len();
  if n == 0 {
    return false;
  }
  let mut reachable = vec![false; n];
  let mut queue = VecDeque::new();
  reachable[0] = true;
  queue.push_back(0usize);

  while let Some(bi) = queue.pop_front() {
    for succ in term_successors(&func.blocks[bi].term) {
      let si = succ.0 as usize;
      if si < n && !reachable[si] {
        reachable[si] = true;
        queue.push_back(si);
      }
    }
  }

  let all_reachable = reachable.iter().all(|&r| r);
  if !all_reachable {
    let mut old_to_new: Vec<Option<BlockId>> = vec![None; n];
    let mut next_id = 0u32;
    for (i, &is_reach) in reachable.iter().enumerate() {
      if is_reach {
        old_to_new[i] = Some(BlockId(next_id));
        next_id += 1;
      }
    }

    let old_blocks = std::mem::take(&mut func.blocks);
    let mut new_blocks = Vec::with_capacity(next_id as usize);
    for (i, mut bb) in old_blocks.into_iter().enumerate() {
      let Some(nid) = old_to_new[i] else {
        continue;
      };
      bb.id = nid;
      visit_term_targets_mut(&mut bb.term, |b| {
        if let Some(nb) = old_to_new.get(b.0 as usize).copied().flatten() {
          *b = nb;
        }
      });
      new_blocks.push(bb);
    }
    func.blocks = new_blocks;
  }

  // Merge trivial single-predecessor linear jump chains (`bb -> succ` where `preds[succ] == [bb]`).
  let mut merged_any = false;
  loop {
    let nb = func.blocks.len();
    let mut preds_cnt = vec![0usize; nb];
    for bb in &func.blocks {
      for s in term_successors(&bb.term) {
        if let Some(c) = preds_cnt.get_mut(s.0 as usize) {
          *c += 1;
        }
      }
    }
    let mut merge_pair: Option<(usize, usize)> = None;
    for (bi, bb) in func.blocks.iter().enumerate() {
      if let Terminator::Jump { target } = bb.term {
        let ti = target.0 as usize;
        if ti != bi && ti != 0 && ti < nb && preds_cnt[ti] == 1 {
          merge_pair = Some((bi, ti));
          break;
        }
      }
    }
    let Some((bi, ti)) = merge_pair else {
      break;
    };
    let succ_insts = std::mem::take(&mut func.blocks[ti].insts);
    let succ_locs = std::mem::take(&mut func.blocks[ti].inst_locs);
    let succ_term = func.blocks[ti].term.clone();
    func.blocks[bi].insts.extend(succ_insts);
    func.blocks[bi].inst_locs.extend(succ_locs);
    func.blocks[bi].term = succ_term;
    func.blocks[ti].term = Terminator::Unreachable;
    // Remove now-unreachable `ti` and compact IDs.
    let mut map = vec![None; nb];
    let mut nid = 0u32;
    for i in 0..nb {
      if i != ti {
        map[i] = Some(BlockId(nid));
        nid += 1;
      }
    }
    let old = std::mem::take(&mut func.blocks);
    for (i, mut bb) in old.into_iter().enumerate() {
      let Some(id) = map[i] else { continue };
      bb.id = id;
      visit_term_targets_mut(&mut bb.term, |b| {
        if let Some(m) = map.get(b.0 as usize).copied().flatten() {
          *b = m;
        }
      });
      func.blocks.push(bb);
    }
    merged_any = true;
  }

  !reachable.iter().all(|&r| r) || merged_any
}

fn eliminate_dead_pure_insts(func: &mut IrFunction, fn_flags: &HashMap<FuncId, FnEffectFlags>) -> bool {
  let mut any_changed = false;
  loop {
    let mut used: HashSet<LocalId> = HashSet::new();
    for bb in &func.blocks {
      let mut term = bb.term.clone();
      visit_term_uses_mut(&mut term, |l| {
        used.insert(*l);
      });
      for inst in &bb.insts {
        for u in inst_uses(inst) {
          used.insert(u);
        }
      }
    }

    let mut removed = false;
    for bb in &mut func.blocks {
      let mut new_insts = Vec::with_capacity(bb.insts.len());
      let mut new_locs = Vec::with_capacity(bb.inst_locs.len());
      for (idx, inst) in bb.insts.drain(..).enumerate() {
        let loc = bb.inst_locs.get(idx).copied().flatten();
        let flags = inst_effect_flags(&inst, fn_flags);
        let defs = inst_defs(&inst);
        let is_dead = flags.is_pure_total() && defs.iter().all(|d| !used.contains(d));
        if is_dead {
          removed = true;
          any_changed = true;
        } else {
          new_insts.push(inst);
          new_locs.push(loc);
        }
      }
      bb.insts = new_insts;
      bb.inst_locs = new_locs;
    }

    if !removed {
      break;
    }
  }
  any_changed
}

fn may_mutate_vec_or_alias(inst: &IrInst) -> bool {
  matches!(
    inst,
    IrInst::VecSet { .. }
      | IrInst::VecSetFields { .. }
      | IrInst::VecPush { .. }
      | IrInst::VecPop { .. }
      | IrInst::VecReverse { .. }
      | IrInst::VecEnsureUnique { .. }
      | IrInst::VecSwap { .. }
      | IrInst::VecAppend { .. }
      | IrInst::VecTruncate { .. }
      | IrInst::VecDropElems { .. }
      | IrInst::SliceViewSet { .. }
      | IrInst::Call { .. }
      | IrInst::CallMulti { .. }
      | IrInst::CallIndirect { .. }
      | IrInst::DictCall { .. }
      | IrInst::EffectCall { .. }
      | IrInst::ExternCall { .. }
      | IrInst::HostCall { .. }
      | IrInst::AsyncOffloadCall { .. }
      | IrInst::AsyncTimeoutCall { .. }
      | IrInst::AsyncRaceCall { .. }
      | IrInst::StructSetInPlace { .. }
      | IrInst::InlineArraySet { .. }
  )
}

/// Fuses pure-scalar POD `Vec`/`Slice` element reads (`VecGetRaw`/`SliceGetRaw` -> `StructGet`)
/// and writes (`StructNew` -> `VecSet`) into inline field accesses (`VecFieldGet`, `SliceFieldGet`,
/// `VecSetFields`) strictly before Perceus borrow/RC insertion.
///
/// Safety invariants:
/// - Read fusion only fires when every use of the fetched `StructPtr` is a `StructGet` inside the
///   same basic block with no intervening mutation/call or redefinition of the container/index.
/// - Bounds checks are emitted once per unchanged `(is_slice, container, index)` group within the
///   block (cleared on any mutation/call or redefinition).
/// - Write fusion replaces `VecSet` at its original position (after all prior reads), requiring
///   that `StructNew`'s result has no other uses and none of its field locals are redefined in between.
pub fn fuse_pod_vec_accesses(module: &mut IrModule) {
  let structs = module.structs.clone();
  for func in &mut module.functions {
    // Count total uses of every local across the entire function.
    let mut total_uses: HashMap<LocalId, usize> = HashMap::new();
    for bb in &func.blocks {
      for inst in &bb.insts {
        for u in inst_uses(inst) {
          *total_uses.entry(u).or_insert(0) += 1;
        }
      }
      let mut term = bb.term.clone();
      visit_term_uses_mut(&mut term, |l| {
        *total_uses.entry(*l).or_insert(0) += 1;
      });
    }

    for bb in &mut func.blocks {
      // Pass A: Read fusion (`VecGetRaw` / `SliceGetRaw` -> `StructGet`).
      let mut read_remove: HashSet<usize> = HashSet::new();
      let mut replacements: HashMap<usize, IrInst> = HashMap::new();
      let mut checked_groups: HashSet<(bool, LocalId, LocalId)> = HashSet::new();

      // Track planned read fusions per `StructGet` index, plus whether `i` is safe to remove.
      let mut planned_reads: HashMap<usize, (usize, bool, LocalId, LocalId, IrType, crate::ir::StructId, usize)> =
        HashMap::new();
      for i in 0..bb.insts.len() {
        let (base, is_slice, container, index, index_ty, elem_ty) = match bb.insts[i] {
          IrInst::VecGetRaw {
            dst,
            vec,
            index,
            index_ty,
            elem_ty,
          } => (dst, false, vec, index, index_ty, elem_ty),
          IrInst::SliceGetRaw {
            dst,
            slice,
            index,
            index_ty,
            elem_ty,
          } => (dst, true, slice, index, index_ty, elem_ty),
          _ => continue,
        };
        let Some(sid) = crate::layout::is_inline_pod_struct(&structs, elem_ty) else {
          continue;
        };
        let Some(&expected_uses) = total_uses.get(&base) else {
          continue;
        };
        if expected_uses == 0 {
          continue;
        }

        let mut matched_indices = Vec::new();
        let mut ok = true;
        for j in (i + 1)..bb.insts.len() {
          let cur = &bb.insts[j];
          if matched_indices.len() < expected_uses && may_mutate_vec_or_alias(cur) {
            ok = false;
            break;
          }
          if matched_indices.len() < expected_uses {
            let defs = inst_defs(cur);
            if defs.contains(&base) || defs.contains(&container) || defs.contains(&index) {
              ok = false;
              break;
            }
          }
          let uses = inst_uses(cur);
          if uses.contains(&base) {
            if let IrInst::StructGet {
              dst: f_dst,
              base: b,
              struct_id,
              field_idx,
            } = *cur
              && b == base
              && struct_id == sid
              && f_dst != container
              && f_dst != index
              && f_dst != base
            {
              matched_indices.push((j, f_dst, field_idx));
            } else {
              ok = false;
              break;
            }
          }
        }
        if ok && matched_indices.len() == expected_uses {
          read_remove.insert(i);
          for (j, f_dst, field_idx) in matched_indices {
            planned_reads.insert(j, (i, is_slice, container, index, index_ty, sid, field_idx));
            let _ = f_dst;
          }
        }
      }

      for j in 0..bb.insts.len() {
        if let Some(&(_, is_slice, container, index, index_ty, sid, field_idx)) = planned_reads.get(&j) {
          let f_dst = match bb.insts[j] {
            IrInst::StructGet { dst, .. } => dst,
            _ => unreachable!(),
          };
          let key = (is_slice, container, index);
          let check_bounds = checked_groups.insert(key);
          let fused = if is_slice {
            IrInst::SliceFieldGet {
              dst: f_dst,
              slice: container,
              index,
              index_ty,
              struct_id: sid,
              field_idx,
              check_bounds,
            }
          } else {
            IrInst::VecFieldGet {
              dst: f_dst,
              vec: container,
              index,
              index_ty,
              struct_id: sid,
              field_idx,
              check_bounds,
            }
          };
          replacements.insert(j, fused);
        } else {
          let cur = &bb.insts[j];
          if may_mutate_vec_or_alias(cur) {
            checked_groups.clear();
          } else {
            let defs = inst_defs(cur);
            if !defs.is_empty() {
              checked_groups.retain(|&(_, c, idx)| !defs.contains(&c) && !defs.contains(&idx));
            }
          }
        }
      }

      if !read_remove.is_empty() {
        let mut new_insts = Vec::with_capacity(bb.insts.len() - read_remove.len());
        let mut new_locs = Vec::with_capacity(bb.inst_locs.len());
        for (idx, inst) in bb.insts.drain(..).enumerate() {
          let loc = bb.inst_locs.get(idx).copied().flatten();
          if read_remove.contains(&idx) {
            continue;
          }
          if let Some(rep) = replacements.remove(&idx) {
            new_insts.push(rep);
          } else {
            new_insts.push(inst);
          }
          new_locs.push(loc);
        }
        bb.insts = new_insts;
        bb.inst_locs = new_locs;
      }

      // Pass B: Write fusion (`StructNew` -> `VecSet`).
      let mut write_remove: HashSet<usize> = HashSet::new();
      let mut write_replace: HashMap<usize, IrInst> = HashMap::new();
      for j in 0..bb.insts.len() {
        let (dst, vec, index, index_ty, val, elem_ty) = match bb.insts[j] {
          IrInst::VecSet {
            dst,
            vec,
            index,
            index_ty,
            val,
            elem_ty,
          } => (dst, vec, index, index_ty, val, elem_ty),
          _ => continue,
        };
        let Some(sid) = crate::layout::is_inline_pod_struct(&structs, elem_ty) else {
          continue;
        };
        if vec == val || index == val {
          continue;
        }
        if total_uses.get(&val).copied().unwrap_or(0) != 1 {
          continue;
        }
        let mut def_idx = None;
        for i in (0..j).rev() {
          if write_remove.contains(&i) {
            continue;
          }
          if inst_defs(&bb.insts[i]).contains(&val) {
            def_idx = Some(i);
            break;
          }
        }
        let Some(i) = def_idx else {
          continue;
        };
        let (struct_id, fields) = match &bb.insts[i] {
          IrInst::StructNew {
            dst: sdst,
            struct_id,
            fields,
          } if *sdst == val && *struct_id == sid => (*struct_id, fields.clone()),
          _ => continue,
        };
        let field_set: HashSet<LocalId> = fields.iter().copied().collect();
        let mut clobbered = false;
        for k in (i + 1)..j {
          if write_remove.contains(&k) {
            continue;
          }
          for d in inst_defs(&bb.insts[k]) {
            if d == val || field_set.contains(&d) {
              clobbered = true;
              break;
            }
          }
          if clobbered {
            break;
          }
        }
        if clobbered {
          continue;
        }
        write_remove.insert(i);
        write_replace.insert(
          j,
          IrInst::VecSetFields {
            dst,
            vec,
            index,
            index_ty,
            struct_id,
            fields: fields.into_iter().map(Some).collect(),
            check_bounds: true,
            assume_unique: false,
          },
        );
      }

      if !write_remove.is_empty() {
        let mut new_insts = Vec::with_capacity(bb.insts.len() - write_remove.len());
        let mut new_locs = Vec::with_capacity(bb.inst_locs.len());
        for (idx, inst) in bb.insts.drain(..).enumerate() {
          let loc = bb.inst_locs.get(idx).copied().flatten();
          if write_remove.contains(&idx) {
            continue;
          }
          if let Some(rep) = write_replace.remove(&idx) {
            new_insts.push(rep);
          } else {
            new_insts.push(inst);
          }
          new_locs.push(loc);
        }
        bb.insts = new_insts;
        bb.inst_locs = new_locs;
      }
    }
  }
}

/// Optimizes `VecSetFields` and `VecFieldGet` within each basic block by:
/// 1. CSE-ing duplicate `VecFieldGet` reads on the same `(len_root, idx_root, struct_id, field_idx)`
///    (deleting the duplicate and rewriting uses when safe, or emitting `Copy` otherwise).
/// 2. Skipping stores for fields proven unchanged from the same `(len_root, idx_root, struct_id, field_idx)`
///    cell with no intervening write to that field (conservatively across *all* indices so `i == j` stays sound)
///    and no intervening value-invalidating op (`VecSwap`, `VecReverse`, `VecSet`, calls, etc.).
/// 3. Eliminating redundant `VecSetFields` / `VecFieldGet` bounds checks when strictly dominated within the
///    same basic block by a checked access on the same `(len_root, idx_root)`.
/// 4. Turning all-unchanged `VecSetFields { check_bounds: false }` into `Copy`, and sweeping now-unused
///    `VecFieldGet { check_bounds: false }` instructions.
pub fn optimize_vec_set_fields_and_bounds(module: &mut IrModule) {
  for func in &mut module.functions {
    let mut any_changed = false;

    // Precompute which locals are used in each block (for safe `cse_alias` deletion vs `Copy` fallback).
    let mut use_blocks: HashMap<LocalId, HashSet<usize>> = HashMap::new();
    for (bi, bb) in func.blocks.iter().enumerate() {
      for inst in &bb.insts {
        for u in inst_uses(inst) {
          use_blocks.entry(u).or_default().insert(bi);
        }
      }
      let mut term = bb.term.clone();
      visit_term_uses_mut(&mut term, |l| {
        use_blocks.entry(*l).or_default().insert(bi);
      });
    }

    for (bi, bb) in func.blocks.iter_mut().enumerate() {
      let mut next_len_root: u32 = 1;
      let mut next_idx_root: u32 = 1;
      let mut len_root: HashMap<LocalId, u32> = HashMap::new();
      let mut idx_root: HashMap<LocalId, u32> = HashMap::new();
      let mut checked_groups: HashSet<(u32, u32)> = HashSet::new();
      // Maps a field value local to (len_root, idx_root, struct_id, field_idx).
      let mut field_origin: HashMap<LocalId, (u32, u32, crate::ir::StructId, usize)> = HashMap::new();
      // Bitmask of field indices overwritten by any VecSetFields on (len_root, struct_id).
      let mut written_fields: HashMap<(u32, crate::ir::StructId), u32> = HashMap::new();
      // Maps (len_root, idx_root, struct_id, field_idx) -> canonical VecFieldGet dst local.
      let mut cached_get: HashMap<(u32, u32, crate::ir::StructId, usize), LocalId> = HashMap::new();
      // Maps deleted duplicate VecFieldGet dst -> canonical prev_dst for in-block use rewriting.
      let mut cse_alias: HashMap<LocalId, LocalId> = HashMap::new();
      let mut remove_indices: HashSet<usize> = HashSet::new();

      let get_or_alloc = |l: LocalId, map: &mut HashMap<LocalId, u32>, next: &mut u32| -> u32 {
        *map.entry(l).or_insert_with(|| {
          let id = *next;
          *next += 1;
          id
        })
      };

      // Because `len_root` and `idx_root` use monotonic `u32` IDs, redefining `d` simply removes `d`
      // from those maps without colliding with older `Copy` aliases that keep their original `u32` ID.
      let invalidate_redef = |d: LocalId,
                              len_root: &mut HashMap<LocalId, u32>,
                              idx_root: &mut HashMap<LocalId, u32>,
                              field_origin: &mut HashMap<LocalId, (u32, u32, crate::ir::StructId, usize)>,
                              cached_get: &mut HashMap<(u32, u32, crate::ir::StructId, usize), LocalId>,
                              cse_alias: &mut HashMap<LocalId, LocalId>| {
        len_root.remove(&d);
        idx_root.remove(&d);
        field_origin.remove(&d);
        cached_get.retain(|_, v| *v != d);
        cse_alias.remove(&d);
        cse_alias.retain(|_, v| *v != d);
      };

      let bb_len = bb.insts.len();
      for idx in 0..bb_len {
        // Rewrite uses in this instruction through `cse_alias` before inspecting origins/CSE.
        if !cse_alias.is_empty() {
          let mut rewritten = false;
          visit_inst_locals_mut(&mut bb.insts[idx], |l, is_def| {
            if !is_def && let Some(&canon) = cse_alias.get(l) {
              *l = canon;
              rewritten = true;
            }
          });
          if rewritten {
            any_changed = true;
          }
        }

        let mut replacement: Option<IrInst> = None;

        match bb.insts[idx].clone() {
          IrInst::Copy { dst, src } => {
            let src_lr = len_root.get(&src).copied();
            let src_ir = idx_root.get(&src).copied();
            invalidate_redef(
              dst,
              &mut len_root,
              &mut idx_root,
              &mut field_origin,
              &mut cached_get,
              &mut cse_alias,
            );
            if let Some(r) = src_lr {
              len_root.insert(dst, r);
            }
            if let Some(r) = src_ir {
              idx_root.insert(dst, r);
            }
          }
          IrInst::VecFieldGet {
            dst,
            vec,
            index,
            index_ty,
            struct_id,
            field_idx,
            check_bounds,
          } => {
            let lroot = get_or_alloc(vec, &mut len_root, &mut next_len_root);
            let iroot = get_or_alloc(index, &mut idx_root, &mut next_idx_root);
            let new_check = if check_bounds {
              if checked_groups.contains(&(lroot, iroot)) {
                false
              } else {
                checked_groups.insert((lroot, iroot));
                true
              }
            } else {
              false
            };

            let cache_key = (lroot, iroot, struct_id, field_idx);
            if !new_check
              && let Some(&prev_dst) = cached_get.get(&cache_key)
              && prev_dst != dst
            {
              // Check (a) zero uses outside this block, and (b) `prev_dst` is not redefined before
              // the last use of `dst` in this block (including terminator uses).
              let only_this_block = use_blocks.get(&dst).is_none_or(|bs| bs.iter().all(|&b| b == bi));
              let mut last_use_of_dst: Option<usize> = None;
              for j in (idx + 1)..bb_len {
                if inst_uses(&bb.insts[j]).contains(&dst) {
                  last_use_of_dst = Some(j);
                }
              }
              let mut term_uses_dst = false;
              let mut term_clone = bb.term.clone();
              visit_term_uses_mut(&mut term_clone, |l| {
                if *l == dst {
                  term_uses_dst = true;
                }
              });
              let end_scan = if term_uses_dst { bb_len } else { last_use_of_dst.map_or(idx + 1, |u| u + 1) };
              let mut prev_clobbered = false;
              for j in (idx + 1)..end_scan {
                if inst_defs(&bb.insts[j]).contains(&prev_dst) {
                  prev_clobbered = true;
                  break;
                }
              }
              invalidate_redef(
                dst,
                &mut len_root,
                &mut idx_root,
                &mut field_origin,
                &mut cached_get,
                &mut cse_alias,
              );
              if only_this_block && !prev_clobbered {
                cse_alias.insert(dst, prev_dst);
                remove_indices.insert(idx);
              } else {
                replacement = Some(IrInst::Copy { dst, src: prev_dst });
              }
              any_changed = true;
            } else {
              if new_check != check_bounds {
                replacement = Some(IrInst::VecFieldGet {
                  dst,
                  vec,
                  index,
                  index_ty,
                  struct_id,
                  field_idx,
                  check_bounds: new_check,
                });
                any_changed = true;
              }
              // Invalidate old bindings of `dst` before recording origin & cache entry.
              invalidate_redef(
                dst,
                &mut len_root,
                &mut idx_root,
                &mut field_origin,
                &mut cached_get,
                &mut cse_alias,
              );
              if dst != vec && dst != index {
                field_origin.insert(dst, (lroot, iroot, struct_id, field_idx));
              }
              cached_get.insert(cache_key, dst);
            }
          }
          IrInst::VecSetFields {
            dst,
            vec,
            index,
            index_ty,
            struct_id,
            fields,
            check_bounds,
            assume_unique,
          } => {
            let lroot = get_or_alloc(vec, &mut len_root, &mut next_len_root);
            let iroot = get_or_alloc(index, &mut idx_root, &mut next_idx_root);
            let prior_written = written_fields.get(&(lroot, struct_id)).copied().unwrap_or(0);

            // Evaluate ALL fields before updating `written_fields` / `cached_get` (safe under `i == j`).
            let mut new_fields = fields.clone();
            let mut new_write_mask: u32 = 0;
            let mut fields_changed = false;
            for (fi, slot) in new_fields.iter_mut().enumerate() {
              debug_assert!(fi < 32, "VecSetFields bitmask only supports up to 32 fields");
              if let Some(fl_id) = *slot {
                let unchanged = field_origin
                  .get(&fl_id)
                  .is_some_and(|&(or, oir, osid, ofi)| or == lroot && oir == iroot && osid == struct_id && ofi == fi)
                  && (prior_written & (1u32 << fi)) == 0;
                if unchanged {
                  *slot = None;
                  fields_changed = true;
                } else {
                  new_write_mask |= 1u32 << fi;
                }
              }
            }

            let new_check = if check_bounds {
              if checked_groups.contains(&(lroot, iroot)) {
                false
              } else {
                checked_groups.insert((lroot, iroot));
                true
              }
            } else {
              false
            };

            if new_write_mask == 0 && !new_check {
              replacement = Some(IrInst::Copy { dst, src: vec });
              any_changed = true;
            } else if fields_changed || new_check != check_bounds {
              replacement = Some(IrInst::VecSetFields {
                dst,
                vec,
                index,
                index_ty,
                struct_id,
                fields: new_fields,
                check_bounds: new_check,
                assume_unique,
              });
              any_changed = true;
            }

            invalidate_redef(
              dst,
              &mut len_root,
              &mut idx_root,
              &mut field_origin,
              &mut cached_get,
              &mut cse_alias,
            );
            // Length is preserved across VecSetFields; values are overwritten only for bits in `new_write_mask`.
            len_root.insert(dst, lroot);
            if new_write_mask != 0 {
              *written_fields.entry((lroot, struct_id)).or_insert(0) |= new_write_mask;
              // Conservatively invalidate cached reads for overwritten fields across ALL indices (`i == j` safe).
              cached_get
                .retain(|&(r, _, sid, fi), _| !(r == lroot && sid == struct_id && (new_write_mask & (1u32 << fi)) != 0));
            }
          }
          // Length-preserving, value-preserving uniqueness op.
          IrInst::VecEnsureUnique { dst, vec, .. } => {
            let lroot = get_or_alloc(vec, &mut len_root, &mut next_len_root);
            invalidate_redef(
              dst,
              &mut len_root,
              &mut idx_root,
              &mut field_origin,
              &mut cached_get,
              &mut cse_alias,
            );
            len_root.insert(dst, lroot);
          }
          // Length-preserving, value-mutating ops: keep `len_root` & `checked_groups`,
          // but invalidate `field_origin`, `written_fields`, and `cached_get` for that `len_root`.
          IrInst::VecSet { dst, vec, .. } | IrInst::VecSwap { dst, vec, .. } | IrInst::VecReverse { dst, vec, .. } => {
            let lroot = get_or_alloc(vec, &mut len_root, &mut next_len_root);
            field_origin.retain(|_, &mut (r, _, _, _)| r != lroot);
            written_fields.retain(|&(r, _), _| r != lroot);
            cached_get.retain(|&(r, _, _, _), _| r != lroot);
            invalidate_redef(
              dst,
              &mut len_root,
              &mut idx_root,
              &mut field_origin,
              &mut cached_get,
              &mut cse_alias,
            );
            len_root.insert(dst, lroot);
          }
          other => {
            if may_mutate_vec_or_alias(&other) {
              checked_groups.clear();
              field_origin.clear();
              written_fields.clear();
              cached_get.clear();
              cse_alias.clear();
              len_root.clear();
              idx_root.clear();
            } else {
              for d in inst_defs(&other) {
                invalidate_redef(
                  d,
                  &mut len_root,
                  &mut idx_root,
                  &mut field_origin,
                  &mut cached_get,
                  &mut cse_alias,
                );
              }
            }
          }
        }

        if let Some(rep) = replacement {
          bb.insts[idx] = rep;
        }
      }

      // Rewrite terminator uses through surviving `cse_alias` entries.
      if !cse_alias.is_empty() {
        visit_term_uses_mut(&mut bb.term, |l| {
          if let Some(&canon) = cse_alias.get(l) {
            *l = canon;
            any_changed = true;
          }
        });
      }

      if !remove_indices.is_empty() {
        let mut new_insts = Vec::with_capacity(bb.insts.len() - remove_indices.len());
        let mut new_locs = Vec::with_capacity(bb.inst_locs.len());
        for (idx, inst) in bb.insts.drain(..).enumerate() {
          let loc = bb.inst_locs.get(idx).copied().flatten();
          if remove_indices.contains(&idx) {
            continue;
          }
          new_insts.push(inst);
          new_locs.push(loc);
        }
        bb.insts = new_insts;
        bb.inst_locs = new_locs;
      }
    }

    if any_changed {
      // Sweep unused `VecFieldGet { check_bounds: false }` (never drop trapping `check_bounds: true`).
      let mut total_uses: HashMap<LocalId, usize> = HashMap::new();
      for bb in &func.blocks {
        for inst in &bb.insts {
          for u in inst_uses(inst) {
            *total_uses.entry(u).or_insert(0) += 1;
          }
        }
        let mut term = bb.term.clone();
        visit_term_uses_mut(&mut term, |l| {
          *total_uses.entry(*l).or_insert(0) += 1;
        });
      }

      for bb in &mut func.blocks {
        let mut new_insts = Vec::with_capacity(bb.insts.len());
        let mut new_locs = Vec::with_capacity(bb.inst_locs.len());
        for (idx, inst) in bb.insts.drain(..).enumerate() {
          let loc = bb.inst_locs.get(idx).copied().flatten();
          if let IrInst::VecFieldGet {
            dst,
            check_bounds: false,
            ..
          } = inst
            && total_uses.get(&dst).copied().unwrap_or(0) == 0
          {
            continue;
          }
          new_insts.push(inst);
          new_locs.push(loc);
        }
        bb.insts = new_insts;
        bb.inst_locs = new_locs;
      }
    }
  }
}

/// Option U1: Hoists `Vec` uniqueness (`rc == 1`) checks out of single-owner mutation loops by
/// inserting a guarded preheader `VecEnsureUnique` before the outermost eligible loop header and
/// marking all in-loop `VecSetFields` on that `Vec` family `assume_unique: true`.
///
/// Strict safety proof (defaults to `assume_unique: false` on any failure):
/// - Loop header `h` has exactly one outside predecessor `pre_bb` ending in `Jump { target: h }`.
/// - All uses/defs of any `LocalId` in the `Vec` family inside the loop are restricted to:
///   `Copy` (staying inside the family), `VecSetFields` (updating the family), `VecFieldGet`,
///   and `VecLen`. No calls, effect ops, closures, `RcInc`/`RcDec`, or escaping copies are allowed
///   anywhere inside the loop.
/// - No family local may be overwritten by a local outside the family inside the loop.
/// - Preheader cloning is guarded against `0`-trip loops and empty `Vec`s: the hoisted
///   `VecEnsureUnique` runs only when the loop's first-iteration entry condition holds (either
///   statically proven `true` or cloned as a header guard) AND `VecLen(entry_v) > 0`, AND when
///   every path through the loop body (assuming `len > 0` and non-empty entry) unconditionally
///   reaches a `VecSetFields` on the family before exiting or looping back.
pub fn hoist_vec_uniqueness_out_of_loops(module: &mut IrModule) {
  for func in &mut module.functions {
    // Only bother if the function actually has a VecSetFields with assume_unique == false.
    let has_candidate = func.blocks.iter().any(|bb| {
      bb.insts.iter().any(|i| {
        matches!(
          i,
          IrInst::VecSetFields {
            assume_unique: false,
            ..
          }
        )
      })
    });
    if !has_candidate {
      continue;
    }

    // Track already-hoisted headers to avoid reprocessing after block splits.
    let mut processed_headers: HashSet<BlockId> = HashSet::new();

    loop {
      let n_blocks = func.blocks.len();
      let id_to_idx: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
      if !id_to_idx.contains_key(&BlockId(0)) && func.blocks.is_empty() {
        break;
      }

      // Build predecessors, successors, and reachable set from entry (blocks[0]).
      let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
      let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
      for (i, bb) in func.blocks.iter().enumerate() {
        for s in term_successors(&bb.term) {
          if let Some(&si) = id_to_idx.get(&s) {
            if !succs[i].contains(&si) {
              succs[i].push(si);
            }
            if !preds[si].contains(&i) {
              preds[si].push(i);
            }
          }
        }
      }
      let mut reachable = vec![false; n_blocks];
      let mut stack = vec![0usize];
      reachable[0] = true;
      while let Some(u) = stack.pop() {
        for &v in &succs[u] {
          if !reachable[v] {
            reachable[v] = true;
            stack.push(v);
          }
        }
      }

      // Iterative dominator sets over reachable blocks.
      let all_reach: HashSet<usize> = (0..n_blocks).filter(|&i| reachable[i]).collect();
      let mut dom: Vec<HashSet<usize>> = (0..n_blocks)
        .map(|i| {
          if i == 0 {
            HashSet::from([0])
          } else if reachable[i] {
            all_reach.clone()
          } else {
            HashSet::new()
          }
        })
        .collect();
      let mut dom_changed = true;
      while dom_changed {
        dom_changed = false;
        for b in 1..n_blocks {
          if !reachable[b] {
            continue;
          }
          let r_preds: Vec<usize> = preds[b].iter().copied().filter(|&p| reachable[p]).collect();
          if r_preds.is_empty() {
            continue;
          }
          let mut new_d = dom[r_preds[0]].clone();
          for &p in &r_preds[1..] {
            new_d.retain(|x| dom[p].contains(x));
          }
          new_d.insert(b);
          if new_d != dom[b] {
            dom[b] = new_d;
            dom_changed = true;
          }
        }
      }

      // Collect natural loops keyed by header index.
      let mut loops_by_header: HashMap<usize, HashSet<usize>> = HashMap::new();
      for u in 0..n_blocks {
        if !reachable[u] {
          continue;
        }
        for &h in &succs[u] {
          if dom[u].contains(&h) {
            let entry = loops_by_header.entry(h).or_default();
            entry.insert(h);
            let mut work = Vec::new();
            if entry.insert(u) {
              work.push(u);
            }
            while let Some(cur) = work.pop() {
              for &p in &preds[cur] {
                if reachable[p] && entry.insert(p) {
                  work.push(p);
                }
              }
            }
          }
        }
      }

      // Sort outermost-first (largest loop body first, tie-break by BlockId).
      let mut sorted_loops: Vec<(usize, HashSet<usize>)> = loops_by_header
        .into_iter()
        .filter(|(h, _)| !processed_headers.contains(&func.blocks[*h].id))
        .collect();
      sorted_loops.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| func.blocks[a.0].id.0.cmp(&func.blocks[b.0].id.0)));

      let mut did_hoist = false;
      for (h, loop_set) in sorted_loops {
        let h_id = func.blocks[h].id;
        // Require a single outside predecessor ending in `Jump { target: h }`.
        let outside_preds: Vec<usize> = preds[h].iter().copied().filter(|p| reachable[*p] && !loop_set.contains(p)).collect();
        if outside_preds.len() != 1 {
          continue;
        }
        let pre_idx = outside_preds[0];
        if !matches!(func.blocks[pre_idx].term, Terminator::Jump { target } if target == h_id) {
          continue;
        }

        // Collect all VecSetFields inside `loop_set` that are not yet `assume_unique`.
        let mut seed_sets: Vec<(usize, usize, LocalId, LocalId, crate::ir::StructId)> = Vec::new();
        let mut has_disallowed_call = false;
        for &bi in &loop_set {
          for (ii, inst) in func.blocks[bi].insts.iter().enumerate() {
            match inst {
              IrInst::Call { .. }
              | IrInst::CallMulti { .. }
              | IrInst::CallIndirect { .. }
              | IrInst::DictCall { .. }
              | IrInst::EffectCall { .. }
              | IrInst::ExternCall { .. }
              | IrInst::HostCall { .. }
              | IrInst::AsyncOffloadCall { .. }
              | IrInst::AsyncTimeoutCall { .. }
              | IrInst::AsyncRaceCall { .. }
              | IrInst::ClosureMake { .. }
              | IrInst::RcInc { .. }
              | IrInst::RcDec { .. }
              | IrInst::VecEnsureUnique { .. } => {
                has_disallowed_call = true;
                break;
              }
              IrInst::VecSetFields {
                dst,
                vec,
                struct_id,
                assume_unique: false,
                ..
              } => {
                seed_sets.push((bi, ii, *vec, *dst, *struct_id));
              }
              _ => {}
            }
          }
          if has_disallowed_call {
            break;
          }
        }
        if has_disallowed_call || seed_sets.is_empty() {
          continue;
        }

        // Build closed Vec family via Copy / VecSetFields connections inside `loop_set`.
        // Reject loops containing more than one independent mutated Vec family unless each is proven.
        let mut family: HashSet<LocalId> = HashSet::new();
        let (_, _, first_vec, first_dst, first_sid) = seed_sets[0];
        family.insert(first_vec);
        family.insert(first_dst);
        let elem_ty = IrType::StructPtr(first_sid);
        let mut grow = true;
        while grow {
          grow = false;
          for &bi in &loop_set {
            for inst in &func.blocks[bi].insts {
              match *inst {
                IrInst::Copy { dst, src } => {
                  if family.contains(&dst) || family.contains(&src) {
                    if family.insert(dst) {
                      grow = true;
                    }
                    if family.insert(src) {
                      grow = true;
                    }
                  }
                }
                IrInst::VecSetFields { dst, vec, .. } => {
                  if family.contains(&dst) || family.contains(&vec) {
                    if family.insert(dst) {
                      grow = true;
                    }
                    if family.insert(vec) {
                      grow = true;
                    }
                  }
                }
                _ => {}
              }
            }
          }
        }

        // Validate every single use/def of `family` inside `loop_set`.
        let mut family_ok = true;
        let mut family_sets: Vec<(usize, usize)> = Vec::new();
        let mut family_def_blocks: HashSet<usize> = HashSet::new();
        let mut family_has_non_family_sid = false;
        for &bi in &loop_set {
          for (ii, inst) in func.blocks[bi].insts.iter().enumerate() {
            let defs = inst_defs(inst);
            let uses = inst_uses(inst);
            let touches_family = defs.iter().any(|l| family.contains(l)) || uses.iter().any(|l| family.contains(l));
            if !touches_family {
              continue;
            }
            match *inst {
              IrInst::Copy { dst, src } if family.contains(&dst) && family.contains(&src) => {
                family_def_blocks.insert(bi);
              }
              IrInst::VecSetFields {
                dst,
                vec,
                index,
                struct_id,
                ..
              } if family.contains(&dst)
                && family.contains(&vec)
                && !family.contains(&index)
                && !uses.iter().skip(2).any(|u| family.contains(u)) =>
              {
                if struct_id != first_sid {
                  family_has_non_family_sid = true;
                  family_ok = false;
                  break;
                }
                family_sets.push((bi, ii));
                family_def_blocks.insert(bi);
              }
              IrInst::VecFieldGet { dst, vec, index, .. }
                if family.contains(&vec) && !family.contains(&dst) && !family.contains(&index) => {}
              IrInst::VecLen { dst, vec } if family.contains(&vec) && !family.contains(&dst) => {}
              _ => {
                family_ok = false;
                break;
              }
            }
          }
          if !family_ok {
            break;
          }
          // Disallow returning/branching directly on a family local inside the loop.
          let mut term_uses_family = false;
          let mut term_copy = func.blocks[bi].term.clone();
          visit_term_uses_mut(&mut term_copy, |l| {
            if family.contains(l) {
              term_uses_family = true;
            }
          });
          if term_uses_family {
            family_ok = false;
            break;
          }
        }
        if !family_ok || family_has_non_family_sid || family_sets.is_empty() {
          continue;
        }
        // Require every family local to have type VecPtr.
        if family.iter().any(|l| func.locals.get(l.0 as usize).copied() != Some(IrType::VecPtr)) {
          continue;
        }

        // Identify the single entry local entering `h` from `pre_bb`:
        // it must be a family local that is live-in to `h` from outside `L` (i.e., defined in `pre_bb`
        // or strictly dominating `pre_bb`, and used inside `L` before being defined along a path from `h`).
        let mut entry_locals: HashSet<LocalId> = HashSet::new();
        for &bi in &loop_set {
          let mut defined_in_block: HashSet<LocalId> = HashSet::new();
          for inst in &func.blocks[bi].insts {
            if bi == h {
              for u in inst_uses(inst) {
                if family.contains(&u) && !defined_in_block.contains(&u) {
                  entry_locals.insert(u);
                }
              }
            }
            for d in inst_defs(inst) {
              if family.contains(&d) {
                defined_in_block.insert(d);
              }
            }
          }
        }
        // Also find family locals used in `loop_set` that are not defined in any dominating block inside `loop_set`.
        let mut def_blocks_per_local: HashMap<LocalId, Vec<usize>> = HashMap::new();
        for &bi in &loop_set {
          for inst in &func.blocks[bi].insts {
            for d in inst_defs(inst) {
              if family.contains(&d) {
                def_blocks_per_local.entry(d).or_default().push(bi);
              }
            }
          }
        }
        // Compute live-in family locals at `h` via simple backward dataflow inside `loop_set`.
        let mut live_in: HashMap<usize, HashSet<LocalId>> = loop_set.iter().map(|&b| (b, HashSet::new())).collect();
        let mut live_changed = true;
        while live_changed {
          live_changed = false;
          for &bi in &loop_set {
            let mut cur: HashSet<LocalId> = HashSet::new();
            for &si in &succs[bi] {
              if let Some(s_in) = live_in.get(&si) {
                cur.extend(s_in.iter().copied());
              }
            }
            for inst in func.blocks[bi].insts.iter().rev() {
              for d in inst_defs(inst) {
                if family.contains(&d) {
                  cur.remove(&d);
                }
              }
              for u in inst_uses(inst) {
                if family.contains(&u) {
                  cur.insert(u);
                }
              }
            }
            let slot = live_in.get_mut(&bi).unwrap();
            if cur != *slot {
              *slot = cur;
              live_changed = true;
            }
          }
        }
        entry_locals.extend(live_in.get(&h).cloned().unwrap_or_default());
        if entry_locals.len() != 1 {
          continue;
        }
        let entry_v = *entry_locals.iter().next().unwrap();

        // Confirm `entry_v` is actually defined somewhere dominating `pre_idx` (e.g. param or inst def).
        let is_param = func.params.iter().any(|(l, _, _)| *l == entry_v);
        let def_in_dom_pre = (0..n_blocks)
          .any(|bi| dom[pre_idx].contains(&bi) && func.blocks[bi].insts.iter().any(|i| inst_defs(i).contains(&entry_v)));
        if !is_param && !def_in_dom_pre {
          continue;
        }

        // Check if header `h` has a simple branch into `loop_set` vs exit outside `loop_set`.
        let (loop_entry_bi, trip_always_true) = match func.blocks[h].term {
          Terminator::Branch { cond, then_bb, else_bb } => {
            let (Some(&ti), Some(&ei)) = (id_to_idx.get(&then_bb), id_to_idx.get(&else_bb)) else {
              continue;
            };
            if !loop_set.contains(&ti) || loop_set.contains(&ei) {
              continue;
            }
            let always = eval_header_cond_true_in_preheader(func, &dom, pre_idx, h, cond, entry_v);
            (ti, always)
          }
          _ => continue,
        };

        // Require unconditional mutation if entered with `len > 0`:
        // either a `VecSetFields` block executes unconditionally on every path from `loop_entry_bi`
        // before exiting/backedge, OR (for nested range loops like `nbody`) a `VecSetFields` exists
        // inside a nested loop whose trip condition is `0 < VecLen(entry_v)` (guaranteed when `len > 0`).
        let mut_blocks: HashSet<usize> = family_sets.iter().map(|&(bi, _)| bi).collect();
        if !always_mutates_when_vec_nonempty(
          func,
          &id_to_idx,
          &succs,
          &dom,
          &loop_set,
          loop_entry_bi,
          h,
          &mut_blocks,
          entry_v,
        ) {
          continue;
        }

        // Only hoist if the loop's first iteration is statically proven true (zero speculative clone
        // on runtime `0`-trip loops like `for i in 0..n` when `n == 0` and `len(v) > 0`).
        if !trip_always_true {
          continue;
        }

        // Emit guarded preheader diamond between `pre_idx` and `h`:
        //   pre_bb: ...; Jump bb_check
        //   bb_check: l_len = VecLen(entry_v); l_zero = ConstUsize(0); l_pos = Ugt(l_len, l_zero); Branch l_pos, bb_uniq, h
        //   bb_uniq: l_uniq = VecEnsureUnique(entry_v, 0, elem_ty); entry_v = Copy(l_uniq); Jump h
        let next_bid = func.blocks.iter().map(|b| b.id.0).max().unwrap_or(0) + 1;
        let check_bid = BlockId(next_bid);
        let uniq_bid = BlockId(next_bid + 1);

        let l_len = LocalId(func.locals.len() as u32);
        func.locals.push(IrType::Usize);
        let l_zero = LocalId(func.locals.len() as u32);
        func.locals.push(IrType::Usize);
        let l_pos = LocalId(func.locals.len() as u32);
        func.locals.push(IrType::Bool);
        let l_uniq = LocalId(func.locals.len() as u32);
        func.locals.push(IrType::VecPtr);

        func.blocks[pre_idx].term = Terminator::Jump { target: check_bid };
        func.blocks.push(BasicBlock {
          id: check_bid,
          insts: vec![
            IrInst::VecLen {
              dst: l_len,
              vec: entry_v,
            },
            IrInst::ConstUsize { dst: l_zero, val: 0 },
            IrInst::BinOp {
              dst: l_pos,
              op: IrBinOp::Ugt,
              operand_ty: IrType::Usize,
              lhs: l_len,
              rhs: l_zero,
            },
          ],
          inst_locs: vec![None, None, None],
          term: Terminator::Branch {
            cond: l_pos,
            then_bb: uniq_bid,
            else_bb: h_id,
          },
        });
        func.blocks.push(BasicBlock {
          id: uniq_bid,
          insts: vec![
            IrInst::VecEnsureUnique {
              dst: l_uniq,
              vec: entry_v,
              extra_cap: l_zero,
              elem_ty,
            },
            IrInst::Copy {
              dst: entry_v,
              src: l_uniq,
            },
          ],
          inst_locs: vec![None, None],
          term: Terminator::Jump { target: h_id },
        });

        // Mark all family VecSetFields inside `loop_set` as `assume_unique: true`.
        for (bi, ii) in family_sets {
          if let IrInst::VecSetFields { assume_unique, .. } = &mut func.blocks[bi].insts[ii] {
            *assume_unique = true;
          }
        }
        processed_headers.insert(h_id);
        did_hoist = true;
        break; // Recompute CFG/doms before considering remaining loops.
      }

      if !did_hoist {
        break;
      }
    }
  }
}

/// Evaluates whether a loop header's `cond` is statically proven `true` on initial entry from
/// `pre_idx` assuming `VecLen(entry_v) > 0` (guaranteed by the `bb_check` guard we emit).
/// Handles both constant bounds (`0 < 50000000`) and direct `0 < VecLen(entry_v)`.
fn eval_header_cond_true_in_preheader(
  func: &IrFunction,
  dom: &[HashSet<usize>],
  pre_idx: usize,
  header_idx: usize,
  cond: LocalId,
  entry_v: LocalId,
) -> bool {
  // Collect scalar integer constants, Copy-equivalence roots, and `VecLen` sources on blocks dominating `pre_idx`.
  let mut consts: HashMap<LocalId, ConstVal> = HashMap::new();
  let mut copy_src: HashMap<LocalId, LocalId> = HashMap::new();
  let mut vec_len_src: HashMap<LocalId, LocalId> = HashMap::new();
  for (bi, bb) in func.blocks.iter().enumerate() {
    if !dom[pre_idx].contains(&bi) {
      continue;
    }
    for inst in &bb.insts {
      if let Some((d, cv)) = ConstVal::from_inst(inst) {
        consts.insert(d, cv);
        copy_src.remove(&d);
        vec_len_src.remove(&d);
      } else if let IrInst::VecLen { dst, vec } = *inst {
        vec_len_src.insert(dst, vec);
        consts.remove(&dst);
        copy_src.remove(&dst);
      } else if let IrInst::Copy { dst, src } = *inst {
        if let Some(&cv) = consts.get(&src) {
          consts.insert(dst, cv);
        } else {
          consts.remove(&dst);
        }
        if let Some(&lv) = vec_len_src.get(&src) {
          vec_len_src.insert(dst, lv);
        } else {
          vec_len_src.remove(&dst);
        }
        copy_src.insert(dst, copy_src.get(&src).copied().unwrap_or(src));
      } else {
        for d in inst_defs(inst) {
          consts.remove(&d);
          copy_src.remove(&d);
          vec_len_src.remove(&d);
        }
      }
    }
  }
  let entry_root = copy_src.get(&entry_v).copied().unwrap_or(entry_v);
  // Find the defining BinOp of `cond` inside `header_idx`.
  let bin = func.blocks[header_idx].insts.iter().rev().find_map(|i| match *i {
    IrInst::BinOp {
      dst,
      op,
      operand_ty,
      lhs,
      rhs,
    } if dst == cond => Some((op, operand_ty, lhs, rhs)),
    _ => None,
  });
  let Some((op, operand_ty, lhs, rhs)) = bin else {
    return false;
  };
  if let (Some(&lc), Some(&rc)) = (consts.get(&lhs), consts.get(&rhs)) {
    return matches!(fold_binop_consts(op, operand_ty, lc, rc), Some(ConstVal::Bool(true)));
  }
  // Under the `bb_check` guard `VecLen(entry_v) > 0`, `0usize < VecLen(entry_v)` is guaranteed true
  // (also allowing `entry_v` to be a `Copy` of the `Vec` passed to `VecLen`).
  if matches!((op, operand_ty), (IrBinOp::Ult, IrType::Usize))
    && matches!(consts.get(&lhs), Some(ConstVal::Usize(0)))
    && let Some(&lv) = vec_len_src.get(&rhs)
  {
    let lv_root = copy_src.get(&lv).copied().unwrap_or(lv);
    return lv_root == entry_root;
  }
  false
}

/// Checks whether every path from `entry_bi` inside `loop_set` (assuming `VecLen(entry_v) > 0`)
/// is guaranteed to execute a `VecSetFields` block in `mut_blocks` before exiting `loop_set` or
/// looping back to `header_idx`.
///
/// Soundness rule for `0 < VecLen(entry_v)` branches:
/// - Tracks only `BinOp(Ult, zero, len)` where `len` is a direct `VecLen(entry_v)` (or `Copy`) and
///   `zero` is a `ConstUsize(0)` (or `Copy`).
/// - When such a branch is entered on its **first** visit (from an outside predecessor where the
///   index local was defined as `0` and NOT yet updated along a backedge), the `then_bb` branch is
///   guaranteed under `len > 0`. On any subsequent visit (after a backedge), both branches are explored.
fn always_mutates_when_vec_nonempty(
  func: &IrFunction,
  id_to_idx: &HashMap<BlockId, usize>,
  succs: &[Vec<usize>],
  dom: &[HashSet<usize>],
  loop_set: &HashSet<usize>,
  entry_bi: usize,
  header_idx: usize,
  mut_blocks: &HashSet<usize>,
  entry_v: LocalId,
) -> bool {
  // Collect locals proven equal to `VecLen(entry_v)` (within `loop_set`) and locals proven `0usize`
  // on initial entry (not reassigned inside a loop backedge).
  let mut def_count: HashMap<LocalId, usize> = HashMap::new();
  for &bi in loop_set {
    for inst in &func.blocks[bi].insts {
      for d in inst_defs(inst) {
        *def_count.entry(d).or_insert(0) += 1;
      }
    }
  }
  let mut len_locals: HashSet<LocalId> = HashSet::new();
  let mut const_zero_locals: HashSet<LocalId> = HashSet::new();
  for &bi in loop_set {
    for inst in &func.blocks[bi].insts {
      match *inst {
        IrInst::VecLen { dst, vec } if vec == entry_v && def_count.get(&dst).copied().unwrap_or(0) == 1 => {
          len_locals.insert(dst);
        }
        IrInst::ConstUsize { dst, val: 0 } => {
          const_zero_locals.insert(dst);
        }
        IrInst::Copy { dst, src } => {
          if len_locals.contains(&src) && def_count.get(&dst).copied().unwrap_or(0) == 1 {
            len_locals.insert(dst);
          }
        }
        _ => {}
      }
    }
  }
  // Map inner loop headers whose branch is `idx < len(entry_v)` where `idx` was initialized to `0`
  // in an outside predecessor (strictly not modified on that entry path).
  let mut first_iter_then: HashMap<(usize, usize), usize> = HashMap::new();
  for &bi in loop_set {
    if let Terminator::Branch { cond, then_bb, .. } = func.blocks[bi].term
      && let Some(&ti) = id_to_idx.get(&then_bb)
      && let Some((lhs, rhs)) = func.blocks[bi].insts.iter().rev().find_map(|i| match *i {
        IrInst::BinOp {
          dst,
          op: IrBinOp::Ult,
          operand_ty: IrType::Usize,
          lhs,
          rhs,
        } if dst == cond => Some((lhs, rhs)),
        _ => None,
      })
      && len_locals.contains(&rhs)
    {
      // Check each **outside** predecessor `p` (`!dom[p].contains(&bi)`, never a backedge)
      // that enters `bi` with `lhs == 0` guaranteed along that entry path.
      for &p in loop_set {
        if !succs[p].contains(&bi) || dom[p].contains(&bi) {
          continue;
        }
        // `lhs` is 0 on `p -> bi` iff `p` sets `lhs = 0` or a block dominating `p` sets `lhs = 0`
        // and no intermediate block along a path from that def to `p` inside `loop_set` redefines `lhs`.
        let set_zero_in_p = func.blocks[p].insts.iter().rev().any(|i| match *i {
          IrInst::ConstUsize { dst, val: 0 } => dst == lhs,
          IrInst::Copy { dst, src } => dst == lhs && const_zero_locals.contains(&src),
          _ => false,
        });
        let set_zero_in_dom_p = const_zero_locals.contains(&lhs)
          && !func.blocks[p].insts.iter().any(|i| inst_defs(i).contains(&lhs))
          && loop_set.iter().any(|&d| {
            d != p
              && dom[p].contains(&d)
              && !dom[d].contains(&bi)
              && func.blocks[d].insts.iter().any(|i| matches!(*i, IrInst::ConstUsize { dst, val: 0 } if dst == lhs))
          });
        if set_zero_in_p || set_zero_in_dom_p {
          first_iter_then.insert((p, bi), ti);
        }
      }
    }
  }

  // BFS/DFS over state `(prev_block, cur_block, visited_cur_without_mut)` to prove every acyclic
  // non-mutating path from `entry_bi` reaches `mut_blocks` before `header_idx` or exiting `loop_set`.
  // Wait: track visited `(cur_block, first_entry_used)` — on a second visit to an inner header
  // (where `first_iter_then` does NOT fire), explore BOTH branches (including loop exit!).
  let mut visited: HashSet<(Option<usize>, usize)> = HashSet::new();
  let mut stack: Vec<(Option<usize>, usize)> = vec![(None, entry_bi)];
  let mut hit_mut = false;
  let mut steps = 0usize;
  while let Some((prev, bi)) = stack.pop() {
    steps += 1;
    if steps > 1024 {
      return false; // Conservative cap on complex CFGs.
    }
    if mut_blocks.contains(&bi) {
      hit_mut = true;
      continue;
    }
    if bi == header_idx || !loop_set.contains(&bi) {
      return false;
    }
    // Check if entering `bi` from `prev` guarantees the first iteration (`0 < len(entry_v)`).
    let forced_then = prev.and_then(|p| first_iter_then.get(&(p, bi)).copied());
    let key = (if forced_then.is_some() { prev } else { None }, bi);
    if !visited.insert(key) {
      continue;
    }
    if let Some(ti) = forced_then {
      stack.push((Some(bi), ti));
      continue;
    }
    if succs[bi].is_empty() {
      return false;
    }
    for &si in &succs[bi] {
      stack.push((Some(bi), si));
    }
  }
  hit_mut
}

// ============================================================================
// Scalar Vec Inner-Loop Versioning (`version_scalar_vec_loops`)
// ============================================================================

struct CfgInfo {
  id_to_idx: HashMap<BlockId, usize>,
  succs: Vec<Vec<usize>>,
  preds: Vec<Vec<usize>>,
  reachable: Vec<bool>,
  dom: Vec<HashSet<usize>>,
  loops_by_header: HashMap<usize, HashSet<usize>>,
}

fn compute_cfg_and_natural_loops(func: &IrFunction) -> CfgInfo {
  let n_blocks = func.blocks.len();
  let id_to_idx: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
  let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
  let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
  for (i, bb) in func.blocks.iter().enumerate() {
    for s in term_successors(&bb.term) {
      if let Some(&si) = id_to_idx.get(&s) {
        if !succs[i].contains(&si) {
          succs[i].push(si);
        }
        if !preds[si].contains(&i) {
          preds[si].push(i);
        }
      }
    }
  }
  let mut reachable = vec![false; n_blocks];
  if n_blocks > 0 {
    let mut stack = vec![0usize];
    reachable[0] = true;
    while let Some(u) = stack.pop() {
      for &v in &succs[u] {
        if !reachable[v] {
          reachable[v] = true;
          stack.push(v);
        }
      }
    }
  }
  let all_reach: HashSet<usize> = (0..n_blocks).filter(|&i| reachable[i]).collect();
  let mut dom: Vec<HashSet<usize>> = (0..n_blocks)
    .map(|i| {
      if i == 0 {
        HashSet::from([0])
      } else if reachable[i] {
        all_reach.clone()
      } else {
        HashSet::new()
      }
    })
    .collect();
  let mut dom_changed = true;
  while dom_changed {
    dom_changed = false;
    for b in 1..n_blocks {
      if !reachable[b] {
        continue;
      }
      let r_preds: Vec<usize> = preds[b].iter().copied().filter(|&p| reachable[p]).collect();
      if r_preds.is_empty() {
        continue;
      }
      let mut new_d = dom[r_preds[0]].clone();
      for &p in &r_preds[1..] {
        new_d.retain(|x| dom[p].contains(x));
      }
      new_d.insert(b);
      if new_d != dom[b] {
        dom[b] = new_d;
        dom_changed = true;
      }
    }
  }
  let mut loops_by_header: HashMap<usize, HashSet<usize>> = HashMap::new();
  for u in 0..n_blocks {
    if !reachable[u] {
      continue;
    }
    for &h in &succs[u] {
      if dom[u].contains(&h) {
        let entry = loops_by_header.entry(h).or_default();
        entry.insert(h);
        let mut work = Vec::new();
        if entry.insert(u) {
          work.push(u);
        }
        while let Some(cur) = work.pop() {
          for &p in &preds[cur] {
            if reachable[p] && entry.insert(p) {
              work.push(p);
            }
          }
        }
      }
    }
  }
  CfgInfo {
    id_to_idx,
    succs,
    preds,
    reachable,
    dom,
    loops_by_header,
  }
}

#[derive(Debug, Clone)]
struct ScalarVecFamily {
  locals: HashSet<LocalId>,
  root_v: LocalId,
  elem_ty: IrType,
  is_mutated: bool,
  access_indices: Vec<LocalId>,
}

#[derive(Debug, Clone)]
enum LoopIvShape {
  /// Header `h` tests `iv < bound` / `iv <= bound` (unsigned or signed).
  PreTested {
    iv: LocalId,
    iv_ty: IrType,
    bound: LocalId,
    inclusive: bool,
    signed: bool,
  },
  /// Preheader `pre` already branched `start <=u limit` into `h`; latch exits when `(limit - iv) <u step`.
  PostTestedStepBy {
    iv: LocalId,
    iv_ty: IrType,
    limit: LocalId,
    step: LocalId,
    sub_is_i64: bool,
  },
}

#[derive(Debug, Clone)]
enum IndexRangeForm {
  /// `idx == iv` -> `[start, last]`
  Direct,
  /// `idx == iv + c` (`c > 0`, constant) -> `[start + c, last + c]`
  AddConst(u64),
  /// `idx == base - iv` (`base` loop-invariant, unsigned) -> `[base - last, base - start]`
  SubFromInv(LocalId),
}

fn is_inst_allowed_in_versioned_loop(inst: &IrInst) -> bool {
  match inst {
    IrInst::ConstI32 { .. }
    | IrInst::ConstI64 { .. }
    | IrInst::ConstU8 { .. }
    | IrInst::ConstU16 { .. }
    | IrInst::ConstU32 { .. }
    | IrInst::ConstU64 { .. }
    | IrInst::ConstUsize { .. }
    | IrInst::ConstF32 { .. }
    | IrInst::ConstF64 { .. }
    | IrInst::ConstBool { .. }
    | IrInst::Copy { .. }
    | IrInst::Bitcast { .. }
    | IrInst::Widen { .. }
    | IrInst::NarrowCast { .. }
    | IrInst::SaturatingSub { .. }
    | IrInst::BinOp { .. }
    | IrInst::UnOp { .. }
    | IrInst::BitUnary { .. }
    | IrInst::IntCast { .. }
    | IrInst::VecLen { .. } => true,
    IrInst::VecGetRaw { elem_ty, .. } | IrInst::VecSet { elem_ty, .. } => elem_ty.is_static_scalar_vec_elem(),
    _ => false,
  }
}

fn def_dominates_block(func: &IrFunction, dom: &[HashSet<usize>], target_bi: usize, local: LocalId) -> bool {
  if func.params.iter().any(|(l, _, _)| *l == local) {
    return true;
  }
  dom[target_bi].iter().any(|&bi| func.blocks[bi].insts.iter().any(|i| inst_defs(i).contains(&local)))
}

fn is_distinct_fresh_vec_alloc(func: &IrFunction, dom: &[HashSet<usize>], pre_idx: usize, a: LocalId, b: LocalId) -> bool {
  let find_fresh_def = |target: LocalId| -> Option<(usize, usize)> {
    let mut cur = target;
    let mut steps = 0;
    while steps < 8 {
      steps += 1;
      let mut defs = Vec::new();
      for (bi, bb) in func.blocks.iter().enumerate() {
        for (ii, inst) in bb.insts.iter().enumerate() {
          if inst_defs(inst).contains(&cur) {
            defs.push((bi, ii, inst));
          }
        }
      }
      if defs.len() != 1 {
        return None;
      }
      let (bi, ii, inst) = defs[0];
      if !dom[pre_idx].contains(&bi) {
        return None;
      }
      match *inst {
        IrInst::Copy { src, .. } | IrInst::VecPush { vec: src, .. } | IrInst::VecSet { vec: src, .. } => {
          // Only trace pure Copy chains safely; Push/Set could return existing alias if shared.
          if !matches!(inst, IrInst::Copy { .. }) {
            return None;
          }
          cur = src;
        }
        IrInst::VecNew { .. }
        | IrInst::VecWithCapacity { .. }
        | IrInst::VecRepeatByte { .. }
        | IrInst::VecFromElems { .. }
        | IrInst::VecFromInlineArray { .. } => return Some((bi, ii)),
        _ => return None,
      }
    }
    None
  };
  matches!((find_fresh_def(a), find_fresh_def(b)), (Some(da), Some(db)) if da != db)
}

fn analyze_loop_iv(
  func: &IrFunction,
  cfg: &CfgInfo,
  pre_idx: usize,
  pre_is_step_by_branch: bool,
  h: usize,
  loop_set: &HashSet<usize>,
) -> Option<LoopIvShape> {
  // Collect defs inside loop_set per local.
  let mut loop_defs: HashMap<LocalId, Vec<(usize, usize)>> = HashMap::new();
  for &bi in loop_set {
    for (ii, inst) in func.blocks[bi].insts.iter().enumerate() {
      for d in inst_defs(inst) {
        loop_defs.entry(d).or_default().push((bi, ii));
      }
    }
  }

  // Track constants inside loop_set and dominating pre_idx.
  let mut const_u64: HashMap<LocalId, u64> = HashMap::new();
  for (bi, bb) in func.blocks.iter().enumerate() {
    if !cfg.dom[pre_idx].contains(&bi) && !loop_set.contains(&bi) {
      continue;
    }
    for inst in &bb.insts {
      if let Some((d, cv)) = ConstVal::from_inst(inst) {
        let u = match cv {
          ConstVal::Usize(v) | ConstVal::U64(v) => Some(v),
          ConstVal::U32(v) => Some(v as u64),
          ConstVal::I64(v) if v >= 0 => Some(v as u64),
          ConstVal::I32(v) if v >= 0 => Some(v as u64),
          _ => None,
        };
        if let Some(val) = u {
          const_u64.insert(d, val);
        } else {
          const_u64.remove(&d);
        }
      }
    }
  }

  // Shape B: Post-tested `step_by` loop (e.g., `sieve::bb26`).
  if pre_is_step_by_branch {
    // pre_idx ends in Branch { cond, then_bb: h, else_bb: exit }.
    let pre_cond = match func.blocks[pre_idx].term {
      Terminator::Branch { cond, .. } => cond,
      _ => return None,
    };
    let (iv, limit) = func.blocks[pre_idx].insts.iter().rev().find_map(|i| match *i {
      IrInst::BinOp {
        dst,
        op: IrBinOp::Ule,
        operand_ty: ty,
        lhs,
        rhs,
      } if dst == pre_cond && matches!(ty, IrType::Usize | IrType::U64) => Some((lhs, rhs)),
      _ => None,
    })?;
    let iv_ty = *func.locals.get(iv.0 as usize)?;
    if !matches!(iv_ty, IrType::Usize | IrType::U64) {
      return None;
    }
    if !def_dominates_block(func, &cfg.dom, pre_idx, limit) {
      return None;
    }
    // Require a single backedge block into `h` and `h` exiting when `(limit - iv) <u step`.
    let back_preds: Vec<usize> = cfg.preds[h].iter().copied().filter(|p| loop_set.contains(p)).collect();
    if back_preds.len() != 1 {
      return None;
    }
    let latch = back_preds[0];
    let (exit_cond, then_bb, else_bb) = match func.blocks[h].term {
      Terminator::Branch { cond, then_bb, else_bb } => (cond, then_bb, else_bb),
      _ => return None,
    };
    let ti = *cfg.id_to_idx.get(&then_bb)?;
    let ei = *cfg.id_to_idx.get(&else_bb)?;
    if loop_set.contains(&ti) || ei != latch {
      return None;
    }
    // Find `exit_cond = (diff <u step)`.
    let (diff, step) = func.blocks[h].insts.iter().rev().find_map(|i| match *i {
      IrInst::BinOp {
        dst,
        op: IrBinOp::Ult,
        operand_ty: ty,
        lhs,
        rhs,
      } if dst == exit_cond && matches!(ty, IrType::Usize | IrType::U64) => Some((lhs, rhs)),
      _ => None,
    })?;
    if !def_dominates_block(func, &cfg.dom, pre_idx, step) || loop_defs.contains_key(&step) {
      return None;
    }
    if loop_defs.contains_key(&limit) {
      return None;
    }
    // Verify `diff` is `limit - iv` (either direct Usize/U64 Sub or I64 Sub with IntCasts).
    let unwrap_cast = |mut l: LocalId| -> (LocalId, bool) {
      let mut saw_i64 = false;
      for _ in 0..4 {
        if l == iv {
          break;
        }
        if let Some(defs) = loop_defs.get(&l)
          && defs.len() == 1
        {
          let (bi, ii) = defs[0];
          match func.blocks[bi].insts[ii] {
            IrInst::IntCast { src, from_ty, to_ty, .. }
              if matches!(
                (from_ty, to_ty),
                (IrType::I64, IrType::Usize | IrType::U64) | (IrType::Usize | IrType::U64, IrType::I64)
              ) =>
            {
              saw_i64 = true;
              l = src;
              continue;
            }
            IrInst::Copy { src, .. } => {
              l = src;
              continue;
            }
            _ => {}
          }
        }
        break;
      }
      (l, saw_i64)
    };
    let (diff_core, saw_i64_outer) = unwrap_cast(diff);
    let sub_defs = loop_defs.get(&diff_core)?;
    if sub_defs.len() != 1 {
      return None;
    }
    let (sbi, sii) = sub_defs[0];
    let (sub_ty, sub_lhs, sub_rhs) = match func.blocks[sbi].insts[sii] {
      IrInst::BinOp {
        op: IrBinOp::Sub,
        operand_ty,
        lhs,
        rhs,
        ..
      } => (operand_ty, lhs, rhs),
      _ => return None,
    };
    let sub_is_i64 = sub_ty == IrType::I64 || saw_i64_outer;
    if !matches!(sub_ty, IrType::Usize | IrType::U64 | IrType::I64) {
      return None;
    }
    let (lhs_root, _) = unwrap_cast(sub_lhs);
    let (rhs_root, _) = unwrap_cast(sub_rhs);
    if lhs_root != limit || rhs_root != iv {
      return None;
    }
    // Verify `iv` is ONLY defined once in loop (inside `latch`) as `iv + step`.
    let iv_defs = loop_defs.get(&iv)?;
    if iv_defs.len() != 1 || iv_defs[0].0 != latch {
      return None;
    }
    let (iv_bi, iv_ii) = iv_defs[0];
    let (add_core, _) = match func.blocks[iv_bi].insts[iv_ii] {
      IrInst::IntCast {
        src,
        from_ty: IrType::I64,
        to_ty,
        ..
      } if to_ty == iv_ty => (src, true),
      _ => (iv, false),
    };
    let add_inst = if add_core == iv {
      &func.blocks[iv_bi].insts[iv_ii]
    } else {
      let ad = loop_defs.get(&add_core)?;
      if ad.len() != 1 {
        return None;
      }
      &func.blocks[ad[0].0].insts[ad[0].1]
    };
    let (add_lhs, add_rhs) = match *add_inst {
      IrInst::BinOp {
        op: IrBinOp::Add,
        lhs,
        rhs,
        ..
      } => (lhs, rhs),
      _ => return None,
    };
    let (al_root, _) = unwrap_cast(add_lhs);
    let (ar_root, _) = unwrap_cast(add_rhs);
    if !((al_root == iv && ar_root == step) || (al_root == step && ar_root == iv)) {
      return None;
    }
    // Ensure `iv` is NOT modified in preheader after condition check.
    if !def_dominates_block(func, &cfg.dom, pre_idx, iv) {
      return None;
    }
    return Some(LoopIvShape::PostTestedStepBy {
      iv,
      iv_ty,
      limit,
      step,
      sub_is_i64,
    });
  }

  // Shape A: Pre-tested header loop (`iv < bound` or `iv <= bound`).
  let (cond, then_bb, else_bb) = match func.blocks[h].term {
    Terminator::Branch { cond, then_bb, else_bb } => (cond, then_bb, else_bb),
    _ => return None,
  };
  let ti = *cfg.id_to_idx.get(&then_bb)?;
  let ei = *cfg.id_to_idx.get(&else_bb)?;
  if !loop_set.contains(&ti) || loop_set.contains(&ei) {
    return None;
  }
  let (op, operand_ty, iv, bound) = func.blocks[h].insts.iter().rev().find_map(|i| match *i {
    IrInst::BinOp {
      dst,
      op,
      operand_ty,
      lhs,
      rhs,
    } if dst == cond => Some((op, operand_ty, lhs, rhs)),
    _ => None,
  })?;
  let (inclusive, signed) = match (op, operand_ty) {
    (IrBinOp::Ult, IrType::Usize | IrType::U64 | IrType::U32) => (false, false),
    (IrBinOp::Ule, IrType::Usize | IrType::U64 | IrType::U32) => (true, false),
    (IrBinOp::Lt, IrType::I32 | IrType::I64) => (false, true),
    (IrBinOp::Le, IrType::I32 | IrType::I64) => (true, true),
    _ => return None,
  };
  if !def_dominates_block(func, &cfg.dom, pre_idx, iv)
    || !def_dominates_block(func, &cfg.dom, pre_idx, bound)
    || loop_defs.contains_key(&bound)
  {
    return None;
  }
  // Require `iv` to be incremented by constant `+1` once per iteration along EVERY backedge to `h`.
  let iv_defs = loop_defs.get(&iv)?;
  if iv_defs.len() != 1 {
    return None;
  }
  let (def_bi, def_ii) = iv_defs[0];
  let back_preds: Vec<usize> = cfg.preds[h].iter().copied().filter(|p| loop_set.contains(p)).collect();
  if back_preds.is_empty() {
    return None;
  }
  // Ensure `def_bi` dominates every backedge and cannot be reached after `def_bi` before `h` without looping.
  // Simplest sound check: `def_bi` is the unique backedge block OR strictly on every path from `ti` to `back_preds`.
  if back_preds.len() == 1 && back_preds[0] == def_bi {
    // OK (standard fused Range loop!)
  } else if !back_preds.iter().all(|&bp| cfg.dom[bp].contains(&def_bi)) {
    return None;
  }
  let (add_op, add_lhs, add_rhs) = match func.blocks[def_bi].insts[def_ii] {
    IrInst::BinOp { op, lhs, rhs, .. } => (op, lhs, rhs),
    _ => return None,
  };
  if add_op != IrBinOp::Add {
    return None;
  }
  let is_plus_one =
    (add_lhs == iv && const_u64.get(&add_rhs) == Some(&1)) || (add_rhs == iv && const_u64.get(&add_lhs) == Some(&1));
  if !is_plus_one {
    return None;
  }
  // For inclusive `iv <= bound` (e.g., `sieve::bb13`), allow an early-exit branch `iv == bound -> exit`
  // after the body (before `def_bi`) — already safe because `iv` is bounded by `bound` on entry to body!
  Some(LoopIvShape::PreTested {
    iv,
    iv_ty: operand_ty,
    bound,
    inclusive,
    signed,
  })
}

fn classify_index_expr(
  func: &IrFunction,
  dom_pre: &HashSet<usize>,
  loop_set: &HashSet<usize>,
  iv: LocalId,
  idx: LocalId,
) -> Option<(IndexRangeForm, Option<(usize, usize)>)> {
  let mut loop_defs: HashMap<LocalId, Vec<(usize, usize)>> = HashMap::new();
  let mut const_u64: HashMap<LocalId, u64> = HashMap::new();
  for (bi, bb) in func.blocks.iter().enumerate() {
    if !dom_pre.contains(&bi) && !loop_set.contains(&bi) {
      continue;
    }
    for (ii, inst) in bb.insts.iter().enumerate() {
      if loop_set.contains(&bi) {
        for d in inst_defs(inst) {
          loop_defs.entry(d).or_default().push((bi, ii));
        }
      }
      if let Some((d, cv)) = ConstVal::from_inst(inst) {
        let u = match cv {
          ConstVal::Usize(v) | ConstVal::U64(v) => Some(v),
          ConstVal::U32(v) => Some(v as u64),
          ConstVal::I64(v) if v >= 0 => Some(v as u64),
          ConstVal::I32(v) if v >= 0 => Some(v as u64),
          _ => None,
        };
        if let Some(val) = u {
          const_u64.insert(d, val);
        } else {
          const_u64.remove(&d);
        }
      }
    }
  }

  let unwrap_copy = |mut l: LocalId| -> LocalId {
    for _ in 0..8 {
      if let Some(defs) = loop_defs.get(&l)
        && defs.len() == 1
        && let IrInst::Copy { src, .. } = func.blocks[defs[0].0].insts[defs[0].1]
      {
        l = src;
        continue;
      }
      break;
    }
    l
  };

  let core = unwrap_copy(idx);
  if core == iv {
    return Some((IndexRangeForm::Direct, None));
  }
  let defs = loop_defs.get(&core)?;
  if defs.len() != 1 {
    return None;
  }
  let (bi, ii) = defs[0];
  match func.blocks[bi].insts[ii] {
    IrInst::BinOp {
      op: IrBinOp::Add,
      operand_ty,
      lhs,
      rhs,
      ..
    } if matches!(operand_ty, IrType::Usize | IrType::U64 | IrType::U32) => {
      let wrap_site = matches!(operand_ty, IrType::Usize | IrType::U64).then_some((bi, ii));
      if unwrap_copy(lhs) == iv
        && let Some(&c) = const_u64.get(&rhs)
      {
        return Some((IndexRangeForm::AddConst(c), wrap_site));
      }
      if unwrap_copy(rhs) == iv
        && let Some(&c) = const_u64.get(&lhs)
      {
        return Some((IndexRangeForm::AddConst(c), wrap_site));
      }
      None
    }
    IrInst::BinOp {
      op: IrBinOp::Sub,
      operand_ty,
      lhs,
      rhs,
      ..
    } if matches!(operand_ty, IrType::Usize | IrType::U64)
      && unwrap_copy(rhs) == iv
      && !loop_defs.contains_key(&lhs)
      && (func.params.iter().any(|(l, _, _)| *l == lhs)
        || dom_pre.iter().any(|&bi| func.blocks[bi].insts.iter().any(|i| inst_defs(i).contains(&lhs)))) =>
    {
      Some((IndexRangeForm::SubFromInv(lhs), Some((bi, ii))))
    }
    _ => None,
  }
}

/// Pre-RC inner scalar-`Vec` loop versioning pass:
const RANGE_OVF_GUARD_MAX: u64 = 0x7FFF_FFFF;
const RANGE_OVF_MAX_INVARIANTS: usize = 4;

/// Computes checked `Usize | U64` `Add`/`Mul` sites inside `loop_set` that are provably
/// overflow-free (`<= u64::MAX`, evaluated in `u128`) under unsigned preheader guards
/// `val <= RANGE_OVF_GUARD_MAX` (`0x7FFF_FFFF`).
///
/// Returns `(wrap_sites, guard_locals)` where `guard_locals` lists only the invariants/bound
/// actually required by the proven non-latch sites (preserving minimal guards on unrelated loops).
fn collect_u128_range_overflow_sites(
  func: &IrFunction,
  dom: &[HashSet<usize>],
  pre_idx: usize,
  loop_set: &HashSet<usize>,
  iv_shape: &LoopIvShape,
) -> (Vec<(usize, usize)>, Vec<LocalId>) {
  let (iv, iv_ty, bound_local, iv_is_inclusive, iv_is_pretested) = match *iv_shape {
    LoopIvShape::PreTested {
      iv,
      iv_ty,
      bound,
      inclusive,
      signed,
    } => {
      if signed || !matches!(iv_ty, IrType::Usize | IrType::U64) {
        return (Vec::new(), Vec::new());
      }
      (iv, iv_ty, bound, inclusive, true)
    }
    LoopIvShape::PostTestedStepBy { iv, iv_ty, limit, .. } => {
      if !matches!(iv_ty, IrType::Usize | IrType::U64) {
        return (Vec::new(), Vec::new());
      }
      (iv, iv_ty, limit, true, false)
    }
  };

  let mut sorted_bis: Vec<usize> = loop_set.iter().copied().collect();
  sorted_bis.sort_by_key(|&bi| func.blocks[bi].id.0);

  // Collect single-def map inside `loop_set`.
  let mut loop_defs: HashMap<LocalId, Vec<(usize, usize)>> = HashMap::new();
  for &bi in &sorted_bis {
    for (ii, inst) in func.blocks[bi].insts.iter().enumerate() {
      for d in inst_defs(inst) {
        loop_defs.entry(d).or_default().push((bi, ii));
      }
    }
  }

  // Collect constant `u64` values dominating `pre_idx` (and not redefined in loop) or inside loop.
  let mut const_u64: HashMap<LocalId, u64> = HashMap::new();
  for (bi, bb) in func.blocks.iter().enumerate() {
    if !dom[pre_idx].contains(&bi) && !loop_set.contains(&bi) {
      continue;
    }
    for inst in &bb.insts {
      if let Some((d, cv)) = ConstVal::from_inst(inst) {
        if !loop_set.contains(&bi) && loop_defs.contains_key(&d) {
          continue;
        }
        if loop_set.contains(&bi) && loop_defs.get(&d).is_some_and(|v| v.len() != 1) {
          continue;
        }
        let u = match cv {
          ConstVal::Usize(v) | ConstVal::U64(v) => Some(v),
          ConstVal::U32(v) => Some(v as u64),
          _ => None,
        };
        if let Some(val) = u {
          const_u64.insert(d, val);
        }
      }
    }
  }

  let is_u64_ty = |l: LocalId| -> bool { matches!(func.locals.get(l.0 as usize).copied(), Some(IrType::Usize | IrType::U64)) };

  // Guard slot 0 is reserved for `bound_local <= RANGE_OVF_GUARD_MAX` (unless constant <= GUARD_MAX).
  let mut guard_locals: Vec<LocalId> = vec![bound_local];
  let bound_is_small_const = const_u64.get(&bound_local).is_some_and(|&c| c <= RANGE_OVF_GUARD_MAX);
  let bound_mask: u8 = if bound_is_small_const { 0 } else { 1 };
  let iv_hi: u128 = if let Some(&c) = const_u64.get(&bound_local)
    && c <= RANGE_OVF_GUARD_MAX
  {
    if iv_is_inclusive { c as u128 } else { c.saturating_sub(1) as u128 }
  } else if iv_is_inclusive {
    RANGE_OVF_GUARD_MAX as u128
  } else {
    (RANGE_OVF_GUARD_MAX - 1) as u128
  };

  // Discover up to `RANGE_OVF_MAX_INVARIANTS` loop-invariant `Usize | U64` operands used by
  // unsigned integer arithmetic inside `loop_set`.
  let mut inv_set: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
  let consider_inv = |l: LocalId, set: &mut std::collections::BTreeSet<u32>| {
    if l == iv || l == bound_local || const_u64.contains_key(&l) || loop_defs.contains_key(&l) || !is_u64_ty(l) {
      return;
    }
    if def_dominates_block(func, dom, pre_idx, l) {
      set.insert(l.0);
    }
  };
  for &bi in &sorted_bis {
    for inst in &func.blocks[bi].insts {
      if let IrInst::BinOp {
        op: IrBinOp::Add | IrBinOp::Mul | IrBinOp::Shr | IrBinOp::Lshr | IrBinOp::Div | IrBinOp::Udiv | IrBinOp::BitAnd,
        operand_ty: IrType::Usize | IrType::U64,
        lhs,
        rhs,
        ..
      } = *inst
      {
        consider_inv(lhs, &mut inv_set);
        consider_inv(rhs, &mut inv_set);
      }
    }
  }
  let mut inv_mask_map: HashMap<LocalId, u8> = HashMap::new();
  for raw_id in inv_set.into_iter().take(RANGE_OVF_MAX_INVARIANTS) {
    let lid = LocalId(raw_id);
    let bit = guard_locals.len();
    guard_locals.push(lid);
    inv_mask_map.insert(lid, 1u8 << bit);
  }

  // Map LocalId -> (upper_bound_u128, required_guard_mask).
  let mut known: HashMap<LocalId, (u128, u8)> = HashMap::new();
  for (&l, &c) in &const_u64 {
    known.insert(l, (c as u128, 0));
  }
  if matches!(iv_ty, IrType::Usize | IrType::U64) {
    known.insert(iv, (iv_hi, bound_mask));
  }
  for (&lid, &mask) in &inv_mask_map {
    known.insert(lid, (RANGE_OVF_GUARD_MAX as u128, mask));
  }
  if !bound_is_small_const {
    known.insert(bound_local, (RANGE_OVF_GUARD_MAX as u128, bound_mask));
  }

  const U64_MAX_U128: u128 = u64::MAX as u128;
  // Bounded fixed-point propagation inside `loop_set`.
  let mut proven_sites: HashMap<(usize, usize), u8> = HashMap::new();
  let mut latch_site: Option<((usize, usize), u8)> = None;
  for _ in 0..8 {
    let mut changed = false;
    for &bi in &sorted_bis {
      for (ii, inst) in func.blocks[bi].insts.iter().enumerate() {
        match *inst {
          IrInst::Copy { dst, src } => {
            if dst == iv || loop_defs.get(&dst).is_some_and(|v| v.len() != 1) {
              continue;
            }
            if let Some(&entry) = known.get(&src)
              && known.get(&dst) != Some(&entry)
            {
              known.insert(dst, entry);
              changed = true;
            }
          }
          IrInst::IntCast {
            dst,
            src,
            from_ty,
            to_ty,
          } if matches!(to_ty, IrType::Usize | IrType::U64) => {
            if dst == iv || loop_defs.get(&dst).is_some_and(|v| v.len() != 1) {
              continue;
            }
            let entry = match from_ty {
              IrType::U8 => Some((u8::MAX as u128, 0)),
              IrType::U16 => Some((u16::MAX as u128, 0)),
              IrType::U32 => Some((u32::MAX as u128, 0)),
              IrType::Usize | IrType::U64 => known.get(&src).copied(),
              _ => None,
            };
            if let Some(e) = entry
              && known.get(&dst) != Some(&e)
            {
              known.insert(dst, e);
              changed = true;
            }
          }
          IrInst::BinOp {
            dst,
            op,
            operand_ty: IrType::Usize | IrType::U64,
            lhs,
            rhs,
          } => {
            // Allow checking the IV latch `iv = iv + 1` without overwriting `iv`'s header bound.
            let is_iv_latch = dst == iv && iv_is_pretested;
            if !is_iv_latch && loop_defs.get(&dst).is_some_and(|v| v.len() != 1) {
              continue;
            }
            let res = match op {
              IrBinOp::Add => {
                if let (Some(&(ha, ma)), Some(&(hb, mb))) = (known.get(&lhs), known.get(&rhs))
                  && let Some(hi) = ha.checked_add(hb)
                  && hi <= U64_MAX_U128
                {
                  Some((hi, ma | mb, true))
                } else {
                  None
                }
              }
              IrBinOp::Mul => {
                if let (Some(&(ha, ma)), Some(&(hb, mb))) = (known.get(&lhs), known.get(&rhs))
                  && let Some(hi) = ha.checked_mul(hb)
                  && hi <= U64_MAX_U128
                {
                  Some((hi, ma | mb, true))
                } else {
                  None
                }
              }
              IrBinOp::Shr | IrBinOp::Lshr => {
                if let (Some(&(ha, ma)), Some(&shift)) = (known.get(&lhs), const_u64.get(&rhs))
                  && shift < 64
                {
                  Some((ha >> shift, ma, false))
                } else {
                  None
                }
              }
              IrBinOp::Div | IrBinOp::Udiv => {
                if let (Some(&(ha, ma)), Some(&d)) = (known.get(&lhs), const_u64.get(&rhs))
                  && d > 0
                {
                  Some((ha / (d as u128), ma, false))
                } else {
                  None
                }
              }
              IrBinOp::BitAnd => match (known.get(&lhs), const_u64.get(&rhs), known.get(&rhs), const_u64.get(&lhs)) {
                (Some(&(ha, ma)), Some(&mask), _, _) => Some((ha.min(mask as u128), ma, false)),
                (None, Some(&mask), _, _) => Some((mask as u128, 0, false)),
                (_, _, Some(&(hb, mb)), Some(&mask)) => Some((hb.min(mask as u128), mb, false)),
                (_, _, None, Some(&mask)) => Some((mask as u128, 0, false)),
                _ => None,
              },
              _ => None,
            };
            if let Some((hi, mask, is_checked_site)) = res {
              if is_iv_latch {
                if is_checked_site {
                  latch_site = Some(((bi, ii), mask));
                }
              } else {
                if is_checked_site {
                  proven_sites.insert((bi, ii), mask);
                }
                let entry = (hi, mask);
                if known.get(&dst) != Some(&entry) {
                  known.insert(dst, entry);
                  changed = true;
                }
              }
            }
          }
          _ => {}
        }
      }
    }
    if !changed {
      break;
    }
  }

  // Only emit range guards when at least one non-latch checked Add/Mul site is hoisted.
  if proven_sites.is_empty() {
    return (Vec::new(), Vec::new());
  }

  let mut req_mask: u8 = 0;
  let mut sites: Vec<(usize, usize)> = Vec::with_capacity(proven_sites.len() + 1);
  let mut sorted_sites: Vec<((usize, usize), u8)> = proven_sites.into_iter().collect();
  sorted_sites.sort_by_key(|&(pos, _)| pos);
  for (pos, mask) in sorted_sites {
    sites.push(pos);
    req_mask |= mask;
  }
  // Include the IV latch too if its guard bit is already required by `req_mask` (or zero-cost).
  if let Some((lpos, lmask)) = latch_site
    && (lmask & !req_mask) == 0
  {
    sites.push(lpos);
  }

  let mut needed_guards: Vec<LocalId> = Vec::new();
  for (bit, &gl) in guard_locals.iter().enumerate() {
    if (req_mask & (1u8 << bit)) != 0 {
      needed_guards.push(gl);
    }
  }
  (sites, needed_guards)
}

///
/// For each eligible inner leaf natural loop whose `Vec` accesses are all static non-RC scalars:
/// - Emits a short-circuiting preheader guard checking (all bounds in 64-bit unsigned `u64`!):
///   1. Loop is non-empty (and signed lower bound `start >= 0` when `iv` is signed),
///   2. `rc == 1` (`RcIsUnique`) for every mutated `Vec` family `M`,
///   3. `M != R` pointer-inequality for every mutated family `M` and every other family `R`
///      (unless statically proven distinct fresh allocations),
///   4. Overflow-free `max_idx_u64 < len_u64` for every family (preventing Wasm `i32.wrap_i64`
///      wraparound and excluding `len == 0` / `data_ptr == NULL`).
/// - On guard pass, enters a `fast_pre` block that loads `data_ptr` once per family (`VecDataPtr`)
///   and runs a cloned fast loop using `VecGetUnchecked`/`VecSetUnchecked`.
/// - On guard fail, jumps directly to the unmodified original slow loop (preserving exact CoW,
///   `rc != 1`, Native no-op, and Wasm OOB trap semantics).
pub fn version_scalar_vec_loops(module: &mut IrModule) {
  for func in &mut module.functions {
    let has_candidate = func.blocks.iter().any(|bb| {
      bb.insts.iter().any(|i| match i {
        IrInst::VecGetRaw { elem_ty, .. } | IrInst::VecSet { elem_ty, .. } => elem_ty.is_static_scalar_vec_elem(),
        _ => false,
      })
    });
    if !has_candidate {
      continue;
    }

    let mut processed_headers: HashSet<BlockId> = HashSet::new();
    loop {
      let cfg = compute_cfg_and_natural_loops(func);
      let all_headers: HashSet<usize> = cfg.loops_by_header.keys().copied().collect();

      // Select inner leaf loops only, sorted deterministically by BlockId.
      let mut candidates: Vec<(usize, HashSet<usize>)> = cfg
        .loops_by_header
        .iter()
        .filter(|&(&h, body)| {
          !processed_headers.contains(&func.blocks[h].id) && !all_headers.iter().any(|&h2| h2 != h && body.contains(&h2))
        })
        .map(|(&h, body)| (h, body.clone()))
        .collect();
      candidates.sort_by_key(|(h, _)| func.blocks[*h].id.0);

      let mut did_version = false;
      for (h, loop_set) in candidates {
        let h_id = func.blocks[h].id;
        // Bound code bloat.
        let total_insts: usize = loop_set.iter().map(|&bi| func.blocks[bi].insts.len()).sum();
        if loop_set.len() > 16 || total_insts > 128 {
          continue;
        }
        // Require single outside predecessor.
        let outside_preds: Vec<usize> =
          cfg.preds[h].iter().copied().filter(|p| cfg.reachable[*p] && !loop_set.contains(p)).collect();
        if outside_preds.len() != 1 {
          continue;
        }
        let pre_idx = outside_preds[0];
        let pre_is_step_by_branch = match func.blocks[pre_idx].term {
          Terminator::Jump { target } if target == h_id => false,
          Terminator::Branch { then_bb, else_bb, .. } if then_bb == h_id && else_bb != h_id => true,
          _ => continue,
        };

        // Require all instructions inside `loop_set` to be safe/pure/static-scalar Vec ops.
        let mut has_vec_op = false;
        let mut loop_ok = true;
        for &bi in &loop_set {
          for inst in &func.blocks[bi].insts {
            if !is_inst_allowed_in_versioned_loop(inst) {
              loop_ok = false;
              break;
            }
            if matches!(inst, IrInst::VecGetRaw { .. } | IrInst::VecSet { .. }) {
              has_vec_op = true;
            }
          }
          if !loop_ok {
            break;
          }
          if matches!(
            func.blocks[bi].term,
            Terminator::Return { .. } | Terminator::ReturnMulti { .. }
          ) {
            loop_ok = false;
            break;
          }
        }
        if !loop_ok || !has_vec_op {
          continue;
        }

        // Analyze induction variable and bounds.
        let Some(iv_shape) = analyze_loop_iv(func, &cfg, pre_idx, pre_is_step_by_branch, h, &loop_set) else {
          continue;
        };
        let iv = match iv_shape {
          LoopIvShape::PreTested { iv, .. } | LoopIvShape::PostTestedStepBy { iv, .. } => iv,
        };

        // Build closed Vec families inside `loop_set`.
        let mut vec_locals_seed: Vec<LocalId> = Vec::new();
        for &bi in &loop_set {
          for inst in &func.blocks[bi].insts {
            match *inst {
              IrInst::VecGetRaw { vec, .. } => {
                if !vec_locals_seed.contains(&vec) {
                  vec_locals_seed.push(vec);
                }
              }
              IrInst::VecSet { dst, vec, .. } => {
                if !vec_locals_seed.contains(&vec) {
                  vec_locals_seed.push(vec);
                }
                if !vec_locals_seed.contains(&dst) {
                  vec_locals_seed.push(dst);
                }
              }
              _ => {}
            }
          }
        }
        let mut assigned: HashSet<LocalId> = HashSet::new();
        let mut families: Vec<ScalarVecFamily> = Vec::new();
        let mut families_ok = true;
        for seed in vec_locals_seed {
          if assigned.contains(&seed) {
            continue;
          }
          let mut fam: HashSet<LocalId> = HashSet::from([seed]);
          let mut grow = true;
          while grow {
            grow = false;
            for &bi in &loop_set {
              for inst in &func.blocks[bi].insts {
                match *inst {
                  IrInst::Copy { dst, src } | IrInst::VecSet { dst, vec: src, .. } => {
                    if fam.contains(&dst) || fam.contains(&src) {
                      grow |= fam.insert(dst);
                      grow |= fam.insert(src);
                    }
                  }
                  _ => {}
                }
              }
            }
          }
          if fam.iter().any(|l| func.locals.get(l.0 as usize).copied() != Some(IrType::VecPtr)) {
            families_ok = false;
            break;
          }
          let mut is_mutated = false;
          let mut elem_ty: Option<IrType> = None;
          let mut access_indices: Vec<LocalId> = Vec::new();
          for &bi in &loop_set {
            for inst in &func.blocks[bi].insts {
              let defs = inst_defs(inst);
              let uses = inst_uses(inst);
              let touches = defs.iter().any(|l| fam.contains(l)) || uses.iter().any(|l| fam.contains(l));
              if !touches {
                continue;
              }
              match *inst {
                IrInst::Copy { dst, src } if fam.contains(&dst) && fam.contains(&src) => {}
                IrInst::VecGetRaw {
                  dst,
                  vec,
                  index,
                  elem_ty: et,
                  ..
                } if fam.contains(&vec) && !fam.contains(&dst) && !fam.contains(&index) => {
                  if elem_ty.is_some() && elem_ty != Some(et) {
                    families_ok = false;
                    break;
                  }
                  elem_ty = Some(et);
                  access_indices.push(index);
                }
                IrInst::VecSet {
                  dst,
                  vec,
                  index,
                  val,
                  elem_ty: et,
                  ..
                } if fam.contains(&dst) && fam.contains(&vec) && !fam.contains(&index) && !fam.contains(&val) => {
                  if elem_ty.is_some() && elem_ty != Some(et) {
                    families_ok = false;
                    break;
                  }
                  elem_ty = Some(et);
                  is_mutated = true;
                  access_indices.push(index);
                }
                IrInst::VecLen { dst, vec } if fam.contains(&vec) && !fam.contains(&dst) => {}
                _ => {
                  families_ok = false;
                  break;
                }
              }
            }
            if !families_ok {
              break;
            }
            let mut term_uses_fam = false;
            let mut tcopy = func.blocks[bi].term.clone();
            visit_term_uses_mut(&mut tcopy, |l| {
              if fam.contains(l) {
                term_uses_fam = true;
              }
            });
            if term_uses_fam {
              families_ok = false;
              break;
            }
          }
          if !families_ok {
            break;
          }
          // Compute live-in family locals at `h` via backward dataflow inside `loop_set`.
          let mut live_in: HashMap<usize, HashSet<LocalId>> = loop_set.iter().map(|&b| (b, HashSet::new())).collect();
          let mut live_changed = true;
          while live_changed {
            live_changed = false;
            for &bi in &loop_set {
              let mut cur: HashSet<LocalId> = HashSet::new();
              for &si in &cfg.succs[bi] {
                if let Some(s_in) = live_in.get(&si) {
                  cur.extend(s_in.iter().copied());
                }
              }
              for inst in func.blocks[bi].insts.iter().rev() {
                for d in inst_defs(inst) {
                  if fam.contains(&d) {
                    cur.remove(&d);
                  }
                }
                for u in inst_uses(inst) {
                  if fam.contains(&u) {
                    cur.insert(u);
                  }
                }
              }
              let slot = live_in.get_mut(&bi).unwrap();
              if cur != *slot {
                *slot = cur;
                live_changed = true;
              }
            }
          }
          let entry_roots: Vec<LocalId> = live_in[&h].iter().copied().collect();
          if entry_roots.len() != 1 || !def_dominates_block(func, &cfg.dom, pre_idx, entry_roots[0]) {
            families_ok = false;
            break;
          }
          let Some(et) = elem_ty else {
            families_ok = false;
            break;
          };
          assigned.extend(fam.iter().copied());
          families.push(ScalarVecFamily {
            locals: fam,
            root_v: entry_roots[0],
            elem_ty: et,
            is_mutated,
            access_indices,
          });
        }
        if !families_ok || families.is_empty() || families.len() > 4 {
          continue;
        }

        // Classify every access index for every family, collecting proven overflow-free
        // `Usize | U64` `SubFromInv` / `AddConst` sites eligible for wrapping `I64` rewrite
        // inside the fast clone only.
        let mut fam_forms: Vec<Vec<IndexRangeForm>> = Vec::with_capacity(families.len());
        let mut wrap_arith_sites: HashSet<(usize, usize)> = HashSet::new();
        let mut indices_ok = true;
        for fam in &families {
          let mut forms = Vec::with_capacity(fam.access_indices.len());
          for &idx in &fam.access_indices {
            let Some((form, wrap_site)) = classify_index_expr(func, &cfg.dom[pre_idx], &loop_set, iv, idx) else {
              indices_ok = false;
              break;
            };
            if let Some(site) = wrap_site {
              wrap_arith_sites.insert(site);
            }
            forms.push(form);
          }
          if !indices_ok {
            break;
          }
          fam_forms.push(forms);
        }
        if !indices_ok {
          continue;
        }

        // General unsigned range-interval versioning: hoist proven-safe checked `Usize | U64`
        // `Add`/`Mul` overflow checks inside this same fast clone under unsigned `<= 0x7FFF_FFFF`
        // preheader guards (zero extra loop clones, strict IEEE FP & slow-loop traps preserved).
        let (range_wrap_sites, range_guard_locals) =
          collect_u128_range_overflow_sites(func, &cfg.dom, pre_idx, &loop_set, &iv_shape);
        for site in range_wrap_sites {
          wrap_arith_sites.insert(site);
        }

        // Helper to allocate locals and emit short-circuiting guard blocks jumping to `h_id` on failure.
        let next_bid = func.blocks.iter().map(|b| b.id.0).max().unwrap_or(0) + 1;
        let new_local = |locals: &mut Vec<IrType>, ty: IrType| -> LocalId {
          let id = LocalId(locals.len() as u32);
          locals.push(ty);
          id
        };
        let mut guard_blocks: Vec<BasicBlock> = Vec::new();
        let first_guard_bid = BlockId(next_bid);

        // We reserve guard block IDs sequentially: emit conditions into a single chain where
        // every check either continues to the next check or branches to `h_id` (slow loop).
        let mut checks: Vec<(Vec<IrInst>, LocalId)> = Vec::new();

        // 1. Uniqueness check (`rc == 1`) for every mutated family M.
        for fam in &families {
          if fam.is_mutated {
            let c = new_local(&mut func.locals, IrType::Bool);
            checks.push((vec![IrInst::RcIsUnique { dst: c, ptr: fam.root_v }], c));
          }
        }

        // 2. Generalized alias exclusion (`M != R`) for every mutated family M and every other family R
        //    unless statically proven distinct fresh allocations.
        for (i, fm) in families.iter().enumerate() {
          if !fm.is_mutated {
            continue;
          }
          for (j, fr) in families.iter().enumerate() {
            if i == j {
              continue;
            }
            if is_distinct_fresh_vec_alloc(func, &cfg.dom, pre_idx, fm.root_v, fr.root_v) {
              continue;
            }
            let c = new_local(&mut func.locals, IrType::Bool);
            checks.push((
              vec![IrInst::BinOp {
                dst: c,
                op: IrBinOp::Ne,
                operand_ty: IrType::VecPtr,
                lhs: fm.root_v,
                rhs: fr.root_v,
              }],
              c,
            ));
          }
        }

        // 3. Empty-loop, signed lower-bound (`start >= 0`), and 64-bit unsigned (`u64`) bounds guards.
        let widen_to_u64 = |insts: &mut Vec<IrInst>, locals: &mut Vec<IrType>, val: LocalId, ty: IrType| -> LocalId {
          if matches!(ty, IrType::Usize | IrType::U64) {
            val
          } else {
            let w = new_local(locals, IrType::Usize);
            insts.push(IrInst::IntCast {
              dst: w,
              src: val,
              from_ty: ty,
              to_ty: IrType::Usize,
            });
            w
          }
        };

        let (start_u64, last_u64, mut pre_bound_insts) = match iv_shape {
          LoopIvShape::PreTested {
            iv: start_l,
            iv_ty,
            bound,
            inclusive,
            signed,
          } => {
            let mut insts = Vec::new();
            if signed {
              let z = new_local(&mut func.locals, iv_ty);
              let non_neg = new_local(&mut func.locals, IrType::Bool);
              match iv_ty {
                IrType::I32 => insts.push(IrInst::ConstI32 { dst: z, val: 0 }),
                IrType::I64 => insts.push(IrInst::ConstI64 { dst: z, val: 0 }),
                _ => unreachable!(),
              }
              insts.push(IrInst::BinOp {
                dst: non_neg,
                op: IrBinOp::Ge,
                operand_ty: iv_ty,
                lhs: start_l,
                rhs: z,
              });
              checks.push((std::mem::take(&mut insts), non_neg));
              // Also require bound >= 0 (if signed) so `u64` widening never wraps negatives.
              let non_neg_b = new_local(&mut func.locals, IrType::Bool);
              checks.push((
                vec![IrInst::BinOp {
                  dst: non_neg_b,
                  op: IrBinOp::Ge,
                  operand_ty: iv_ty,
                  lhs: bound,
                  rhs: z,
                }],
                non_neg_b,
              ));
            }
            let mut s_insts = Vec::new();
            let s_u = widen_to_u64(&mut s_insts, &mut func.locals, start_l, iv_ty);
            let b_u = widen_to_u64(&mut s_insts, &mut func.locals, bound, iv_ty);
            let non_empty = new_local(&mut func.locals, IrType::Bool);
            s_insts.push(IrInst::BinOp {
              dst: non_empty,
              op: if inclusive { IrBinOp::Ule } else { IrBinOp::Ult },
              operand_ty: IrType::Usize,
              lhs: s_u,
              rhs: b_u,
            });
            checks.push((s_insts, non_empty));

            let mut l_insts = Vec::new();
            let last = if inclusive {
              b_u
            } else {
              let one = new_local(&mut func.locals, IrType::Usize);
              let lm1 = new_local(&mut func.locals, IrType::Usize);
              l_insts.push(IrInst::ConstUsize { dst: one, val: 1 });
              l_insts.push(IrInst::BinOp {
                dst: lm1,
                op: IrBinOp::Sub,
                operand_ty: IrType::Usize,
                lhs: b_u,
                rhs: one,
              });
              lm1
            };
            (s_u, last, l_insts)
          }
          LoopIvShape::PostTestedStepBy {
            iv: start_l,
            iv_ty,
            limit,
            step,
            sub_is_i64,
          } => {
            let s_u = start_l;
            let mut insts = Vec::new();
            let z = new_local(&mut func.locals, iv_ty);
            let pos_step = new_local(&mut func.locals, IrType::Bool);
            insts.push(IrInst::ConstUsize { dst: z, val: 0 });
            insts.push(IrInst::BinOp {
              dst: pos_step,
              op: IrBinOp::Ugt,
              operand_ty: IrType::Usize,
              lhs: step,
              rhs: z,
            });
            checks.push((insts, pos_step));
            if sub_is_i64 {
              let max_i64 = new_local(&mut func.locals, IrType::Usize);
              let ok_i64 = new_local(&mut func.locals, IrType::Bool);
              checks.push((
                vec![
                  IrInst::ConstUsize {
                    dst: max_i64,
                    val: i64::MAX as u64,
                  },
                  IrInst::BinOp {
                    dst: ok_i64,
                    op: IrBinOp::Ule,
                    operand_ty: IrType::Usize,
                    lhs: limit,
                    rhs: max_i64,
                  },
                ],
                ok_i64,
              ));
            }
            (s_u, limit, Vec::new())
          }
        };

        for (fi, fam) in families.iter().enumerate() {
          let len_l = new_local(&mut func.locals, IrType::Usize);
          let mut len_insts = std::mem::take(&mut pre_bound_insts);
          len_insts.push(IrInst::VecLen {
            dst: len_l,
            vec: fam.root_v,
          });
          let mut emitted_len = false;
          let mut need_direct = false;
          let mut max_add: Option<u64> = None;
          let mut sub_bases: Vec<LocalId> = Vec::new();
          for form in &fam_forms[fi] {
            match *form {
              IndexRangeForm::Direct => need_direct = true,
              IndexRangeForm::AddConst(c) => {
                max_add = Some(max_add.map_or(c, |m| m.max(c)));
              }
              IndexRangeForm::SubFromInv(b) => {
                if !sub_bases.contains(&b) {
                  sub_bases.push(b);
                }
              }
            }
          }
          if need_direct {
            let c = new_local(&mut func.locals, IrType::Bool);
            let mut ci = if !emitted_len {
              emitted_len = true;
              std::mem::take(&mut len_insts)
            } else {
              Vec::new()
            };
            ci.push(IrInst::BinOp {
              dst: c,
              op: IrBinOp::Ult,
              operand_ty: IrType::Usize,
              lhs: last_u64,
              rhs: len_l,
            });
            checks.push((ci, c));
          }
          if let Some(c_off) = max_add {
            let mut ci = if !emitted_len {
              emitted_len = true;
              std::mem::take(&mut len_insts)
            } else {
              Vec::new()
            };
            let cv = new_local(&mut func.locals, IrType::Usize);
            let len_gt_c = new_local(&mut func.locals, IrType::Bool);
            ci.push(IrInst::ConstUsize { dst: cv, val: c_off });
            ci.push(IrInst::BinOp {
              dst: len_gt_c,
              op: IrBinOp::Ugt,
              operand_ty: IrType::Usize,
              lhs: len_l,
              rhs: cv,
            });
            checks.push((ci, len_gt_c));

            let lim = new_local(&mut func.locals, IrType::Usize);
            let ok = new_local(&mut func.locals, IrType::Bool);
            checks.push((
              vec![
                IrInst::BinOp {
                  dst: lim,
                  op: IrBinOp::Sub,
                  operand_ty: IrType::Usize,
                  lhs: len_l,
                  rhs: cv,
                },
                IrInst::BinOp {
                  dst: ok,
                  op: IrBinOp::Ult,
                  operand_ty: IrType::Usize,
                  lhs: last_u64,
                  rhs: lim,
                },
              ],
              ok,
            ));
          }
          for base in sub_bases {
            let mut ci = if !emitted_len {
              emitted_len = true;
              std::mem::take(&mut len_insts)
            } else {
              Vec::new()
            };
            let no_underflow = new_local(&mut func.locals, IrType::Bool);
            ci.push(IrInst::BinOp {
              dst: no_underflow,
              op: IrBinOp::Ule,
              operand_ty: IrType::Usize,
              lhs: last_u64,
              rhs: base,
            });
            checks.push((ci, no_underflow));

            let diff = new_local(&mut func.locals, IrType::Usize);
            let ok = new_local(&mut func.locals, IrType::Bool);
            checks.push((
              vec![
                IrInst::BinOp {
                  dst: diff,
                  op: IrBinOp::Sub,
                  operand_ty: IrType::Usize,
                  lhs: base,
                  rhs: start_u64,
                },
                IrInst::BinOp {
                  dst: ok,
                  op: IrBinOp::Ult,
                  operand_ty: IrType::Usize,
                  lhs: diff,
                  rhs: len_l,
                },
              ],
              ok,
            ));
          }
        }

        // 4. Unsigned upper-bound guards (`val <= 0x7FFF_FFFF`) for range-interval overflow hoisting.
        for gl in range_guard_locals {
          let g_ty = func.locals[gl.0 as usize];
          let g_max = new_local(&mut func.locals, g_ty);
          let g_ok = new_local(&mut func.locals, IrType::Bool);
          let max_inst = match g_ty {
            IrType::U64 => IrInst::ConstU64 {
              dst: g_max,
              val: RANGE_OVF_GUARD_MAX,
            },
            _ => IrInst::ConstUsize {
              dst: g_max,
              val: RANGE_OVF_GUARD_MAX,
            },
          };
          checks.push((
            vec![
              max_inst,
              IrInst::BinOp {
                dst: g_ok,
                op: IrBinOp::Ule,
                operand_ty: g_ty,
                lhs: gl,
                rhs: g_max,
              },
            ],
            g_ok,
          ));
        }

        // Allocate `fast_pre` and cloned loop block IDs deterministically.
        let fast_pre_bid = BlockId(next_bid + checks.len() as u32);
        let mut sorted_loop_bis: Vec<usize> = loop_set.iter().copied().collect();
        sorted_loop_bis.sort_by_key(|&bi| func.blocks[bi].id.0);
        let mut clone_bid_map: HashMap<BlockId, BlockId> = HashMap::new();
        let mut clone_cursor = fast_pre_bid.0 + 1;
        for &bi in &sorted_loop_bis {
          let old_bid = func.blocks[bi].id;
          clone_bid_map.insert(old_bid, BlockId(clone_cursor));
          clone_cursor += 1;
        }
        let cloned_h_bid = clone_bid_map[&h_id];

        // Emit the guard chain.
        let mut guard_cursor = next_bid;
        let n_checks = checks.len();
        for (idx, (insts, cond)) in checks.into_iter().enumerate() {
          let bid = BlockId(guard_cursor);
          guard_cursor += 1;
          let next_target = if idx + 1 == n_checks { fast_pre_bid } else { BlockId(guard_cursor) };
          let len = insts.len();
          guard_blocks.push(BasicBlock {
            id: bid,
            insts,
            inst_locs: vec![None; len],
            term: Terminator::Branch {
              cond,
              then_bb: next_target,
              else_bb: h_id,
            },
          });
        }

        // Emit `fast_pre` loading `data_ptr` (non-RC `RawPtr`) once per family.
        let mut dp_by_local: HashMap<LocalId, LocalId> = HashMap::new();
        let mut fast_pre_insts = Vec::with_capacity(families.len());
        for fam in &families {
          let dp = new_local(&mut func.locals, IrType::RawPtr);
          fast_pre_insts.push(IrInst::VecDataPtr {
            dst: dp,
            vec: fam.root_v,
            elem_ty: fam.elem_ty,
          });
          for &l in &fam.locals {
            dp_by_local.insert(l, dp);
          }
        }
        let fast_pre_len = fast_pre_insts.len();
        let fast_pre_bb = BasicBlock {
          id: fast_pre_bid,
          insts: fast_pre_insts,
          inst_locs: vec![None; fast_pre_len],
          term: Terminator::Jump { target: cloned_h_bid },
        };

        // Clone loop blocks, rewriting `VecGetRaw`/`VecSet` to unchecked ops, guarded
        // `Usize | U64` `SubFromInv`/`AddConst` arithmetic to wrapping `I64`, and remapping
        // internal edges. The original slow loop stays completely untouched.
        let mut cloned_blocks: Vec<BasicBlock> = Vec::with_capacity(sorted_loop_bis.len());
        for &bi in &sorted_loop_bis {
          let src_bb = &func.blocks[bi];
          let mut new_insts: Vec<IrInst> = Vec::with_capacity(src_bb.insts.len() + 4);
          let mut new_locs: Vec<Option<crate::ir::SourceLocId>> = Vec::with_capacity(src_bb.insts.len() + 4);
          for (ii, inst) in src_bb.insts.iter().enumerate() {
            let loc = src_bb.inst_locs.get(ii).copied().flatten();
            if wrap_arith_sites.contains(&(bi, ii))
              && let IrInst::BinOp {
                dst,
                op: op @ (IrBinOp::Sub | IrBinOp::Add | IrBinOp::Mul),
                operand_ty: ty @ (IrType::Usize | IrType::U64),
                lhs,
                rhs,
              } = *inst
            {
              // Preheader guard already proved `0 <= iv <= base < len` (SubFromInv)
              // or `len > c && last < len - c` (AddConst), so `u64` mod `2^64` matches
              // non-trapping wrapping two's-complement `I64` on both LLVM and Wasm.
              let l64 = new_local(&mut func.locals, IrType::I64);
              let r64 = new_local(&mut func.locals, IrType::I64);
              let res64 = new_local(&mut func.locals, IrType::I64);
              new_insts.push(IrInst::IntCast {
                dst: l64,
                src: lhs,
                from_ty: ty,
                to_ty: IrType::I64,
              });
              new_locs.push(loc);
              new_insts.push(IrInst::IntCast {
                dst: r64,
                src: rhs,
                from_ty: ty,
                to_ty: IrType::I64,
              });
              new_locs.push(loc);
              new_insts.push(IrInst::BinOp {
                dst: res64,
                op,
                operand_ty: IrType::I64,
                lhs: l64,
                rhs: r64,
              });
              new_locs.push(loc);
              new_insts.push(IrInst::IntCast {
                dst,
                src: res64,
                from_ty: IrType::I64,
                to_ty: ty,
              });
              new_locs.push(loc);
              continue;
            }
            let mapped = match *inst {
              IrInst::VecGetRaw {
                dst,
                vec,
                index,
                index_ty,
                elem_ty,
              } => IrInst::VecGetUnchecked {
                dst,
                vec,
                data_ptr: dp_by_local[&vec],
                index,
                index_ty,
                elem_ty,
              },
              IrInst::VecSet {
                dst,
                vec,
                index,
                index_ty,
                val,
                elem_ty,
              } => IrInst::VecSetUnchecked {
                dst,
                vec,
                data_ptr: dp_by_local[&vec],
                index,
                index_ty,
                val,
                elem_ty,
              },
              ref other => other.clone(),
            };
            new_insts.push(mapped);
            new_locs.push(loc);
          }
          let new_term = match &src_bb.term {
            Terminator::Jump { target } => Terminator::Jump {
              target: clone_bid_map.get(target).copied().unwrap_or(*target),
            },
            Terminator::Branch { cond, then_bb, else_bb } => Terminator::Branch {
              cond: *cond,
              then_bb: clone_bid_map.get(then_bb).copied().unwrap_or(*then_bb),
              else_bb: clone_bid_map.get(else_bb).copied().unwrap_or(*else_bb),
            },
            Terminator::Switch {
              scrutinee,
              scrutinee_ty,
              cases,
              default,
            } => Terminator::Switch {
              scrutinee: *scrutinee,
              scrutinee_ty: *scrutinee_ty,
              cases: cases.iter().map(|(v, t)| (*v, clone_bid_map.get(t).copied().unwrap_or(*t))).collect(),
              default: clone_bid_map.get(default).copied().unwrap_or(*default),
            },
            other => other.clone(),
          };
          cloned_blocks.push(BasicBlock {
            id: clone_bid_map[&src_bb.id],
            insts: new_insts,
            inst_locs: new_locs,
            term: new_term,
          });
        }

        // Redirect preheader edge to `first_guard_bid`.
        match &mut func.blocks[pre_idx].term {
          Terminator::Jump { target } if *target == h_id => {
            *target = first_guard_bid;
          }
          Terminator::Branch { then_bb, .. } if *then_bb == h_id => {
            *then_bb = first_guard_bid;
          }
          _ => unreachable!(),
        }

        func.blocks.extend(guard_blocks);
        func.blocks.push(fast_pre_bb);
        func.blocks.extend(cloned_blocks);

        processed_headers.insert(h_id);
        processed_headers.insert(cloned_h_bid);
        did_version = true;
        break; // Recompute CFG/doms before considering remaining loops.
      }

      if !did_version {
        break;
      }
    }
  }
}

/// Conservative pre-RC peephole eliminating spurious `RcInc`/`RcDec` bounces caused by
/// `Copy { dst: new, src: old }` followed immediately by read-only `VecGetRaw`/`VecLen` on `old`
/// (e.g., `count_flips::bb10` and `next_perm::bb4`), and pruning dead `VecPtr` `Copy` assignments
/// (e.g., loop-exit `Copy(27, 31)` in `count_flips::bb11`).
///
/// Safety invariants:
/// - Only rewrites `VecGetRaw`/`VecLen` reads of `old` -> `new` within the same basic block
///   strictly before any redefinition, mutation, consuming op, or call touching anything in the
///   block, and only when `old` has zero remaining uses after the rewritten reads and is not live-out.
/// - Only removes `Copy { dst, src }` when `dst` is strictly dead after the copy (never used before
///   redefinition in the block, not used in terminator, and not live-out).
pub fn forward_copy_vec_reads(module: &mut IrModule) {
  for func in &mut module.functions {
    let n_blocks = func.blocks.len();
    if n_blocks == 0 {
      continue;
    }
    let is_vec = |l: LocalId| func.locals.get(l.0 as usize).copied() == Some(IrType::VecPtr);

    let id_to_idx: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
    for (bi, bb) in func.blocks.iter().enumerate() {
      for s in term_successors(&bb.term) {
        if let Some(&si) = id_to_idx.get(&s)
          && !succs[bi].contains(&si)
        {
          succs[bi].push(si);
        }
      }
    }

    // Backward liveness restricted to `VecPtr` locals.
    let mut live_in: Vec<HashSet<LocalId>> = vec![HashSet::new(); n_blocks];
    let mut live_out: Vec<HashSet<LocalId>> = vec![HashSet::new(); n_blocks];
    let mut changed_live = true;
    while changed_live {
      changed_live = false;
      for bi in (0..n_blocks).rev() {
        let mut out_set: HashSet<LocalId> = HashSet::new();
        for &si in &succs[bi] {
          out_set.extend(live_in[si].iter().copied());
        }
        let mut cur = out_set.clone();
        let mut term = func.blocks[bi].term.clone();
        visit_term_uses_mut(&mut term, |l| {
          if is_vec(*l) {
            cur.insert(*l);
          }
        });
        for inst in func.blocks[bi].insts.iter().rev() {
          for d in inst_defs(inst) {
            cur.remove(&d);
          }
          for u in inst_uses(inst) {
            if is_vec(u) {
              cur.insert(u);
            }
          }
        }
        if out_set != live_out[bi] || cur != live_in[bi] {
          live_out[bi] = out_set;
          live_in[bi] = cur;
          changed_live = true;
        }
      }
    }

    for bi in 0..n_blocks {
      // 1. Forward `Copy { dst: new, src: old }` into immediate pure VecGetRaw/VecLen reads of `old`.
      let inst_len = func.blocks[bi].insts.len();
      for i in 0..inst_len {
        let IrInst::Copy { dst: new, src: old } = func.blocks[bi].insts[i] else {
          continue;
        };
        if new == old || !is_vec(old) || !is_vec(new) {
          continue;
        }
        let mut rewrite_sites: Vec<usize> = Vec::new();
        let mut barrier = inst_len;
        for j in (i + 1)..inst_len {
          let inst = &func.blocks[bi].insts[j];
          match *inst {
            IrInst::VecGetRaw { vec, index, .. } if vec == old && index != old && index != new => {
              rewrite_sites.push(j);
            }
            IrInst::VecLen { vec, .. } if vec == old => {
              rewrite_sites.push(j);
            }
            IrInst::Call { .. }
            | IrInst::CallMulti { .. }
            | IrInst::CallIndirect { .. }
            | IrInst::DictCall { .. }
            | IrInst::EffectCall { .. }
            | IrInst::ExternCall { .. }
            | IrInst::HostCall { .. }
            | IrInst::AsyncOffloadCall { .. }
            | IrInst::AsyncTimeoutCall { .. }
            | IrInst::AsyncRaceCall { .. }
            | IrInst::AsyncAllCall { .. }
            | IrInst::ClosureMake { .. } => {
              barrier = j;
              break;
            }
            _ => {
              let defs = inst_defs(inst);
              let uses = inst_uses(inst);
              if defs.contains(&new) || defs.contains(&old) || uses.contains(&new) || uses.contains(&old) {
                barrier = j;
                break;
              }
            }
          }
        }
        if rewrite_sites.is_empty() {
          continue;
        }
        // Verify `old` is strictly dead at `barrier` (not redefined-before-read is checked by
        // scanning forward until redef or end of block).
        let mut old_live_after = false;
        for j in barrier..inst_len {
          let inst = &func.blocks[bi].insts[j];
          if inst_uses(inst).contains(&old) {
            old_live_after = true;
            break;
          }
          if inst_defs(inst).contains(&old) {
            // Redefined before any read -> old value dead!
            break;
          }
          if j + 1 == inst_len && live_out[bi].contains(&old) {
            old_live_after = true;
          }
        }
        if !old_live_after {
          let mut term_uses_old = false;
          let mut tcopy = func.blocks[bi].term.clone();
          visit_term_uses_mut(&mut tcopy, |l| {
            if *l == old {
              term_uses_old = true;
            }
          });
          let redefined_from_barrier = (barrier..inst_len).any(|j| inst_defs(&func.blocks[bi].insts[j]).contains(&old));
          if !redefined_from_barrier && (term_uses_old || live_out[bi].contains(&old)) {
            old_live_after = true;
          }
        }
        if old_live_after {
          continue;
        }
        for j in rewrite_sites {
          match &mut func.blocks[bi].insts[j] {
            IrInst::VecGetRaw { vec, .. } | IrInst::VecLen { vec, .. } if *vec == old => {
              *vec = new;
            }
            _ => unreachable!(),
          }
        }
      }

      // 2. Remove dead `VecPtr` `Copy { dst, src }` assignments (e.g. `count_flips::bb11`).
      let mut live = live_out[bi].clone();
      let mut term = func.blocks[bi].term.clone();
      visit_term_uses_mut(&mut term, |l| {
        if is_vec(*l) {
          live.insert(*l);
        }
      });
      let mut keep = vec![true; func.blocks[bi].insts.len()];
      for i in (0..func.blocks[bi].insts.len()).rev() {
        let inst = &func.blocks[bi].insts[i];
        if let IrInst::Copy { dst, .. } = *inst
          && is_vec(dst)
          && !live.contains(&dst)
        {
          keep[i] = false;
          continue;
        }
        for d in inst_defs(inst) {
          live.remove(&d);
        }
        for u in inst_uses(inst) {
          if is_vec(u) {
            live.insert(u);
          }
        }
      }
      if keep.iter().any(|&k| !k) {
        let old_insts = std::mem::take(&mut func.blocks[bi].insts);
        let old_locs = std::mem::take(&mut func.blocks[bi].inst_locs);
        for (i, (inst, loc)) in old_insts.into_iter().zip(old_locs).enumerate() {
          if keep[i] {
            func.blocks[bi].insts.push(inst);
            func.blocks[bi].inst_locs.push(loc);
          }
        }
      }
    }
  }
}

/// Hoists loop-invariant `SoaEnsureUnique`, `SoaLen`, and deduplicated `SoaColPtr`
/// instructions out of single-header natural loops containing `SoaColLoadSimd` or
/// `SoaColStoreSimd`.
///
/// Conservative preconditions:
/// - Single reachable outside predecessor ending in `Terminator::Jump { target: header }`.
/// - Loop body contains at least one `SoaColLoadSimd` / `SoaColStoreSimd`.
/// - No calls, closures, `RcInc`/`RcDec`, or resizing/mutating `Soa*` ops (`SoaPush`,
///   `SoaSwapRemove`, `SoaColSet`, `SoaMapCol`, `SoaFused*`) anywhere in the loop.
/// - For mutating loops (containing `SoaEnsureUnique`), all `SoaEnsureUnique` ops must belong
///   to one closed `Copy`/`SoaEnsureUnique` family with a single entry local `entry_v`, and
///   no non-family instruction may touch any family local (except `SoaLen` / `SoaColPtr`).
/// - For read-only loops (no `SoaEnsureUnique`), each hoisted `vec` must not be defined
///   inside the loop.
/// - Empty-loop (`0`-iteration) safety: cloning a shared `SoaVec` via `SoaEnsureUnique` in
///   the preheader produces an observationally identical copy with `rc == 1` while leaving
///   the original shared copy untouched.
pub fn hoist_soa_simd_out_of_loops(module: &mut IrModule) -> bool {
  let mut any_changed = false;
  for func in &mut module.functions {
    let has_simd_soa = func
      .blocks
      .iter()
      .any(|bb| bb.insts.iter().any(|i| matches!(i, IrInst::SoaColLoadSimd { .. } | IrInst::SoaColStoreSimd { .. })));
    if !has_simd_soa {
      continue;
    }

    let mut next_alias_domain = 0u32;
    let n_blocks = func.blocks.len();
    if n_blocks == 0 {
      continue;
    }
    let id_to_idx: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
    for (i, bb) in func.blocks.iter().enumerate() {
      for s in term_successors(&bb.term) {
        if let Some(&si) = id_to_idx.get(&s) {
          if !succs[i].contains(&si) {
            succs[i].push(si);
          }
          if !preds[si].contains(&i) {
            preds[si].push(i);
          }
        }
      }
    }
    let mut reachable = vec![false; n_blocks];
    let mut stack = vec![0usize];
    reachable[0] = true;
    while let Some(u) = stack.pop() {
      for &v in &succs[u] {
        if !reachable[v] {
          reachable[v] = true;
          stack.push(v);
        }
      }
    }
    let all_reach: HashSet<usize> = (0..n_blocks).filter(|&i| reachable[i]).collect();
    let mut dom: Vec<HashSet<usize>> = (0..n_blocks)
      .map(|i| {
        if i == 0 {
          HashSet::from([0])
        } else if reachable[i] {
          all_reach.clone()
        } else {
          HashSet::new()
        }
      })
      .collect();
    let mut dom_changed = true;
    while dom_changed {
      dom_changed = false;
      for b in 1..n_blocks {
        if !reachable[b] {
          continue;
        }
        let r_preds: Vec<usize> = preds[b].iter().copied().filter(|&p| reachable[p]).collect();
        if r_preds.is_empty() {
          continue;
        }
        let mut new_d = dom[r_preds[0]].clone();
        for &p in &r_preds[1..] {
          new_d.retain(|x| dom[p].contains(x));
        }
        new_d.insert(b);
        if new_d != dom[b] {
          dom[b] = new_d;
          dom_changed = true;
        }
      }
    }

    let mut loops_by_header: HashMap<usize, HashSet<usize>> = HashMap::new();
    for u in 0..n_blocks {
      if !reachable[u] {
        continue;
      }
      for &h in &succs[u] {
        if dom[u].contains(&h) {
          let entry = loops_by_header.entry(h).or_default();
          entry.insert(h);
          let mut work = Vec::new();
          if entry.insert(u) {
            work.push(u);
          }
          while let Some(cur) = work.pop() {
            for &p in &preds[cur] {
              if reachable[p] && entry.insert(p) {
                work.push(p);
              }
            }
          }
        }
      }
    }

    // Innermost loops first so inner SIMD loops hoist cleanly before outer loops.
    let mut sorted_loops: Vec<(usize, HashSet<usize>)> = loops_by_header.into_iter().collect();
    sorted_loops.sort_by(|a, b| a.1.len().cmp(&b.1.len()).then_with(|| func.blocks[a.0].id.0.cmp(&func.blocks[b.0].id.0)));

    for (h, loop_set) in sorted_loops {
      let h_id = func.blocks[h].id;
      let outside_preds: Vec<usize> = preds[h].iter().copied().filter(|p| reachable[*p] && !loop_set.contains(p)).collect();
      if outside_preds.len() != 1 {
        continue;
      }
      let pre_idx = outside_preds[0];
      if !matches!(func.blocks[pre_idx].term, Terminator::Jump { target } if target == h_id) {
        continue;
      }

      let mut has_simd = false;
      let mut disallowed = false;
      let mut ensure_sites: Vec<(usize, usize, LocalId, LocalId)> = Vec::new();
      let mut len_sites: Vec<(usize, usize, LocalId, LocalId)> = Vec::new();
      let mut col_sites: Vec<(usize, usize, LocalId, LocalId, u32)> = Vec::new();
      let mut defs_in_loop: HashSet<LocalId> = HashSet::new();
      for &bi in &loop_set {
        for (ii, inst) in func.blocks[bi].insts.iter().enumerate() {
          for d in inst_defs(inst) {
            defs_in_loop.insert(d);
          }
          match *inst {
            IrInst::SoaColLoadSimd { .. } | IrInst::SoaColStoreSimd { .. } => {
              has_simd = true;
            }
            IrInst::SoaEnsureUnique { dst, vec } => {
              ensure_sites.push((bi, ii, dst, vec));
            }
            IrInst::SoaLen { dst, vec } => {
              len_sites.push((bi, ii, dst, vec));
            }
            IrInst::SoaColPtr { dst, vec, col } => {
              col_sites.push((bi, ii, dst, vec, col));
            }
            IrInst::Call { .. }
            | IrInst::CallMulti { .. }
            | IrInst::CallIndirect { .. }
            | IrInst::DictCall { .. }
            | IrInst::EffectCall { .. }
            | IrInst::ExternCall { .. }
            | IrInst::HostCall { .. }
            | IrInst::AsyncOffloadCall { .. }
            | IrInst::AsyncTimeoutCall { .. }
            | IrInst::AsyncRaceCall { .. }
            | IrInst::ClosureMake { .. }
            | IrInst::RcInc { .. }
            | IrInst::RcDec { .. }
            | IrInst::SoaPush { .. }
            | IrInst::SoaSwapRemove { .. }
            | IrInst::SoaColSet { .. }
            | IrInst::SoaMapCol { .. }
            | IrInst::SoaFusedMapCol { .. }
            | IrInst::SoaFusedFold { .. } => {
              disallowed = true;
              break;
            }
            _ => {}
          }
        }
        if disallowed {
          break;
        }
      }
      if disallowed || !has_simd || (ensure_sites.is_empty() && len_sites.is_empty() && col_sites.is_empty()) {
        continue;
      }

      if !ensure_sites.is_empty() {
        // Build closed Copy / SoaEnsureUnique family starting from `ensure_sites[0]`.
        let mut family: HashSet<LocalId> = HashSet::new();
        family.insert(ensure_sites[0].2);
        family.insert(ensure_sites[0].3);
        let mut grow = true;
        while grow {
          grow = false;
          for &bi in &loop_set {
            for inst in &func.blocks[bi].insts {
              if let IrInst::Copy { dst, src } | IrInst::SoaEnsureUnique { dst, vec: src } = *inst
                && (family.contains(&dst) || family.contains(&src))
              {
                grow |= family.insert(dst);
                grow |= family.insert(src);
              }
            }
          }
        }
        // Every SoaEnsureUnique in the loop must belong to this single family.
        if ensure_sites.iter().any(|(_, _, dst, vec)| !family.contains(dst) || !family.contains(vec)) {
          continue;
        }
        // Reject any disallowed use/def of `family` inside the loop.
        let mut family_ok = true;
        let mut pure_family_defs: HashSet<LocalId> = HashSet::new();
        for &bi in &loop_set {
          for inst in &func.blocks[bi].insts {
            let defs = inst_defs(inst);
            let uses = inst_uses(inst);
            let touches = defs.iter().any(|l| family.contains(l)) || uses.iter().any(|l| family.contains(l));
            if !touches {
              continue;
            }
            match *inst {
              IrInst::Copy { dst, src } if family.contains(&dst) && family.contains(&src) => {
                // Only back-edge reassignment (`src` is an ensured local) or intra-family copy is allowed.
                if defs.len() == 1 {
                  pure_family_defs.insert(dst);
                }
              }
              IrInst::SoaEnsureUnique { dst, vec } if family.contains(&dst) && family.contains(&vec) => {
                pure_family_defs.insert(dst);
              }
              IrInst::SoaLen { dst, vec } if family.contains(&vec) && !family.contains(&dst) => {}
              IrInst::SoaColPtr { dst, vec, .. } if family.contains(&vec) && !family.contains(&dst) => {}
              _ => {
                family_ok = false;
                break;
              }
            }
          }
          if !family_ok {
            break;
          }
        }
        if !family_ok {
          continue;
        }
        // Identify the single entry local defined outside the loop (params or preheader defs).
        let mut outside_defs: HashSet<LocalId> = HashSet::new();
        for &(pid, _, _) in &func.params {
          if family.contains(&pid) {
            outside_defs.insert(pid);
          }
        }
        for (bi, bb) in func.blocks.iter().enumerate() {
          if loop_set.contains(&bi) {
            continue;
          }
          for inst in &bb.insts {
            for d in inst_defs(inst) {
              if family.contains(&d) {
                outside_defs.insert(d);
              }
            }
          }
        }
        // Reject if any family local is a function param (we must not overwrite a caller's alias
        // with `uniq_pre` unless it's strictly a loop-carried local).
        if func.params.iter().any(|(pid, _, _)| family.contains(pid)) {
          continue;
        }
        let mut entry_cands: Vec<LocalId> = outside_defs.into_iter().collect();
        entry_cands.sort_by_key(|l| l.0);
        if entry_cands.len() != 1 {
          continue;
        }
        let entry_v = entry_cands[0];
        let mut uniq_pre_loc = None;
        for &(bi, ii, _, _) in &ensure_sites {
          if uniq_pre_loc.is_none() {
            uniq_pre_loc = func.blocks[bi].inst_locs.get(ii).copied();
          }
        }
        let hoist_loc = uniq_pre_loc.unwrap_or_default();
        let uniq_pre = LocalId(func.locals.len() as u32);
        func.locals.push(IrType::SoaVecPtr);
        let len_pre = if len_sites.iter().any(|(_, _, _, v)| family.contains(v)) {
          let l = LocalId(func.locals.len() as u32);
          func.locals.push(IrType::Usize);
          Some(l)
        } else {
          None
        };
        let mut col_map: HashMap<u32, LocalId> = HashMap::new();
        let mut col_order: Vec<u32> = Vec::new();
        for &(_, _, _, v, col) in &col_sites {
          if family.contains(&v) && !col_map.contains_key(&col) {
            let l = LocalId(func.locals.len() as u32);
            func.locals.push(IrType::SoaColPtr);
            col_map.insert(col, l);
            col_order.push(col);
          }
        }

        // Emit hoisted ops in preheader.
        let pre_bb = &mut func.blocks[pre_idx];
        pre_bb.insts.push(IrInst::SoaEnsureUnique {
          dst: uniq_pre,
          vec: entry_v,
        });
        pre_bb.inst_locs.push(hoist_loc);
        if let Some(lp) = len_pre {
          pre_bb.insts.push(IrInst::SoaLen { dst: lp, vec: uniq_pre });
          pre_bb.inst_locs.push(hoist_loc);
        }
        for col in col_order {
          let cp = col_map[&col];
          pre_bb.insts.push(IrInst::SoaColPtr {
            dst: cp,
            vec: uniq_pre,
            col,
          });
          pre_bb.inst_locs.push(hoist_loc);
        }
        pre_bb.insts.push(IrInst::Copy {
          dst: entry_v,
          src: uniq_pre,
        });
        pre_bb.inst_locs.push(hoist_loc);

        // Replace loop-internal SoaEnsureUnique / SoaLen / SoaColPtr for `family`, and drop
        // redundant loop-internal `Copy { dst, src }` between `family` locals so `entry_v` /
        // `uniq_pre` is no longer loop-carried (eliminating intra-loop `RcInc`/`RcDec` ping-pong).
        let mut repl_map: HashMap<LocalId, LocalId> = HashMap::new();
        for &bi in &loop_set {
          let old_insts = std::mem::take(&mut func.blocks[bi].insts);
          let old_locs = std::mem::take(&mut func.blocks[bi].inst_locs);
          for (inst, loc) in old_insts.into_iter().zip(old_locs) {
            match inst {
              IrInst::SoaEnsureUnique { dst, vec } if family.contains(&dst) && family.contains(&vec) => {
                repl_map.insert(dst, uniq_pre);
              }
              IrInst::Copy { dst, src } if family.contains(&dst) && family.contains(&src) => {
                // Redundant: every `family` local equals `uniq_pre` after preheader hoist.
              }
              IrInst::SoaLen { dst, vec } if family.contains(&vec) => {
                if let Some(lp) = len_pre {
                  repl_map.insert(dst, lp);
                  func.blocks[bi].insts.push(IrInst::Copy { dst, src: lp });
                  func.blocks[bi].inst_locs.push(loc);
                } else {
                  func.blocks[bi].insts.push(inst);
                  func.blocks[bi].inst_locs.push(loc);
                }
              }
              IrInst::SoaColPtr { dst, vec, col } if family.contains(&vec) => {
                if let Some(&cp) = col_map.get(&col) {
                  repl_map.insert(dst, cp);
                  func.blocks[bi].insts.push(IrInst::Copy { dst, src: cp });
                  func.blocks[bi].inst_locs.push(loc);
                } else {
                  func.blocks[bi].insts.push(inst);
                  func.blocks[bi].inst_locs.push(loc);
                }
              }
              other => {
                func.blocks[bi].insts.push(other);
                func.blocks[bi].inst_locs.push(loc);
              }
            }
          }
        }
        // Directly rewrite uses of hoisted `col_ptr` and `len_pre` inside `loop_set` so `rc.rs`'s
        // `raw_ptr_owners` points straight to `uniq_pre` and bounds-check hoisting sees `len_pre`.
        let dom_id = next_alias_domain;
        next_alias_domain += 1;
        let hoisted_col_alias: HashMap<LocalId, (u32, u32)> =
          col_map.iter().map(|(&col, &cp)| (cp, (dom_id, col))).collect();
        if !repl_map.is_empty() || !hoisted_col_alias.is_empty() {
          for &bi in &loop_set {
            for inst in &mut func.blocks[bi].insts {
              match inst {
                IrInst::SoaColLoadSimd {
                  col_ptr, alias_scope, ..
                }
                | IrInst::SoaColStoreSimd {
                  col_ptr, alias_scope, ..
                } => {
                  if let Some(&hoisted) = repl_map.get(col_ptr) {
                    *col_ptr = hoisted;
                  }
                  if let Some(&tag) = hoisted_col_alias.get(col_ptr) {
                    *alias_scope = Some(tag);
                  }
                }
                IrInst::BinOp { lhs, rhs, .. } => {
                  if let Some(&hoisted) = repl_map.get(lhs) {
                    *lhs = hoisted;
                  }
                  if let Some(&hoisted) = repl_map.get(rhs) {
                    *rhs = hoisted;
                  }
                }
                _ => {}
              }
            }
          }
        }
        if let Some(lp) = len_pre {
          let _ = hoist_counted_simd_bounds_checks(
            func,
            h,
            pre_idx,
            &loop_set,
            lp,
            &hoisted_col_alias,
            &preds,
            &id_to_idx,
            &dom,
          );
        }
        let _ = pure_family_defs;
        any_changed = true;
      } else {
        // Read-only SIMD loop (no SoaEnsureUnique): hoist SoaLen & deduplicated SoaColPtr
        // for any `SoaVecPtr` that is loop-invariant (not defined inside `loop_set`).
        let mut len_map: HashMap<LocalId, LocalId> = HashMap::new();
        let mut len_order: Vec<LocalId> = Vec::new();
        for &(_, _, _, v) in &len_sites {
          if !defs_in_loop.contains(&v) && !len_map.contains_key(&v) {
            let l = LocalId(func.locals.len() as u32);
            func.locals.push(IrType::Usize);
            len_map.insert(v, l);
            len_order.push(v);
          }
        }
        let mut col_map: HashMap<(LocalId, u32), LocalId> = HashMap::new();
        let mut col_order: Vec<(LocalId, u32)> = Vec::new();
        for &(_, _, _, v, col) in &col_sites {
          if !defs_in_loop.contains(&v) && !col_map.contains_key(&(v, col)) {
            let l = LocalId(func.locals.len() as u32);
            func.locals.push(IrType::SoaColPtr);
            col_map.insert((v, col), l);
            col_order.push((v, col));
          }
        }
        if len_order.is_empty() && col_order.is_empty() {
          continue;
        }
        let hoist_loc = func.blocks[pre_idx].inst_locs.last().copied().unwrap_or_default();
        let pre_bb = &mut func.blocks[pre_idx];
        for v in len_order {
          let lp = len_map[&v];
          pre_bb.insts.push(IrInst::SoaLen { dst: lp, vec: v });
          pre_bb.inst_locs.push(hoist_loc);
        }
        for (v, col) in col_order {
          let cp = col_map[&(v, col)];
          pre_bb.insts.push(IrInst::SoaColPtr { dst: cp, vec: v, col });
          pre_bb.inst_locs.push(hoist_loc);
        }
        let mut repl_map: HashMap<LocalId, LocalId> = HashMap::new();
        for &bi in &loop_set {
          let old_insts = std::mem::take(&mut func.blocks[bi].insts);
          let old_locs = std::mem::take(&mut func.blocks[bi].inst_locs);
          for (inst, loc) in old_insts.into_iter().zip(old_locs) {
            match inst {
              IrInst::SoaLen { dst, vec } if len_map.contains_key(&vec) => {
                let lp = len_map[&vec];
                repl_map.insert(dst, lp);
                func.blocks[bi].insts.push(IrInst::Copy { dst, src: lp });
                func.blocks[bi].inst_locs.push(loc);
              }
              IrInst::SoaColPtr { dst, vec, col } if col_map.contains_key(&(vec, col)) => {
                let cp = col_map[&(vec, col)];
                repl_map.insert(dst, cp);
                func.blocks[bi].insts.push(IrInst::Copy { dst, src: cp });
                func.blocks[bi].inst_locs.push(loc);
              }
              other => {
                func.blocks[bi].insts.push(other);
                func.blocks[bi].inst_locs.push(loc);
              }
            }
          }
        }
        let mut base_domains: HashMap<LocalId, u32> = HashMap::new();
        let mut hoisted_col_alias: HashMap<LocalId, (u32, u32)> = HashMap::new();
        for (&(vec, col), &cp) in &col_map {
          let dom_id = *base_domains.entry(vec).or_insert_with(|| {
            let d = next_alias_domain;
            next_alias_domain += 1;
            d
          });
          hoisted_col_alias.insert(cp, (dom_id, col));
        }
        if !repl_map.is_empty() || !hoisted_col_alias.is_empty() {
          for &bi in &loop_set {
            for inst in &mut func.blocks[bi].insts {
              match inst {
                IrInst::SoaColLoadSimd {
                  col_ptr, alias_scope, ..
                }
                | IrInst::SoaColStoreSimd {
                  col_ptr, alias_scope, ..
                } => {
                  if let Some(&hoisted) = repl_map.get(col_ptr) {
                    *col_ptr = hoisted;
                  }
                  if let Some(&tag) = hoisted_col_alias.get(col_ptr) {
                    *alias_scope = Some(tag);
                  }
                }
                IrInst::BinOp { lhs, rhs, .. } => {
                  if let Some(&hoisted) = repl_map.get(lhs) {
                    *lhs = hoisted;
                  }
                  if let Some(&hoisted) = repl_map.get(rhs) {
                    *rhs = hoisted;
                  }
                }
                _ => {}
              }
            }
          }
        }
        if len_map.len() == 1 {
          let lp = *len_map.values().next().unwrap();
          let _ = hoist_counted_simd_bounds_checks(
            func,
            h,
            pre_idx,
            &loop_set,
            lp,
            &hoisted_col_alias,
            &preds,
            &id_to_idx,
            &dom,
          );
        }
        any_changed = true;
      }
    }
  }
  any_changed
}

/// Hoists per-iteration overflow-safe SIMD bounds checks (`idx <= len && len - idx >= width`)
/// out of a counted loop `ci in 0..chunks` when every matched check uses `idx = ci * width`
/// (or `ci << log2(width)`) and `len` is the hoisted preheader length `len_pre`.
///
/// Emits `chunks <= (len_pre >> log2(width))` once in the preheader (always true for
/// `chunks == 0`, trapping via `IrInst::ContractTrap` + `Terminator::Trap` otherwise).
fn hoist_counted_simd_bounds_checks(
  func: &mut IrFunction,
  h: usize,
  pre_idx: usize,
  loop_set: &HashSet<usize>,
  len_pre: LocalId,
  hoisted_col_alias: &HashMap<LocalId, (u32, u32)>,
  preds: &[Vec<usize>],
  id_to_idx: &HashMap<BlockId, usize>,
  dom: &[HashSet<usize>],
) -> bool {
  // 1. Match header condition `ci < chunks` (unsigned `Usize` `Ult`).
  let Terminator::Branch { cond, then_bb, else_bb } = func.blocks[h].term else {
    return false;
  };
  let (Some(&then_idx), Some(&else_idx)) = (id_to_idx.get(&then_bb), id_to_idx.get(&else_bb)) else {
    return false;
  };
  if !loop_set.contains(&then_idx) || loop_set.contains(&else_idx) {
    return false;
  }
  let mut header_cmp = None;
  for inst in &func.blocks[h].insts {
    if let IrInst::BinOp {
      dst,
      op: IrBinOp::Ult,
      operand_ty: IrType::Usize,
      lhs,
      rhs,
    } = *inst
      && dst == cond
    {
      header_cmp = Some((lhs, rhs));
    }
  }
  let Some((ci, chunks)) = header_cmp else {
    return false;
  };

  // Collect constants and trivial Copy origins in preheader dominators + loop for clean matching.
  let pre_dom = match dom.get(pre_idx) {
    Some(d) => d,
    None => return false,
  };
  let mut const_vals: HashMap<LocalId, u64> = HashMap::new();
  let mut defs_in_loop: HashSet<LocalId> = HashSet::new();
  let mut copy_origin_loop: HashMap<LocalId, LocalId> = HashMap::new();
  let mut copy_origin_outside: HashMap<LocalId, LocalId> = HashMap::new();
  let mut ci_outside_defs: Vec<(usize, Option<u64>, Option<LocalId>)> = Vec::new();
  let mut ci_outside_non_trivial = false;
  if func.params.iter().any(|(pid, _, _)| *pid == ci) {
    return false;
  }
  for (bi, bb) in func.blocks.iter().enumerate() {
    if loop_set.contains(&bi) {
      continue;
    }
    let dominates_pre = pre_dom.contains(&bi);
    for inst in &bb.insts {
      for d in inst_defs(inst) {
        if d == ci {
          match *inst {
            IrInst::ConstUsize { val, .. } => ci_outside_defs.push((bi, Some(val), None)),
            IrInst::Copy { src, .. } => ci_outside_defs.push((bi, None, Some(src))),
            _ => ci_outside_non_trivial = true,
          }
        }
      }
      if dominates_pre {
        match *inst {
          IrInst::ConstUsize { dst, val } => {
            const_vals.insert(dst, val);
          }
          IrInst::Copy { dst, src } => {
            copy_origin_outside.insert(dst, src);
          }
          _ => {}
        }
      }
    }
  }
  for &bi in loop_set {
    for inst in &func.blocks[bi].insts {
      for d in inst_defs(inst) {
        defs_in_loop.insert(d);
      }
      match *inst {
        IrInst::ConstUsize { dst, val } => {
          const_vals.insert(dst, val);
        }
        IrInst::Copy { dst, src } => {
          copy_origin_loop.insert(dst, src);
        }
        _ => {}
      }
    }
  }
  if defs_in_loop.contains(&chunks) {
    return false;
  }
  // Verify `ci` is initialized to 0 on a block dominating `pre_idx`, and never given another value outside the loop.
  if ci_outside_non_trivial || ci_outside_defs.is_empty() {
    return false;
  }
  let resolve_outside = |mut l: LocalId| -> LocalId {
    for _ in 0..8 {
      if let Some(&s) = copy_origin_outside.get(&l) {
        l = s;
      } else {
        break;
      }
    }
    l
  };
  let mut ci_zero_dom_found = false;
  for (bi, val_opt, src_opt) in ci_outside_defs {
    let val = if let Some(v) = val_opt {
      Some(v)
    } else if let Some(src) = src_opt {
      let root = resolve_outside(src);
      const_vals.get(&root).copied()
    } else {
      None
    };
    if val != Some(0) {
      return false;
    }
    if pre_dom.contains(&bi) {
      ci_zero_dom_found = true;
    }
  }
  if !ci_zero_dom_found {
    return false;
  }
  // Verify `ci` is only updated via `ci + 1` inside `loop_set` (no arbitrary reassignment/skip).
  let mut ci_update_ok = true;
  let mut ci_defs_count = 0usize;
  let mut ci_family: HashSet<LocalId> = HashSet::from([ci]);
  let mut grow = true;
  while grow {
    grow = false;
    for &bi in loop_set {
      for inst in &func.blocks[bi].insts {
        if let IrInst::Copy { dst, src } = *inst
          && dst == ci
          && src != ci
        {
          // Allow `Copy(ci, next_ci)` only when `next_ci = ci + 1`.
          let mut is_inc = false;
          for &bi2 in loop_set {
            for i2 in &func.blocks[bi2].insts {
              if let IrInst::BinOp {
                dst: d2,
                op: IrBinOp::Add,
                operand_ty: IrType::Usize,
                lhs,
                rhs,
              } = *i2
                && d2 == src
              {
                let is_ci_plus_1 = (lhs == ci && const_vals.get(&rhs).copied() == Some(1))
                  || (rhs == ci && const_vals.get(&lhs).copied() == Some(1));
                if is_ci_plus_1 {
                  is_inc = true;
                }
              }
            }
          }
          if is_inc {
            grow |= ci_family.insert(src);
          } else {
            ci_update_ok = false;
          }
        }
      }
    }
  }
  for &bi in loop_set {
    for inst in &func.blocks[bi].insts {
      for d in inst_defs(inst) {
        if d == ci {
          ci_defs_count += 1;
          match *inst {
            IrInst::BinOp {
              op: IrBinOp::Add,
              operand_ty: IrType::Usize,
              lhs,
              rhs,
              ..
            } if (lhs == ci && const_vals.get(&rhs).copied() == Some(1))
              || (rhs == ci && const_vals.get(&lhs).copied() == Some(1)) => {}
            IrInst::Copy { src, .. } if ci_family.contains(&src) => {}
            _ => {
              ci_update_ok = false;
            }
          }
        }
      }
    }
  }
  if !ci_update_ok || ci_defs_count != 1 {
    return false;
  }

  // Helper: prove `idx` equals `ci * width` (where width is a power of 2 in {2, 4, 8}).
  let mut idx_width_map: HashMap<LocalId, u64> = HashMap::new();
  for &bi in loop_set {
    for inst in &func.blocks[bi].insts {
      match *inst {
        IrInst::BinOp {
          dst,
          op: IrBinOp::Mul,
          operand_ty: IrType::Usize,
          lhs,
          rhs,
        } => {
          let w = if lhs == ci {
            const_vals.get(&rhs).copied()
          } else if rhs == ci {
            const_vals.get(&lhs).copied()
          } else {
            None
          };
          if let Some(w @ (2 | 4 | 8)) = w {
            idx_width_map.insert(dst, w);
          }
        }
        IrInst::BinOp {
          dst,
          op: IrBinOp::Shl,
          operand_ty: IrType::Usize,
          lhs,
          rhs,
        } if lhs == ci => {
          if let Some(sh @ (1 | 2 | 3)) = const_vals.get(&rhs).copied() {
            idx_width_map.insert(dst, 1u64 << sh);
          }
        }
        _ => {}
      }
    }
  }
  let resolve_idx_width = |mut l: LocalId| -> Option<u64> {
    for _ in 0..8 {
      if let Some(&w) = idx_width_map.get(&l) {
        return Some(w);
      }
      if let Some(&s) = copy_origin_loop.get(&l) {
        l = s;
      } else {
        return None;
      }
    }
    None
  };
  let is_len_pre = |mut l: LocalId| -> bool {
    for _ in 0..8 {
      if l == len_pre {
        return true;
      }
      if let Some(&s) = copy_origin_loop.get(&l) {
        l = s;
      } else {
        return false;
      }
    }
    false
  };

  // 2. Match every bounds-check diamond inside `loop_set`.
  //    Pattern:
  //      bb_a: ... idx_le = Ule(idx, len); Branch(idx_le, bb_rem, bb_fail)
  //      bb_rem (single pred bb_a): rem = Sub(len, idx); [w_loc = ConstUsize(width);] in_bounds = Uge(rem, w_loc); Branch(in_bounds, bb_ok, bb_fail)
  //      bb_fail: ContractTrap(msg); Trap
  let mut matched: Vec<(usize, u64, StringId)> = Vec::new();
  for &bb_a in loop_set {
    let Terminator::Branch {
      cond: c_le,
      then_bb: rem_id,
      else_bb: fail_id,
    } = func.blocks[bb_a].term
    else {
      continue;
    };
    let (Some(&bb_rem), Some(&bb_fail)) = (id_to_idx.get(&rem_id), id_to_idx.get(&fail_id)) else {
      continue;
    };
    if !loop_set.contains(&bb_rem) {
      continue;
    }
    if preds[bb_rem].len() != 1 || preds[bb_rem][0] != bb_a {
      continue;
    }
    let Some(idx_local) = func.blocks[bb_a].insts.iter().rev().find_map(|i| match *i {
      IrInst::BinOp {
        dst,
        op: IrBinOp::Ule,
        operand_ty: IrType::Usize,
        lhs,
        rhs,
      } if dst == c_le && is_len_pre(rhs) => Some(lhs),
      _ => None,
    }) else {
      continue;
    };
    let Some(idx_w) = resolve_idx_width(idx_local) else {
      continue;
    };
    let Terminator::Branch {
      cond: c_ge,
      then_bb: _ok_id,
      else_bb: fail_id2,
    } = func.blocks[bb_rem].term
    else {
      continue;
    };
    if fail_id2 != fail_id {
      continue;
    }
    let rem_check_w = (|| -> Option<u64> {
      let mut rem_dst = None;
      let mut ge_w = None;
      for inst in &func.blocks[bb_rem].insts {
        match *inst {
          IrInst::BinOp {
            dst,
            op: IrBinOp::Sub,
            operand_ty: IrType::Usize,
            lhs,
            rhs,
          } if is_len_pre(lhs) && rhs == idx_local => {
            rem_dst = Some(dst);
          }
          IrInst::BinOp {
            dst,
            op: IrBinOp::Uge,
            operand_ty: IrType::Usize,
            lhs,
            rhs,
          } if dst == c_ge && rem_dst == Some(lhs) => {
            ge_w = const_vals.get(&rhs).copied();
          }
          _ => {}
        }
      }
      ge_w
    })();
    if rem_check_w != Some(idx_w) {
      continue;
    }
    let trap_msg = match (&func.blocks[bb_fail].insts[..], &func.blocks[bb_fail].term) {
      ([IrInst::ContractTrap { msg }], Terminator::Trap { .. }) => *msg,
      _ => continue,
    };
    matched.push((bb_a, idx_w, trap_msg));
  }
  if matched.is_empty() {
    return false;
  }

  // 3. Emit one preheader guard per distinct `width` (e.g. `chunks <= (len_pre >> log2(width))`).
  let mut guard_widths: Vec<(u64, StringId)> = Vec::new();
  for &(_, w, msg) in &matched {
    if !guard_widths.iter().any(|(ew, _)| *ew == w) {
      guard_widths.push((w, msg));
    }
  }
  let h_id = func.blocks[h].id;
  let hoist_loc = func.blocks[pre_idx].inst_locs.last().copied().unwrap_or_default();
  let mut cur_pre_idx = pre_idx;
  let mut next_bb_id = func.blocks.iter().map(|b| b.id.0).max().unwrap_or(0) + 1;
  let guard_count = guard_widths.len();

  for (gi, (w, msg)) in guard_widths.into_iter().enumerate() {
    let shift = w.trailing_zeros() as u64;
    let sh_loc = LocalId(func.locals.len() as u32);
    func.locals.push(IrType::Usize);
    let max_chunks = LocalId(func.locals.len() as u32);
    func.locals.push(IrType::Usize);
    let ok = LocalId(func.locals.len() as u32);
    func.locals.push(IrType::Bool);

    let fail_id = BlockId(next_bb_id);
    next_bb_id += 1;
    let cont_id = if gi + 1 == guard_count {
      h_id
    } else {
      let id = BlockId(next_bb_id);
      next_bb_id += 1;
      id
    };

    let pre_bb = &mut func.blocks[cur_pre_idx];
    pre_bb.insts.push(IrInst::ConstUsize { dst: sh_loc, val: shift });
    pre_bb.inst_locs.push(hoist_loc);
    pre_bb.insts.push(IrInst::BinOp {
      dst: max_chunks,
      op: IrBinOp::Lshr,
      operand_ty: IrType::Usize,
      lhs: len_pre,
      rhs: sh_loc,
    });
    pre_bb.inst_locs.push(hoist_loc);
    pre_bb.insts.push(IrInst::BinOp {
      dst: ok,
      op: IrBinOp::Ule,
      operand_ty: IrType::Usize,
      lhs: chunks,
      rhs: max_chunks,
    });
    pre_bb.inst_locs.push(hoist_loc);
    pre_bb.term = Terminator::Branch {
      cond: ok,
      then_bb: cont_id,
      else_bb: fail_id,
    };

    func.blocks.push(BasicBlock {
      id: fail_id,
      inst_locs: vec![hoist_loc],
      insts: vec![IrInst::ContractTrap { msg }],
      term: Terminator::Trap {
        reason: Some("SoaVec SIMD index out of bounds".to_string()),
        loc: hoist_loc,
      },
    });
    if cont_id != h_id {
      func.blocks.push(BasicBlock {
        id: cont_id,
        inst_locs: vec![],
        insts: vec![],
        term: Terminator::Jump { target: h_id },
      });
      cur_pre_idx = func.blocks.len() - 1;
    }
  }

  // 4. Bypass matched per-iteration bounds-check diamonds inside `loop_set`.
  for (bb_a, _, _) in matched {
    let Terminator::Branch { then_bb: rem_id, .. } = func.blocks[bb_a].term else {
      continue;
    };
    let Some(&bb_rem) = id_to_idx.get(&rem_id) else {
      continue;
    };
    let Terminator::Branch { then_bb: ok_id, .. } = func.blocks[bb_rem].term else {
      continue;
    };
    func.blocks[bb_a].term = Terminator::Jump { target: ok_id };
  }

  // 5. Promote proven byte alignment on hoisted `SoaColLoadSimd` / `SoaColStoreSimd`:
  //    `SoaVec` columns are 32 B aligned via `gob_alloc_aligned32`, so `idx = ci * width`
  //    (or `ci << log2(width)`) guarantees 32 B alignment for `f32x8` and 16 B for `f32x4`/`f64x2`.
  for &bi in loop_set {
    for inst in &mut func.blocks[bi].insts {
      match inst {
        IrInst::SoaColLoadSimd {
          col_ptr, idx, ty, align, ..
        }
        | IrInst::SoaColStoreSimd {
          col_ptr, idx, ty, align, ..
        } => {
          if !hoisted_col_alias.contains_key(col_ptr) {
            continue;
          }
          let proven_w = resolve_idx_width(*idx);
          match (*ty, proven_w) {
            (IrType::F32x8, Some(8)) => *align = (*align).max(32),
            (IrType::F32x4, Some(4)) => *align = (*align).max(16),
            (IrType::F64x2, Some(2)) => *align = (*align).max(16),
            _ => {}
          }
        }
        _ => {}
      }
    }
  }
  true
}

#[cfg(test)]
mod soa_simd_hoist_tests {
  use super::*;
  use crate::ir::{IrModule, SourceLocId, StructId};

  fn make_test_module(body_extra: Vec<IrInst>) -> IrModule {
    // Blocks: 0=preheader -> 1=header -> 2=body -> 1 (back-edge), 1 -> 3=exit.
    // Locals:
    //   0: param s (SoaVecPtr)
    //   1: acc (SoaVecPtr)
    //   2: i (Usize)
    //   3: n (Usize)
    //   4: cond (Bool)
    //   5: col_x (SoaColPtr)
    //   6: col_vx_r (SoaColPtr)
    //   7: vx (F32x4)
    //   8: x (F32x4)
    //   9: uniq (SoaVecPtr)
    //  10: len (Usize)
    //  11: col_vx_w (SoaColPtr)
    //  12: one (Usize)
    let locals = vec![
      IrType::SoaVecPtr,
      IrType::SoaVecPtr,
      IrType::Usize,
      IrType::Usize,
      IrType::Bool,
      IrType::SoaColPtr,
      IrType::SoaColPtr,
      IrType::F32x4,
      IrType::F32x4,
      IrType::SoaVecPtr,
      IrType::Usize,
      IrType::SoaColPtr,
      IrType::Usize,
    ];
    let mut body_insts = vec![
      IrInst::SoaColPtr {
        dst: LocalId(5),
        vec: LocalId(1),
        col: 0,
      },
      IrInst::SoaColLoadSimd {
        dst: LocalId(8),
        col_ptr: LocalId(5),
        idx: LocalId(2),
        ty: IrType::F32x4,
        align: 4,
        alias_scope: None,
      },
      IrInst::SoaColPtr {
        dst: LocalId(6),
        vec: LocalId(1),
        col: 2,
      },
      IrInst::SoaColLoadSimd {
        dst: LocalId(7),
        col_ptr: LocalId(6),
        idx: LocalId(2),
        ty: IrType::F32x4,
        align: 4,
        alias_scope: None,
      },
      IrInst::SoaEnsureUnique {
        dst: LocalId(9),
        vec: LocalId(1),
      },
      IrInst::SoaLen {
        dst: LocalId(10),
        vec: LocalId(9),
      },
      IrInst::SoaColPtr {
        dst: LocalId(11),
        vec: LocalId(9),
        col: 2,
      },
      IrInst::SoaColStoreSimd {
        col_ptr: LocalId(11),
        idx: LocalId(2),
        val: LocalId(7),
        ty: IrType::F32x4,
        align: 4,
        alias_scope: None,
      },
      IrInst::Copy {
        dst: LocalId(1),
        src: LocalId(9),
      },
    ];
    body_insts.extend(body_extra);
    body_insts.push(IrInst::ConstUsize {
      dst: LocalId(12),
      val: 1,
    });
    body_insts.push(IrInst::BinOp {
      dst: LocalId(2),
      op: IrBinOp::Add,
      operand_ty: IrType::Usize,
      lhs: LocalId(2),
      rhs: LocalId(12),
    });

    let blocks = vec![
      BasicBlock {
        id: BlockId(0),
        inst_locs: vec![Some(SourceLocId(0)); 3],
        insts: vec![
          IrInst::Copy {
            dst: LocalId(1),
            src: LocalId(0),
          },
          IrInst::ConstUsize { dst: LocalId(2), val: 0 },
          IrInst::ConstUsize {
            dst: LocalId(3),
            val: 10,
          },
        ],
        term: Terminator::Jump { target: BlockId(1) },
      },
      BasicBlock {
        id: BlockId(1),
        inst_locs: vec![Some(SourceLocId(0))],
        insts: vec![IrInst::BinOp {
          dst: LocalId(4),
          op: IrBinOp::Ult,
          operand_ty: IrType::Usize,
          lhs: LocalId(2),
          rhs: LocalId(3),
        }],
        term: Terminator::Branch {
          cond: LocalId(4),
          then_bb: BlockId(2),
          else_bb: BlockId(3),
        },
      },
      BasicBlock {
        id: BlockId(2),
        inst_locs: vec![Some(SourceLocId(0)); body_insts.len()],
        insts: body_insts,
        term: Terminator::Jump { target: BlockId(1) },
      },
      BasicBlock {
        id: BlockId(3),
        inst_locs: vec![],
        insts: vec![],
        term: Terminator::Return { value: Some(LocalId(1)) },
      },
    ];
    let _ = StructId(0);
    IrModule {
      module_name: None,
      source_locs: vec![],
      structs: vec![],
      enums: vec![],
      inline_arrays: vec![],
      dicts: vec![],
      extern_fns: vec![],
      strings: vec![],
      functions: vec![IrFunction {
        id: FuncId(0),
        name: "simd_loop".to_string(),
        params: vec![(LocalId(0), IrType::SoaVecPtr, crate::ir::Ownership::Owned)],
        ret_type: IrType::SoaVecPtr,
        locals,
        blocks,
        effects: FnEffectFlags::empty(),
      }],
      entry_func: Some(FuncId(0)),
      exports: vec![],
      tests: vec![],
      required_runtime_features: Default::default(),
    }
  }

  #[test]
  fn hoists_and_dedups_soa_ensure_unique_len_and_col_ptr() {
    let mut m = make_test_module(vec![]);
    assert!(hoist_soa_simd_out_of_loops(&mut m));
    let f = &m.functions[0];
    let pre = &f.blocks[0].insts;
    let body = &f.blocks[2].insts;

    assert_eq!(pre.iter().filter(|i| matches!(i, IrInst::SoaEnsureUnique { .. })).count(), 1);
    assert_eq!(pre.iter().filter(|i| matches!(i, IrInst::SoaLen { .. })).count(), 1);
    // Col 0 once + col 2 deduplicated to once = 2 total in preheader.
    assert_eq!(pre.iter().filter(|i| matches!(i, IrInst::SoaColPtr { .. })).count(), 2);

    assert_eq!(body.iter().filter(|i| matches!(i, IrInst::SoaEnsureUnique { .. })).count(), 0);
    assert_eq!(body.iter().filter(|i| matches!(i, IrInst::SoaLen { .. })).count(), 0);
    assert_eq!(body.iter().filter(|i| matches!(i, IrInst::SoaColPtr { .. })).count(), 0);
    // Redundant loop-carried Copy(acc, uniq) must also be removed to eliminate intra-loop RC churn.
    assert_eq!(
      body
        .iter()
        .filter(|i| matches!(i, IrInst::Copy { dst, src } if *dst == LocalId(1) && *src == LocalId(9)))
        .count(),
      0
    );
  }

  fn make_counted_bounds_module(mul_factor: u64, use_add: bool) -> IrModule {
    // 0=preheader -> 1=header -> 2=body_check -> 3=rem_check -> 4=ok_body -> 1, {2,3}->5=fail, 1->6=exit
    let locals = vec![
      IrType::SoaVecPtr, // 0: s
      IrType::SoaVecPtr, // 1: acc
      IrType::Usize,     // 2: ci
      IrType::Usize,     // 3: chunks
      IrType::Bool,      // 4: h_cond
      IrType::Usize,     // 5: k (4 or 1)
      IrType::Usize,     // 6: idx
      IrType::Usize,     // 7: len
      IrType::Bool,      // 8: idx_le
      IrType::Usize,     // 9: rem
      IrType::Usize,     // 10: w4
      IrType::Bool,      // 11: in_bounds
      IrType::SoaColPtr, // 12: col_ptr
      IrType::F32x4,     // 13: v
      IrType::SoaVecPtr, // 14: uniq
      IrType::Usize,     // 15: one
      IrType::Usize,     // 16: next_ci
    ];
    let idx_op = if use_add { IrBinOp::Add } else { IrBinOp::Mul };
    let blocks = vec![
      BasicBlock {
        id: BlockId(0),
        inst_locs: vec![Some(SourceLocId(0)); 3],
        insts: vec![
          IrInst::Copy {
            dst: LocalId(1),
            src: LocalId(0),
          },
          IrInst::ConstUsize { dst: LocalId(2), val: 0 },
          IrInst::ConstUsize {
            dst: LocalId(3),
            val: 10,
          },
        ],
        term: Terminator::Jump { target: BlockId(1) },
      },
      BasicBlock {
        id: BlockId(1),
        inst_locs: vec![Some(SourceLocId(0))],
        insts: vec![IrInst::BinOp {
          dst: LocalId(4),
          op: IrBinOp::Ult,
          operand_ty: IrType::Usize,
          lhs: LocalId(2),
          rhs: LocalId(3),
        }],
        term: Terminator::Branch {
          cond: LocalId(4),
          then_bb: BlockId(2),
          else_bb: BlockId(6),
        },
      },
      BasicBlock {
        id: BlockId(2),
        inst_locs: vec![Some(SourceLocId(0)); 4],
        insts: vec![
          IrInst::ConstUsize {
            dst: LocalId(5),
            val: mul_factor,
          },
          IrInst::BinOp {
            dst: LocalId(6),
            op: idx_op,
            operand_ty: IrType::Usize,
            lhs: LocalId(2),
            rhs: LocalId(5),
          },
          IrInst::SoaLen {
            dst: LocalId(7),
            vec: LocalId(1),
          },
          IrInst::BinOp {
            dst: LocalId(8),
            op: IrBinOp::Ule,
            operand_ty: IrType::Usize,
            lhs: LocalId(6),
            rhs: LocalId(7),
          },
        ],
        term: Terminator::Branch {
          cond: LocalId(8),
          then_bb: BlockId(3),
          else_bb: BlockId(5),
        },
      },
      BasicBlock {
        id: BlockId(3),
        inst_locs: vec![Some(SourceLocId(0)); 3],
        insts: vec![
          IrInst::BinOp {
            dst: LocalId(9),
            op: IrBinOp::Sub,
            operand_ty: IrType::Usize,
            lhs: LocalId(7),
            rhs: LocalId(6),
          },
          IrInst::ConstUsize {
            dst: LocalId(10),
            val: 4,
          },
          IrInst::BinOp {
            dst: LocalId(11),
            op: IrBinOp::Uge,
            operand_ty: IrType::Usize,
            lhs: LocalId(9),
            rhs: LocalId(10),
          },
        ],
        term: Terminator::Branch {
          cond: LocalId(11),
          then_bb: BlockId(4),
          else_bb: BlockId(5),
        },
      },
      BasicBlock {
        id: BlockId(4),
        inst_locs: vec![Some(SourceLocId(0)); 8],
        insts: vec![
          IrInst::SoaColPtr {
            dst: LocalId(12),
            vec: LocalId(1),
            col: 0,
          },
          IrInst::SoaColLoadSimd {
            dst: LocalId(13),
            col_ptr: LocalId(12),
            idx: LocalId(6),
            ty: IrType::F32x4,
            align: 4,
            alias_scope: None,
          },
          IrInst::SoaEnsureUnique {
            dst: LocalId(14),
            vec: LocalId(1),
          },
          IrInst::SoaColStoreSimd {
            col_ptr: LocalId(12),
            idx: LocalId(6),
            val: LocalId(13),
            ty: IrType::F32x4,
            align: 4,
            alias_scope: None,
          },
          IrInst::Copy {
            dst: LocalId(1),
            src: LocalId(14),
          },
          IrInst::ConstUsize {
            dst: LocalId(15),
            val: 1,
          },
          IrInst::BinOp {
            dst: LocalId(16),
            op: IrBinOp::Add,
            operand_ty: IrType::Usize,
            lhs: LocalId(2),
            rhs: LocalId(15),
          },
          IrInst::Copy {
            dst: LocalId(2),
            src: LocalId(16),
          },
        ],
        term: Terminator::Jump { target: BlockId(1) },
      },
      BasicBlock {
        id: BlockId(5),
        inst_locs: vec![Some(SourceLocId(0))],
        insts: vec![IrInst::ContractTrap {
          msg: crate::ir::StringId(0),
        }],
        term: Terminator::Trap {
          reason: Some("oob".to_string()),
          loc: Some(SourceLocId(0)),
        },
      },
      BasicBlock {
        id: BlockId(6),
        inst_locs: vec![],
        insts: vec![],
        term: Terminator::Return { value: Some(LocalId(1)) },
      },
    ];
    IrModule {
      module_name: None,
      source_locs: vec![],
      structs: vec![],
      enums: vec![],
      inline_arrays: vec![],
      dicts: vec![],
      extern_fns: vec![],
      strings: vec!["oob".to_string()],
      functions: vec![IrFunction {
        id: FuncId(0),
        name: "counted_simd".to_string(),
        params: vec![(LocalId(0), IrType::SoaVecPtr, crate::ir::Ownership::Owned)],
        ret_type: IrType::SoaVecPtr,
        locals,
        blocks,
        effects: FnEffectFlags::empty(),
      }],
      entry_func: Some(FuncId(0)),
      exports: vec![],
      tests: vec![],
      required_runtime_features: Default::default(),
    }
  }

  #[test]
  fn hoists_bounds_check_for_counted_mul4_loop() {
    let mut m = make_counted_bounds_module(4, false);
    assert!(hoist_soa_simd_out_of_loops(&mut m));
    let f = &m.functions[0];
    // Preheader now checks `chunks <= (len >> 2)` via Branch.
    assert!(f.blocks[0].insts.iter().any(|i| matches!(i, IrInst::BinOp { op: IrBinOp::Lshr, .. })));
    assert!(matches!(f.blocks[0].term, Terminator::Branch { .. }));
    // Per-iteration check block `bb2` now jumps unconditionally to `bb4`.
    assert!(matches!(f.blocks[2].term, Terminator::Jump { target: BlockId(4) }));
    // Proven `idx = ci * 4` on `f32x4` promotes alignment to `16`.
    for inst in &f.blocks[4].insts {
      match *inst {
        IrInst::SoaColLoadSimd { align, alias_scope, .. } | IrInst::SoaColStoreSimd { align, alias_scope, .. } => {
          assert_eq!(align, 16);
          assert!(alias_scope.is_some());
        }
        _ => {}
      }
    }
  }

  #[test]
  fn hoists_bounds_check_for_counted_mul2_f64x2_loop() {
    let mut m = make_counted_bounds_module(2, false);
    let f0 = &mut m.functions[0];
    f0.locals[13] = IrType::F64x2;
    for bb in &mut f0.blocks {
      for inst in &mut bb.insts {
        match inst {
          IrInst::ConstUsize { dst: LocalId(10), val } => *val = 2,
          IrInst::SoaColLoadSimd { ty, align, .. } | IrInst::SoaColStoreSimd { ty, align, .. } => {
            *ty = IrType::F64x2;
            *align = 8;
          }
          _ => {}
        }
      }
    }
    assert!(hoist_soa_simd_out_of_loops(&mut m));
    for inst in &m.functions[0].blocks[4].insts {
      match *inst {
        IrInst::SoaColLoadSimd { align, .. } | IrInst::SoaColStoreSimd { align, .. } => {
          assert_eq!(align, 16);
        }
        _ => {}
      }
    }
  }

  #[test]
  fn hoists_bounds_check_for_counted_mul8_f32x8_loop() {
    let mut m = make_counted_bounds_module(8, false);
    let f0 = &mut m.functions[0];
    f0.locals[13] = IrType::F32x8;
    for bb in &mut f0.blocks {
      for inst in &mut bb.insts {
        match inst {
          IrInst::ConstUsize { dst: LocalId(10), val } => *val = 8,
          IrInst::SoaColLoadSimd { ty, .. } | IrInst::SoaColStoreSimd { ty, .. } => *ty = IrType::F32x8,
          _ => {}
        }
      }
    }
    assert!(hoist_soa_simd_out_of_loops(&mut m));
    let f = &m.functions[0];
    // Preheader now emits `ConstUsize(3)` and `Lshr(len_pre, 3)` for `width = 8`.
    let lshr_rhs = f.blocks[0].insts.iter().find_map(|i| match *i {
      IrInst::BinOp {
        op: IrBinOp::Lshr, rhs, ..
      } => Some(rhs),
      _ => None,
    });
    let rhs = lshr_rhs.expect("expected hoisted Lshr");
    assert!(f.blocks[0].insts.iter().any(|i| matches!(*i, IrInst::ConstUsize { dst, val: 3 } if dst == rhs)));
    assert!(matches!(f.blocks[0].term, Terminator::Branch { .. }));
    assert!(matches!(f.blocks[2].term, Terminator::Jump { target: BlockId(4) }));
    // Proven `idx = ci * 8` on `f32x8` promotes alignment to `32` with alias scope set.
    for inst in &f.blocks[4].insts {
      match *inst {
        IrInst::SoaColLoadSimd { align, alias_scope, .. } | IrInst::SoaColStoreSimd { align, alias_scope, .. } => {
          assert_eq!(align, 32);
          assert!(alias_scope.is_some());
        }
        _ => {}
      }
    }
  }

  #[test]
  fn keeps_bounds_check_for_non_mul_width_index() {
    let mut m = make_counted_bounds_module(1, true);
    assert!(hoist_soa_simd_out_of_loops(&mut m));
    let f = &m.functions[0];
    // Preheader must NOT emit a hoisted Lshr bounds guard.
    assert!(!f.blocks[0].insts.iter().any(|i| matches!(i, IrInst::BinOp { op: IrBinOp::Lshr, .. })));
    // Per-iteration check block `bb2` must retain its Branch to `bb3`/`bb5`.
    assert!(matches!(
      f.blocks[2].term,
      Terminator::Branch {
        then_bb: BlockId(3),
        else_bb: BlockId(5),
        ..
      }
    ));
    // Non-multiple index must keep default scalar alignment (`4`).
    for inst in &f.blocks[4].insts {
      match *inst {
        IrInst::SoaColLoadSimd { align, .. } | IrInst::SoaColStoreSimd { align, .. } => {
          assert_eq!(align, 4);
        }
        _ => {}
      }
    }
  }

  #[test]
  fn skips_hoisting_when_loop_contains_soa_push() {
    let mut m = make_test_module(vec![IrInst::SoaPush {
      dst: LocalId(1),
      vec: LocalId(1),
      vals: vec![],
    }]);
    assert!(!hoist_soa_simd_out_of_loops(&mut m));
    let f = &m.functions[0];
    assert_eq!(
      f.blocks[0].insts.iter().filter(|i| matches!(i, IrInst::SoaEnsureUnique { .. })).count(),
      0
    );
    assert_eq!(
      f.blocks[2].insts.iter().filter(|i| matches!(i, IrInst::SoaEnsureUnique { .. })).count(),
      1
    );
  }
}
