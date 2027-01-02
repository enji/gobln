//! Pre-RC Direct-Call 2-Tuple Return Unboxing.
//!
//! Lowers eligible direct-call functions returning a 2-tuple (`__Tuple*` struct with exactly
//! two non-`Unit`, non-`FnPtr`, non-`InlineArray` fields) into multi-value returns
//! (`ret_multi: Some([t0, t1])`, `Terminator::ReturnMulti`, `IrInst::CallMulti`) strictly
//! after inlining/SROA and before `infer_borrows` / `insert_reference_counting`.
//!
//! Both backends lower this natively with zero heap allocation for the wrapper tuple:
//! - LLVM: `{ T0, T1 }` first-class aggregate return (returned in registers on x86-64/ARM64)
//! - Core Wasm: native multi-value result signature `[T0, T1]`

use std::collections::{HashMap, HashSet};

use crate::effects::{inst_defs, inst_uses, visit_term_uses_mut};
use crate::ir::{FuncId, IrFunction, IrInst, IrModule, IrType, LocalId, StructId, Terminator};

/// Returns `true` for tuple field types supported by the v1 multi-value return ABI.
fn is_supported_field_ty(ty: IrType) -> bool {
    !matches!(ty, IrType::Unit | IrType::FnPtr | IrType::InlineArray(_))
}

