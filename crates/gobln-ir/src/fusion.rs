//! Compile-time Strymonas-style loop fusion for `SoaVec[T]` columns, flat-POD `Vec[T]` buffers,
//! and `i32`/`i64`/`usize` `start..end` / `start..=end` ranges (`zip` + `filter` + `map` + `write_col` / `write_vec` / `fold` / `sum`).
//!
//! All stream descriptor types (`StreamSource`, `StreamOp`, `StreamSink`) exist strictly at
//! compile time during IR lowering and leave zero runtime representation.

use std::collections::{HashMap, HashSet};

use gobln_typeck::{Ty, TypedExpr, TypedExprKind, TypedLambda};

use crate::effects::{self, FnEffectFlags};
use crate::ir::{
  BlockId, FusedBufKind, FusedRange, IrBinOp, IrFunction, IrInst, IrType, LocalId, Ownership, SoaColArg, StructId, Terminator,
};
use crate::lower::FnBuilder;

/// Compile-time-only source descriptor for a fused stream.
#[derive(Debug, Clone)]
pub(crate) enum StreamSource {
  SoaCol {
    vec: LocalId,
    col_idx: u32,
    elem_ty: IrType,
  },
  VecBuf {
    vec: LocalId,
    elem_ty: IrType,
  },
  Range {
    start: LocalId,
    end: LocalId,
    elem_ty: IrType,
    inclusive: bool,
  },
}

/// Compile-time-only operator tree for a fused stream.
#[derive(Debug, Clone)]
pub(crate) enum StreamOp<'a> {
  Source(StreamSource),
  Zip {
    left: Box<StreamOp<'a>>,
    right: Box<StreamOp<'a>>,
  },
  Map {
    input: Box<StreamOp<'a>>,
    body: &'a TypedLambda,
    captures: &'a [(String, Ty)],
  },
  Filter {
    input: Box<StreamOp<'a>>,
    pred: &'a TypedLambda,
    captures: &'a [(String, Ty)],
  },
}

/// Compile-time-only sink descriptor for a fused stream.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) enum StreamSink<'a> {
  WriteSoaCols {
    dst_vec: LocalId,
    dst_cols: Vec<(u32, IrType)>,
  },
  WriteVec {
    dst_vec: LocalId,
    dst_elem_ty: IrType,
  },
  Fold {
    init: LocalId,
    acc_ty: IrType,
    step: &'a TypedLambda,
    captures: &'a [(String, Ty)],
    reassoc: bool,
  },
}

enum StreamStage<'a> {
  Map {
    body: &'a TypedLambda,
    captures: &'a [(String, Ty)],
  },
  Filter {
    pred: &'a TypedLambda,
    captures: &'a [(String, Ty)],
  },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BufKey {
  SoaCol(LocalId, u32),
  VecBuf(LocalId),
}

enum SourceSlot {
  Buffer {
    slot_idx: usize,
    elem_ty: IrType,
    is_vec_buf: bool,
  },
  Range {
    range_idx: usize,
    elem_ty: IrType,
  },
}

/// Collects all `StreamSource` leaves in left-to-right order (matching `|a, b, ...|` params)
/// and stages in inner-to-outer order while verifying linearity (every node has one consumer
/// and no `Map`/`Filter` appears inside a `Zip`).
fn collect_stream_plan<'a>(
  op: &'a StreamOp<'a>,
  sources_out: &mut Vec<StreamSource>,
  stages_out: &mut Vec<StreamStage<'a>>,
) -> bool {
  match op {
    StreamOp::Map { input, body, captures } => {
      if !collect_stream_plan(input, sources_out, stages_out) {
        return false;
      }
      stages_out.push(StreamStage::Map { body, captures });
      true
    }
    StreamOp::Filter { input, pred, captures } => {
      if !collect_stream_plan(input, sources_out, stages_out) {
        return false;
      }
      stages_out.push(StreamStage::Filter { pred, captures });
      true
    }
    StreamOp::Zip { left, right } => {
      if !stages_out.is_empty() {
        return false;
      }
      let mut left_stages = Vec::new();
      let mut right_stages = Vec::new();
      if !collect_stream_plan(left, sources_out, &mut left_stages)
        || !collect_stream_plan(right, sources_out, &mut right_stages)
      {
        return false;
      }
      left_stages.is_empty() && right_stages.is_empty()
    }
    StreamOp::Source(src) => {
      sources_out.push(src.clone());
      true
    }
  }
}

