use std::collections::{HashMap, HashSet};

use crate::ir::{BlockId, IrFunction, IrInst, IrModule, IrType, LocalId, Ownership, RcKind, StructLayout, Terminator};

fn rc_kind_of(structs: &[StructLayout], ty: IrType) -> Option<RcKind> {
  match ty {
    IrType::StructPtr(sid) if structs.get(sid.0 as usize).is_some_and(|s| s.is_closure_env) => {
      Some(RcKind::ClosureEnv)
    }
    _ => ty.rc_kind(),
  }
}

/// Perceus / FBIP Last-Use Analysis and Precise Reference Counting pass.
///
/// Guarantees:
/// 1. When a heap-RC local is consumed by an FBIP mutator (`VecPush`, `VecSet`, `MapInsert`, etc.)
///    at its **last use**, NO `RcInc` is emitted: `rc` remains `1` so the mutation executes in-place.
/// 2. When a heap-RC local is still live after a consuming operation (or duplicated via `Copy`/`Call`),
///    `RcInc` is emitted beforehand so `rc >= 2` triggers Copy-on-Write without mutating the alias.
/// 3. When a heap-RC local dies after a read-only use or on a single-predecessor branch/loop-exit edge,
///    `RcDec` is emitted immediately for deterministic GC-free deallocation.
/// 4. Parameters inferred as `Ownership::Borrowed` by `borrow.rs` are never `RcDec`'d inside the callee
///    and arguments passed to `Borrowed` callee parameters do not trigger caller `RcInc`.
pub fn insert_reference_counting(module: &mut IrModule) {
  let callee_borrows: Vec<Vec<bool>> = module
    .functions
    .iter()
    .map(|f| {
      f.params
        .iter()
        .filter(|(_, ty, _)| *ty != IrType::Unit)
        .map(|(_, _, own)| *own == Ownership::Borrowed)
        .collect()
    })
    .collect();

  let structs = &module.structs;
  for func in &mut module.functions {
    insert_rc_for_fn(func, structs, &callee_borrows);
  }
}

