use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::ir::{
    BasicBlock, BlockId, DictId, FuncId, IrInst, IrModule, IrType, RcKind, Terminator,
};

/// Computes the deterministic set of optional runtime crate features required by all functions
/// currently present in `module` (called post-DCE so dead code never pulls optional runtimes).
pub fn compute_required_runtime_features(module: &IrModule) -> BTreeSet<String> {
    let mut features = BTreeSet::new();
    for func in &module.functions {
        if func.ret_type == IrType::BigIntPtr || func.locals.contains(&IrType::BigIntPtr) {
            features.insert("bigint".to_string());
        }
        if func.ret_type == IrType::RegexPtr || func.locals.contains(&IrType::RegexPtr) {
            features.insert("regex".to_string());
        }
        if func.ret_type == IrType::SqlitePtr || func.locals.contains(&IrType::SqlitePtr) {
            features.insert("sqlite".to_string());
        }
        if func.ret_type == IrType::PgPtr || func.locals.contains(&IrType::PgPtr) {
            features.insert("postgres".to_string());
        }
        if func.ret_type == IrType::HobPtr || func.locals.contains(&IrType::HobPtr) {
            features.insert("hob".to_string());
        }
        for bb in &func.blocks {
            for inst in &bb.insts {
                match inst {
                    IrInst::BigIntFromI64 { .. }
                    | IrInst::BigIntFromU64 { .. }
                    | IrInst::BigIntToI64 { .. }
                    | IrInst::BigIntToU64 { .. }
                    | IrInst::BigIntToF64 { .. }
                    | IrInst::BigIntUnary { .. }
                    | IrInst::BigIntBinary { .. }
                    | IrInst::BigIntPow { .. }
                    | IrInst::BigIntModPow { .. }
                    | IrInst::BigIntParseRadix { .. }
                    | IrInst::RcDec {
                        kind: RcKind::BigInt,
                        ..
                    } => {
                        features.insert("bigint".to_string());
                    }
                    IrInst::RegexCompile { .. }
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
                    | IrInst::RcDec {
                        kind: RcKind::Regex,
                        ..
                    } => {
                        features.insert("regex".to_string());
                    }
                    IrInst::SqliteOpenInMemory { .. }
                    | IrInst::SqliteOpen { .. }
                    | IrInst::SqliteOpenCached { .. }
                    | IrInst::SqliteExecute { .. }
                    | IrInst::SqliteQuery { .. }
                    | IrInst::SqliteTx { .. }
                    | IrInst::SqliteClose { .. } => {
                        features.insert("sqlite".to_string());
                    }
                    IrInst::PgConnect { .. }
                    | IrInst::PgConnectCached { .. }
                    | IrInst::PgExecute { .. }
                    | IrInst::PgQuery { .. }
                    | IrInst::PgTx { .. }
                    | IrInst::PgClose { .. } => {
                        features.insert("postgres".to_string());
                    }
                    IrInst::HobCreate { .. }
                    | IrInst::HobDestroy { .. }
                    | IrInst::HobPollEvent { .. }
                    | IrInst::HobSubmitFrame { .. }
                    | IrInst::HobMeasureText { .. }
                    | IrInst::HobWake { .. } => {
                        features.insert("hob".to_string());
                    }
                    _ => {}
                }
            }
        }
    }
    features
}