fn build_stream_op<'a>(
  builder: &mut FnBuilder<'_>,
  expr: &'a TypedExpr,
  vec_locals: &mut HashMap<String, LocalId>,
) -> Option<StreamOp<'a>> {
  match &expr.kind {
    TypedExprKind::SoaColAccess { vec, col } => {
      let sid = match &vec.ty {
        Ty::SoaVec(inner) => match &**inner {
          Ty::Struct(id) => StructId(id.0 as u32),
          _ => return None,
        },
        _ => return None,
      };
      let elem_ty = builder.soa_struct_field_ty(sid, *col)?;
      let vec_local = resolve_vec_local(builder, vec, vec_locals)?;
      Some(StreamOp::Source(StreamSource::SoaCol {
        vec: vec_local,
        col_idx: *col,
        elem_ty,
      }))
    }
    TypedExprKind::Range { start, end, inclusive } => {
      let st_ty = builder.lower_ty(&start.ty);
      let en_ty = builder.lower_ty(&end.ty);
      if st_ty != en_ty || !matches!(st_ty, IrType::I32 | IrType::I64 | IrType::Usize) {
        return None;
      }
      let s = builder.lower_expr(start)?;
      let e = builder.lower_expr(end)?;
      Some(StreamOp::Source(StreamSource::Range {
        start: s,
        end: e,
        elem_ty: st_ty,
        inclusive: *inclusive,
      }))
    }
    TypedExprKind::SoaZip { left, right } => {
      let l = build_stream_op(builder, left, vec_locals)?;
      let r = build_stream_op(builder, right, vec_locals)?;
      Some(StreamOp::Zip {
        left: Box::new(l),
        right: Box::new(r),
      })
    }
    TypedExprKind::SoaMap { input, body, captures } => {
      let inp = build_stream_op(builder, input, vec_locals)?;
      Some(StreamOp::Map {
        input: Box::new(inp),
        body,
        captures,
      })
    }
    TypedExprKind::SoaFilter { input, pred, captures } => {
      let inp = build_stream_op(builder, input, vec_locals)?;
      Some(StreamOp::Filter {
        input: Box::new(inp),
        pred,
        captures,
      })
    }
    _ => {
      if let Ty::Vec(elem) = &expr.ty {
        let elem_ty = builder.lower_ty(elem);
        if matches!(
          elem_ty,
          IrType::I32
            | IrType::I64
            | IrType::U8
            | IrType::U16
            | IrType::U32
            | IrType::U64
            | IrType::Usize
            | IrType::F32
            | IrType::F64
            | IrType::Bool
        ) {
          let vec_local = resolve_vec_local(builder, expr, vec_locals)?;
          return Some(StreamOp::Source(StreamSource::VecBuf { vec: vec_local, elem_ty }));
        }
      }
      None
    }
  }
}

fn resolve_vec_local(
  builder: &mut FnBuilder<'_>,
  vec_expr: &TypedExpr,
  vec_locals: &mut HashMap<String, LocalId>,
) -> Option<LocalId> {
  if let TypedExprKind::Var(name) = &vec_expr.kind {
    if let Some(&lid) = vec_locals.get(name) {
      return Some(lid);
    }
    let lid = builder.lookup_var(name);
    vec_locals.insert(name.clone(), lid);
    return Some(lid);
  }
  builder.lower_expr(vec_expr)
}

/// Verifies that every instruction and terminator inside the lowered closure region
/// `[start_bb[start_idx..], ..., end_bb[..end_idx]]` is free of side effects and stays
/// strictly within the region (no jumps before `start_bb`, no `Return`/`Trap`/`Unreachable`).
fn region_insts_are_pure(
  blocks: &[crate::ir::BasicBlock],
  start_bb: BlockId,
  start_idx: usize,
  end_bb: BlockId,
  end_idx: usize,
) -> bool {
  if start_bb == end_bb {
    for inst in &blocks[start_bb.0 as usize].insts[start_idx..end_idx] {
      if effects::inst_local_effect_flags(inst).contains(FnEffectFlags::HAS_SIDE_EFFECT) {
        return false;
      }
    }
    return true;
  }

  let mut visited: HashSet<u32> = HashSet::new();
  let mut work: Vec<BlockId> = vec![start_bb];
  while let Some(bb) = work.pop() {
    if !visited.insert(bb.0) {
      continue;
    }
    let Some(block) = blocks.get(bb.0 as usize) else {
      return false;
    };
    let first = if bb == start_bb { start_idx } else { 0 };
    let last = if bb == end_bb { end_idx } else { block.insts.len() };
    if first > last || last > block.insts.len() {
      return false;
    }
    for inst in &block.insts[first..last] {
      if effects::inst_local_effect_flags(inst).contains(FnEffectFlags::HAS_SIDE_EFFECT) {
        return false;
      }
    }
    if bb == end_bb {
      continue; // `end_bb` is the open merge block; do not bleed past `end_idx`.
    }
    let check_push = |t: BlockId, work: &mut Vec<BlockId>| -> bool {
      if t.0 < start_bb.0 || (t.0 as usize) >= blocks.len() {
        return false;
      }
      work.push(t);
      true
    };
    match &block.term {
      Terminator::Jump { target } => {
        if !check_push(*target, &mut work) {
          return false;
        }
      }
      Terminator::Branch { then_bb, else_bb, .. } => {
        if !check_push(*then_bb, &mut work) || !check_push(*else_bb, &mut work) {
          return false;
        }
      }
      Terminator::Switch { cases, default, .. } => {
        for &(_, t) in cases {
          if !check_push(t, &mut work) {
            return false;
          }
        }
        if !check_push(*default, &mut work) {
          return false;
        }
      }
      Terminator::Return { .. } | Terminator::ReturnMulti { .. } | Terminator::Trap { .. } | Terminator::Unreachable => {
        return false;
      }
    }
  }
  true
}