fn insert_rc_for_fn(func: &mut IrFunction, structs: &[StructLayout], callee_borrows: &[Vec<bool>]) {
  let num_blocks = func.blocks.len();
  if num_blocks == 0 {
    return;
  }

  let borrowed_params: HashSet<LocalId> = func
    .params
    .iter()
    .filter(|(_, ty, own)| ty.is_heap_rc() && *own == Ownership::Borrowed)
    .map(|(id, _, _)| *id)
    .collect();

  let is_rc = |id: LocalId| -> bool { func.locals.get(id.0 as usize).is_some_and(|ty| ty.is_heap_rc()) };

  // Track raw pointers (`FfiManagedRaw`, `FfiVecDataPtr`) back to their owning RC handle so the
  // handle stays alive across every use of the derived raw pointer (preventing premature RC=0 free).
  let mut raw_ptr_owners: HashMap<LocalId, LocalId> = HashMap::new();
  for bb in &func.blocks {
    for inst in &bb.insts {
      match inst {
        IrInst::FfiManagedRaw { dst, managed } => {
          raw_ptr_owners.insert(*dst, *managed);
        }
        IrInst::FfiVecDataPtr { dst, vec } => {
          raw_ptr_owners.insert(*dst, *vec);
        }
        IrInst::Copy { dst, src } => {
          if let Some(&owner) = raw_ptr_owners.get(src) {
            raw_ptr_owners.insert(*dst, owner);
          }
        }
        _ => {}
      }
    }
  }

  let effective_all_uses = |inst: &IrInst| -> Vec<LocalId> {
    let mut uses = inst_all_uses(inst, callee_borrows);
    let mut extra = Vec::new();
    for &u in &uses {
      if let Some(&owner) = raw_ptr_owners.get(&u) {
        extra.push(owner);
      }
    }
    uses.extend(extra);
    uses
  };

  let effective_borrowed_uses = |inst: &IrInst| -> Vec<LocalId> {
    let mut uses = inst_borrowed_uses(inst, callee_borrows);
    let mut extra = Vec::new();
    for u in inst_all_uses(inst, callee_borrows) {
      if let Some(&owner) = raw_ptr_owners.get(&u) {
        extra.push(owner);
      }
    }
    uses.extend(extra);
    uses
  };

  // Build predecessor & successor lists.
  let mut succs: Vec<Vec<usize>> = vec![Vec::new(); num_blocks];
  let mut preds: Vec<Vec<usize>> = vec![Vec::new(); num_blocks];
  for (bi, bb) in func.blocks.iter().enumerate() {
    for target in term_successors(&bb.term) {
      let ti = target.0 as usize;
      if ti < num_blocks {
        succs[bi].push(ti);
        preds[ti].push(bi);
      }
    }
  }

  // Standard backwards liveness over heap-RC locals.
  let mut live_in: Vec<HashSet<LocalId>> = vec![HashSet::new(); num_blocks];
  let mut live_out: Vec<HashSet<LocalId>> = vec![HashSet::new(); num_blocks];

  let mut changed = true;
  while changed {
    changed = false;
    for bi in (0..num_blocks).rev() {
      let mut out_set = HashSet::new();
      for &si in &succs[bi] {
        out_set.extend(live_in[si].iter().copied());
      }

      let mut cur = out_set.clone();
      for u in term_uses(&func.blocks[bi].term) {
        if is_rc(u) {
          cur.insert(u);
        }
      }
      for inst in func.blocks[bi].insts.iter().rev() {
        if let Some(d) = inst_def(inst) {
          cur.remove(&d);
        }
        for u in effective_all_uses(inst) {
          if is_rc(u) {
            cur.insert(u);
          }
        }
      }

      if out_set != live_out[bi] || cur != live_in[bi] {
        live_out[bi] = out_set;
        live_in[bi] = cur;
        changed = true;
      }
    }
  }

  // Identify locally-created structs/tuples whose fields are uniquely destructured
  // (e.g. `let (v2, popped) = Vec.pop(v);`) and never escape or get read twice.
  // Extracting fields from these transfers ownership directly without bumping rc,
  // preserving `rc == 1` for FBIP in-place reuse and exact `live_allocs == 0` cleanup.
  let uniquely_destructured = find_uniquely_destructured_aggregates(func, callee_borrows);

  // Rewrite each basic block with precise `RcInc` / `RcDec`.
  for bi in 0..num_blocks {
    let bb = &func.blocks[bi];
    let old_insts = bb.insts.clone();
    let old_locs = bb.inst_locs.clone();
    let term = bb.term.clone();

    // Compute per-instruction live-after sets by scanning backwards.
    let mut live_after: Vec<HashSet<LocalId>> = vec![HashSet::new(); old_insts.len()];
    let mut cur = live_out[bi].clone();
    for u in term_uses(&term) {
      if is_rc(u) {
        cur.insert(u);
      }
    }
    for i in (0..old_insts.len()).rev() {
      live_after[i] = cur.clone();
      if let Some(d) = inst_def(&old_insts[i]) {
        cur.remove(&d);
      }
      for u in effective_all_uses(&old_insts[i]) {
        if is_rc(u) {
          cur.insert(u);
        }
      }
    }

    let mut new_insts = Vec::with_capacity(old_insts.len() + 8);
    let mut new_locs = Vec::with_capacity(old_insts.len() + 8);

    // Entry drops: drop any `Owned` heap-RC parameter that is never used anywhere in the function
    // (e.g. an ignored `_` parameter in an address-taken effect handler arm).
    if bi == 0 {
      let mut dead_params: Vec<LocalId> = func
        .params
        .iter()
        .filter(|(id, ty, own)| ty.is_heap_rc() && *own == Ownership::Owned && !live_in[0].contains(id))
        .map(|(id, _, _)| *id)
        .collect();
      dead_params.sort_by_key(|l| l.0);
      for ptr in dead_params {
        if let Some(kind) = rc_kind_of(structs, func.locals[ptr.0 as usize]) {
          new_insts.push(IrInst::RcDec { ptr, kind });
          new_locs.push(None);
        }
      }
    }

    // Edge drops: drop any heap-RC local that is live exiting EVERY predecessor of `bi`
    // (e.g. used on the other arm of a branch or in a loop body) and is NOT live entering `bi`
    // (excluding `Borrowed` params owned by caller).
    if !preds[bi].is_empty() {
      let first_pred = preds[bi][0];
      let mut dead_on_entry: Vec<LocalId> = live_out[first_pred]
        .iter()
        .copied()
        .filter(|id| {
          !live_in[bi].contains(id)
            && !borrowed_params.contains(id)
            && preds[bi][1..].iter().all(|&p| live_out[p].contains(id))
        })
        .collect();
      dead_on_entry.sort_by_key(|l| l.0);
      for ptr in dead_on_entry {
        if let Some(kind) = rc_kind_of(structs, func.locals[ptr.0 as usize]) {
          new_insts.push(IrInst::RcDec { ptr, kind });
          new_locs.push(None);
        }
      }
    }

    for (i, inst) in old_insts.into_iter().enumerate() {
      let inst_loc = old_locs.get(i).copied().flatten();
      let after = &live_after[i];
      let consumed = inst_consumed_uses(&inst, callee_borrows);
      let borrowed = effective_borrowed_uses(&inst);

      // Count how many times each local is consumed by this single instruction.
      let mut consume_counts: HashMap<LocalId, usize> = HashMap::new();
      for &u in &consumed {
        if is_rc(u) {
          *consume_counts.entry(u).or_insert(0) += 1;
        }
      }

      let def_local = inst_def(&inst);
      // Emit `RcInc` for consumed uses that are still live after (or consumed multiple times).
      // For `Borrowed` params, callee holds 0 ownership count, so every consumed use needs an `RcInc`.
      let mut inc_done: Vec<LocalId> = Vec::new();
      for (&u, &count) in &consume_counts {
        let extra = if borrowed_params.contains(&u) {
          count
        } else {
          let still_live = after.contains(&u) && def_local != Some(u);
          count.saturating_sub(1) + usize::from(still_live)
        };
        for _ in 0..extra {
          inc_done.push(u);
        }
      }
      inc_done.sort_by_key(|l| l.0);
      for ptr in inc_done {
        new_insts.push(IrInst::RcInc { ptr });
        new_locs.push(None);
      }

      // StructPtr `RcDec` recursively drops its heap-RC fields when `rc` reaches 0, so
      // `StructGet` always retains (`RcInc`) extracted heap-RC fields; EnumPtr keeps simple
      // header-only drop so uniquely destructured enums can still transfer children directly.
      let transfers_unique_child = match &inst {
        IrInst::EnumPayloadGet { base, .. } => !after.contains(base) && uniquely_destructured.contains(base),
        _ => false,
      };
      let extracts_borrowed_child = inst_extracts_child_ptr(&inst) && !transfers_unique_child;
      new_insts.push(inst);
      new_locs.push(inst_loc);

      // When extracting a heap-RC child from a parent aggregate/collection, retain its RC
      // so the extracted handle owns an independent reference even if the parent is freed.
      if extracts_borrowed_child
        && let Some(d) = def_local
        && is_rc(d)
      {
        new_insts.push(IrInst::RcInc { ptr: d });
        new_locs.push(None);
      }

      // Drop borrowed (read-only) locals that hit their last use here and weren't consumed
      // (skipping `Borrowed` params owned by the caller).
      let mut dead_borrowed: Vec<LocalId> = Vec::new();
      let mut seen = HashSet::new();
      for u in borrowed {
        if is_rc(u)
          && !borrowed_params.contains(&u)
          && !after.contains(&u)
          && !consume_counts.contains_key(&u)
          && seen.insert(u)
        {
          dead_borrowed.push(u);
        }
      }
      dead_borrowed.sort_by_key(|l| l.0);
      for ptr in dead_borrowed {
        if let Some(kind) = rc_kind_of(structs, func.locals[ptr.0 as usize]) {
          new_insts.push(IrInst::RcDec { ptr, kind });
          new_locs.push(None);
        }
      }

      // If an allocated/produced heap value is immediately unused (e.g. expression statement), drop it.
      if let Some(d) = def_local
        && is_rc(d)
        && !after.contains(&d)
        && let Some(kind) = rc_kind_of(structs, func.locals[d.0 as usize])
      {
        new_insts.push(IrInst::RcDec { ptr: d, kind });
        new_locs.push(None);
      }
    }

    func.blocks[bi].insts = new_insts;
    func.blocks[bi].inst_locs = new_locs;
  }
}