/// Reachability Dead Code Elimination (DCE) on Typed IR.
/// - When `keep_tests == false` (`gob build` / `gob run`): traces strictly from `entry_func` (`main`),
///   eliminating all `test "..." { ... }` blocks, test-only helpers, unused stdlib functions, and unused trait dicts.
/// - When `keep_tests == true` (`gob test`): traces from all `test` roots (and `entry_func` if present).
pub fn eliminate_dead_code(module: &mut IrModule, keep_tests: bool) {
    let mut reachable: HashSet<FuncId> = HashSet::new();
    let mut reachable_dicts: HashSet<DictId> = HashSet::new();
    let mut queue: VecDeque<FuncId> = VecDeque::new();
    // Default host-op wrappers (`Console`, `Fs`, `Clock`, `Shell`, `Async`) referenced in reachable
    // `EffectDictNew` instructions are only traced (keeping their `HostCall` bodies) when a reachable
    // `EffectCall` matches their `(op_idx, arg_tys, ret_ty)` slot. Uncalled slots keep an
    // `Unreachable` stub so table indices stay intact without emitting unused `gobln_host` imports.
    let mut deferred_host_slots: HashMap<(u32, Vec<IrType>, IrType), Vec<FuncId>> = HashMap::new();
    let mut called_effect_slots: HashSet<(u32, Vec<IrType>, IrType)> = HashSet::new();
    let mut slot_stub_funcs: HashSet<FuncId> = HashSet::new();

    if keep_tests {
        for t in &module.tests {
            if reachable.insert(t.func) {
                queue.push_back(t.func);
            }
        }
    } else {
        module.tests.clear();
    }
    for (_, exp_fid) in &module.exports {
        if reachable.insert(*exp_fid) {
            queue.push_back(*exp_fid);
        }
    }
    if let Some(entry) = module.entry_func
        && reachable.insert(entry)
    {
        queue.push_back(entry);
    }
    if !keep_tests && module.entry_func.is_none() && module.exports.is_empty() {
        return;
    }

    while let Some(fid) = queue.pop_front() {
        let Some(func) = module.functions.get(fid.0 as usize) else {
            continue;
        };
        for bb in &func.blocks {
            for inst in &bb.insts {
                match inst {
                    IrInst::Call { func: callee, .. } | IrInst::CallMulti { func: callee, .. } => {
                        if reachable.insert(*callee) {
                            queue.push_back(*callee);
                        }
                    }
                    IrInst::DictNew { dict_id, .. } => {
                        if reachable_dicts.insert(*dict_id)
                            && let Some(dict) = module.dicts.get(dict_id.0 as usize)
                        {
                            for &m in &dict.methods {
                                if reachable.insert(m) {
                                    queue.push_back(m);
                                }
                            }
                        }
                    }
                    IrInst::MapNew { hash_fn, eq_fn, .. } => {
                        if let Some(hf) = hash_fn
                            && reachable.insert(*hf)
                        {
                            queue.push_back(*hf);
                        }
                        if let Some(ef) = eq_fn
                            && reachable.insert(*ef)
                        {
                            queue.push_back(*ef);
                        }
                    }
                    IrInst::SortedMapNew { cmp_fn, .. } => {
                        if let Some(cf) = cmp_fn
                            && reachable.insert(*cf)
                        {
                            queue.push_back(*cf);
                        }
                    }
                    IrInst::EffectDictNew { op_funcs, .. } => {
                        for (slot_idx, &of) in op_funcs.iter().enumerate() {
                            if let Some(op_fn) = module.functions.get(of.0 as usize)
                                && op_fn.name.starts_with("__gob_host_")
                            {
                                let sig = (
                                    slot_idx as u32,
                                    op_fn
                                        .params
                                        .iter()
                                        .skip(1)
                                        .map(|(_, t, _)| *t)
                                        .collect::<Vec<_>>(),
                                    op_fn.ret_type,
                                );
                                if called_effect_slots.contains(&sig) {
                                    slot_stub_funcs.remove(&of);
                                    if reachable.insert(of) {
                                        queue.push_back(of);
                                    }
                                } else {
                                    slot_stub_funcs.insert(of);
                                    deferred_host_slots.entry(sig).or_default().push(of);
                                }
                            } else if reachable.insert(of) {
                                queue.push_back(of);
                            }
                        }
                    }
                    IrInst::EffectCall {
                        op_idx,
                        arg_tys,
                        ret_ty,
                        ..
                    } => {
                        let sig = (*op_idx, arg_tys.clone(), *ret_ty);
                        if called_effect_slots.insert(sig.clone())
                            && let Some(funcs) = deferred_host_slots.remove(&sig)
                        {
                            for of in funcs {
                                slot_stub_funcs.remove(&of);
                                if reachable.insert(of) {
                                    queue.push_back(of);
                                }
                            }
                        }
                    }
                    IrInst::AsyncAllCall { fn_a, fn_b, .. }
                    | IrInst::AsyncRaceCall { fn_a, fn_b, .. } => {
                        if reachable.insert(*fn_a) {
                            queue.push_back(*fn_a);
                        }
                        if reachable.insert(*fn_b) {
                            queue.push_back(*fn_b);
                        }
                    }
                    IrInst::AsyncTimeoutCall { body_fn, .. }
                    | IrInst::AsyncOffloadCall { body_fn, .. } => {
                        if reachable.insert(*body_fn) {
                            queue.push_back(*body_fn);
                        }
                    }
                    IrInst::SoaMapCol { func, .. }
                    | IrInst::SoaFusedMapCol { func, .. }
                    | IrInst::SoaFusedFold { func, .. } => {
                        if reachable.insert(*func) {
                            queue.push_back(*func);
                        }
                    }
                    IrInst::FnMake { func, .. } | IrInst::ClosureMake { func, .. } => {
                        if reachable.insert(*func) {
                            queue.push_back(*func);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Keep uncalled default host-op wrappers as signature-preserving `Unreachable` stubs so
    // `EffectDictNew` table slots remain valid without importing unused `gobln_host` functions.
    let mut id_remap: HashMap<FuncId, FuncId> = HashMap::new();
    let mut kept = Vec::with_capacity(reachable.len() + slot_stub_funcs.len());
    for mut func in std::mem::take(&mut module.functions) {
        if reachable.contains(&func.id) {
            let new_id = FuncId(kept.len() as u32);
            id_remap.insert(func.id, new_id);
            func.id = new_id;
            kept.push(func);
        } else if slot_stub_funcs.contains(&func.id) {
            let new_id = FuncId(kept.len() as u32);
            id_remap.insert(func.id, new_id);
            func.id = new_id;
            func.locals = func.params.iter().map(|(_, t, _)| *t).collect();
            func.blocks = vec![BasicBlock {
                id: BlockId(0),
                insts: Vec::new(),
                inst_locs: Vec::new(),
                term: Terminator::Unreachable,
            }];
            kept.push(func);
        }
    }

    let mut dict_remap: HashMap<DictId, DictId> = HashMap::new();
    let mut kept_dicts = Vec::with_capacity(reachable_dicts.len());
    for mut dict in std::mem::take(&mut module.dicts) {
        if reachable_dicts.contains(&dict.id) {
            let new_did = DictId(kept_dicts.len() as u32);
            dict_remap.insert(dict.id, new_did);
            dict.id = new_did;
            for m in &mut dict.methods {
                if let Some(&mapped) = id_remap.get(m) {
                    *m = mapped;
                }
            }
            kept_dicts.push(dict);
        }
    }

    for func in &mut kept {
        for bb in &mut func.blocks {
            for inst in &mut bb.insts {
                match inst {
                    IrInst::Call { func: callee, .. } | IrInst::CallMulti { func: callee, .. } => {
                        if let Some(&mapped) = id_remap.get(callee) {
                            *callee = mapped;
                        }
                    }
                    IrInst::DictNew { dict_id, .. } => {
                        if let Some(&mapped) = dict_remap.get(dict_id) {
                            *dict_id = mapped;
                        }
                    }
                    IrInst::MapNew { hash_fn, eq_fn, .. } => {
                        if let Some(hf) = hash_fn
                            && let Some(&mapped) = id_remap.get(hf)
                        {
                            *hf = mapped;
                        }
                        if let Some(ef) = eq_fn
                            && let Some(&mapped) = id_remap.get(ef)
                        {
                            *ef = mapped;
                        }
                    }
                    IrInst::SortedMapNew { cmp_fn, .. } => {
                        if let Some(cf) = cmp_fn
                            && let Some(&mapped) = id_remap.get(cf)
                        {
                            *cf = mapped;
                        }
                    }
                    IrInst::EffectDictNew { op_funcs, .. } => {
                        for of in op_funcs {
                            if let Some(&mapped) = id_remap.get(of) {
                                *of = mapped;
                            }
                        }
                    }
                    IrInst::AsyncAllCall { fn_a, fn_b, .. }
                    | IrInst::AsyncRaceCall { fn_a, fn_b, .. } => {
                        if let Some(&mapped) = id_remap.get(fn_a) {
                            *fn_a = mapped;
                        }
                        if let Some(&mapped) = id_remap.get(fn_b) {
                            *fn_b = mapped;
                        }
                    }
                    IrInst::AsyncTimeoutCall { body_fn, .. }
                    | IrInst::AsyncOffloadCall { body_fn, .. } => {
                        if let Some(&mapped) = id_remap.get(body_fn) {
                            *body_fn = mapped;
                        }
                    }
                    IrInst::FnMake { func, .. } | IrInst::ClosureMake { func, .. } => {
                        if let Some(&mapped) = id_remap.get(func) {
                            *func = mapped;
                        }
                    }
                    IrInst::SoaMapCol { func, .. }
                    | IrInst::SoaFusedMapCol { func, .. }
                    | IrInst::SoaFusedFold { func, .. } => {
                        if let Some(&mapped) = id_remap.get(func) {
                            *func = mapped;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(entry) = module.entry_func {
        module.entry_func = id_remap.get(&entry).copied();
    }
    module.exports = std::mem::take(&mut module.exports)
        .into_iter()
        .filter_map(|(name, fid)| id_remap.get(&fid).copied().map(|m| (name, m)))
        .collect();
    for t in &mut module.tests {
        if let Some(&mapped) = id_remap.get(&t.func) {
            t.func = mapped;
        }
    }
    module.dicts = kept_dicts;
    module.functions = kept;
    module.required_runtime_features = compute_required_runtime_features(module);
}