/// Collects every `FuncId` referenced anywhere outside direct `IrInst::Call` instructions.
/// Uses an exhaustive match on `IrInst` so new instruction variants cannot silently bypass it.
fn collect_non_call_func_refs(module: &IrModule) -> HashSet<FuncId> {
    let mut refs: HashSet<FuncId> = HashSet::new();
    if let Some(entry) = module.entry_func {
        refs.insert(entry);
    }
    for &(_, fid) in &module.exports {
        refs.insert(fid);
    }
    for t in &module.tests {
        refs.insert(t.func);
    }
    for d in &module.dicts {
        for &m in &d.methods {
            refs.insert(m);
        }
    }
    for func in &module.functions {
        for bb in &func.blocks {
            for inst in &bb.insts {
                match inst {
                    IrInst::MapNew { hash_fn, eq_fn, .. } => {
                        if let Some(hf) = hash_fn {
                            refs.insert(*hf);
                        }
                        if let Some(ef) = eq_fn {
                            refs.insert(*ef);
                        }
                    }
                    IrInst::SortedMapNew { cmp_fn, .. } => {
                        if let Some(cf) = cmp_fn {
                            refs.insert(*cf);
                        }
                    }
                    IrInst::FnMake { func: fid, .. } | IrInst::ClosureMake { func: fid, .. } => {
                        refs.insert(*fid);
                    }
                    IrInst::EffectDictNew { op_funcs, .. } => {
                        for &of in op_funcs {
                            refs.insert(of);
                        }
                    }
                    IrInst::AsyncAllCall { fn_a, fn_b, .. }
                    | IrInst::AsyncRaceCall { fn_a, fn_b, .. } => {
                        refs.insert(*fn_a);
                        refs.insert(*fn_b);
                    }
                    IrInst::AsyncTimeoutCall { body_fn, .. }
                    | IrInst::AsyncOffloadCall { body_fn, .. } => {
                        refs.insert(*body_fn);
                    }
                    IrInst::SoaMapCol { func: fid, .. }
                    | IrInst::SoaFusedMapCol { func: fid, .. }
                    | IrInst::SoaFusedFold { func: fid, .. } => {
                        refs.insert(*fid);
                    }
                    IrInst::Call { .. } | IrInst::CallMulti { .. } => {}
                    // All remaining variants contain no `FuncId`.
                    IrInst::SoaNew { .. }
                    | IrInst::SoaWithCapacity { .. }
                    | IrInst::SoaLen { .. }
                    | IrInst::SoaPush { .. }
                    | IrInst::SoaSwapRemove { .. }
                    | IrInst::SoaColGet { .. }
                    | IrInst::SoaColSet { .. }
                    | IrInst::SoaColLoad { .. }
                    | IrInst::SoaColStore { .. }
                    | IrInst::IndexAddNuw { .. }
                    | IrInst::ConstI32 { .. }
                    | IrInst::ConstI64 { .. }
                    | IrInst::ConstU8 { .. }
                    | IrInst::ConstU16 { .. }
                    | IrInst::ConstU32 { .. }
                    | IrInst::ConstU64 { .. }
                    | IrInst::ConstUsize { .. }
                    | IrInst::ConstF32 { .. }
                    | IrInst::ConstF64 { .. }
                    | IrInst::ConstBool { .. }
                    | IrInst::ConstStr { .. }
                    | IrInst::Copy { .. }
                    | IrInst::Bitcast { .. }
                    | IrInst::Widen { .. }
                    | IrInst::NarrowCast { .. }
                    | IrInst::IntCast { .. }
                    | IrInst::SaturatingSub { .. }
                    | IrInst::BinOp { .. }
                    | IrInst::Fma { .. }
                    | IrInst::Select { .. }
                    | IrInst::RsqrtApprox { .. }
                    | IrInst::UnOp { .. }
                    | IrInst::StructNew { .. }
                    | IrInst::StructGet { .. }
                    | IrInst::StructSetInPlace { .. }
                    | IrInst::EnumNew { .. }
                    | IrInst::EnumTag { .. }
                    | IrInst::EnumPayloadGet { .. }
                    | IrInst::InlineArrayNew { .. }
                    | IrInst::InlineArrayGetConst { .. }
                    | IrInst::InlineArrayGetDyn { .. }
                    | IrInst::InlineArraySet { .. }
                    | IrInst::InlineArrayFromVec { .. }
                    | IrInst::InlineArrayDropElems { .. }
                    | IrInst::VecNew { .. }
                    | IrInst::VecWithCapacity { .. }
                    | IrInst::VecRepeatByte { .. }
                    | IrInst::VecFromElems { .. }
                    | IrInst::VecFromInlineArray { .. }
                    | IrInst::VecLen { .. }
                    | IrInst::VecGetRaw { .. }
                    | IrInst::VecDataPtr { .. }
                    | IrInst::VecGetUnchecked { .. }
                    | IrInst::VecFieldGet { .. }
                    | IrInst::VecGetOpt { .. }
                    | IrInst::VecPush { .. }
                    | IrInst::VecSet { .. }
                    | IrInst::VecSetUnchecked { .. }
                    | IrInst::VecSetFields { .. }
                    | IrInst::VecPop { .. }
                    | IrInst::VecReverse { .. }
                    | IrInst::VecEnsureUnique { .. }
                    | IrInst::VecSwap { .. }
                    | IrInst::VecAppend { .. }
                    | IrInst::VecTruncate { .. }
                    | IrInst::VecDropElems { .. }
                    | IrInst::SliceFromVec { .. }
                    | IrInst::SliceFromSlice { .. }
                    | IrInst::SliceLen { .. }
                    | IrInst::SliceGetRaw { .. }
                    | IrInst::SliceFieldGet { .. }
                    | IrInst::SliceGetOpt { .. }
                    | IrInst::SliceToVec { .. }
                    | IrInst::SliceViewAlloc { .. }
                    | IrInst::SliceViewSet { .. }
                    | IrInst::DequeNew { .. }
                    | IrInst::DequePush { .. }
                    | IrInst::DequePop { .. }
                    | IrInst::DequeLen { .. }
                    | IrInst::DequeGetRaw { .. }
                    | IrInst::DequeGetOpt { .. }
                    | IrInst::MapLen { .. }
                    | IrInst::MapInsert { .. }
                    | IrInst::MapGet { .. }
                    | IrInst::MapContains { .. }
                    | IrInst::MapRemove { .. }
                    | IrInst::MapKeys { .. }
                    | IrInst::MapValues { .. }
                    | IrInst::MapUsedEntries { .. }
                    | IrInst::MapEntryLive { .. }
                    | IrInst::MapEntryKey { .. }
                    | IrInst::MapEntryVal { .. }
                    | IrInst::SortedMapLen { .. }
                    | IrInst::SortedMapInsert { .. }
                    | IrInst::SortedMapGet { .. }
                    | IrInst::SortedMapMinKey { .. }
                    | IrInst::SortedMapKeys { .. }
                    | IrInst::HeapNew { .. }
                    | IrInst::HeapPush { .. }
                    | IrInst::HeapPop { .. }
                    | IrInst::HeapLen { .. }
                    | IrInst::GridNew { .. }
                    | IrInst::GridWidth { .. }
                    | IrInst::GridHeight { .. }
                    | IrInst::GridGet { .. }
                    | IrInst::GridGetRaw { .. }
                    | IrInst::GridSet { .. }
                    | IrInst::BitSetNew { .. }
                    | IrInst::BitSetInsert { .. }
                    | IrInst::BitSetRemove { .. }
                    | IrInst::BitSetContains { .. }
                    | IrInst::BitSetLen { .. }
                    | IrInst::MulModU64 { .. }
                    | IrInst::BitUnary { .. }
                    | IrInst::MathF64Unary { .. }
                    | IrInst::MathF64Binary { .. }
                    | IrInst::StringLen { .. }
                    | IrInst::StringConcat { .. }
                    | IrInst::StringEq { .. }
                    | IrInst::StringCmp { .. }
                    | IrInst::StringWithCapacity { .. }
                    | IrInst::StringAppend { .. }
                    | IrInst::StringPushChar { .. }
                    | IrInst::StringFromUtf8Bytes { .. }
                    | IrInst::U8VecFromString { .. }
                    | IrInst::StringJoin { .. }
                    | IrInst::StringLines { .. }
                    | IrInst::StringByteAt { .. }
                    | IrInst::StringDecodeChar { .. }
                    | IrInst::StringParseFloat { .. }
                    | IrInst::ShowPrim { .. }
                    | IrInst::FloatFormatFixed { .. }
                    | IrInst::HashPrim { .. }
                    | IrInst::HashCombine { .. }
                    | IrInst::FromStrPrim { .. }
                    | IrInst::Assert { .. }
                    | IrInst::DictNew { .. }
                    | IrInst::DictCall { .. }
                    | IrInst::SortedMapEntryKey { .. }
                    | IrInst::SortedMapEntryVal { .. }
                    | IrInst::HeapPeek { .. }
                    | IrInst::RcInc { .. }
                    | IrInst::RcDec { .. }
                    | IrInst::RcIsUnique { .. }
                    | IrInst::CallIndirect { .. }
                    | IrInst::EffectCall { .. }
                    | IrInst::HostCall { .. }
                    | IrInst::ExternCall { .. }
                    | IrInst::ContractTrap { .. }
                    | IrInst::FfiStrToCStr { .. }
                    | IrInst::FfiFreeCStr { .. }
                    | IrInst::FfiVecDataPtr { .. }
                    | IrInst::FfiOutPtr { .. }
                    | IrInst::FfiReadOut { .. }
                    | IrInst::FfiManage { .. }
                    | IrInst::FfiManagedRaw { .. }
                    | IrInst::FfiPtrIsNull { .. }
                    | IrInst::BigIntFromI64 { .. }
                    | IrInst::BigIntFromU64 { .. }
                    | IrInst::BigIntToI64 { .. }
                    | IrInst::BigIntToU64 { .. }
                    | IrInst::BigIntToF64 { .. }
                    | IrInst::BigIntUnary { .. }
                    | IrInst::BigIntBinary { .. }
                    | IrInst::BigIntPow { .. }
                    | IrInst::BigIntModPow { .. }
                    | IrInst::BigIntParseRadix { .. }
                    | IrInst::RegexCompile { .. }
                    | IrInst::RegexIsMatch { .. }
                    | IrInst::RegexFind { .. }
                    | IrInst::RegexFindAllPairs { .. }
                    | IrInst::RegexCapturesFlat { .. }
                    | IrInst::RegexCapturesAllFlat { .. }
                    | IrInst::RegexReplace { .. }
                    | IrInst::RegexReplaceAll { .. }
                    | IrInst::RegexSplit { .. }
                    | IrInst::RegexEscape { .. }
                    | IrInst::RegexSliceUtf8 { .. }
                    | IrInst::SqliteOpenInMemory { .. }
                    | IrInst::SqliteOpen { .. }
                    | IrInst::SqliteOpenCached { .. }
                    | IrInst::SqliteExecute { .. }
                    | IrInst::SqliteQuery { .. }
                    | IrInst::SqliteTx { .. }
                    | IrInst::SqliteClose { .. }
                    | IrInst::PgConnect { .. }
                    | IrInst::PgConnectCached { .. }
                    | IrInst::PgExecute { .. }
                    | IrInst::PgQuery { .. }
                    | IrInst::PgTx { .. }
                    | IrInst::PgClose { .. }
                    | IrInst::HobCreate { .. }
                    | IrInst::HobDestroy { .. }
                    | IrInst::HobPollEvent { .. }
                    | IrInst::HobSubmitFrame { .. }
                    | IrInst::HobMeasureText { .. }
                    | IrInst::HobWake { .. } => {}
                }
            }
        }
    }
    refs
}