fn term_successors(term: &Terminator) -> Vec<BlockId> {
  match term {
    Terminator::Jump { target } => vec![*target],
    Terminator::Branch { then_bb, else_bb, .. } => vec![*then_bb, *else_bb],
    Terminator::Switch { cases, default, .. } => {
      let mut out: Vec<_> = cases.iter().map(|(_, b)| *b).collect();
      out.push(*default);
      out
    }
    Terminator::Return { .. } | Terminator::Trap { .. } | Terminator::Unreachable => Vec::new(),
  }
}

fn term_uses(term: &Terminator) -> Vec<LocalId> {
  match term {
    Terminator::Branch { cond, .. } => vec![*cond],
    Terminator::Switch { scrutinee, .. } => vec![*scrutinee],
    Terminator::Return { value: Some(v) } => vec![*v],
    Terminator::Jump { .. } | Terminator::Return { value: None } | Terminator::Trap { .. } | Terminator::Unreachable => {
      Vec::new()
    }
  }
}

pub(crate) fn inst_def(inst: &IrInst) -> Option<LocalId> {
  match inst {
    IrInst::ConstI32 { dst, .. }
    | IrInst::ConstI64 { dst, .. }
    | IrInst::ConstU8 { dst, .. }
    | IrInst::ConstU16 { dst, .. }
    | IrInst::ConstU32 { dst, .. }
    | IrInst::ConstU64 { dst, .. }
    | IrInst::ConstUsize { dst, .. }
    | IrInst::ConstF32 { dst, .. }
    | IrInst::ConstF64 { dst, .. }
    | IrInst::ConstBool { dst, .. }
    | IrInst::ConstStr { dst, .. }
    | IrInst::Copy { dst, .. }
    | IrInst::Bitcast { dst, .. }
    | IrInst::Widen { dst, .. }
    | IrInst::NarrowCast { dst, .. }
    | IrInst::IntCast { dst, .. }
    | IrInst::SaturatingSub { dst, .. }
    | IrInst::BinOp { dst, .. }
    | IrInst::UnOp { dst, .. }
    | IrInst::StructNew { dst, .. }
    | IrInst::FnMake { dst, .. }
    | IrInst::ClosureMake { dst, .. }
    | IrInst::StructGet { dst, .. }
    | IrInst::EnumNew { dst, .. }
    | IrInst::EnumTag { dst, .. }
    | IrInst::EnumPayloadGet { dst, .. }
    | IrInst::InlineArrayNew { dst, .. }
    | IrInst::InlineArrayGetConst { dst, .. }
    | IrInst::InlineArrayGetDyn { dst, .. }
    | IrInst::InlineArraySet { dst, .. }
    | IrInst::InlineArrayFromVec { dst, .. }
    | IrInst::StringLen { dst, .. }
    | IrInst::StringConcat { dst, .. }
    | IrInst::StringEq { dst, .. }
    | IrInst::StringCmp { dst, .. }
    | IrInst::StringWithCapacity { dst, .. }
    | IrInst::StringAppend { dst, .. }
    | IrInst::StringPushChar { dst, .. }
    | IrInst::StringJoin { dst, .. }
    | IrInst::StringLines { dst, .. }
    | IrInst::StringByteAt { dst, .. }
    | IrInst::StringDecodeChar { dst, .. }
    | IrInst::ShowPrim { dst, .. }
    | IrInst::HashPrim { dst, .. }
    | IrInst::HashCombine { dst, .. }
    | IrInst::FromStrPrim { dst, .. }
    | IrInst::DictNew { dst, .. }
    | IrInst::VecNew { dst, .. }
    | IrInst::VecWithCapacity { dst, .. }
    | IrInst::VecFromElems { dst, .. }
    | IrInst::VecFromInlineArray { dst, .. }
    | IrInst::VecLen { dst, .. }
    | IrInst::VecGetRaw { dst, .. }
    | IrInst::VecGetOpt { dst, .. }
    | IrInst::VecPush { dst, .. }
    | IrInst::VecSet { dst, .. }
    | IrInst::VecPop { dst, .. }
    | IrInst::VecReverse { dst, .. }
    | IrInst::VecEnsureUnique { dst, .. }
    | IrInst::VecSwap { dst, .. }
    | IrInst::VecAppend { dst, .. }
    | IrInst::VecTruncate { dst, .. }
    | IrInst::SliceFromVec { dst, .. }
    | IrInst::SliceFromSlice { dst, .. }
    | IrInst::SliceLen { dst, .. }
    | IrInst::SliceGetRaw { dst, .. }
    | IrInst::SliceGetOpt { dst, .. }
    | IrInst::SliceToVec { dst, .. }
    | IrInst::SliceViewAlloc { dst }
    | IrInst::DequeNew { dst, .. }
    | IrInst::DequeLen { dst, .. }
    | IrInst::DequePush { dst, .. }
    | IrInst::DequePop { dst, .. }
    | IrInst::DequeGetRaw { dst, .. }
    | IrInst::DequeGetOpt { dst, .. }
    | IrInst::MapNew { dst, .. }
    | IrInst::MapLen { dst, .. }
    | IrInst::MapInsert { dst, .. }
    | IrInst::MapGet { dst, .. }
    | IrInst::MapContains { dst, .. }
    | IrInst::MapRemove { dst, .. }
    | IrInst::MapKeys { dst, .. }
    | IrInst::MapValues { dst, .. }
    | IrInst::MapUsedEntries { dst, .. }
    | IrInst::MapEntryLive { dst, .. }
    | IrInst::MapEntryKey { dst, .. }
    | IrInst::MapEntryVal { dst, .. }
    | IrInst::SortedMapNew { dst, .. }
    | IrInst::SortedMapLen { dst, .. }
    | IrInst::SortedMapInsert { dst, .. }
    | IrInst::SortedMapGet { dst, .. }
    | IrInst::SortedMapMinKey { dst, .. }
    | IrInst::SortedMapKeys { dst, .. }
    | IrInst::SortedMapEntryKey { dst, .. }
    | IrInst::SortedMapEntryVal { dst, .. }
    | IrInst::HeapNew { dst, .. }
    | IrInst::HeapLen { dst, .. }
    | IrInst::HeapPush { dst, .. }
    | IrInst::HeapPeek { dst, .. }
    | IrInst::HeapPop { dst, .. }
    | IrInst::GridNew { dst, .. }
    | IrInst::GridWidth { dst, .. }
    | IrInst::GridHeight { dst, .. }
    | IrInst::GridGet { dst, .. }
    | IrInst::GridGetRaw { dst, .. }
    | IrInst::GridSet { dst, .. }
    | IrInst::BitSetNew { dst }
    | IrInst::BitSetInsert { dst, .. }
    | IrInst::BitSetRemove { dst, .. }
    | IrInst::BitSetContains { dst, .. }
    | IrInst::BitSetLen { dst, .. }
    | IrInst::MulModU64 { dst, .. }
    | IrInst::BitUnary { dst, .. }
    | IrInst::MathF64Unary { dst, .. }
    | IrInst::MathF64Binary { dst, .. }
    | IrInst::RcIsUnique { dst, .. }
    | IrInst::EffectDictNew { dst, .. }
    | IrInst::FfiStrToCStr { dst, .. }
    | IrInst::FfiVecDataPtr { dst, .. }
    | IrInst::FfiOutPtr { dst, .. }
    | IrInst::FfiReadOut { dst, .. }
    | IrInst::FfiManage { dst, .. }
    | IrInst::FfiManagedRaw { dst, .. }
    | IrInst::FfiPtrIsNull { dst, .. }
    | IrInst::AsyncAllCall { dst, .. }
    | IrInst::AsyncTimeoutCall { dst, .. }
    | IrInst::BigIntFromI64 { dst, .. }
    | IrInst::BigIntFromU64 { dst, .. }
    | IrInst::BigIntToF64 { dst, .. }
    | IrInst::BigIntUnary { dst, .. }
    | IrInst::BigIntBinary { dst, .. }
    | IrInst::BigIntPow { dst, .. }
    | IrInst::BigIntModPow { dst, .. } => Some(*dst),
    IrInst::BigIntParseRadix { dst_val, .. } => Some(*dst_val),
    IrInst::Call { dst, .. }
    | IrInst::CallIndirect { dst, .. }
    | IrInst::DictCall { dst, .. }
    | IrInst::EffectCall { dst, .. }
    | IrInst::HostCall { dst, .. }
    | IrInst::ExternCall { dst, .. }
    | IrInst::AsyncOffloadCall { dst, .. }
    | IrInst::AsyncRaceCall { dst, .. } => *dst,
    IrInst::StructSetInPlace { .. }
    | IrInst::RcInc { .. }
    | IrInst::RcDec { .. }
    | IrInst::VecDropElems { .. }
    | IrInst::SliceViewSet { .. }
    | IrInst::Assert { .. }
    | IrInst::ContractTrap { .. }
    | IrInst::FfiFreeCStr { .. }
    | IrInst::StringParseFloat { .. }
    | IrInst::BigIntToI64 { .. }
    | IrInst::BigIntToU64 { .. } => None,
  }
}

