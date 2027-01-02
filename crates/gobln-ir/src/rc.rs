use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ir::{
    ArrayLayoutId, BasicBlock, BlockId, InlineArrayLayout, IrFunction, IrInst, IrModule, IrType,
    LocalId, Ownership, RcKind, StructLayout, Terminator,
};

fn rc_kind_of(structs: &[StructLayout], ty: IrType) -> Option<RcKind> {
    match ty {
        IrType::StructPtr(sid)
            if structs
                .get(sid.0 as usize)
                .is_some_and(|s| s.is_closure_env) =>
        {
            Some(RcKind::ClosureEnv)
        }
        IrType::InlineArray(_) => Some(RcKind::Simple),
        _ => ty.rc_kind(),
    }
}

/// Option B1: Promotes escaping `InlineArray[T, N]` locals (`InlineArrayNew` / `InlineArraySet`)
/// from stack (`heap: false`, `rc = -1` sentinel) to heap RC boxes (`heap: true`, `rc = 1`).
/// Non-escaping locals (including `std.html` attribute literals) stay strictly on the stack.
pub fn promote_escaping_inline_arrays(module: &mut IrModule) {
    let callee_rets: Vec<IrType> = module.functions.iter().map(|f| f.ret_type).collect();
    let callee_ret_multis: Vec<Option<Vec<IrType>>> = module
        .functions
        .iter()
        .map(|f| f.ret_multi_types(&module.structs))
        .collect();
    let inline_arrays = &module.inline_arrays;
    let ret_can_hold_arr = |ret_ty: IrType| {
        matches!(
            ret_ty,
            IrType::InlineArray(_)
                | IrType::StructPtr(_)
                | IrType::EnumPtr(_)
                | IrType::VecPtr
                | IrType::MapPtr
                | IrType::SortedMapPtr
                | IrType::DequePtr
                | IrType::SlicePtr
                | IrType::GridPtr
                | IrType::HeapPtr
                | IrType::FnPtr
        )
    };

    for func in &mut module.functions {
        let mut escaping: HashSet<LocalId> = HashSet::new();
        let is_arr =
            |l: LocalId| matches!(func.locals.get(l.0 as usize), Some(IrType::InlineArray(_)));

        // Seed direct escape sites.
        for bb in &func.blocks {
            match &bb.term {
                Terminator::Return { value: Some(v) } => {
                    if is_arr(*v) {
                        escaping.insert(*v);
                    }
                }
                Terminator::ReturnMulti { values } => {
                    for v in values {
                        if is_arr(*v) {
                            escaping.insert(*v);
                        }
                    }
                }
                _ => {}
            }
            for inst in &bb.insts {
                match inst {
                    IrInst::StructNew { fields, .. } => {
                        for &f in fields {
                            if is_arr(f) {
                                escaping.insert(f);
                            }
                        }
                    }
                    IrInst::StructSetInPlace { value, .. } => {
                        if is_arr(*value) {
                            escaping.insert(*value);
                        }
                    }
                    IrInst::EnumNew { payloads, .. } => {
                        for &p in payloads {
                            if is_arr(p) {
                                escaping.insert(p);
                            }
                        }
                    }
                    IrInst::VecFromElems { elems, .. } => {
                        for &e in elems {
                            if is_arr(e) {
                                escaping.insert(e);
                            }
                        }
                    }
                    IrInst::VecFromInlineArray { arr, layout_id, .. } => {
                        if let Some(al) = inline_arrays.get(layout_id.0 as usize)
                            && matches!(al.elem_ty, IrType::InlineArray(_))
                        {
                            escaping.insert(*arr);
                        }
                    }
                    IrInst::InlineArrayNew { elems, .. } => {
                        // Seed any inner `InlineArray` stored inside an outer `InlineArray` so nested
                        // elements are uniformly heap RC boxes (no mixed stack/heap inner pointers).
                        for &e in elems {
                            if is_arr(e) {
                                escaping.insert(e);
                            }
                        }
                    }
                    IrInst::InlineArraySet { value, .. } => {
                        if is_arr(*value) {
                            escaping.insert(*value);
                        }
                    }
                    IrInst::Copy { dst, src } => {
                        // If a non-escaping stack array with RC elements is copied into another local,
                        // `find_owned_inline_arrays` drops ownership tracking for the source and `rc.rs`
                        // emits `RcDec` on the destination — which would be a silent no-op against `rc = -1`.
                        // Promote such arrays to heap RC boxes so `RcInc`/`RcDec` remain exact.
                        if is_arr(*src)
                            && let Some(IrType::InlineArray(aid)) =
                                func.locals.get(src.0 as usize).copied()
                            && inline_array_elem_needs_drop(aid, inline_arrays)
                        {
                            escaping.insert(*src);
                            escaping.insert(*dst);
                        }
                    }
                    IrInst::VecPush { val, .. }
                    | IrInst::VecSet { val, .. }
                    | IrInst::DequePush { val, .. }
                    | IrInst::HeapPush { val, .. }
                    | IrInst::GridSet { val, .. } => {
                        if is_arr(*val) {
                            escaping.insert(*val);
                        }
                    }
                    IrInst::GridNew { fill, .. } => {
                        if is_arr(*fill) {
                            escaping.insert(*fill);
                        }
                    }
                    IrInst::MapInsert { key, val, .. }
                    | IrInst::SortedMapInsert { key, val, .. } => {
                        if is_arr(*key) {
                            escaping.insert(*key);
                        }
                        if is_arr(*val) {
                            escaping.insert(*val);
                        }
                    }
                    IrInst::ClosureMake { env, .. } => {
                        if is_arr(*env) {
                            escaping.insert(*env);
                        }
                    }
                    IrInst::EffectDictNew {
                        env_ptr: Some(ep), ..
                    } => {
                        if is_arr(*ep) {
                            escaping.insert(*ep);
                        }
                    }
                    IrInst::Call {
                        func: callee_id,
                        args,
                        ..
                    }
                    | IrInst::CallMulti {
                        func: callee_id,
                        args,
                        ..
                    } => {
                        let can_hold = if let Some(tys) = callee_ret_multis
                            .get(callee_id.0 as usize)
                            .and_then(|o| o.as_deref())
                        {
                            tys.iter().any(|&t| ret_can_hold_arr(t))
                        } else {
                            let ret_ty = callee_rets
                                .get(callee_id.0 as usize)
                                .copied()
                                .unwrap_or(IrType::Unit);
                            ret_can_hold_arr(ret_ty)
                        };
                        if can_hold {
                            for &a in args {
                                if is_arr(a) {
                                    escaping.insert(a);
                                }
                            }
                        }
                    }
                    IrInst::CallIndirect { args, .. }
                    | IrInst::DictCall { args, .. }
                    | IrInst::EffectCall { args, .. }
                    | IrInst::ExternCall { args, .. }
                    | IrInst::HostCall { args, .. } => {
                        for &a in args {
                            if is_arr(a) {
                                escaping.insert(a);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // Fixed-point propagate escape backwards across `Copy`, nested `InlineArrayNew`/`Set`,
        // and `InlineArrayGetConst`/`Dyn` whose extracted inner array escapes.
        let mut changed = true;
        while changed {
            changed = false;
            for bb in &func.blocks {
                for inst in &bb.insts {
                    match inst {
                        IrInst::Copy { dst, src } => {
                            if escaping.contains(dst) && is_arr(*src) && escaping.insert(*src) {
                                changed = true;
                            }
                            if escaping.contains(src) && is_arr(*dst) && escaping.insert(*dst) {
                                changed = true;
                            }
                        }
                        IrInst::InlineArrayNew { dst, elems, .. } => {
                            if escaping.contains(dst) {
                                for &e in elems {
                                    if is_arr(e) && escaping.insert(e) {
                                        changed = true;
                                    }
                                }
                            }
                        }
                        IrInst::InlineArraySet {
                            dst,
                            base,
                            value,
                            layout_id,
                            ..
                        } => {
                            if escaping.contains(dst) {
                                if is_arr(*value) && escaping.insert(*value) {
                                    changed = true;
                                }
                                if let Some(al) = inline_arrays.get(layout_id.0 as usize)
                                    && matches!(al.elem_ty, IrType::InlineArray(_))
                                    && is_arr(*base)
                                    && escaping.insert(*base)
                                {
                                    changed = true;
                                }
                            }
                        }
                        IrInst::InlineArrayGetConst { dst, base, .. }
                        | IrInst::InlineArrayGetDyn { dst, base, .. } => {
                            if escaping.contains(dst) && is_arr(*base) && escaping.insert(*base) {
                                changed = true;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        // Flip `heap = true` on all escaping array constructors/sets.
        for bb in &mut func.blocks {
            for inst in &mut bb.insts {
                match inst {
                    IrInst::InlineArrayNew { dst, heap, .. }
                    | IrInst::InlineArraySet { dst, heap, .. }
                        if escaping.contains(dst) =>
                    {
                        *heap = true;
                    }
                    _ => {}
                }
            }
        }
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
    let inline_arrays = &module.inline_arrays;
    let callee_rets: Vec<IrType> = module.functions.iter().map(|f| f.ret_type).collect();
    let callee_ret_multis: Vec<Option<Vec<IrType>>> = module
        .functions
        .iter()
        .map(|f| f.ret_multi_types(structs))
        .collect();
    let readonly_vec_params = compute_readonly_vec_params(module, &callee_borrows);
    for (fi, func) in module.functions.iter_mut().enumerate() {
        let ro_vec_locals = readonly_vec_locals_for_fn(func, &readonly_vec_params[fi]);
        insert_rc_for_fn(
            func,
            structs,
            inline_arrays,
            &callee_borrows,
            &callee_rets,
            &callee_ret_multis,
            &ro_vec_locals,
        );
    }
}

pub fn inline_array_elem_needs_drop(
    aid: ArrayLayoutId,
    inline_arrays: &[InlineArrayLayout],
) -> bool {
    let Some(al) = inline_arrays.get(aid.0 as usize) else {
        return false;
    };
    al.elem_ty.is_heap_rc() || matches!(al.elem_ty, IrType::InlineArray(_))
}

fn find_owned_inline_arrays(
    func: &IrFunction,
    inline_arrays: &[InlineArrayLayout],
    callee_rets: &[IrType],
    callee_ret_multis: &[Option<Vec<IrType>>],
) -> (HashSet<LocalId>, HashSet<LocalId>) {
    // Track all stack-allocated locals (`heap: false`, `rc = -1`). Heap-promoted arrays (`heap: true`)
    // are managed exclusively via standard `RcInc`/`RcDec` and drop thunks (never `InlineArrayDropElems`).
    let mut def_counts: HashMap<LocalId, usize> = HashMap::new();
    let mut stack_all: HashSet<LocalId> = HashSet::new();
    let mut candidates: HashSet<LocalId> = HashSet::new();
    let mut escaped: HashSet<LocalId> = HashSet::new();

    for bb in &func.blocks {
        for inst in &bb.insts {
            if let Some(d) = inst_def(inst) {
                *def_counts.entry(d).or_insert(0) += 1;
                match *inst {
                    IrInst::InlineArrayNew {
                        dst,
                        layout_id,
                        heap: false,
                        ..
                    }
                    | IrInst::InlineArraySet {
                        dst,
                        layout_id,
                        heap: false,
                        ..
                    } => {
                        stack_all.insert(dst);
                        if inline_array_elem_needs_drop(layout_id, inline_arrays) {
                            candidates.insert(dst);
                        }
                    }
                    _ => {
                        escaped.insert(d);
                    }
                }
            }
            match inst {
                IrInst::Copy { src, .. } => {
                    escaped.insert(*src);
                }
                IrInst::StructNew { fields, .. } => {
                    for f in fields {
                        escaped.insert(*f);
                    }
                }
                IrInst::StructSetInPlace { value, .. } => {
                    escaped.insert(*value);
                }
                IrInst::EnumNew { payloads, .. } => {
                    for p in payloads {
                        escaped.insert(*p);
                    }
                }
                // Nested InlineArray takes ownership of `inner` so only `outer` recursively drops it.
                IrInst::InlineArrayNew { elems, .. } => {
                    for e in elems {
                        escaped.insert(*e);
                    }
                }
                IrInst::InlineArraySet { value, .. } => {
                    escaped.insert(*value);
                }
                IrInst::Call {
                    func: callee_id,
                    args,
                    ..
                }
                | IrInst::CallMulti {
                    func: callee_id,
                    args,
                    ..
                } => {
                    let ret_can_hold_arr = |ret_ty: IrType| {
                        matches!(
                            ret_ty,
                            IrType::InlineArray(_)
                                | IrType::StructPtr(_)
                                | IrType::EnumPtr(_)
                                | IrType::VecPtr
                                | IrType::MapPtr
                                | IrType::SortedMapPtr
                                | IrType::DequePtr
                                | IrType::SlicePtr
                                | IrType::GridPtr
                                | IrType::HeapPtr
                                | IrType::FnPtr
                        )
                    };
                    let can_hold = if let Some(tys) = callee_ret_multis
                        .get(callee_id.0 as usize)
                        .and_then(|o| o.as_deref())
                    {
                        tys.iter().any(|&t| ret_can_hold_arr(t))
                    } else {
                        let ret_ty = callee_rets
                            .get(callee_id.0 as usize)
                            .copied()
                            .unwrap_or(IrType::Unit);
                        ret_can_hold_arr(ret_ty)
                    };
                    if can_hold {
                        for a in args {
                            escaped.insert(*a);
                        }
                    }
                }
                IrInst::CallIndirect { args, .. }
                | IrInst::DictCall { args, .. }
                | IrInst::EffectCall { args, .. }
                | IrInst::ExternCall { args, .. }
                | IrInst::HostCall { args, .. } => {
                    for a in args {
                        escaped.insert(*a);
                    }
                }
                _ => {}
            }
        }
        match &bb.term {
            Terminator::Return { value: Some(v) } => {
                escaped.insert(*v);
            }
            Terminator::ReturnMulti { values } => {
                for v in values {
                    escaped.insert(*v);
                }
            }
            _ => {}
        }
    }

    let owned_stack_drop = candidates
        .into_iter()
        .filter(|id| def_counts.get(id).copied().unwrap_or(0) == 1 && !escaped.contains(id))
        .collect();
    (stack_all, owned_stack_drop)
}

fn emit_drop_local(
    new_insts: &mut Vec<IrInst>,
    new_locs: &mut Vec<Option<crate::ir::SourceLocId>>,
    ptr: LocalId,
    locals: &[IrType],
    structs: &[StructLayout],
    owned_stack_arrays: &HashSet<LocalId>,
) {
    let ty = locals[ptr.0 as usize];
    if owned_stack_arrays.contains(&ptr)
        && let IrType::InlineArray(layout_id) = ty
    {
        new_insts.push(IrInst::InlineArrayDropElems {
            arr: ptr,
            layout_id,
        });
        new_locs.push(None);
    } else if let Some(kind) = rc_kind_of(structs, ty) {
        new_insts.push(IrInst::RcDec { ptr, kind });
        new_locs.push(None);
    }
}

fn insert_rc_for_fn(
    func: &mut IrFunction,
    structs: &[StructLayout],
    inline_arrays: &[InlineArrayLayout],
    callee_borrows: &[Vec<bool>],
    callee_rets: &[IrType],
    callee_ret_multis: &[Option<Vec<IrType>>],
    readonly_vec_params: &HashSet<LocalId>,
) {
    let num_blocks = func.blocks.len();
    if num_blocks == 0 {
        return;
    }

    let (stack_inline_arrays, owned_inline_arrays) =
        find_owned_inline_arrays(func, inline_arrays, callee_rets, callee_ret_multis);

    let borrowed_params: HashSet<LocalId> = func
        .params
        .iter()
        .filter(|(_, ty, own)| ty.is_heap_rc() && *own == Ownership::Borrowed)
        .map(|(id, _, _)| *id)
        .collect();

    // `is_rc` covers all heap-RC values INCLUDING heap-promoted `InlineArray`s (and `InlineArray`
    // params/extractions, which safely treat `rc = -1` stack arrays as immortal no-ops).
    // `stack_inline_arrays` are strictly non-escaping `rc = -1` locals — never `RcInc`/`RcDec`'d!
    let is_rc = |id: LocalId| -> bool {
        match func.locals.get(id.0 as usize) {
            Some(IrType::InlineArray(_)) => !stack_inline_arrays.contains(&id),
            Some(ty) => ty.is_heap_rc(),
            None => false,
        }
    };
    let is_tracked = |id: LocalId| -> bool { is_rc(id) || owned_inline_arrays.contains(&id) };

    // Borrowed-only children extracted from immutable `EnumPtr` chains rooted at `Borrowed` params,
    // or from `VecGetRaw(EnumPtr)` on interprocedurally proven-unmutated `Borrowed` `VecPtr` params,
    // need neither extraction `RcInc` nor `RcDec`.
    let borrowed_children = compute_borrowed_children(
        func,
        &borrowed_params,
        readonly_vec_params,
        callee_borrows,
        is_rc,
    );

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
                if is_tracked(u) {
                    cur.insert(u);
                }
            }
            for inst in func.blocks[bi].insts.iter().rev() {
                for d in crate::effects::inst_defs(inst) {
                    cur.remove(&d);
                }
                for u in effective_all_uses(inst) {
                    if is_tracked(u) {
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

    // Rewrite each basic block with precise `RcInc` / `RcDec`.
    let mut edge_drops: BTreeMap<(usize, usize), Vec<LocalId>> = BTreeMap::new();
    for bi in 0..num_blocks {
        let bb = &func.blocks[bi];
        let old_insts = bb.insts.clone();
        let old_locs = bb.inst_locs.clone();
        let term = bb.term.clone();

        // Compute per-instruction live-after sets by scanning backwards.
        let mut live_after: Vec<HashSet<LocalId>> = vec![HashSet::new(); old_insts.len()];
        let mut cur = live_out[bi].clone();
        for u in term_uses(&term) {
            if is_tracked(u) {
                cur.insert(u);
            }
        }
        for i in (0..old_insts.len()).rev() {
            live_after[i] = cur.clone();
            for d in crate::effects::inst_defs(&old_insts[i]) {
                cur.remove(&d);
            }
            for u in effective_all_uses(&old_insts[i]) {
                if is_tracked(u) {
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
                .filter(|(id, ty, own)| {
                    ty.is_heap_rc() && *own == Ownership::Owned && !live_in[0].contains(id)
                })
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

        // Edge drops: drop any heap-RC local that is NOT live entering `bi` (excluding `Borrowed`
        // params/children owned elsewhere) when it IS live exiting one or more predecessors of `bi`.
        // - If live exiting EVERY predecessor, drop directly at the start of `bi` (no extra blocks).
        // - If live exiting only SOME predecessors (e.g. an early loop exit jumping to a merge block),
        //   emit the drop in a split trampoline block on each live predecessor's edge to `bi`.
        if !preds[bi].is_empty() {
            let mut unique_preds: Vec<usize> = preds[bi].clone();
            unique_preds.sort_unstable();
            unique_preds.dedup();
            let mut candidates: Vec<LocalId> = Vec::new();
            let mut seen_cand: HashSet<LocalId> = HashSet::new();
            for &p in &unique_preds {
                for &id in &live_out[p] {
                    if !live_in[bi].contains(&id)
                        && !borrowed_params.contains(&id)
                        && !borrowed_children.contains(&id)
                        && seen_cand.insert(id)
                    {
                        candidates.push(id);
                    }
                }
            }
            candidates.sort_by_key(|l| l.0);
            for ptr in candidates {
                let mut live_preds: Vec<usize> = Vec::new();
                for &p in &unique_preds {
                    if live_out[p].contains(&ptr) {
                        live_preds.push(p);
                    }
                }
                if live_preds.len() == unique_preds.len() {
                    emit_drop_local(
                        &mut new_insts,
                        &mut new_locs,
                        ptr,
                        &func.locals,
                        structs,
                        &owned_inline_arrays,
                    );
                } else {
                    for p in live_preds {
                        edge_drops.entry((p, bi)).or_default().push(ptr);
                    }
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

            let defs = crate::effects::inst_defs(&inst);
            let def_local = if defs.len() == 1 { Some(defs[0]) } else { None };
            // Emit `RcInc` for consumed uses that are still live after, also borrowed by the same
            // instruction (e.g. `f(x_borrowed, x_owned)`), or consumed multiple times.
            // For `Borrowed` handles, callee holds 0 ownership count, so every consumed use needs an `RcInc`.
            let mut inc_done: Vec<LocalId> = Vec::new();
            for (&u, &count) in &consume_counts {
                let extra = if borrowed_params.contains(&u) || borrowed_children.contains(&u) {
                    count
                } else {
                    let also_borrowed = borrowed.contains(&u);
                    let still_live = (after.contains(&u) && !defs.contains(&u)) || also_borrowed;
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

            // Both `StructPtr` and `EnumPtr` `RcDec` recursively drop heap-RC fields/payloads when `rc`
            // reaches 0, so extractions normally retain (`RcInc`) extracted children. Children in
            // `borrowed_children` skip both this `RcInc` and all corresponding `RcDec`s.
            let extracts_borrowed_child = inst_extracts_child_ptr(&inst, structs);
            new_insts.push(inst);
            new_locs.push(inst_loc);

            // When extracting a heap-RC child from a parent aggregate/collection, retain its RC
            // so the extracted handle owns an independent reference even if the parent is freed.
            if extracts_borrowed_child
                && let Some(d) = def_local
                && is_rc(d)
                && !borrowed_children.contains(&d)
            {
                new_insts.push(IrInst::RcInc { ptr: d });
                new_locs.push(None);
            }

            // Drop borrowed (read-only) locals — and non-escaping InlineArrays even when passed to a
            // borrowing Call — that hit their last use here and weren't consumed. Also drop locals
            // that were both borrowed and consumed by this instruction (e.g. `f(x_borrowed, x_owned)`),
            // since the pre-call `RcInc` kept the caller's reference alive across the call.
            let mut dead_borrowed: Vec<LocalId> = Vec::new();
            let mut seen = HashSet::new();
            for u in borrowed {
                if is_tracked(u)
                    && !borrowed_params.contains(&u)
                    && !borrowed_children.contains(&u)
                    && !after.contains(&u)
                    && !defs.contains(&u)
                    && seen.insert(u)
                {
                    dead_borrowed.push(u);
                }
            }
            for u in &consumed {
                if owned_inline_arrays.contains(u) && !after.contains(u) && seen.insert(*u) {
                    dead_borrowed.push(*u);
                }
            }
            dead_borrowed.sort_by_key(|l| l.0);
            for ptr in dead_borrowed {
                emit_drop_local(
                    &mut new_insts,
                    &mut new_locs,
                    ptr,
                    &func.locals,
                    structs,
                    &owned_inline_arrays,
                );
            }

            // If an allocated/produced heap value or owned InlineArray is immediately unused, drop it.
            // Loop over all `defs` so unused RC results from `CallMulti` (e.g. `let (_, id) = ...`) are dropped.
            let mut dead_defs: Vec<LocalId> = defs
                .into_iter()
                .filter(|&d| {
                    is_tracked(d) && !borrowed_children.contains(&d) && !after.contains(&d)
                })
                .collect();
            dead_defs.sort_by_key(|l| l.0);
            for d in dead_defs {
                emit_drop_local(
                    &mut new_insts,
                    &mut new_locs,
                    d,
                    &func.locals,
                    structs,
                    &owned_inline_arrays,
                );
            }
        }

        // Handle multiplicity and borrowed handles in `Terminator::ReturnMulti` (e.g. `(x, x)` needs
        // an extra `RcInc(x)` so the caller receives two independent owned references).
        if let Terminator::ReturnMulti { values } = &term {
            let mut ret_counts: HashMap<LocalId, usize> = HashMap::new();
            for &v in values {
                if is_rc(v) {
                    *ret_counts.entry(v).or_insert(0) += 1;
                }
            }
            let mut ret_incs: Vec<LocalId> = Vec::new();
            for (&v, &count) in &ret_counts {
                let extra = if borrowed_params.contains(&v) || borrowed_children.contains(&v) {
                    count
                } else {
                    count.saturating_sub(1)
                };
                for _ in 0..extra {
                    ret_incs.push(v);
                }
            }
            ret_incs.sort_by_key(|l| l.0);
            for ptr in ret_incs {
                new_insts.push(IrInst::RcInc { ptr });
                new_locs.push(None);
            }
        }

        func.blocks[bi].insts = new_insts;
        func.blocks[bi].inst_locs = new_locs;
    }

    // Materialize trampoline blocks for partial edge drops (splitting `pred -> target`).
    for ((pred_idx, target_idx), mut ptrs) in edge_drops {
        ptrs.sort_by_key(|l| l.0);
        ptrs.dedup();
        let mut drop_insts = Vec::with_capacity(ptrs.len());
        let mut drop_locs = Vec::with_capacity(ptrs.len());
        for ptr in ptrs {
            emit_drop_local(
                &mut drop_insts,
                &mut drop_locs,
                ptr,
                &func.locals,
                structs,
                &owned_inline_arrays,
            );
        }
        if drop_insts.is_empty() {
            continue;
        }
        let old_target = BlockId(target_idx as u32);
        let drop_bb = BlockId(func.blocks.len() as u32);
        func.blocks.push(BasicBlock {
            id: drop_bb,
            insts: drop_insts,
            inst_locs: drop_locs,
            term: Terminator::Jump { target: old_target },
        });
        rewrite_term_target(&mut func.blocks[pred_idx].term, old_target, drop_bb);
    }

    #[cfg(debug_assertions)]
    for bb in &func.blocks {
        for inst in &bb.insts {
            if let IrInst::RcInc { ptr } | IrInst::RcDec { ptr, .. } = inst {
                debug_assert!(
                    !borrowed_children.contains(ptr),
                    "borrowed-only child {ptr:?} must not have RcInc/RcDec in {}",
                    func.name
                );
            }
        }
    }
}

fn rewrite_term_target(term: &mut Terminator, from: BlockId, to: BlockId) {
    match term {
        Terminator::Jump { target } => {
            if *target == from {
                *target = to;
            }
        }
        Terminator::Branch {
            then_bb, else_bb, ..
        } => {
            if *then_bb == from {
                *then_bb = to;
            }
            if *else_bb == from {
                *else_bb = to;
            }
        }
        Terminator::Switch { cases, default, .. } => {
            for (_, target) in cases {
                if *target == from {
                    *target = to;
                }
            }
            if *default == from {
                *default = to;
            }
        }
        Terminator::Return { .. }
        | Terminator::ReturnMulti { .. }
        | Terminator::Trap { .. }
        | Terminator::Unreachable => {}
    }
}

fn term_successors(term: &Terminator) -> Vec<BlockId> {
    match term {
        Terminator::Jump { target } => vec![*target],
        Terminator::Branch {
            then_bb, else_bb, ..
        } => vec![*then_bb, *else_bb],
        Terminator::Switch { cases, default, .. } => {
            let mut out: Vec<_> = cases.iter().map(|(_, b)| *b).collect();
            out.push(*default);
            out
        }
        Terminator::Return { .. }
        | Terminator::ReturnMulti { .. }
        | Terminator::Trap { .. }
        | Terminator::Unreachable => Vec::new(),
    }
}

fn term_uses(term: &Terminator) -> Vec<LocalId> {
    match term {
        Terminator::Branch { cond, .. } => vec![*cond],
        Terminator::Switch { scrutinee, .. } => vec![*scrutinee],
        Terminator::Return { value: Some(v) } => vec![*v],
        Terminator::ReturnMulti { values } => values.clone(),
        Terminator::Jump { .. }
        | Terminator::Return { value: None }
        | Terminator::Trap { .. }
        | Terminator::Unreachable => Vec::new(),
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
        | IrInst::Fma { dst, .. }
        | IrInst::Select { dst, .. }
        | IrInst::RsqrtApprox { dst, .. }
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
        | IrInst::StringFromUtf8Bytes { dst, .. }
        | IrInst::U8VecFromString { dst, .. }
        | IrInst::StringJoin { dst, .. }
        | IrInst::StringLines { dst, .. }
        | IrInst::StringByteAt { dst, .. }
        | IrInst::StringDecodeChar { dst, .. }
        | IrInst::ShowPrim { dst, .. }
        | IrInst::FloatFormatFixed { dst, .. }
        | IrInst::HashPrim { dst, .. }
        | IrInst::HashCombine { dst, .. }
        | IrInst::FromStrPrim { dst, .. }
        | IrInst::DictNew { dst, .. }
        | IrInst::VecNew { dst, .. }
        | IrInst::VecWithCapacity { dst, .. }
        | IrInst::VecRepeatByte { dst, .. }
        | IrInst::VecFromElems { dst, .. }
        | IrInst::VecFromInlineArray { dst, .. }
        | IrInst::VecLen { dst, .. }
        | IrInst::VecGetRaw { dst, .. }
        | IrInst::VecDataPtr { dst, .. }
        | IrInst::VecGetUnchecked { dst, .. }
        | IrInst::VecFieldGet { dst, .. }
        | IrInst::VecGetOpt { dst, .. }
        | IrInst::VecPush { dst, .. }
        | IrInst::VecSet { dst, .. }
        | IrInst::VecSetUnchecked { dst, .. }
        | IrInst::VecSetFields { dst, .. }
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
        | IrInst::SliceFieldGet { dst, .. }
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
        | IrInst::SoaNew { dst, .. }
        | IrInst::SoaWithCapacity { dst, .. }
        | IrInst::SoaLen { dst, .. }
        | IrInst::SoaPush { dst, .. }
        | IrInst::SoaSwapRemove { dst, .. }
        | IrInst::SoaColGet { dst, .. }
        | IrInst::SoaColSet { dst, .. }
        | IrInst::SoaMapCol { dst, .. }
        | IrInst::SoaFusedMapCol { dst, .. }
        | IrInst::SoaFusedFold { dst, .. }
        | IrInst::SoaColLoad { dst, .. }
        | IrInst::IndexAddNuw { dst, .. }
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
        | IrInst::BigIntModPow { dst, .. }
        | IrInst::RegexIsMatch { dst, .. }
        | IrInst::RegexFindAllPairs { dst, .. }
        | IrInst::RegexCapturesFlat { dst, .. }
        | IrInst::RegexReplace { dst, .. }
        | IrInst::RegexReplaceAll { dst, .. }
        | IrInst::RegexSplit { dst, .. }
        | IrInst::RegexEscape { dst, .. }
        | IrInst::RegexSliceUtf8 { dst, .. } => Some(*dst),
        IrInst::BigIntParseRadix { dst_val, .. } => Some(*dst_val),
        IrInst::RegexCompile { dst_val, .. }
        | IrInst::SqliteOpenInMemory { dst_val, .. }
        | IrInst::SqliteOpen { dst_val, .. }
        | IrInst::SqliteOpenCached { dst_val, .. }
        | IrInst::SqliteExecute { dst_val, .. }
        | IrInst::SqliteQuery { dst_val, .. }
        | IrInst::SqliteTx { dst_val, .. }
        | IrInst::PgConnect { dst_val, .. }
        | IrInst::PgConnectCached { dst_val, .. }
        | IrInst::PgExecute { dst_val, .. }
        | IrInst::PgQuery { dst_val, .. }
        | IrInst::PgTx { dst_val, .. }
        | IrInst::HobCreate { dst_val, .. }
        | IrInst::HobPollEvent { dst_val, .. }
        | IrInst::HobSubmitFrame { dst_val, .. }
        | IrInst::HobMeasureText { dst_val, .. }
        | IrInst::HobWake { dst_val, .. } => Some(*dst_val),
        IrInst::RegexFind { dst_found, .. } => Some(*dst_found),
        IrInst::RegexCapturesAllFlat { dst_vec, .. } => Some(*dst_vec),
        IrInst::Call { dst, .. }
        | IrInst::CallIndirect { dst, .. }
        | IrInst::DictCall { dst, .. }
        | IrInst::EffectCall { dst, .. }
        | IrInst::HostCall { dst, .. }
        | IrInst::ExternCall { dst, .. }
        | IrInst::AsyncOffloadCall { dst, .. }
        | IrInst::AsyncRaceCall { dst, .. } => *dst,
        IrInst::CallMulti { .. }
        | IrInst::SoaColStore { .. }
        | IrInst::StructSetInPlace { .. }
        | IrInst::RcInc { .. }
        | IrInst::RcDec { .. }
        | IrInst::VecDropElems { .. }
        | IrInst::InlineArrayDropElems { .. }
        | IrInst::SliceViewSet { .. }
        | IrInst::Assert { .. }
        | IrInst::ContractTrap { .. }
        | IrInst::FfiFreeCStr { .. }
        | IrInst::StringParseFloat { .. }
        | IrInst::BigIntToI64 { .. }
        | IrInst::BigIntToU64 { .. }
        | IrInst::SqliteClose { .. }
        | IrInst::PgClose { .. }
        | IrInst::HobDestroy { .. } => None,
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
        IrInst::VecSetUnchecked { vec, .. } => vec![*vec],
        IrInst::VecSetFields { vec, .. } => vec![*vec],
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
        IrInst::SoaPush { vec, .. }
        | IrInst::SoaSwapRemove { vec, .. }
        | IrInst::SoaColSet { vec, .. }
        | IrInst::SoaMapCol { vec, .. } => vec![*vec],
        IrInst::SoaFusedMapCol { dst_vec, .. } => vec![*dst_vec],
        IrInst::BitSetInsert { bs, .. } | IrInst::BitSetRemove { bs, .. } => vec![*bs],
        IrInst::StringAppend { base, .. }
        | IrInst::StringPushChar { base, .. } => vec![*base],
        IrInst::StringFromUtf8Bytes { vec, .. } => vec![*vec],
        IrInst::U8VecFromString { s, .. } => vec![*s],
        IrInst::DictCall { args, .. }
        | IrInst::EffectCall { args, .. }
        | IrInst::CallIndirect { args, .. } => args.clone(),
        IrInst::ClosureMake { env, .. } => vec![*env],
        IrInst::EffectDictNew { env_ptr, .. }
        | IrInst::AsyncOffloadCall { env_ptr, .. }
        | IrInst::AsyncTimeoutCall { env_ptr, .. } => env_ptr.iter().copied().collect(),
        _ => Vec::new(),
    }
}

/// Operands whose ownership is consumed (moved into a new aggregate, FBIP mutator, or `Owned` callee param).
fn inst_consumed_uses(inst: &IrInst, callee_borrows: &[Vec<bool>]) -> Vec<LocalId> {
    if let IrInst::Call { func, args, .. } | IrInst::CallMulti { func, args, .. } = inst {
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
    if let IrInst::Call { func, args, .. } | IrInst::CallMulti { func, args, .. } = inst {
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
        IrInst::Fma { a, b, c, .. } => vec![*a, *b, *c],
        IrInst::Select {
            cond,
            then_val,
            else_val,
            ..
        } => vec![*cond, *then_val, *else_val],
        IrInst::RsqrtApprox { val, .. } => vec![*val],
        IrInst::UnOp { operand, .. } => vec![*operand],
        IrInst::SoaLen { vec, .. }
        | IrInst::SoaColGet { vec, .. } => vec![*vec],
        IrInst::SoaWithCapacity { cap, .. } => vec![*cap],
        IrInst::IndexAddNuw { lhs, rhs, .. } => vec![*lhs, *rhs],
        IrInst::SoaColLoad { ptr, index, .. } => vec![*ptr, *index],
        IrInst::SoaColStore { ptr, index, val, .. } => vec![*ptr, *index, *val],
        IrInst::SoaColSet { index, .. } => vec![*index],
        IrInst::SoaPush { vec: _, vals, .. } => vals.clone(),
        IrInst::SoaSwapRemove { index, .. } => vec![*index],
        IrInst::SoaMapCol { vec: _, capture_args, .. } => capture_args.clone(),
        IrInst::SoaFusedMapCol {
            src_vecs,
            capture_args,
            ..
        } => {
            let mut v = Vec::with_capacity(src_vecs.len() + capture_args.len());
            v.extend_from_slice(src_vecs);
            v.extend_from_slice(capture_args);
            v
        }
        IrInst::SoaFusedFold {
            src_vecs,
            init,
            capture_args,
            ..
        } => {
            let mut v = Vec::with_capacity(src_vecs.len() + 1 + capture_args.len());
            v.extend_from_slice(src_vecs);
            v.push(*init);
            v.extend_from_slice(capture_args);
            v
        }
        IrInst::StructGet { base, .. }
        | IrInst::EnumTag { base, .. }
        | IrInst::EnumPayloadGet { base, .. }
        | IrInst::InlineArrayGetConst { base, .. } => vec![*base],
        IrInst::InlineArrayGetDyn { base, index, .. } => vec![*base, *index],
        IrInst::InlineArraySet { base, index, .. } => vec![*base, *index],
        IrInst::InlineArrayFromVec { vec, .. } => vec![*vec],
        IrInst::StructSetInPlace { base, .. } => vec![*base],
        IrInst::StringLen { s, .. }
        | IrInst::StringLines { s, .. }
        | IrInst::StringParseFloat { s, .. } => vec![*s],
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
        IrInst::RegexCompile { pattern, .. } => vec![*pattern],
        IrInst::RegexIsMatch { re, text, .. }
        | IrInst::RegexFind { re, text, .. }
        | IrInst::RegexFindAllPairs { re, text, .. }
        | IrInst::RegexCapturesFlat { re, text, .. }
        | IrInst::RegexCapturesAllFlat { re, text, .. }
        | IrInst::RegexSplit { re, text, .. } => vec![*re, *text],
        IrInst::RegexReplace { re, text, rep, .. }
        | IrInst::RegexReplaceAll { re, text, rep, .. } => vec![*re, *text, *rep],
        IrInst::RegexEscape { text, .. } => vec![*text],
        IrInst::RegexSliceUtf8 {
            text, start, end, ..
        } => vec![*text, *start, *end],
        IrInst::SqliteOpenInMemory { .. } => Vec::new(),
        IrInst::SqliteOpen { path, .. } | IrInst::SqliteOpenCached { path, .. } => vec![*path],
        IrInst::PgConnect { dsn, .. } | IrInst::PgConnectCached { dsn, .. } => vec![*dsn],
        IrInst::SqliteExecute {
            db, sql, params, ..
        }
        | IrInst::SqliteQuery {
            db, sql, params, ..
        }
        | IrInst::PgExecute {
            db, sql, params, ..
        }
        | IrInst::PgQuery {
            db, sql, params, ..
        } => vec![*db, *sql, *params],
        IrInst::SqliteTx { db, .. }
        | IrInst::PgTx { db, .. }
        | IrInst::SqliteClose { db }
        | IrInst::PgClose { db } => vec![*db],
        IrInst::HobCreate { cfg, .. } => vec![*cfg],
        IrInst::HobDestroy { h } | IrInst::HobWake { h, .. } => vec![*h],
        IrInst::HobPollEvent { h, timeout_ms, .. } => vec![*h, *timeout_ms],
        IrInst::HobSubmitFrame { h, frame, .. } => vec![*h, *frame],
        IrInst::HobMeasureText {
            h, text, font_size, ..
        } => vec![*h, *text, *font_size],
        IrInst::StringByteAt { s, index, .. } => vec![*s, *index],
        IrInst::StringDecodeChar { s, pos, .. } => vec![*s, *pos],
        IrInst::StringConcat { a, b, .. }
        | IrInst::StringEq { a, b, .. }
        | IrInst::StringCmp { a, b, .. } => vec![*a, *b],
        IrInst::StringAppend { suffix, .. } => vec![*suffix],
        IrInst::StringJoin { vec, sep, .. } => vec![*vec, *sep],
        IrInst::ShowPrim { val, .. } | IrInst::HashPrim { val, .. } => vec![*val],
        IrInst::FloatFormatFixed { val, digits, .. } => vec![*val, *digits],
        IrInst::FromStrPrim { s, .. } => vec![*s],
        IrInst::VecRepeatByte { val, count, .. } => vec![*val, *count],
        IrInst::VecFromInlineArray { arr, .. } => vec![*arr],
        IrInst::VecLen { vec, .. } | IrInst::VecDropElems { vec, .. } => vec![*vec],
        IrInst::Assert { cond, msg } => {
            let mut uses = vec![*cond];
            if let Some(m) = msg {
                uses.push(*m);
            }
            uses
        }
        IrInst::VecGetRaw { vec, index, .. }
        | IrInst::VecFieldGet { vec, index, .. }
        | IrInst::VecGetOpt { vec, index, .. } => vec![*vec, *index],
        IrInst::VecDataPtr { vec, .. } => vec![*vec],
        IrInst::VecGetUnchecked {
            vec,
            data_ptr,
            index,
            ..
        } => vec![*vec, *data_ptr, *index],
        IrInst::VecSet { index, .. } => vec![*index],
        IrInst::VecSetUnchecked {
            data_ptr,
            index,
            val,
            ..
        } => vec![*data_ptr, *index, *val],
        IrInst::VecSetFields { index, fields, .. } => {
            let mut out = Vec::with_capacity(1 + fields.len());
            out.push(*index);
            out.extend(fields.iter().copied().flatten());
            out
        }
        IrInst::VecEnsureUnique { extra_cap, .. } => vec![*extra_cap],
        IrInst::VecSwap { i, j, .. } => vec![*i, *j],
        IrInst::VecTruncate { new_len, .. } => vec![*new_len],
        IrInst::SliceFromVec {
            vec, start, end, ..
        } => vec![*vec, *start, *end],
        IrInst::SliceFromSlice {
            slice, start, end, ..
        } => vec![*slice, *start, *end],
        IrInst::SliceLen { slice, .. } | IrInst::SliceToVec { slice, .. } => vec![*slice],
        IrInst::SliceGetRaw { slice, index, .. }
        | IrInst::SliceFieldGet { slice, index, .. }
        | IrInst::SliceGetOpt { slice, index, .. } => vec![*slice, *index],
        IrInst::SliceViewSet {
            view,
            src,
            start,
            len,
            ..
        } => vec![*view, *src, *start, *len],
        IrInst::DequeLen { deque, .. } => vec![*deque],
        IrInst::DequeGetRaw { deque, index, .. } | IrInst::DequeGetOpt { deque, index, .. } => {
            vec![*deque, *index]
        }
        IrInst::MapLen { map, .. }
        | IrInst::MapKeys { map, .. }
        | IrInst::MapValues { map, .. }
        | IrInst::MapUsedEntries { map, .. } => vec![*map],
        IrInst::MapGet { map, key, .. } | IrInst::MapContains { map, key, .. } => vec![*map, *key],
        IrInst::MapRemove { key, .. } => vec![*key],
        IrInst::MapEntryLive { map, slot, .. }
        | IrInst::MapEntryKey { map, slot, .. }
        | IrInst::MapEntryVal { map, slot, .. } => {
            vec![*map, *slot]
        }
        IrInst::SortedMapLen { map, .. }
        | IrInst::SortedMapMinKey { map, .. }
        | IrInst::SortedMapKeys { map, .. } => vec![*map],
        IrInst::SortedMapGet { map, key, .. } => vec![*map, *key],
        IrInst::SortedMapEntryKey { map, idx, .. } | IrInst::SortedMapEntryVal { map, idx, .. } => {
            vec![*map, *idx]
        }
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
        IrInst::RcInc { ptr } | IrInst::RcDec { ptr, .. } | IrInst::RcIsUnique { ptr, .. } => {
            vec![*ptr]
        }
        IrInst::InlineArrayDropElems { arr, .. } => vec![*arr],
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

fn inst_extracts_child_ptr(inst: &IrInst, structs: &[StructLayout]) -> bool {
    match inst {
        IrInst::VecGetRaw { elem_ty, .. } | IrInst::SliceGetRaw { elem_ty, .. } => {
            crate::layout::is_inline_pod_struct(structs, *elem_ty).is_none()
        }
        IrInst::StructGet { .. }
        | IrInst::EnumPayloadGet { .. }
        | IrInst::InlineArrayGetConst { .. }
        | IrInst::InlineArrayGetDyn { .. }
        | IrInst::GridGetRaw { .. }
        | IrInst::DequeGetRaw { .. }
        | IrInst::MapEntryKey { .. }
        | IrInst::MapEntryVal { .. }
        | IrInst::SortedMapEntryKey { .. }
        | IrInst::SortedMapEntryVal { .. } => true,
        _ => false,
    }
}

/// Returns true iff `inst` only reads `target` without capturing, returning, mutating, freeing,
/// inspecting uniqueness (`RcIsUnique`), or transferring ownership of `target`.
fn inst_is_safe_borrowed_child_use(
    target: LocalId,
    inst: &IrInst,
    callee_borrows: &[Vec<bool>],
) -> bool {
    match inst {
        IrInst::EnumTag { base, .. } | IrInst::EnumPayloadGet { base, .. } => *base == target,
        IrInst::StringLen { s, .. } => *s == target,
        IrInst::StringEq { a, b, .. } | IrInst::StringCmp { a, b, .. } => {
            *a == target || *b == target
        }
        IrInst::Call {
            func: callee, args, ..
        }
        | IrInst::CallMulti {
            func: callee, args, ..
        } => {
            let borrows = callee_borrows.get(callee.0 as usize);
            args.iter().enumerate().all(|(idx, &arg)| {
                arg != target || borrows.and_then(|b| b.get(idx)).copied().unwrap_or(false)
            })
        }
        _ => false,
    }
}

/// Returns true iff `inst` is a strictly read-only use of a `Borrowed` `VecPtr` parameter `pid`
/// (whitelist only — every other instruction, including `Copy`, `CallMulti`, `CallIndirect`,
/// `DictCall`, `EffectCall`, `HostCall`, `ExternCall`, `VecGetOpt`, and all `Vec` mutators,
/// immediately disqualifies `pid`).
fn inst_is_readonly_vec_use(
    pid: LocalId,
    inst: &IrInst,
    callee_borrows: &[Vec<bool>],
    readonly_vec_params: &[Vec<bool>],
    id_to_idx: &HashMap<crate::ir::FuncId, usize>,
) -> bool {
    match inst {
        IrInst::VecLen { vec, .. } => *vec == pid,
        IrInst::VecGetRaw { vec, index, .. } => *vec == pid && *index != pid,
        IrInst::Call {
            func: callee, args, ..
        } => {
            let Some(&cidx) = id_to_idx.get(callee) else {
                return false;
            };
            let borrows = &callee_borrows[cidx];
            let ro = &readonly_vec_params[cidx];
            args.iter().enumerate().all(|(slot, &arg)| {
                arg != pid
                    || (borrows.get(slot).copied().unwrap_or(false)
                        && ro.get(slot).copied().unwrap_or(false))
            })
        }
        _ => false,
    }
}

/// Computes an interprocedural shrinking fixed point of non-unit parameter slots that are
/// `IrType::VecPtr`, `Ownership::Borrowed`, never reassigned, never used in any terminator, and
/// used strictly by read-only `Vec` inspections (`VecLen`, `VecGetRaw`) or forwarded to other
/// proven-read-only direct-`Call` `VecPtr` slots across all blocks (including dead blocks).
fn compute_readonly_vec_params(module: &IrModule, callee_borrows: &[Vec<bool>]) -> Vec<Vec<bool>> {
    let id_to_idx: HashMap<crate::ir::FuncId, usize> = module
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.id, i))
        .collect();

    // Seed optimistically: every non-unit `Borrowed` `VecPtr` param with zero re-definitions.
    let mut ro: Vec<Vec<bool>> = Vec::with_capacity(module.functions.len());
    let mut slot_locals: Vec<Vec<LocalId>> = Vec::with_capacity(module.functions.len());
    for func in &module.functions {
        let mut def_counts: HashMap<LocalId, usize> = HashMap::new();
        for bb in &func.blocks {
            for inst in &bb.insts {
                for d in crate::effects::inst_defs(inst) {
                    *def_counts.entry(d).or_insert(0) += 1;
                }
            }
        }
        let mut flags = Vec::new();
        let mut locals = Vec::new();
        for &(lid, ty, own) in &func.params {
            if ty == IrType::Unit {
                continue;
            }
            let eligible = ty == IrType::VecPtr
                && own == Ownership::Borrowed
                && def_counts.get(&lid).copied().unwrap_or(0) == 0;
            flags.push(eligible);
            locals.push(lid);
        }
        ro.push(flags);
        slot_locals.push(locals);
    }

    let mut changed = true;
    while changed {
        changed = false;
        for (fi, func) in module.functions.iter().enumerate() {
            for slot in 0..ro[fi].len() {
                if !ro[fi][slot] {
                    continue;
                }
                let pid = slot_locals[fi][slot];
                let mut ok = true;
                'outer: for bb in &func.blocks {
                    if term_uses(&bb.term).contains(&pid) {
                        ok = false;
                        break;
                    }
                    for inst in &bb.insts {
                        if inst_all_uses(inst, callee_borrows).contains(&pid)
                            && !inst_is_readonly_vec_use(pid, inst, callee_borrows, &ro, &id_to_idx)
                        {
                            ok = false;
                            break 'outer;
                        }
                    }
                }
                if !ok {
                    ro[fi][slot] = false;
                    changed = true;
                }
            }
        }
    }

    ro
}

fn readonly_vec_locals_for_fn(func: &IrFunction, flags: &[bool]) -> HashSet<LocalId> {
    let mut out = HashSet::new();
    let mut slot = 0usize;
    for &(lid, ty, _) in &func.params {
        if ty == IrType::Unit {
            continue;
        }
        if flags.get(slot).copied().unwrap_or(false) {
            out.insert(lid);
        }
        slot += 1;
    }
    out
}

/// Computes the maximal conservative set of single-def locals extracted via immutable
/// `EnumPayloadGet` chains rooted at `Borrowed` `EnumPtr` parameters, or via `VecGetRaw`
/// (`elem_ty: IrType::EnumPtr(_)`) rooted at interprocedurally proven-unmutated `Borrowed`
/// `VecPtr` parameters, that are used strictly by read-only or `Borrowed` direct-call
/// operations across the entire function (including dead blocks).
///
/// Locals in the returned set skip both extraction `RcInc` and all `RcDec` drops.
fn compute_borrowed_children(
    func: &IrFunction,
    borrowed_params: &HashSet<LocalId>,
    readonly_vec_params: &HashSet<LocalId>,
    callee_borrows: &[Vec<bool>],
    is_rc: impl Fn(LocalId) -> bool,
) -> HashSet<LocalId> {
    if borrowed_params.is_empty() && readonly_vec_params.is_empty() {
        return HashSet::new();
    }

    let param_ids: HashSet<LocalId> = func.params.iter().map(|(id, _, _)| *id).collect();
    let mut def_counts: HashMap<LocalId, usize> = HashMap::new();
    let mut invalidated_roots: HashSet<LocalId> = HashSet::new();

    for bb in &func.blocks {
        for inst in &bb.insts {
            for d in crate::effects::inst_defs(inst) {
                *def_counts.entry(d).or_insert(0) += 1;
            }
            match inst {
                IrInst::StructSetInPlace { base, .. } => {
                    invalidated_roots.insert(*base);
                }
                IrInst::RcDec { ptr, .. } => {
                    invalidated_roots.insert(*ptr);
                }
                _ => {}
            }
        }
    }

    let valid_enum_roots: HashSet<LocalId> = borrowed_params
        .iter()
        .copied()
        .filter(|p| def_counts.get(p).copied().unwrap_or(0) == 0 && !invalidated_roots.contains(p))
        .collect();
    let valid_vec_roots: HashSet<LocalId> = readonly_vec_params
        .iter()
        .copied()
        .filter(|p| def_counts.get(p).copied().unwrap_or(0) == 0 && !invalidated_roots.contains(p))
        .collect();
    if valid_enum_roots.is_empty() && valid_vec_roots.is_empty() {
        return HashSet::new();
    }

    // Collect single-def candidates: `EnumPayloadGet` (rooted at enum roots or other safe children)
    // and `VecGetRaw` loading `IrType::EnumPtr(_)` strictly from proven-unmutated `VecPtr` roots.
    let mut parent: HashMap<LocalId, (LocalId, bool)> = HashMap::new();
    for bb in &func.blocks {
        for inst in &bb.insts {
            match *inst {
                IrInst::EnumPayloadGet { dst, base, .. }
                    if is_rc(dst)
                        && def_counts.get(&dst).copied().unwrap_or(0) == 1
                        && !param_ids.contains(&dst) =>
                {
                    parent.insert(dst, (base, false));
                }
                IrInst::VecGetRaw {
                    dst,
                    vec,
                    elem_ty: IrType::EnumPtr(_),
                    ..
                } if is_rc(dst)
                    && def_counts.get(&dst).copied().unwrap_or(0) == 1
                    && !param_ids.contains(&dst)
                    && valid_vec_roots.contains(&vec) =>
                {
                    parent.insert(dst, (vec, true));
                }
                _ => {}
            }
        }
    }
    if parent.is_empty() {
        return HashSet::new();
    }

    let mut safe: HashSet<LocalId> = parent.keys().copied().collect();

    // Immediately disqualify any candidate with a forbidden instruction use or any terminator use.
    for bb in &func.blocks {
        for inst in &bb.insts {
            for u in inst_all_uses(inst, callee_borrows) {
                if safe.contains(&u) && !inst_is_safe_borrowed_child_use(u, inst, callee_borrows) {
                    safe.remove(&u);
                }
            }
        }
        for u in term_uses(&bb.term) {
            safe.remove(&u);
        }
    }

    // Shrinking fixed point: keep a candidate only if its parent is a valid root or still safe.
    let mut changed = true;
    while changed {
        let to_remove: Vec<LocalId> = safe
            .iter()
            .copied()
            .filter(|c| {
                let (p, from_vec) = parent[c];
                if from_vec {
                    !valid_vec_roots.contains(&p)
                } else {
                    !valid_enum_roots.contains(&p) && !safe.contains(&p)
                }
            })
            .collect();
        changed = !to_remove.is_empty();
        for c in to_remove {
            safe.remove(&c);
        }
    }

    safe
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::FnEffectFlags;
    use crate::ir::{
        BasicBlock, BlockId, EnumId, EnumLayout, FieldLayout, FuncId, IrBinOp, StructId,
        VariantLayout,
    };

    fn make_tree_enum() -> EnumLayout {
        EnumLayout {
            id: EnumId(0),
            name: "Tree".to_string(),
            is_unit_only: false,
            variants: vec![
                VariantLayout {
                    tag: 0,
                    name: "Leaf".to_string(),
                    payloads: vec![],
                    total_size: 8,
                },
                VariantLayout {
                    tag: 1,
                    name: "Node".to_string(),
                    payloads: vec![
                        FieldLayout {
                            name: "_0".to_string(),
                            ty: IrType::EnumPtr(EnumId(0)),
                            offset: 8,
                            size: 4,
                        },
                        FieldLayout {
                            name: "_1".to_string(),
                            ty: IrType::EnumPtr(EnumId(0)),
                            offset: 12,
                            size: 4,
                        },
                    ],
                    total_size: 16,
                },
            ],
        }
    }

    fn base_module(functions: Vec<IrFunction>) -> IrModule {
        IrModule {
            module_name: None,
            source_locs: vec![],
            structs: vec![],
            enums: vec![make_tree_enum()],
            inline_arrays: vec![],
            dicts: vec![],
            extern_fns: vec![],
            strings: vec![],
            functions,
            entry_func: Some(FuncId(0)),
            exports: vec![],
            tests: vec![],
            required_runtime_features: Default::default(),
        }
    }

    fn count_rc_for(func: &IrFunction, target: LocalId) -> (usize, usize) {
        let mut incs = 0;
        let mut decs = 0;
        for bb in &func.blocks {
            for inst in &bb.insts {
                match inst {
                    IrInst::RcInc { ptr } if *ptr == target => incs += 1,
                    IrInst::RcDec { ptr, .. } if *ptr == target => decs += 1,
                    _ => {}
                }
            }
        }
        (incs, decs)
    }

    fn mk_fn(
        id: u32,
        name: &str,
        params: Vec<(LocalId, IrType, Ownership)>,
        locals: Vec<IrType>,
        ret_type: IrType,
        blocks: Vec<BasicBlock>,
    ) -> IrFunction {
        IrFunction {
            id: FuncId(id),
            name: name.to_string(),
            params,
            ret_type,
            effects: FnEffectFlags::empty(),
            locals,
            blocks,
        }
    }

    fn bb(id: u32, insts: Vec<IrInst>, term: Terminator) -> BasicBlock {
        BasicBlock {
            id: BlockId(id),
            insts,
            inst_locs: vec![None; 0],
            term,
        }
    }

    #[test]
    fn check_tree_borrowed_children_elide_all_rc() {
        let t = IrType::EnumPtr(EnumId(0));
        // fn check(t: Borrowed Tree) -> i64 { match t { Leaf -> 1, Node(l, r) -> 1 + check(l) + check(r) } }
        let f = mk_fn(
            0,
            "check",
            vec![(LocalId(0), t, Ownership::Borrowed)],
            vec![
                t,
                IrType::I32,
                t,
                t,
                IrType::I64,
                IrType::I64,
                IrType::I64,
                IrType::I64,
                IrType::I64,
            ],
            IrType::I64,
            vec![
                bb(
                    0,
                    vec![IrInst::EnumTag {
                        dst: LocalId(1),
                        enum_id: EnumId(0),
                        base: LocalId(0),
                    }],
                    Terminator::Switch {
                        scrutinee: LocalId(1),
                        scrutinee_ty: IrType::I32,
                        cases: vec![(0, BlockId(1))],
                        default: BlockId(2),
                    },
                ),
                bb(
                    1,
                    vec![IrInst::ConstI64 {
                        dst: LocalId(4),
                        val: 1,
                    }],
                    Terminator::Return {
                        value: Some(LocalId(4)),
                    },
                ),
                bb(
                    2,
                    vec![
                        IrInst::EnumPayloadGet {
                            dst: LocalId(2),
                            base: LocalId(0),
                            enum_id: EnumId(0),
                            tag: 1,
                            field_idx: 0,
                        },
                        IrInst::EnumPayloadGet {
                            dst: LocalId(3),
                            base: LocalId(0),
                            enum_id: EnumId(0),
                            tag: 1,
                            field_idx: 1,
                        },
                        IrInst::Call {
                            dst: Some(LocalId(5)),
                            func: FuncId(0),
                            args: vec![LocalId(2)],
                        },
                        IrInst::Call {
                            dst: Some(LocalId(6)),
                            func: FuncId(0),
                            args: vec![LocalId(3)],
                        },
                        IrInst::BinOp {
                            dst: LocalId(7),
                            op: IrBinOp::Add,
                            operand_ty: IrType::I64,
                            lhs: LocalId(5),
                            rhs: LocalId(6),
                        },
                    ],
                    Terminator::Return {
                        value: Some(LocalId(7)),
                    },
                ),
            ],
        );
        let mut m = base_module(vec![f]);
        insert_reference_counting(&mut m);
        assert_eq!(count_rc_for(&m.functions[0], LocalId(2)), (0, 0));
        assert_eq!(count_rc_for(&m.functions[0], LocalId(3)), (0, 0));
    }

    #[test]
    fn nested_borrowed_chain_elides_both_levels() {
        let t = IrType::EnumPtr(EnumId(0));
        let f = mk_fn(
            0,
            "nested",
            vec![(LocalId(0), t, Ownership::Borrowed)],
            vec![t, t, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::EnumPayloadGet {
                        dst: LocalId(1),
                        base: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 0,
                    },
                    IrInst::EnumPayloadGet {
                        dst: LocalId(2),
                        base: LocalId(1),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 1,
                    },
                    IrInst::EnumTag {
                        dst: LocalId(3),
                        enum_id: EnumId(0),
                        base: LocalId(2),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(3)),
                },
            )],
        );
        let mut m = base_module(vec![f]);
        insert_reference_counting(&mut m);
        assert_eq!(count_rc_for(&m.functions[0], LocalId(1)), (0, 0));
        assert_eq!(count_rc_for(&m.functions[0], LocalId(2)), (0, 0));
    }

    #[test]
    fn mixed_siblings_elide_only_borrowed_child() {
        let t = IrType::EnumPtr(EnumId(0));
        let f = mk_fn(
            0,
            "mixed",
            vec![(LocalId(0), t, Ownership::Borrowed)],
            vec![t, t, t, IrType::I32],
            t,
            vec![bb(
                0,
                vec![
                    IrInst::EnumPayloadGet {
                        dst: LocalId(1),
                        base: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 0,
                    },
                    IrInst::EnumPayloadGet {
                        dst: LocalId(2),
                        base: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 1,
                    },
                    IrInst::EnumTag {
                        dst: LocalId(3),
                        enum_id: EnumId(0),
                        base: LocalId(1),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(2)),
                },
            )],
        );
        let mut m = base_module(vec![f]);
        insert_reference_counting(&mut m);
        assert_eq!(
            count_rc_for(&m.functions[0], LocalId(1)),
            (0, 0),
            "read-only sibling elides RC"
        );
        assert_eq!(
            count_rc_for(&m.functions[0], LocalId(2)),
            (1, 0),
            "returned sibling keeps extraction RcInc"
        );
    }

    #[test]
    fn escape_on_one_branch_disqualifies_child_globally() {
        let t = IrType::EnumPtr(EnumId(0));
        let f = mk_fn(
            0,
            "maybe_escape",
            vec![
                (LocalId(0), t, Ownership::Borrowed),
                (LocalId(1), IrType::Bool, Ownership::Owned),
            ],
            vec![t, IrType::Bool, t, IrType::I32, t],
            t,
            vec![
                bb(
                    0,
                    vec![IrInst::EnumPayloadGet {
                        dst: LocalId(2),
                        base: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 0,
                    }],
                    Terminator::Branch {
                        cond: LocalId(1),
                        then_bb: BlockId(1),
                        else_bb: BlockId(2),
                    },
                ),
                bb(
                    1,
                    vec![],
                    Terminator::Return {
                        value: Some(LocalId(2)),
                    },
                ),
                bb(
                    2,
                    vec![
                        IrInst::EnumTag {
                            dst: LocalId(3),
                            enum_id: EnumId(0),
                            base: LocalId(2),
                        },
                        IrInst::EnumNew {
                            dst: LocalId(4),
                            enum_id: EnumId(0),
                            tag: 0,
                            payloads: vec![],
                        },
                    ],
                    Terminator::Return {
                        value: Some(LocalId(4)),
                    },
                ),
            ],
        );
        let mut m = base_module(vec![f]);
        insert_reference_counting(&mut m);
        assert_eq!(
            count_rc_for(&m.functions[0], LocalId(2)),
            (1, 1),
            "must retain and drop on non-returning arm"
        );
    }

    #[test]
    fn child_passed_to_mixed_borrowed_and_owned_slots_keeps_rc() {
        let t = IrType::EnumPtr(EnumId(0));
        let callee = mk_fn(
            1,
            "pair",
            vec![
                (LocalId(0), t, Ownership::Borrowed),
                (LocalId(1), t, Ownership::Owned),
            ],
            vec![t, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![IrInst::EnumTag {
                    dst: LocalId(2),
                    enum_id: EnumId(0),
                    base: LocalId(0),
                }],
                Terminator::Return {
                    value: Some(LocalId(2)),
                },
            )],
        );
        let caller = mk_fn(
            0,
            "caller",
            vec![(LocalId(0), t, Ownership::Borrowed)],
            vec![t, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::EnumPayloadGet {
                        dst: LocalId(1),
                        base: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 0,
                    },
                    IrInst::Call {
                        dst: Some(LocalId(2)),
                        func: FuncId(1),
                        args: vec![LocalId(1), LocalId(1)],
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(2)),
                },
            )],
        );
        let mut m = base_module(vec![caller, callee]);
        insert_reference_counting(&mut m);
        // Child gets extraction RcInc + extra RcInc for Owned slot while Borrowed slot stays alive, then dead_borrowed drops remaining ref.
        let (incs, decs) = count_rc_for(&m.functions[0], LocalId(1));
        assert_eq!(
            incs, 2,
            "must retain on extraction and for Borrowed+Owned alias"
        );
        assert_eq!(decs, 1, "must drop caller's remaining ref after call");
    }

    #[test]
    fn owned_parent_and_reassigned_child_keep_rc() {
        let t = IrType::EnumPtr(EnumId(0));
        let owned_fn = mk_fn(
            0,
            "owned_parent",
            vec![(LocalId(0), t, Ownership::Owned)],
            vec![t, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::EnumPayloadGet {
                        dst: LocalId(1),
                        base: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 0,
                    },
                    IrInst::EnumTag {
                        dst: LocalId(2),
                        enum_id: EnumId(0),
                        base: LocalId(1),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(2)),
                },
            )],
        );
        let mut m1 = base_module(vec![owned_fn]);
        insert_reference_counting(&mut m1);
        assert_eq!(count_rc_for(&m1.functions[0], LocalId(1)), (1, 1));

        let reassigned_fn = mk_fn(
            0,
            "reassigned",
            vec![
                (LocalId(0), t, Ownership::Borrowed),
                (LocalId(1), IrType::Bool, Ownership::Owned),
            ],
            vec![t, IrType::Bool, t, IrType::I32],
            IrType::I32,
            vec![
                bb(
                    0,
                    vec![IrInst::EnumPayloadGet {
                        dst: LocalId(2),
                        base: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 0,
                    }],
                    Terminator::Branch {
                        cond: LocalId(1),
                        then_bb: BlockId(1),
                        else_bb: BlockId(2),
                    },
                ),
                bb(
                    1,
                    vec![IrInst::EnumPayloadGet {
                        dst: LocalId(2),
                        base: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 1,
                    }],
                    Terminator::Jump { target: BlockId(2) },
                ),
                bb(
                    2,
                    vec![IrInst::EnumTag {
                        dst: LocalId(3),
                        enum_id: EnumId(0),
                        base: LocalId(2),
                    }],
                    Terminator::Return {
                        value: Some(LocalId(3)),
                    },
                ),
            ],
        );
        let mut m2 = base_module(vec![reassigned_fn]);
        insert_reference_counting(&mut m2);
        let (incs, decs) = count_rc_for(&m2.functions[0], LocalId(2));
        assert!(
            incs >= 2 && decs >= 1,
            "reassigned child must keep RC: ({incs}, {decs})"
        );
    }

    #[test]
    fn struct_set_in_place_on_root_disqualifies_borrowed_children() {
        let t = IrType::EnumPtr(EnumId(0));
        let f = mk_fn(
            0,
            "mut_root",
            vec![
                (LocalId(0), t, Ownership::Borrowed),
                (LocalId(1), IrType::I32, Ownership::Owned),
            ],
            vec![t, IrType::I32, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::EnumPayloadGet {
                        dst: LocalId(2),
                        base: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 1,
                        field_idx: 0,
                    },
                    IrInst::StructSetInPlace {
                        base: LocalId(0),
                        struct_id: StructId(0),
                        field_idx: 0,
                        value: LocalId(1),
                    },
                    IrInst::EnumTag {
                        dst: LocalId(3),
                        enum_id: EnumId(0),
                        base: LocalId(2),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(3)),
                },
            )],
        );
        let mut m = base_module(vec![f]);
        insert_reference_counting(&mut m);
        assert_eq!(count_rc_for(&m.functions[0], LocalId(2)), (1, 1));
    }

    #[test]
    fn caller_borrowed_and_owned_alias_local_emits_inc_and_post_call_dec() {
        let t = IrType::EnumPtr(EnumId(0));
        let callee = mk_fn(
            1,
            "pair",
            vec![
                (LocalId(0), t, Ownership::Borrowed),
                (LocalId(1), t, Ownership::Owned),
            ],
            vec![t, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![IrInst::EnumTag {
                    dst: LocalId(2),
                    enum_id: EnumId(0),
                    base: LocalId(0),
                }],
                Terminator::Return {
                    value: Some(LocalId(2)),
                },
            )],
        );
        let caller = mk_fn(
            0,
            "caller",
            vec![],
            vec![t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::EnumNew {
                        dst: LocalId(0),
                        enum_id: EnumId(0),
                        tag: 0,
                        payloads: vec![],
                    },
                    IrInst::Call {
                        dst: Some(LocalId(1)),
                        func: FuncId(1),
                        args: vec![LocalId(0), LocalId(0)],
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(1)),
                },
            )],
        );
        let mut m = base_module(vec![caller, callee]);
        insert_reference_counting(&mut m);
        assert_eq!(count_rc_for(&m.functions[0], LocalId(0)), (1, 1));
    }

    #[test]
    fn vec_get_raw_check_tree_shape_elides_all_rc() {
        let t = IrType::EnumPtr(EnumId(0));
        let f = mk_fn(
            0,
            "check_arena",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::I64, Ownership::Owned),
            ],
            vec![IrType::VecPtr, IrType::I64, t, IrType::I32, t, IrType::I64],
            IrType::I64,
            vec![
                bb(
                    0,
                    vec![
                        IrInst::VecGetRaw {
                            dst: LocalId(2),
                            vec: LocalId(0),
                            index: LocalId(1),
                            index_ty: IrType::I64,
                            elem_ty: t,
                        },
                        IrInst::EnumTag {
                            dst: LocalId(3),
                            enum_id: EnumId(0),
                            base: LocalId(2),
                        },
                    ],
                    Terminator::Switch {
                        scrutinee: LocalId(3),
                        scrutinee_ty: IrType::I32,
                        cases: vec![(0, BlockId(1))],
                        default: BlockId(2),
                    },
                ),
                bb(
                    1,
                    vec![IrInst::ConstI64 {
                        dst: LocalId(5),
                        val: 1,
                    }],
                    Terminator::Return {
                        value: Some(LocalId(5)),
                    },
                ),
                bb(
                    2,
                    vec![
                        IrInst::EnumPayloadGet {
                            dst: LocalId(4),
                            base: LocalId(2),
                            enum_id: EnumId(0),
                            tag: 1,
                            field_idx: 0,
                        },
                        IrInst::EnumTag {
                            dst: LocalId(3),
                            enum_id: EnumId(0),
                            base: LocalId(4),
                        },
                        IrInst::Call {
                            dst: Some(LocalId(5)),
                            func: FuncId(0),
                            args: vec![LocalId(0), LocalId(1)],
                        },
                    ],
                    Terminator::Return {
                        value: Some(LocalId(5)),
                    },
                ),
            ],
        );
        let mut m = base_module(vec![f]);
        insert_reference_counting(&mut m);
        assert_eq!(count_rc_for(&m.functions[0], LocalId(0)), (0, 0));
        assert_eq!(count_rc_for(&m.functions[0], LocalId(2)), (0, 0));
        // Transitive VecGetRaw(EnumPtr) -> EnumPayloadGet(EnumPtr) also elides RC!
        assert_eq!(count_rc_for(&m.functions[0], LocalId(4)), (0, 0));
    }

    #[test]
    fn mutated_vec_param_disqualifies_readonly_even_in_other_branch() {
        let t = IrType::EnumPtr(EnumId(0));
        let f = mk_fn(
            0,
            "mut_vec",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::I64, Ownership::Owned),
                (LocalId(2), IrType::Bool, Ownership::Owned),
            ],
            vec![
                IrType::VecPtr,
                IrType::I64,
                IrType::Bool,
                t,
                IrType::I32,
                IrType::VecPtr,
            ],
            IrType::I32,
            vec![
                bb(
                    0,
                    vec![IrInst::VecGetRaw {
                        dst: LocalId(3),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::I64,
                        elem_ty: t,
                    }],
                    Terminator::Branch {
                        cond: LocalId(2),
                        then_bb: BlockId(1),
                        else_bb: BlockId(2),
                    },
                ),
                bb(
                    1,
                    vec![IrInst::VecPush {
                        dst: LocalId(5),
                        vec: LocalId(0),
                        val: LocalId(1),
                        elem_ty: IrType::I64,
                    }],
                    Terminator::Jump { target: BlockId(2) },
                ),
                bb(
                    2,
                    vec![IrInst::EnumTag {
                        dst: LocalId(4),
                        enum_id: EnumId(0),
                        base: LocalId(3),
                    }],
                    Terminator::Return {
                        value: Some(LocalId(4)),
                    },
                ),
            ],
        );
        let mut m = base_module(vec![f]);
        insert_reference_counting(&mut m);
        assert_eq!(count_rc_for(&m.functions[0], LocalId(3)), (1, 1));
    }

    #[test]
    fn transitive_helper_mutation_disqualifies_caller_vec_param() {
        let t = IrType::EnumPtr(EnumId(0));
        let helper = mk_fn(
            1,
            "mut_helper",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::I64, Ownership::Owned),
            ],
            vec![IrType::VecPtr, IrType::I64, IrType::VecPtr],
            IrType::I64,
            vec![bb(
                0,
                vec![IrInst::VecPush {
                    dst: LocalId(2),
                    vec: LocalId(0),
                    val: LocalId(1),
                    elem_ty: IrType::I64,
                }],
                Terminator::Return {
                    value: Some(LocalId(1)),
                },
            )],
        );
        let caller = mk_fn(
            0,
            "outer",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::I64, Ownership::Owned),
            ],
            vec![IrType::VecPtr, IrType::I64, t, IrType::I64, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::VecGetRaw {
                        dst: LocalId(2),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::I64,
                        elem_ty: t,
                    },
                    IrInst::Call {
                        dst: Some(LocalId(3)),
                        func: FuncId(1),
                        args: vec![LocalId(0), LocalId(1)],
                    },
                    IrInst::EnumTag {
                        dst: LocalId(4),
                        enum_id: EnumId(0),
                        base: LocalId(2),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(4)),
                },
            )],
        );
        let mut m = base_module(vec![caller, helper]);
        insert_reference_counting(&mut m);
        assert_eq!(count_rc_for(&m.functions[0], LocalId(2)), (1, 1));
    }

    #[test]
    fn self_aliased_vec_call_disqualifies_when_second_slot_not_readonly() {
        let t = IrType::EnumPtr(EnumId(0));
        let callee = mk_fn(
            1,
            "aliased",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::VecPtr, Ownership::Owned),
                (LocalId(2), IrType::I64, Ownership::Owned),
            ],
            vec![IrType::VecPtr, IrType::VecPtr, IrType::I64, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::VecGetRaw {
                        dst: LocalId(3),
                        vec: LocalId(0),
                        index: LocalId(2),
                        index_ty: IrType::I64,
                        elem_ty: t,
                    },
                    IrInst::EnumTag {
                        dst: LocalId(4),
                        enum_id: EnumId(0),
                        base: LocalId(3),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(4)),
                },
            )],
        );
        let caller = mk_fn(
            0,
            "caller",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::I64, Ownership::Owned),
            ],
            vec![IrType::VecPtr, IrType::I64, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::VecGetRaw {
                        dst: LocalId(2),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::I64,
                        elem_ty: t,
                    },
                    IrInst::Call {
                        dst: Some(LocalId(3)),
                        func: FuncId(1),
                        args: vec![LocalId(0), LocalId(0), LocalId(1)],
                    },
                    IrInst::EnumTag {
                        dst: LocalId(3),
                        enum_id: EnumId(0),
                        base: LocalId(2),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(3)),
                },
            )],
        );
        let mut m = base_module(vec![caller, callee]);
        insert_reference_counting(&mut m);
        // Callee's param 0 is read-only, so its load elides RC; caller passes `(v, v)` with slot 1 Owned, so caller keeps RC!
        assert_eq!(count_rc_for(&m.functions[1], LocalId(3)), (0, 0));
        assert_eq!(count_rc_for(&m.functions[0], LocalId(2)), (1, 1));
        assert!(count_rc_for(&m.functions[0], LocalId(0)).0 >= 1);
    }

    #[test]
    fn non_enum_vec_get_raw_copy_reassigned_and_mixed_elems() {
        let t = IrType::EnumPtr(EnumId(0));
        // 1. Non-EnumPtr (VecPtr) must NOT be seeded as borrowed child.
        let non_enum = mk_fn(
            0,
            "non_enum",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::I64, Ownership::Owned),
            ],
            vec![IrType::VecPtr, IrType::I64, IrType::VecPtr, IrType::I64],
            IrType::I64,
            vec![bb(
                0,
                vec![
                    IrInst::VecGetRaw {
                        dst: LocalId(2),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::I64,
                        elem_ty: IrType::VecPtr,
                    },
                    IrInst::VecLen {
                        dst: LocalId(3),
                        vec: LocalId(2),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(3)),
                },
            )],
        );
        let mut m1 = base_module(vec![non_enum]);
        insert_reference_counting(&mut m1);
        assert_eq!(count_rc_for(&m1.functions[0], LocalId(2)), (1, 1));

        // 2. Copy(v) alias disqualifies readonly_vec_params.
        let aliased_copy = mk_fn(
            0,
            "copy_v",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::I64, Ownership::Owned),
            ],
            vec![IrType::VecPtr, IrType::I64, IrType::VecPtr, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::Copy {
                        dst: LocalId(2),
                        src: LocalId(0),
                    },
                    IrInst::VecGetRaw {
                        dst: LocalId(3),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::I64,
                        elem_ty: t,
                    },
                    IrInst::EnumTag {
                        dst: LocalId(4),
                        enum_id: EnumId(0),
                        base: LocalId(3),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(4)),
                },
            )],
        );
        let mut m2 = base_module(vec![aliased_copy]);
        insert_reference_counting(&mut m2);
        assert_eq!(count_rc_for(&m2.functions[0], LocalId(3)), (1, 1));

        // 3. Reassigned VecPtr param disqualifies readonly_vec_params.
        let reassigned_v = mk_fn(
            0,
            "reassigned_v",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::I64, Ownership::Owned),
            ],
            vec![IrType::VecPtr, IrType::I64, t, IrType::I32],
            IrType::I32,
            vec![bb(
                0,
                vec![
                    IrInst::VecNew {
                        dst: LocalId(0),
                        elem_ty: t,
                    },
                    IrInst::VecGetRaw {
                        dst: LocalId(2),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::I64,
                        elem_ty: t,
                    },
                    IrInst::EnumTag {
                        dst: LocalId(3),
                        enum_id: EnumId(0),
                        base: LocalId(2),
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(3)),
                },
            )],
        );
        let mut m3 = base_module(vec![reassigned_v]);
        insert_reference_counting(&mut m3);
        assert_eq!(count_rc_for(&m3.functions[0], LocalId(2)), (1, 1));

        // 4. Mixed elements: e1 borrowed-only elides RC, e2 returned keeps RC!
        let mixed = mk_fn(
            0,
            "mixed_elems",
            vec![
                (LocalId(0), IrType::VecPtr, Ownership::Borrowed),
                (LocalId(1), IrType::I64, Ownership::Owned),
            ],
            vec![IrType::VecPtr, IrType::I64, t, t, IrType::I32],
            t,
            vec![bb(
                0,
                vec![
                    IrInst::VecGetRaw {
                        dst: LocalId(2),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::I64,
                        elem_ty: t,
                    },
                    IrInst::EnumTag {
                        dst: LocalId(4),
                        enum_id: EnumId(0),
                        base: LocalId(2),
                    },
                    IrInst::VecGetRaw {
                        dst: LocalId(3),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::I64,
                        elem_ty: t,
                    },
                ],
                Terminator::Return {
                    value: Some(LocalId(3)),
                },
            )],
        );
        let mut m4 = base_module(vec![mixed]);
        insert_reference_counting(&mut m4);
        assert_eq!(count_rc_for(&m4.functions[0], LocalId(2)), (0, 0));
        assert_eq!(count_rc_for(&m4.functions[0], LocalId(3)).0, 1);
    }

    #[test]
    fn partial_edge_drops_split_critical_edges_without_splitting_full_joins() {
        // Models `lower_string_prefix_suffix`:
        //   bb0: branch cond(1) -> bb2 (early exit) | bb1 (loop header)
        //   bb1: branch cond(1) -> bb4 (loop body) | bb3 (matched)
        //   bb4: use StringPtr(0) (StringLen -> 2); branch cond(1) -> bb1 (backedge) | bb2 (mismatch)
        //   bb3: jump -> bb2 (sole pred bb1 -> drops 0 inside bb3; live_out[bb3] lacks 0)
        //   bb2: return Unit (preds = [bb0, bb4, bb3]; live_out agrees only partially!)
        let f = mk_fn(
            0,
            "partial_edge_drop",
            vec![
                (LocalId(0), IrType::StringPtr, Ownership::Owned),
                (LocalId(1), IrType::Bool, Ownership::Owned),
            ],
            vec![IrType::StringPtr, IrType::Bool, IrType::I64],
            IrType::Unit,
            vec![
                bb(
                    0,
                    vec![],
                    Terminator::Branch {
                        cond: LocalId(1),
                        then_bb: BlockId(2),
                        else_bb: BlockId(1),
                    },
                ),
                bb(
                    1,
                    vec![],
                    Terminator::Branch {
                        cond: LocalId(1),
                        then_bb: BlockId(4),
                        else_bb: BlockId(3),
                    },
                ),
                bb(2, vec![], Terminator::Return { value: None }),
                bb(3, vec![], Terminator::Jump { target: BlockId(2) }),
                bb(
                    4,
                    vec![IrInst::StringLen {
                        dst: LocalId(2),
                        s: LocalId(0),
                    }],
                    Terminator::Branch {
                        cond: LocalId(1),
                        then_bb: BlockId(1),
                        else_bb: BlockId(2),
                    },
                ),
            ],
        );
        let mut m = base_module(vec![f]);
        insert_reference_counting(&mut m);
        let out = &m.functions[0];
        // Original 5 blocks + 2 split trampolines (`bb0 -> bb2`, `bb4 -> bb2`).
        assert_eq!(out.blocks.len(), 7);
        assert_eq!(count_rc_for(out, LocalId(0)), (0, 3));
        // `bb2` must stay empty (drops live on edges, not double-dropped on merge).
        assert!(out.blocks[2].insts.is_empty());
        // `bb3` (sole pred bb1) drops LocalId(0) directly.
        assert!(matches!(
            out.blocks[3].insts.as_slice(),
            [IrInst::RcDec {
                ptr: LocalId(0),
                ..
            }]
        ));
        // Both `bb0`'s then_bb and `bb4`'s else_bb jump to distinct trampolines that drop LocalId(0) and jump to bb2.
        let Terminator::Branch {
            then_bb: t0,
            else_bb: e0,
            ..
        } = out.blocks[0].term
        else {
            panic!()
        };
        let Terminator::Branch {
            then_bb: t4,
            else_bb: e4,
            ..
        } = out.blocks[4].term
        else {
            panic!()
        };
        assert_eq!(e0, BlockId(1));
        assert_eq!(t4, BlockId(1));
        assert_ne!(t0, BlockId(2));
        assert_ne!(e4, BlockId(2));
        assert_ne!(t0, e4);
        for tramp in [t0, e4] {
            let tb = &out.blocks[tramp.0 as usize];
            assert!(matches!(
                tb.insts.as_slice(),
                [IrInst::RcDec {
                    ptr: LocalId(0),
                    ..
                }]
            ));
            assert!(matches!(tb.term, Terminator::Jump { target: BlockId(2) }));
        }

        // Full-join fast path: both predecessors of bb2 have LocalId(0) live out -> drop directly in bb2, no split!
        let full = mk_fn(
            0,
            "full_join_no_split",
            vec![
                (LocalId(0), IrType::StringPtr, Ownership::Owned),
                (LocalId(1), IrType::Bool, Ownership::Owned),
            ],
            vec![IrType::StringPtr, IrType::Bool, IrType::I64],
            IrType::Unit,
            vec![
                bb(
                    0,
                    vec![],
                    Terminator::Branch {
                        cond: LocalId(1),
                        then_bb: BlockId(2),
                        else_bb: BlockId(1),
                    },
                ),
                bb(
                    1,
                    vec![],
                    Terminator::Branch {
                        cond: LocalId(1),
                        then_bb: BlockId(3),
                        else_bb: BlockId(2),
                    },
                ),
                bb(2, vec![], Terminator::Return { value: None }),
                bb(
                    3,
                    vec![IrInst::StringLen {
                        dst: LocalId(2),
                        s: LocalId(0),
                    }],
                    Terminator::Return { value: None },
                ),
            ],
        );
        let mut m_full = base_module(vec![full]);
        insert_reference_counting(&mut m_full);
        let out_full = &m_full.functions[0];
        assert_eq!(out_full.blocks.len(), 4);
        assert_eq!(count_rc_for(out_full, LocalId(0)), (0, 2));
        assert!(matches!(
            out_full.blocks[2].insts.as_slice(),
            [IrInst::RcDec {
                ptr: LocalId(0),
                ..
            }]
        ));
    }
}