struct CalleePlan {
    struct_id: StructId,
    field_tys: Vec<IrType>,
    tuple_locals: HashSet<LocalId>,
}

/// Checks whether `func` satisfies all callee-side preconditions for `2..=4`-tuple return unboxing.
/// Every `Return { value: Some(r) }` must trace exclusively backward through `Copy` chains to
/// `StructNew { struct_id: sid, fields }`, and no local on those chains may escape or
/// be read via `StructGet` / `StructSetInPlace` / etc.
fn analyze_callee(
    func: &IrFunction,
    module: &IrModule,
    non_call_refs: &HashSet<FuncId>,
) -> Option<CalleePlan> {
    if func.ret_multi_types(&module.structs).is_some()
        || non_call_refs.contains(&func.id)
        || func.blocks.is_empty()
    {
        return None;
    }
    let IrType::StructPtr(sid) = func.ret_type else {
        return None;
    };
    let sl = module.structs.get(sid.0 as usize)?;
    if !sl.name.starts_with("__Tuple")
        || !(2..=4).contains(&sl.fields.len())
        || sl.is_closure_env
        || sl.is_c_repr
    {
        return None;
    }
    let field_tys: Vec<IrType> = sl.fields.iter().map(|f| f.ty).collect();
    if field_tys.iter().any(|&t| !is_supported_field_ty(t)) {
        return None;
    }
    let arity = field_tys.len();

    let param_ids: HashSet<LocalId> = func.params.iter().map(|(id, _, _)| *id).collect();
    let mut def_sites: HashMap<LocalId, Vec<(usize, usize)>> = HashMap::new();
    let mut worklist: Vec<LocalId> = Vec::new();
    let mut saw_return = false;

    for (bi, bb) in func.blocks.iter().enumerate() {
        for (ii, inst) in bb.insts.iter().enumerate() {
            for d in inst_defs(inst) {
                def_sites.entry(d).or_default().push((bi, ii));
            }
        }
        match bb.term {
            Terminator::Return { value: Some(v) } => {
                saw_return = true;
                worklist.push(v);
            }
            Terminator::Return { value: None } | Terminator::ReturnMulti { .. } => {
                return None;
            }
            _ => {}
        }
    }
    if !saw_return {
        return None;
    }

    // Backward closure over `Copy` chains feeding `Return`.
    let mut tuple_locals: HashSet<LocalId> = HashSet::new();
    let mut saw_struct_new = false;
    while let Some(l) = worklist.pop() {
        if !tuple_locals.insert(l) {
            continue;
        }
        if param_ids.contains(&l) {
            return None;
        }
        if func.locals.get(l.0 as usize).copied() != Some(IrType::StructPtr(sid)) {
            return None;
        }
        let Some(defs) = def_sites.get(&l) else {
            return None;
        };
        if defs.is_empty() {
            return None;
        }
        for &(bi, ii) in defs {
            match &func.blocks[bi].insts[ii] {
                IrInst::StructNew {
                    dst,
                    struct_id,
                    fields,
                } if *dst == l && *struct_id == sid && fields.len() == arity => {
                    saw_struct_new = true;
                }
                IrInst::Copy { dst, src } if *dst == l => {
                    worklist.push(*src);
                }
                _ => return None,
            }
        }
    }
    if !saw_struct_new {
        return None;
    }

    // Verify no local in `tuple_locals` has any use outside `Copy` into another `tuple_local`
    // or `Terminator::Return`.
    for bb in &func.blocks {
        for inst in &bb.insts {
            let uses = inst_uses(inst);
            if uses.iter().any(|u| tuple_locals.contains(u)) {
                match inst {
                    IrInst::Copy { dst, src }
                        if tuple_locals.contains(src) && tuple_locals.contains(dst) => {}
                    _ => return None,
                }
            }
        }
        let mut term = bb.term.clone();
        let mut bad_term = false;
        visit_term_uses_mut(&mut term, |l| {
            if tuple_locals.contains(l) {
                match bb.term {
                    Terminator::Return { value: Some(v) } if v == *l => {}
                    _ => bad_term = true,
                }
            }
        });
        if bad_term {
            return None;
        }
    }

    Some(CalleePlan {
        struct_id: sid,
        field_tys,
        tuple_locals,
    })
}