/// Non-`Call` consumed uses (used by both `borrow.rs` and `rc.rs`).
pub(crate) fn inst_consumed_uses_non_call(inst: &IrInst) -> Vec<LocalId> {
  match inst {
    IrInst::Copy { src, .. } => vec![*src],
    IrInst::StructNew { fields, .. } => fields.clone(),
    IrInst::StructSetInPlace { value, .. } => vec![*value],
    IrInst::EnumNew { payloads, .. } => payloads.clone(),
    IrInst::InlineArrayNew { elems, .. } => elems.clone(),
    IrInst::InlineArraySet { value, .. } => vec![*value],
    IrInst::VecFromElems { elems, .. } => elems.clone(),
    IrInst::VecPush { vec, val, .. } => vec![*vec, *val],
    IrInst::VecSet { vec, val, .. } => vec![*vec, *val],
    IrInst::VecPop { vec, .. }
    | IrInst::VecReverse { vec, .. }
    | IrInst::VecEnsureUnique { vec, .. }
    | IrInst::VecSwap { vec, .. }
    | IrInst::VecTruncate { vec, .. } => vec![*vec],
    IrInst::VecAppend { xs, ys, .. } => vec![*xs, *ys],
    IrInst::DequePush { deque, val, .. } => vec![*deque, *val],
    IrInst::DequePop { deque, .. } => vec![*deque],
    IrInst::MapInsert { map, key, val, .. } => vec![*map, *key, *val],
    IrInst::MapRemove { map, .. } => vec![*map],
    IrInst::SortedMapInsert { map, key, val, .. } => vec![*map, *key, *val],
    IrInst::HeapPush { heap, val, .. } => vec![*heap, *val],
    IrInst::HeapPop { heap, .. } => vec![*heap],
    IrInst::GridNew { fill, .. } => vec![*fill],
    IrInst::GridSet { grid, val, .. } => vec![*grid, *val],
    IrInst::BitSetInsert { bs, .. } | IrInst::BitSetRemove { bs, .. } => vec![*bs],
    IrInst::StringAppend { base, .. } | IrInst::StringPushChar { base, .. } => vec![*base],
    IrInst::DictCall { args, .. } | IrInst::EffectCall { args, .. } | IrInst::CallIndirect { args, .. } => args.clone(),
    IrInst::ClosureMake { env, .. } => vec![*env],
    IrInst::EffectDictNew { env_ptr, .. }
    | IrInst::AsyncOffloadCall { env_ptr, .. }
    | IrInst::AsyncTimeoutCall { env_ptr, .. } => env_ptr.iter().copied().collect(),
    _ => Vec::new(),
  }
}