fn collect_captures(
  builder: &mut FnBuilder<'_>,
  stages: &[StreamStage<'_>],
  extra_captures: &[(String, Ty)],
) -> Vec<(String, LocalId, IrType)> {
  let mut cap_locals: Vec<(String, LocalId, IrType)> = Vec::new();
  let mut seen_caps: HashSet<String> = HashSet::new();
  let mut push_cap = |name: &str, ty: &Ty| {
    if seen_caps.insert(name.to_string()) {
      let lt = builder.lower_ty(ty);
      let l = builder.lookup_var(name);
      cap_locals.push((name.to_string(), l, lt));
    }
  };
  for stage in stages {
    let caps = match stage {
      StreamStage::Map { captures, .. } => *captures,
      StreamStage::Filter { captures, .. } => *captures,
    };
    for (name, ty) in caps {
      push_cap(name, ty);
    }
  }
  for (name, ty) in extra_captures {
    push_cap(name, ty);
  }
  cap_locals
}

fn emit_source_values(
  hfb: &mut FnBuilder<'_>,
  idx: LocalId,
  source_slots: &[SourceSlot],
  col_params: &[LocalId],
  range_start_params: &[LocalId],
) -> Vec<Option<LocalId>> {
  let mut loaded_cols: HashMap<usize, LocalId> = HashMap::new();
  let mut values: Vec<Option<LocalId>> = Vec::with_capacity(source_slots.len());
  for slot in source_slots {
    match *slot {
      SourceSlot::Buffer {
        slot_idx,
        elem_ty,
        is_vec_buf,
      } => {
        if elem_ty == IrType::Unit {
          values.push(None);
          continue;
        }
        let val = *loaded_cols.entry(slot_idx).or_insert_with(|| {
          let l = hfb.new_local(elem_ty);
          hfb.emit(IrInst::SoaColLoad {
            dst: l,
            ptr: col_params[slot_idx],
            index: idx,
            elem_ty,
            is_vec_buf,
          });
          l
        });
        values.push(Some(val));
      }
      SourceSlot::Range { range_idx, elem_ty } => {
        let sum64 = hfb.new_local(IrType::I64);
        hfb.emit(IrInst::BinOp {
          dst: sum64,
          op: IrBinOp::Add,
          operand_ty: IrType::I64,
          lhs: range_start_params[range_idx],
          rhs: idx,
        });
        let val = if elem_ty == IrType::I32 {
          let v32 = hfb.new_local(IrType::I32);
          hfb.emit(IrInst::IntCast {
            dst: v32,
            src: sum64,
            from_ty: IrType::I64,
            to_ty: IrType::I32,
          });
          v32
        } else if elem_ty == IrType::Usize {
          let vu = hfb.new_local(IrType::Usize);
          hfb.emit(IrInst::IntCast {
            dst: vu,
            src: sum64,
            from_ty: IrType::I64,
            to_ty: IrType::Usize,
          });
          vu
        } else {
          sum64
        };
        values.push(Some(val));
      }
    }
  }
  values
}

/// Lowers `SoaWriteCol { stream, dst_vec, dst_cols }` (1..=4 columns) into `IrInst::SoaFusedMapCol`.
pub(crate) fn lower_soa_write_cols(
  builder: &mut FnBuilder<'_>,
  stream_expr: &TypedExpr,
  dst_vec_expr: &TypedExpr,
  dst_col_indices: &[u32],
) -> Option<LocalId> {
  if dst_col_indices.is_empty() || dst_col_indices.len() > 4 {
    return None;
  }
  let mut vec_locals: HashMap<String, LocalId> = HashMap::new();
  let dst_vec = resolve_vec_local(builder, dst_vec_expr, &mut vec_locals)?;
  let dst_sid = match &dst_vec_expr.ty {
    Ty::SoaVec(inner) => match &**inner {
      Ty::Struct(id) => StructId(id.0 as u32),
      _ => return None,
    },
    _ => return None,
  };
  let mut seen = HashSet::new();
  let mut dst_cols = Vec::with_capacity(dst_col_indices.len());
  for &col_idx in dst_col_indices {
    if !seen.insert(col_idx) {
      return None;
    }
    let elem_ty = builder.soa_struct_field_ty(dst_sid, col_idx)?;
    dst_cols.push((col_idx, elem_ty));
  }
  let sink = StreamSink::WriteSoaCols { dst_vec, dst_cols };
  lower_fused_write(builder, stream_expr, sink, vec_locals)
}

/// Lowers `SoaWriteVec { stream, dst_vec, elem_ty }` into `IrInst::SoaFusedMapCol`.
pub(crate) fn lower_soa_write_vec(
  builder: &mut FnBuilder<'_>,
  stream_expr: &TypedExpr,
  dst_vec_expr: &TypedExpr,
  elem_ty: &Ty,
) -> Option<LocalId> {
  let mut vec_locals: HashMap<String, LocalId> = HashMap::new();
  let dst_vec = resolve_vec_local(builder, dst_vec_expr, &mut vec_locals)?;
  let dst_elem_ty = builder.lower_ty(elem_ty);
  let sink = StreamSink::WriteVec { dst_vec, dst_elem_ty };
  lower_fused_write(builder, stream_expr, sink, vec_locals)
}

fn lower_fused_write(
  builder: &mut FnBuilder<'_>,
  stream_expr: &TypedExpr,
  sink: StreamSink<'_>,
  mut vec_locals: HashMap<String, LocalId>,
) -> Option<LocalId> {
  let (dst_kind, sink_vec, sink_cols, dst_ir_ty) = match sink {
    StreamSink::WriteSoaCols { dst_vec, dst_cols } => (FusedBufKind::SoaCol, dst_vec, dst_cols, IrType::SoaVecPtr),
    StreamSink::WriteVec { dst_vec, dst_elem_ty } => (FusedBufKind::VecBuf, dst_vec, vec![(0u32, dst_elem_ty)], IrType::VecPtr),
    StreamSink::Fold { .. } => unreachable!(),
  };

  let op = build_stream_op(builder, stream_expr, &mut vec_locals)?;
  let mut sources = Vec::new();
  let mut stages = Vec::new();
  if !collect_stream_plan(&op, &mut sources, &mut stages)
    || stages.is_empty()
    || sources.is_empty()
    || stages.iter().any(|s| matches!(s, StreamStage::Filter { .. }))
  {
    return None;
  }

  // Deduplicate buffer slots across all K destination columns and sources.
  // Slots `0..K` are always the distinct writable destination columns on `dst_vec` (vec_slot 0).
  // Any source referencing one of those columns shares its non-`readonly` parameter.
  let mut src_vecs: Vec<LocalId> = Vec::new();
  let mut src_vec_kinds: Vec<FusedBufKind> = Vec::new();
  let mut src_vec_slot: HashMap<LocalId, u32> = HashMap::new();
  let mut cols: Vec<SoaColArg> = Vec::with_capacity(sink_cols.len() + sources.len());
  let mut col_lookup: HashMap<BufKey, usize> = HashMap::new();
  for &(col_idx, _ty) in &sink_cols {
    let slot = cols.len();
    cols.push(SoaColArg {
      kind: dst_kind,
      vec_slot: 0,
      col_idx,
      is_writable: true,
      noalias: true,
    });
    let sink_key = match dst_kind {
      FusedBufKind::SoaCol => BufKey::SoaCol(sink_vec, col_idx),
      FusedBufKind::VecBuf => BufKey::VecBuf(sink_vec),
    };
    col_lookup.insert(sink_key, slot);
  }
  let mut ranges: Vec<FusedRange> = Vec::new();

  let mut source_slots: Vec<SourceSlot> = Vec::with_capacity(sources.len());
  for src in &sources {
    match *src {
      StreamSource::SoaCol { vec, col_idx, elem_ty } => {
        let key = BufKey::SoaCol(vec, col_idx);
        let slot_idx = if let Some(&existing) = col_lookup.get(&key) {
          existing
        } else {
          let (vec_slot, noalias) = if dst_kind == FusedBufKind::SoaCol && vec == sink_vec {
            (0u32, true)
          } else {
            let vs = *src_vec_slot.entry(vec).or_insert_with(|| {
              src_vecs.push(vec);
              src_vec_kinds.push(FusedBufKind::SoaCol);
              src_vecs.len() as u32
            });
            (vs, false)
          };
          let idx = cols.len();
          cols.push(SoaColArg {
            kind: FusedBufKind::SoaCol,
            vec_slot,
            col_idx,
            is_writable: false,
            noalias,
          });
          col_lookup.insert(key, idx);
          idx
        };
        source_slots.push(SourceSlot::Buffer {
          slot_idx,
          elem_ty,
          is_vec_buf: false,
        });
      }
      StreamSource::VecBuf { vec, elem_ty } => {
        let key = BufKey::VecBuf(vec);
        let slot_idx = if let Some(&existing) = col_lookup.get(&key) {
          existing
        } else {
          let (vec_slot, noalias) = if dst_kind == FusedBufKind::VecBuf && vec == sink_vec {
            (0u32, true)
          } else {
            let vs = *src_vec_slot.entry(vec).or_insert_with(|| {
              src_vecs.push(vec);
              src_vec_kinds.push(FusedBufKind::VecBuf);
              src_vecs.len() as u32
            });
            (vs, false)
          };
          let idx = cols.len();
          cols.push(SoaColArg {
            kind: FusedBufKind::VecBuf,
            vec_slot,
            col_idx: 0,
            is_writable: false,
            noalias,
          });
          col_lookup.insert(key, idx);
          idx
        };
        source_slots.push(SourceSlot::Buffer {
          slot_idx,
          elem_ty,
          is_vec_buf: true,
        });
      }
      StreamSource::Range {
        start,
        end,
        elem_ty,
        inclusive,
      } => {
        let range_idx = ranges.len();
        ranges.push(FusedRange {
          start,
          end,
          elem_ty,
          inclusive,
        });
        source_slots.push(SourceSlot::Range { range_idx, elem_ty });
      }
    }
  }

  let cap_locals = collect_captures(builder, &stages, &[]);
  let func_id = builder.alloc_extra_func_id();
  let mut hfb = builder.new_child_fn_builder();
  let entry_bb = hfb.new_block();
  hfb.cur_bb = entry_bb;

  let n_param = hfb.new_local(IrType::I64);
  let mut params = vec![(n_param, IrType::I64, Ownership::Owned)];
  let mut col_params = Vec::with_capacity(cols.len());
  for col in &cols {
    let p = hfb.new_local(IrType::SoaColPtr);
    let own = if col.is_writable { Ownership::Owned } else { Ownership::Borrowed };
    params.push((p, IrType::SoaColPtr, own));
    col_params.push(p);
  }
  let mut range_start_params = Vec::with_capacity(ranges.len());
  for _ in &ranges {
    let p = hfb.new_local(IrType::I64);
    params.push((p, IrType::I64, Ownership::Owned));
    range_start_params.push(p);
  }
  for (name, _l, lt) in &cap_locals {
    let p = hfb.new_local(*lt);
    hfb.bind_var(name.clone(), p);
    params.push((p, *lt, Ownership::Borrowed));
  }

  let idx = hfb.new_local(IrType::I64);
  let zero = hfb.new_local(IrType::I64);
  hfb.emit(IrInst::ConstI64 { dst: zero, val: 0 });
  hfb.emit(IrInst::Copy { dst: idx, src: zero });

  let cond_bb = hfb.new_block();
  let body_bb = hfb.new_block();
  let exit_bb = hfb.new_block();
  hfb.terminate(Terminator::Jump { target: cond_bb });

  hfb.cur_bb = cond_bb;
  let cmp = hfb.new_local(IrType::Bool);
  hfb.emit(IrInst::BinOp {
    dst: cmp,
    op: IrBinOp::Lt,
    operand_ty: IrType::I64,
    lhs: idx,
    rhs: n_param,
  });
  hfb.terminate(Terminator::Branch {
    cond: cmp,
    then_bb: body_bb,
    else_bb: exit_bb,
  });

  hfb.cur_bb = body_bb;
  let mut current_vals = emit_source_values(&mut hfb, idx, &source_slots, &col_params, &range_start_params);

  let num_sink_cols = sink_cols.len();
  let last_stage_idx = stages.len() - 1;
  let mut final_store_vals: Vec<Option<LocalId>> = Vec::new();
  for (si, stage) in stages.iter().enumerate() {
    let StreamStage::Map { body, .. } = stage else {
      return None;
    };
    let stage_start_bb = hfb.cur_bb;
    let stage_start_idx = hfb.blocks[stage_start_bb.0 as usize].insts.len();
    hfb.push_scope();
    for (pi, (pname, _)) in body.params.iter().enumerate() {
      if let Some(Some(v)) = current_vals.get(pi) {
        hfb.bind_var(pname.clone(), *v);
      }
    }
    if si == last_stage_idx && num_sink_cols >= 2 {
      if let Some(vals) = hfb.lower_closure_tuple_block(&body.body, num_sink_cols) {
        final_store_vals = vals;
      } else {
        let tup_opt = hfb.lower_closure_block(&body.body);
        if let Some(tup) = tup_opt {
          let tup_ir_ty = hfb.lower_ty(&body.body.ty);
          if let IrType::StructPtr(sid) = tup_ir_ty {
            for (k, &(_, col_ty)) in sink_cols.iter().enumerate() {
              if col_ty == IrType::Unit {
                final_store_vals.push(None);
              } else {
                let d = hfb.new_local(col_ty);
                hfb.emit(IrInst::StructGet {
                  dst: d,
                  base: tup,
                  struct_id: sid,
                  field_idx: k,
                });
                final_store_vals.push(Some(d));
              }
            }
          } else {
            return None;
          }
        }
      }
      current_vals = Vec::new();
    } else {
      let res = hfb.lower_closure_block(&body.body);
      current_vals = vec![res];
    }
    hfb.pop_scope();
    let stage_end_bb = hfb.cur_bb;
    let stage_end_idx = hfb.blocks[stage_end_bb.0 as usize].insts.len();
    if !region_insts_are_pure(&hfb.blocks, stage_start_bb, stage_start_idx, stage_end_bb, stage_end_idx) {
      return None;
    }
  }

  if num_sink_cols == 1 {
    let sink_ty = sink_cols[0].1;
    if sink_ty != IrType::Unit {
      let v = current_vals.into_iter().next().flatten().unwrap_or_else(|| hfb.new_local(sink_ty));
      hfb.emit(IrInst::SoaColStore {
        ptr: col_params[0],
        index: idx,
        val: v,
        elem_ty: sink_ty,
        is_vec_buf: dst_kind == FusedBufKind::VecBuf,
      });
    }
  } else {
    for (k, &(_, sink_ty)) in sink_cols.iter().enumerate() {
      if sink_ty != IrType::Unit {
        let v = final_store_vals.get(k).copied().flatten().unwrap_or_else(|| hfb.new_local(sink_ty));
        hfb.emit(IrInst::SoaColStore {
          ptr: col_params[k],
          index: idx,
          val: v,
          elem_ty: sink_ty,
          is_vec_buf: false,
        });
      }
    }
  }

  let one = hfb.new_local(IrType::I64);
  hfb.emit(IrInst::ConstI64 { dst: one, val: 1 });
  let next = hfb.new_local(IrType::I64);
  hfb.emit(IrInst::IndexAddNuw {
    dst: next,
    lhs: idx,
    rhs: one,
  });
  hfb.emit(IrInst::Copy { dst: idx, src: next });
  hfb.terminate(Terminator::Jump { target: cond_bb });

  hfb.cur_bb = exit_bb;
  hfb.terminate(Terminator::Return { value: None });

  let (locals, blocks) = hfb.into_parts();
  let hfn = IrFunction {
    id: func_id,
    name: format!("__gob_soa_fused_{}", func_id.0),
    params,
    ret_type: IrType::Unit,
    locals,
    blocks,
    effects: FnEffectFlags::empty(),
  };
  builder.push_extra_function(hfn);

  let capture_args: Vec<LocalId> = cap_locals.iter().map(|(_, l, _)| *l).collect();
  let dst = builder.new_local(dst_ir_ty);
  let dst_cols: Vec<u32> = sink_cols.iter().map(|&(c, _)| c).collect();
  builder.emit(IrInst::SoaFusedMapCol {
    dst,
    dst_kind,
    dst_vec: sink_vec,
    dst_cols,
    src_vecs,
    src_vec_kinds,
    cols,
    ranges,
    func: func_id,
    capture_args,
  });
  Some(dst)
}

/// Lowers `SoaFold { stream, init, step, captures }` (and desugared `.sum()`) into a single
/// read-only outlined loop function `__gob_soa_fused_fold_<fid>` and emits `IrInst::SoaFusedFold`.
pub(crate) fn lower_soa_fold(
  builder: &mut FnBuilder<'_>,
  stream_expr: &TypedExpr,
  init_expr: &TypedExpr,
  step_lam: &TypedLambda,
  step_captures: &[(String, Ty)],
  reassoc: bool,
  checked_signed_sum: bool,
) -> Option<LocalId> {
  let mut vec_locals: HashMap<String, LocalId> = HashMap::new();
  let init = builder.lower_expr(init_expr)?;
  let acc_ty = builder.lower_ty(&init_expr.ty);
  let sink = StreamSink::Fold {
    init,
    acc_ty,
    step: step_lam,
    captures: step_captures,
    reassoc,
  };
  let StreamSink::Fold {
    init: sink_init,
    acc_ty: sink_acc_ty,
    step: sink_step,
    captures: sink_caps,
    reassoc: sink_reassoc,
  } = sink
  else {
    unreachable!()
  };

  let op = build_stream_op(builder, stream_expr, &mut vec_locals)?;
  let mut sources = Vec::new();
  let mut stages = Vec::new();
  if !collect_stream_plan(&op, &mut sources, &mut stages) || sources.is_empty() {
    return None;
  }

  let mut src_vecs: Vec<LocalId> = Vec::new();
  let mut src_vec_kinds: Vec<FusedBufKind> = Vec::new();
  let mut src_vec_slot: HashMap<LocalId, u32> = HashMap::new();
  for src in &sources {
    let (vec, kind) = match *src {
      StreamSource::SoaCol { vec, .. } => (vec, FusedBufKind::SoaCol),
      StreamSource::VecBuf { vec, .. } => (vec, FusedBufKind::VecBuf),
      StreamSource::Range { .. } => continue,
    };
    src_vec_slot.entry(vec).or_insert_with(|| {
      let slot = src_vecs.len() as u32;
      src_vecs.push(vec);
      src_vec_kinds.push(kind);
      slot
    });
  }
  let single_vec = src_vecs.len() == 1;

  let mut cols: Vec<SoaColArg> = Vec::new();
  let mut col_lookup: HashMap<BufKey, usize> = HashMap::new();
  let mut ranges: Vec<FusedRange> = Vec::new();
  let mut source_slots: Vec<SourceSlot> = Vec::with_capacity(sources.len());
  for src in &sources {
    match *src {
      StreamSource::SoaCol { vec, col_idx, elem_ty } => {
        let key = BufKey::SoaCol(vec, col_idx);
        let slot_idx = if let Some(&existing) = col_lookup.get(&key) {
          existing
        } else {
          let idx = cols.len();
          cols.push(SoaColArg {
            kind: FusedBufKind::SoaCol,
            vec_slot: src_vec_slot[&vec],
            col_idx,
            is_writable: false,
            noalias: single_vec,
          });
          col_lookup.insert(key, idx);
          idx
        };
        source_slots.push(SourceSlot::Buffer {
          slot_idx,
          elem_ty,
          is_vec_buf: false,
        });
      }
      StreamSource::VecBuf { vec, elem_ty } => {
        let key = BufKey::VecBuf(vec);
        let slot_idx = if let Some(&existing) = col_lookup.get(&key) {
          existing
        } else {
          let idx = cols.len();
          cols.push(SoaColArg {
            kind: FusedBufKind::VecBuf,
            vec_slot: src_vec_slot[&vec],
            col_idx: 0,
            is_writable: false,
            noalias: single_vec,
          });
          col_lookup.insert(key, idx);
          idx
        };
        source_slots.push(SourceSlot::Buffer {
          slot_idx,
          elem_ty,
          is_vec_buf: true,
        });
      }
      StreamSource::Range {
        start,
        end,
        elem_ty,
        inclusive,
      } => {
        let range_idx = ranges.len();
        ranges.push(FusedRange {
          start,
          end,
          elem_ty,
          inclusive,
        });
        source_slots.push(SourceSlot::Range { range_idx, elem_ty });
      }
    }
  }

  let cap_locals = collect_captures(builder, &stages, sink_caps);
  let has_filter = stages.iter().any(|s| matches!(s, StreamStage::Filter { .. }));

  let func_id = builder.alloc_extra_func_id();
  let mut hfb = builder.new_child_fn_builder();
  let entry_bb = hfb.new_block();
  hfb.cur_bb = entry_bb;

  let n_param = hfb.new_local(IrType::I64);
  let mut params = vec![(n_param, IrType::I64, Ownership::Owned)];
  let mut col_params = Vec::with_capacity(cols.len());
  for _col in &cols {
    let p = hfb.new_local(IrType::SoaColPtr);
    params.push((p, IrType::SoaColPtr, Ownership::Borrowed));
    col_params.push(p);
  }
  let mut range_start_params = Vec::with_capacity(ranges.len());
  for _ in &ranges {
    let p = hfb.new_local(IrType::I64);
    params.push((p, IrType::I64, Ownership::Owned));
    range_start_params.push(p);
  }
  let init_param = hfb.new_local(sink_acc_ty);
  params.push((init_param, sink_acc_ty, Ownership::Owned));
  for (name, _l, lt) in &cap_locals {
    let p = hfb.new_local(*lt);
    hfb.bind_var(name.clone(), p);
    params.push((p, *lt, Ownership::Borrowed));
  }

  let idx = hfb.new_local(IrType::I64);
  let zero = hfb.new_local(IrType::I64);
  hfb.emit(IrInst::ConstI64 { dst: zero, val: 0 });
  hfb.emit(IrInst::Copy { dst: idx, src: zero });
  let acc = hfb.new_local(sink_acc_ty);
  hfb.emit(IrInst::Copy {
    dst: acc,
    src: init_param,
  });

  let cond_bb = hfb.new_block();
  let body_bb = hfb.new_block();
  let latch_bb = if has_filter { Some(hfb.new_block()) } else { None };
  let exit_bb = hfb.new_block();
  hfb.terminate(Terminator::Jump { target: cond_bb });

  hfb.cur_bb = cond_bb;
  let cmp = hfb.new_local(IrType::Bool);
  hfb.emit(IrInst::BinOp {
    dst: cmp,
    op: IrBinOp::Lt,
    operand_ty: IrType::I64,
    lhs: idx,
    rhs: n_param,
  });
  hfb.terminate(Terminator::Branch {
    cond: cmp,
    then_bb: body_bb,
    else_bb: exit_bb,
  });

  hfb.cur_bb = body_bb;
  let mut current_vals = emit_source_values(&mut hfb, idx, &source_slots, &col_params, &range_start_params);

  for stage in &stages {
    match stage {
      StreamStage::Map { body, .. } => {
        let start = hfb.blocks[hfb.cur_bb.0 as usize].insts.len();
        let start_bb = hfb.cur_bb;
        hfb.push_scope();
        for (pi, (pname, _)) in body.params.iter().enumerate() {
          if let Some(Some(v)) = current_vals.get(pi) {
            hfb.bind_var(pname.clone(), *v);
          }
        }
        let res = hfb.lower_closure_block(&body.body);
        hfb.pop_scope();
        let end_bb = hfb.cur_bb;
        let end_idx = hfb.blocks[end_bb.0 as usize].insts.len();
        if !region_insts_are_pure(&hfb.blocks, start_bb, start, end_bb, end_idx) {
          return None;
        }
        current_vals = vec![res];
      }
      StreamStage::Filter { pred, .. } => {
        let start = hfb.blocks[hfb.cur_bb.0 as usize].insts.len();
        let start_bb = hfb.cur_bb;
        hfb.push_scope();
        for (pi, (pname, _)) in pred.params.iter().enumerate() {
          if let Some(Some(v)) = current_vals.get(pi) {
            hfb.bind_var(pname.clone(), *v);
          }
        }
        let cond_opt = hfb.lower_closure_block(&pred.body);
        hfb.pop_scope();
        let end_bb = hfb.cur_bb;
        let end_idx = hfb.blocks[end_bb.0 as usize].insts.len();
        if !region_insts_are_pure(&hfb.blocks, start_bb, start, end_bb, end_idx) {
          return None;
        }
        let cond = cond_opt.unwrap_or_else(|| {
          let b = hfb.new_local(IrType::Bool);
          hfb.emit(IrInst::ConstBool { dst: b, val: false });
          b
        });
        let next_bb = hfb.new_block();
        let skip_bb = latch_bb.expect("has_filter guarantees latch_bb");
        hfb.terminate(Terminator::Branch {
          cond,
          then_bb: next_bb,
          else_bb: skip_bb,
        });
        hfb.cur_bb = next_bb;
      }
    }
  }

  let use_checked_signed_add = checked_signed_sum && matches!(sink_acc_ty, IrType::I32 | IrType::I64);
  let next_acc = if use_checked_signed_add {
    // Compiler-synthesized signed integer `.sum()` step: emit explicit checked overflow
    // trap (leaving `hfb.cur_bb` at the non-trapping `ok_bb`) without relaxing
    // `region_insts_are_pure` for user-provided closures.
    let elem_v = current_vals.first().and_then(|v| *v).unwrap_or(acc);
    let dst = hfb.new_local(sink_acc_ty);
    hfb.emit_checked_signed_add(sink_acc_ty, dst, acc, elem_v);
    dst
  } else {
    let step_start_bb = hfb.cur_bb;
    let step_start = hfb.blocks[step_start_bb.0 as usize].insts.len();
    hfb.push_scope();
    if let Some((acc_name, _)) = sink_step.params.first() {
      hfb.bind_var(acc_name.clone(), acc);
    }
    if let Some((elem_name, _)) = sink_step.params.get(1)
      && let Some(Some(elem_v)) = current_vals.first()
    {
      hfb.bind_var(elem_name.clone(), *elem_v);
    }
    let next_acc = hfb.lower_closure_block(&sink_step.body).unwrap_or(acc);
    hfb.pop_scope();
    let step_end_bb = hfb.cur_bb;
    let step_end_idx = hfb.blocks[step_end_bb.0 as usize].insts.len();
    // Attach `IrBinOp::FaddReassoc` strictly to the single accumulator reduction `fadd`
    // inside the `.sum_reassoc()` fold step — never to any map, filter, or fma instruction.
    if sink_reassoc && matches!(sink_acc_ty, IrType::F32 | IrType::F64) {
      for inst in &mut hfb.blocks[step_start_bb.0 as usize].insts[step_start..] {
        if let IrInst::BinOp { op, operand_ty, .. } = inst
          && *op == IrBinOp::Add
          && *operand_ty == sink_acc_ty
        {
          *op = IrBinOp::FaddReassoc;
        }
      }
    }
    if !region_insts_are_pure(&hfb.blocks, step_start_bb, step_start, step_end_bb, step_end_idx) {
      return None;
    }
    next_acc
  };

  hfb.emit(IrInst::Copy { dst: acc, src: next_acc });
  if let Some(lbb) = latch_bb {
    hfb.terminate(Terminator::Jump { target: lbb });
    hfb.cur_bb = lbb;
  }

  let one = hfb.new_local(IrType::I64);
  hfb.emit(IrInst::ConstI64 { dst: one, val: 1 });
  let next_idx = hfb.new_local(IrType::I64);
  hfb.emit(IrInst::IndexAddNuw {
    dst: next_idx,
    lhs: idx,
    rhs: one,
  });
  hfb.emit(IrInst::Copy { dst: idx, src: next_idx });
  hfb.terminate(Terminator::Jump { target: cond_bb });

  hfb.cur_bb = exit_bb;
  hfb.terminate(Terminator::Return { value: Some(acc) });

  let (locals, blocks) = hfb.into_parts();
  let hfn = IrFunction {
    id: func_id,
    name: format!("__gob_soa_fused_fold_{}", func_id.0),
    params,
    ret_type: sink_acc_ty,
    locals,
    blocks,
    effects: if use_checked_signed_add { FnEffectFlags::MAY_TRAP } else { FnEffectFlags::empty() },
  };
  builder.push_extra_function(hfn);

  let capture_args: Vec<LocalId> = cap_locals.iter().map(|(_, l, _)| *l).collect();
  let dst = builder.new_local(sink_acc_ty);
  builder.emit(IrInst::SoaFusedFold {
    dst,
    src_vecs,
    src_vec_kinds,
    cols,
    ranges,
    init: sink_init,
    func: func_id,
    capture_args,
    reassoc: sink_reassoc,
  });
  Some(dst)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ir::BasicBlock;

  fn make_bb(id: u32, insts: Vec<IrInst>, term: Terminator) -> BasicBlock {
    BasicBlock {
      id: BlockId(id),
      inst_locs: vec![None; insts.len()],
      insts,
      term,
    }
  }

  fn impure_inst() -> IrInst {
    IrInst::ExternCall {
      dst: None,
      extern_idx: 0,
      args: vec![],
    }
  }

  #[test]
  fn region_purity_accepts_pure_single_and_multiblock_if_else() {
    let pure_add = IrInst::ConstI64 {
      dst: LocalId(1),
      val: 42,
    };
    // Single-block pure with an impure instruction strictly after `end_idx` (must not bleed).
    let single = vec![make_bb(
      0,
      vec![pure_add.clone(), impure_inst()],
      Terminator::Return { value: None },
    )];
    assert!(region_insts_are_pure(&single, BlockId(0), 0, BlockId(0), 1));
    assert!(!region_insts_are_pure(&single, BlockId(0), 0, BlockId(0), 2));

    // Multi-block if/else diamond with pure branches and impure instruction after merge `end_idx`.
    let diamond = vec![
      make_bb(
        0,
        vec![pure_add.clone()],
        Terminator::Branch {
          cond: LocalId(0),
          then_bb: BlockId(1),
          else_bb: BlockId(2),
        },
      ),
      make_bb(1, vec![pure_add.clone()], Terminator::Jump { target: BlockId(3) }),
      make_bb(2, vec![pure_add.clone()], Terminator::Jump { target: BlockId(3) }),
      make_bb(3, vec![pure_add, impure_inst()], Terminator::Return { value: None }),
    ];
    assert!(region_insts_are_pure(&diamond, BlockId(0), 0, BlockId(3), 1));
    assert!(!region_insts_are_pure(&diamond, BlockId(0), 0, BlockId(3), 2));
  }

  #[test]
  fn region_purity_rejects_impure_then_or_else_branch_and_return_term() {
    let pure = IrInst::ConstI64 { dst: LocalId(1), val: 1 };
    let bad_then = vec![
      make_bb(
        0,
        vec![],
        Terminator::Branch {
          cond: LocalId(0),
          then_bb: BlockId(1),
          else_bb: BlockId(2),
        },
      ),
      make_bb(1, vec![impure_inst()], Terminator::Jump { target: BlockId(3) }),
      make_bb(2, vec![pure.clone()], Terminator::Jump { target: BlockId(3) }),
      make_bb(3, vec![], Terminator::Return { value: None }),
    ];
    assert!(!region_insts_are_pure(&bad_then, BlockId(0), 0, BlockId(3), 0));

    let bad_else = vec![
      make_bb(
        0,
        vec![],
        Terminator::Branch {
          cond: LocalId(0),
          then_bb: BlockId(1),
          else_bb: BlockId(2),
        },
      ),
      make_bb(1, vec![pure.clone()], Terminator::Jump { target: BlockId(3) }),
      make_bb(2, vec![impure_inst()], Terminator::Jump { target: BlockId(3) }),
      make_bb(3, vec![], Terminator::Return { value: None }),
    ];
    assert!(!region_insts_are_pure(&bad_else, BlockId(0), 0, BlockId(3), 0));

    let bad_ret = vec![
      make_bb(
        0,
        vec![],
        Terminator::Branch {
          cond: LocalId(0),
          then_bb: BlockId(1),
          else_bb: BlockId(2),
        },
      ),
      make_bb(1, vec![pure.clone()], Terminator::Return { value: Some(LocalId(1)) }),
      make_bb(2, vec![pure], Terminator::Jump { target: BlockId(3) }),
      make_bb(3, vec![], Terminator::Return { value: None }),
    ];
    assert!(!region_insts_are_pure(&bad_ret, BlockId(0), 0, BlockId(3), 0));
  }
}