/// Checks whether every direct `Call` to `fid` across the entire module satisfies caller-side
/// preconditions (either ignored `dst: None`, or single-def `dst: Some(c)` consumed strictly by
/// `StructGet { base: c, struct_id: sid, field_idx }` with `field_idx < arity`).
fn all_callers_eligible(module: &IrModule, fid: FuncId, plan: &CalleePlan) -> bool {
    for caller in &module.functions {
        let param_ids: HashSet<LocalId> = caller.params.iter().map(|(id, _, _)| *id).collect();
        let mut call_dsts: HashSet<LocalId> = HashSet::new();
        let mut def_counts: HashMap<LocalId, usize> = HashMap::new();

        for bb in &caller.blocks {
            for inst in &bb.insts {
                for d in inst_defs(inst) {
                    *def_counts.entry(d).or_insert(0) += 1;
                }
                if let IrInst::Call { dst, func, .. } = inst
                    && *func == fid
                    && let Some(c) = dst
                {
                    if param_ids.contains(c)
                        || caller.locals.get(c.0 as usize).copied()
                            != Some(IrType::StructPtr(plan.struct_id))
                    {
                        return false;
                    }
                    call_dsts.insert(*c);
                }
            }
        }

        if call_dsts.is_empty() {
            continue;
        }

        for c in &call_dsts {
            if def_counts.get(c).copied().unwrap_or(0) != 1 {
                return false;
            }
        }

        for bb in &caller.blocks {
            for inst in &bb.insts {
                let uses = inst_uses(inst);
                if uses.iter().any(|u| call_dsts.contains(u)) {
                    match inst {
                        IrInst::StructGet {
                            dst: g,
                            base,
                            struct_id,
                            field_idx,
                        } if call_dsts.contains(base)
                            && *struct_id == plan.struct_id
                            && *field_idx < plan.field_tys.len()
                            && caller.locals.get(g.0 as usize).copied()
                                == Some(plan.field_tys[*field_idx]) => {}
                        _ => return false,
                    }
                }
            }
            let mut term = bb.term.clone();
            let mut bad_term = false;
            visit_term_uses_mut(&mut term, |l| {
                if call_dsts.contains(l) {
                    bad_term = true;
                }
            });
            if bad_term {
                return false;
            }
        }
    }
    true
}