/// Operands whose ownership is consumed (moved into a new aggregate, FBIP mutator, or `Owned` callee param).
fn inst_consumed_uses(inst: &IrInst, callee_borrows: &[Vec<bool>]) -> Vec<LocalId> {
  if let IrInst::Call { func, args, .. } = inst {
    let borrows = callee_borrows.get(func.0 as usize);
    return args
      .iter()
      .enumerate()
      .filter_map(|(idx, &arg)| {
        let is_borrowed = borrows.and_then(|b| b.get(idx)).copied().unwrap_or(false);
        if is_borrowed { None } else { Some(arg) }
      })
      .collect();
  }
  inst_consumed_uses_non_call(inst)
}

/// Operands that are only read (borrowed) and NOT consumed by the instruction.
fn inst_borrowed_uses(inst: &IrInst, callee_borrows: &[Vec<bool>]) -> Vec<LocalId> {
  if let IrInst::Call { func, args, .. } = inst {
    let borrows = callee_borrows.get(func.0 as usize);
    return args
      .iter()
      .enumerate()
      .filter_map(|(idx, &arg)| {
        let is_borrowed = borrows.and_then(|b| b.get(idx)).copied().unwrap_or(false);
        if is_borrowed { Some(arg) } else { None }
      })
      .collect();
  }
  match inst {
    IrInst::Bitcast { src, .. }
    | IrInst::Widen { src, .. }
    | IrInst::NarrowCast { src, .. }
    | IrInst::IntCast { src, .. } => vec![*src],
    IrInst::BinOp { lhs, rhs, .. } | IrInst::SaturatingSub { lhs, rhs, .. } => vec![*lhs, *rhs],
    IrInst::UnOp { operand, .. } => vec![*operand],
    IrInst::StructGet { base, .. }
    | IrInst::EnumTag { base, .. }
    | IrInst::EnumPayloadGet { base, .. }
    | IrInst::InlineArrayGetConst { base, .. } => vec![*base],
    IrInst::InlineArrayGetDyn { base, index, .. } => vec![*base, *index],
    IrInst::InlineArraySet { base, index, .. } => vec![*base, *index],
    IrInst::InlineArrayFromVec { vec, .. } => vec![*vec],
    IrInst::StructSetInPlace { base, .. } => vec![*base],
    IrInst::StringLen { s, .. } | IrInst::StringLines { s, .. } | IrInst::StringParseFloat { s, .. } => vec![*s],
    IrInst::BigIntFromI64 { val, .. } | IrInst::BigIntFromU64 { val, .. } => vec![*val],
    IrInst::BigIntToI64 { src, .. }
    | IrInst::BigIntToU64 { src, .. }
    | IrInst::BigIntToF64 { src, .. }
    | IrInst::BigIntUnary { src, .. } => vec![*src],
    IrInst::BigIntBinary { lhs, rhs, .. } => vec![*lhs, *rhs],
    IrInst::BigIntPow { base, exp, .. } => vec![*base, *exp],
    IrInst::BigIntModPow {
      base, exp, modulus, ..
    } => vec![*base, *exp, *modulus],
    IrInst::BigIntParseRadix { s, radix, .. } => vec![*s, *radix],
    IrInst::StringByteAt { s, index, .. } => vec![*s, *index],
    IrInst::StringDecodeChar { s, pos, .. } => vec![*s, *pos],
    IrInst::StringConcat { a, b, .. } | IrInst::StringEq { a, b, .. } | IrInst::StringCmp { a, b, .. } => vec![*a, *b],
    IrInst::StringAppend { suffix, .. } => vec![*suffix],
    IrInst::StringJoin { vec, sep, .. } => vec![*vec, *sep],
    IrInst::ShowPrim { val, .. } | IrInst::HashPrim { val, .. } => vec![*val],
    IrInst::FromStrPrim { s, .. } => vec![*s],
    IrInst::VecFromInlineArray { arr, .. } => vec![*arr],
    IrInst::VecLen { vec, .. } | IrInst::VecDropElems { vec, .. } => vec![*vec],
    IrInst::VecGetRaw { vec, index, .. } | IrInst::VecGetOpt { vec, index, .. } => vec![*vec, *index],
    IrInst::VecSet { index, .. } => vec![*index],
    IrInst::VecEnsureUnique { extra_cap, .. } => vec![*extra_cap],
    IrInst::VecSwap { i, j, .. } => vec![*i, *j],
    IrInst::VecTruncate { new_len, .. } => vec![*new_len],
    IrInst::SliceFromVec { vec, start, end, .. } => vec![*vec, *start, *end],
    IrInst::SliceFromSlice { slice, start, end, .. } => vec![*slice, *start, *end],
    IrInst::SliceLen { slice, .. } | IrInst::SliceToVec { slice, .. } => vec![*slice],
    IrInst::SliceGetRaw { slice, index, .. } | IrInst::SliceGetOpt { slice, index, .. } => vec![*slice, *index],
    IrInst::SliceViewSet {
      view, src, start, len, ..
    } => vec![*view, *src, *start, *len],
    IrInst::DequeLen { deque, .. } => vec![*deque],
    IrInst::DequeGetRaw { deque, index, .. } | IrInst::DequeGetOpt { deque, index, .. } => vec![*deque, *index],
    IrInst::MapLen { map, .. }
    | IrInst::MapKeys { map, .. }
    | IrInst::MapValues { map, .. }
    | IrInst::MapUsedEntries { map, .. } => vec![*map],
    IrInst::MapGet { map, key, .. } | IrInst::MapContains { map, key, .. } => vec![*map, *key],
    IrInst::MapRemove { key, .. } => vec![*key],
    IrInst::MapEntryLive { map, slot, .. } | IrInst::MapEntryKey { map, slot, .. } | IrInst::MapEntryVal { map, slot, .. } => {
      vec![*map, *slot]
    }
    IrInst::SortedMapLen { map, .. } | IrInst::SortedMapMinKey { map, .. } | IrInst::SortedMapKeys { map, .. } => vec![*map],
    IrInst::SortedMapGet { map, key, .. } => vec![*map, *key],
    IrInst::SortedMapEntryKey { map, idx, .. } | IrInst::SortedMapEntryVal { map, idx, .. } => vec![*map, *idx],
    IrInst::HeapLen { heap, .. } | IrInst::HeapPeek { heap, .. } => vec![*heap],
    IrInst::GridNew { width, height, .. } => vec![*width, *height],
    IrInst::GridWidth { grid, .. } | IrInst::GridHeight { grid, .. } => vec![*grid],
    IrInst::GridGet { grid, x, y, .. } => vec![*grid, *x, *y],
    IrInst::GridGetRaw { grid, index, .. } => vec![*grid, *index],
    IrInst::GridSet { x, y, .. } => vec![*x, *y],
    IrInst::BitSetInsert { bit, .. } | IrInst::BitSetRemove { bit, .. } => vec![*bit],
    IrInst::BitSetContains { bs, bit, .. } => vec![*bs, *bit],
    IrInst::BitSetLen { bs, .. } => vec![*bs],
    IrInst::MulModU64 { a, b, modulus, .. } => vec![*a, *b, *modulus],
    IrInst::BitUnary { src, .. } | IrInst::MathF64Unary { src, .. } => vec![*src],
    IrInst::MathF64Binary { lhs, rhs, .. } => vec![*lhs, *rhs],
    IrInst::RcInc { ptr } | IrInst::RcDec { ptr, .. } | IrInst::RcIsUnique { ptr, .. } => vec![*ptr],
    IrInst::EffectCall { dict, .. } => vec![*dict],
    IrInst::CallIndirect { callee, .. } => vec![*callee],
    IrInst::HostCall { args, .. } | IrInst::ExternCall { args, .. } => args.clone(),
    IrInst::FfiStrToCStr { s, .. } => vec![*s],
    IrInst::FfiVecDataPtr { vec, .. } => vec![*vec],
    IrInst::FfiManagedRaw { managed, .. } => vec![*managed],
    IrInst::FfiFreeCStr { ptr } | IrInst::FfiPtrIsNull { ptr, .. } => vec![*ptr],
    IrInst::FfiReadOut { buf, .. } => vec![*buf],
    IrInst::FfiManage { raw_ptr, .. } => vec![*raw_ptr],
    IrInst::AsyncTimeoutCall { ms, .. } => vec![*ms],
    _ => Vec::new(),
  }
}

