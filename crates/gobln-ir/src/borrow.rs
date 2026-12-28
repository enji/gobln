use std::collections::{HashMap, HashSet};

use crate::ir::{FuncId, IrFunction, IrInst, IrModule, LocalId, Ownership, Terminator};
use crate::rc::{inst_consumed_uses_non_call, inst_def};

/// Interprocedural Borrow Inference (Escape Analysis) on `Typed IR`.
///
/// Marks read-only heap-RC function parameters that never escape (not returned, not stored
/// into aggregates/collections, not mutated via FBIP mutators, and not passed to `Owned`
/// parameters of callees) as `Ownership::Borrowed`.
///
/// Downstream effects:
/// - `rc.rs` omits `RcInc` at call sites and `RcDec` inside the callee for `Borrowed` parameters.
/// - `gobln-llvm` attaches LLVM `readonly` attributes to `Borrowed` pointer parameters.
pub fn infer_borrows(module: &mut IrModule) {
    let num_fns = module.functions.len();
    if num_fns == 0 {
        return;
    }

    // Address-taken functions (trait dicts, effect handlers, Map/SortedMap callbacks, async tasks)
    // keep uniform `Owned` ABI so indirect thunks never need per-target ownership dispatch.
    let mut address_taken: HashSet<FuncId> = HashSet::new();
    // Tier 2 closure bodies (`ClosureMake` targets): param 0 (`env`) MUST remain `Ownership::Borrowed`
    // while user params 1.. stay `Ownership::Owned` to match the uniform `CallIndirect` ABI.
    let mut closure_targets: HashSet<FuncId> = HashSet::new();
    for d in &module.dicts {
        for &m in &d.methods {
            address_taken.insert(m);
        }
    }
    for f in &module.functions {
        for bb in &f.blocks {
            for inst in &bb.insts {
                match inst {
                    IrInst::MapNew { hash_fn, eq_fn, .. } => {
                        if let Some(hf) = hash_fn {
                            address_taken.insert(*hf);
                        }
                        if let Some(ef) = eq_fn {
                            address_taken.insert(*ef);
                        }
                    }
                    IrInst::SortedMapNew {
                        cmp_fn: Some(cf), ..
                    } => {
                        address_taken.insert(*cf);
                    }
                    IrInst::EffectDictNew { op_funcs, .. } => {
                        for &of in op_funcs {
                            address_taken.insert(of);
                        }
                    }
                    IrInst::AsyncAllCall { fn_a, fn_b, .. }
                    | IrInst::AsyncRaceCall { fn_a, fn_b, .. } => {
                        address_taken.insert(*fn_a);
                        address_taken.insert(*fn_b);
                    }
                    IrInst::AsyncTimeoutCall { body_fn, .. }
                    | IrInst::AsyncOffloadCall { body_fn, .. } => {
                        address_taken.insert(*body_fn);
                    }
                    IrInst::FnMake { func, .. } => {
                        address_taken.insert(*func);
                    }
                    IrInst::ClosureMake { func, .. } => {
                        closure_targets.insert(*func);
                    }
                    _ => {}
                }
            }
        }
    }

    // Initialize: every heap-RC param of a non-address-taken function starts optimistically as `Borrowed`.
    // Non-heap-RC params keep `Owned` (value types have no RC).
    let mut borrowed: Vec<Vec<bool>> = module
        .functions
        .iter()
        .map(|f| {
            let is_addr = address_taken.contains(&f.id);
            let is_closure_target = closure_targets.contains(&f.id);
            f.params
                .iter()
                .enumerate()
                .map(|(pi, (_, ty, own))| {
                    if is_closure_target {
                        pi == 0 && ty.is_heap_rc()
                    } else if is_addr || !ty.is_heap_rc() {
                        *own == Ownership::Borrowed
                    } else {
                        true
                    }
                })
                .collect()
        })
        .collect();

    // Fixed-point propagation: if a parameter (or alias copied/converted from it) escapes, mark Owned (`false`).
    let mut changed = true;
    while changed {
        changed = false;
        for fi in 0..num_fns {
            if address_taken.contains(&module.functions[fi].id)
                || closure_targets.contains(&module.functions[fi].id)
            {
                continue;
            }
            let func = &module.functions[fi];
            let aliases = compute_param_aliases(func);
            let mut must_own = vec![false; func.params.len()];

            for bb in &func.blocks {
                for inst in &bb.insts {
                    // 1. Non-Call consuming instructions (StructNew, EnumNew, VecPush, MapInsert, DictCall, EffectCall, ...)
                    //    exclude pure `Copy` (including `retag`) which is tracked through `aliases` instead!
                    if !matches!(
                        inst,
                        IrInst::Copy { .. } | IrInst::Call { .. } | IrInst::CallMulti { .. }
                    ) {
                        for u in inst_consumed_uses_non_call(inst) {
                            if let Some(ps) = aliases.get(&u) {
                                for &pidx in ps {
                                    must_own[pidx] = true;
                                }
                            }
                        }
                    }

                    // 2. Direct `Call`: if callee param `j` is NOT borrowed, caller arg `j` must be Owned.
                    if let IrInst::Call {
                        func: callee, args, ..
                    }
                    | IrInst::CallMulti {
                        func: callee, args, ..
                    } = inst
                    {
                        let callee_idx = callee.0 as usize;
                        let callee_borrows = borrowed.get(callee_idx);
                        let callee_params = module.functions.get(callee_idx).map(|cf| &cf.params);
                        // Match non-unit IR args to callee's non-unit params in order.
                        let mut param_slot = 0usize;
                        for &arg in args {
                            if let Some(cparams) = callee_params {
                                while param_slot < cparams.len()
                                    && cparams[param_slot].1 == crate::ir::IrType::Unit
                                {
                                    param_slot += 1;
                                }
                            }
                            let is_callee_borrowed = callee_borrows
                                .and_then(|b| b.get(param_slot))
                                .copied()
                                .unwrap_or(false);
                            if !is_callee_borrowed && let Some(ps) = aliases.get(&arg) {
                                for &pidx in ps {
                                    must_own[pidx] = true;
                                }
                            }
                            param_slot += 1;
                        }
                    }
                }

                // 3. Returning a parameter (or alias of it) escapes -> must be Owned.
                match &bb.term {
                    Terminator::Return { value: Some(v) } => {
                        if let Some(ps) = aliases.get(v) {
                            for &pidx in ps {
                                must_own[pidx] = true;
                            }
                        }
                    }
                    Terminator::ReturnMulti { values } => {
                        for v in values {
                            if let Some(ps) = aliases.get(v) {
                                for &pidx in ps {
                                    must_own[pidx] = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            for (pi, &needs_own) in must_own.iter().enumerate() {
                if needs_own && borrowed[fi][pi] {
                    borrowed[fi][pi] = false;
                    changed = true;
                }
            }
        }
    }

    for (fi, func) in module.functions.iter_mut().enumerate() {
        for (pi, (_, ty, own)) in func.params.iter_mut().enumerate() {
            if ty.is_heap_rc() {
                *own = if borrowed[fi][pi] {
                    Ownership::Borrowed
                } else {
                    Ownership::Owned
                };
            }
        }
    }
}

/// Computes which parameter indices each local may alias through `Copy` / `StructGet` chains.
/// Tracking `StructGet` ensures that if a function extracts a heap-RC child from a struct parameter
/// and consumes/FBIP-mutates that child, the struct parameter is marked `Owned` so the caller can
/// transfer `rc == 1` ownership and let the callee drop the wrapper before in-place mutation.
fn compute_param_aliases(func: &IrFunction) -> HashMap<LocalId, HashSet<usize>> {
    let mut aliases: HashMap<LocalId, HashSet<usize>> = HashMap::new();
    for (idx, &(lid, ty, _)) in func.params.iter().enumerate() {
        if ty.is_heap_rc() {
            let mut s = HashSet::new();
            s.insert(idx);
            aliases.insert(lid, s);
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for bb in &func.blocks {
            for inst in &bb.insts {
                if let IrInst::Copy { dst, src } = inst
                    && let Some(src_set) = aliases.get(src).cloned()
                {
                    let entry = aliases.entry(*dst).or_default();
                    let before = entry.len();
                    entry.extend(src_set);
                    if entry.len() != before {
                        changed = true;
                    }
                } else if let IrInst::StructGet { dst, base, .. } = inst
                    && func
                        .locals
                        .get(dst.0 as usize)
                        .is_some_and(|t| t.is_heap_rc())
                    && let Some(base_set) = aliases.get(base).cloned()
                {
                    let entry = aliases.entry(*dst).or_default();
                    let before = entry.len();
                    entry.extend(base_set);
                    if entry.len() != before {
                        changed = true;
                    }
                } else if let Some(d) = inst_def(inst) {
                    // If a local is redefined by a fresh allocation, keep conservative union if in a loop/join.
                    let _ = d;
                }
            }
        }
    }
    aliases
}