/// Unboxes eligible direct-call `2..=4`-tuple returns into multi-value returns across `module`.
/// Returns `true` if at least one function was transformed.
pub fn unbox_direct_2tuple_returns(module: &mut IrModule) -> bool {
    let non_call_refs = collect_non_call_func_refs(module);
    let mut plans: HashMap<FuncId, CalleePlan> = HashMap::new();

    for func in &module.functions {
        if let Some(plan) = analyze_callee(func, module, &non_call_refs)
            && all_callers_eligible(module, func.id, &plan)
        {
            plans.insert(func.id, plan);
        }
    }
    if plans.is_empty() {
        return false;
    }

    // 1. Rewrite eligible callees (signature, StructNew/Copy chains, Return -> ReturnMulti).
    for func in &mut module.functions {
        let Some(plan) = plans.get(&func.id) else {
            continue;
        };

        let mut sorted_locals: Vec<LocalId> = plan.tuple_locals.iter().copied().collect();
        sorted_locals.sort_by_key(|l| l.0);
        let mut slots_map: HashMap<LocalId, Vec<LocalId>> =
            HashMap::with_capacity(sorted_locals.len());
        for l in sorted_locals {
            let mut slots = Vec::with_capacity(plan.field_tys.len());
            for &fty in &plan.field_tys {
                let li = LocalId(func.locals.len() as u32);
                func.locals.push(fty);
                slots.push(li);
            }
            slots_map.insert(l, slots);
        }

        for bb in &mut func.blocks {
            let old_insts = std::mem::take(&mut bb.insts);
            let old_locs = std::mem::take(&mut bb.inst_locs);
            let mut new_insts = Vec::with_capacity(old_insts.len() + plan.field_tys.len());
            let mut new_locs = Vec::with_capacity(old_insts.len() + plan.field_tys.len());

            for (idx, inst) in old_insts.into_iter().enumerate() {
                let loc = old_locs.get(idx).copied().flatten();
                match inst {
                    IrInst::StructNew {
                        dst,
                        struct_id,
                        fields,
                    } if struct_id == plan.struct_id && plan.tuple_locals.contains(&dst) => {
                        let dst_slots = &slots_map[&dst];
                        for (&d, &f) in dst_slots.iter().zip(fields.iter()) {
                            new_insts.push(IrInst::Copy { dst: d, src: f });
                            new_locs.push(loc);
                        }
                    }
                    IrInst::Copy { dst, src }
                        if plan.tuple_locals.contains(&dst) && plan.tuple_locals.contains(&src) =>
                    {
                        let dst_slots = &slots_map[&dst];
                        let src_slots = &slots_map[&src];
                        for (&d, &s) in dst_slots.iter().zip(src_slots.iter()) {
                            new_insts.push(IrInst::Copy { dst: d, src: s });
                            new_locs.push(loc);
                        }
                    }
                    other => {
                        new_insts.push(other);
                        new_locs.push(loc);
                    }
                }
            }
            bb.insts = new_insts;
            bb.inst_locs = new_locs;

            if let Terminator::Return { value: Some(v) } = bb.term
                && let Some(vals) = slots_map.get(&v)
            {
                bb.term = Terminator::ReturnMulti {
                    values: vals.clone(),
                };
            }
        }
    }

    // 2. Rewrite all direct calls to unboxed callees (`Call` -> `CallMulti`, `StructGet` -> `Copy`).
    for caller in &mut module.functions {
        let mut call_dst_slots: HashMap<LocalId, Vec<LocalId>> = HashMap::new();
        for bb in &mut caller.blocks {
            for inst in &mut bb.insts {
                if let IrInst::Call { dst, func, args } = inst
                    && let Some(plan) = plans.get(func)
                {
                    let mut dsts = Vec::with_capacity(plan.field_tys.len());
                    for &fty in &plan.field_tys {
                        let di = LocalId(caller.locals.len() as u32);
                        caller.locals.push(fty);
                        dsts.push(di);
                    }
                    if let Some(c) = *dst {
                        call_dst_slots.insert(c, dsts.clone());
                    }
                    let callee = *func;
                    let call_args = std::mem::take(args);
                    *inst = IrInst::CallMulti {
                        dsts,
                        func: callee,
                        args: call_args,
                    };
                }
            }
        }

        if call_dst_slots.is_empty() {
            continue;
        }

        for bb in &mut caller.blocks {
            for inst in &mut bb.insts {
                if let IrInst::StructGet {
                    dst,
                    base,
                    field_idx,
                    ..
                } = inst
                    && let Some(slots) = call_dst_slots.get(base)
                {
                    let d = *dst;
                    let fi = *field_idx;
                    *inst = IrInst::Copy {
                        dst: d,
                        src: slots[fi],
                    };
                }
            }
        }
    }

    true
}