fn inst_all_uses(inst: &IrInst, callee_borrows: &[Vec<bool>]) -> Vec<LocalId> {
  let mut all = inst_consumed_uses(inst, callee_borrows);
  all.extend(inst_borrowed_uses(inst, callee_borrows));
  all
}

fn inst_extracts_child_ptr(inst: &IrInst) -> bool {
  matches!(
    inst,
    IrInst::StructGet { .. }
      | IrInst::EnumPayloadGet { .. }
      | IrInst::InlineArrayGetConst { .. }
      | IrInst::InlineArrayGetDyn { .. }
      | IrInst::VecGetRaw { .. }
      | IrInst::GridGetRaw { .. }
      | IrInst::SliceGetRaw { .. }
      | IrInst::DequeGetRaw { .. }
      | IrInst::MapEntryKey { .. }
      | IrInst::MapEntryVal { .. }
      | IrInst::SortedMapEntryKey { .. }
      | IrInst::SortedMapEntryVal { .. }
  )
}

/// Finds locally-produced aggregate locals (`StructPtr` / `EnumPtr`) that never escape
/// (never returned, passed to calls, copied, or stored into another aggregate) and whose
/// fields/payloads are extracted at most once per `(tag, field_idx)`.
fn find_uniquely_destructured_aggregates(func: &IrFunction, callee_borrows: &[Vec<bool>]) -> HashSet<LocalId> {
  let param_set: HashSet<LocalId> = func.params.iter().map(|(id, _, _)| *id).collect();
  let mut candidate: HashSet<LocalId> = HashSet::new();
  let mut disqualified: HashSet<LocalId> = HashSet::new();
  let mut seen_struct_fields: HashMap<LocalId, HashSet<usize>> = HashMap::new();
  let mut seen_enum_fields: HashMap<LocalId, HashSet<(u32, usize)>> = HashMap::new();

  for bb in &func.blocks {
    for inst in &bb.insts {
      if let Some(d) = inst_def(inst)
        && !param_set.contains(&d)
        && matches!(
          func.locals.get(d.0 as usize),
          Some(crate::ir::IrType::StructPtr(_) | crate::ir::IrType::EnumPtr(_))
        )
      {
        candidate.insert(d);
      }

      // Any consumed use disqualifies the local from being a non-escaping destructured aggregate.
      for u in inst_consumed_uses(inst, callee_borrows) {
        disqualified.insert(u);
      }

      match inst {
        IrInst::StructGet { base, field_idx, .. } => {
          if !seen_struct_fields.entry(*base).or_default().insert(*field_idx) {
            disqualified.insert(*base);
          }
        }
        IrInst::EnumTag { .. } => {}
        IrInst::EnumPayloadGet {
          base, tag, field_idx, ..
        } => {
          if !seen_enum_fields.entry(*base).or_default().insert((*tag, *field_idx)) {
            disqualified.insert(*base);
          }
        }
        _ => {
          for u in inst_borrowed_uses(inst, callee_borrows) {
            disqualified.insert(u);
          }
        }
      }
    }
    for u in term_uses(&bb.term) {
      disqualified.insert(u);
    }
  }

  candidate.into_iter().filter(|id| !disqualified.contains(id)).collect()
}
