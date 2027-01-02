//! Function purity / effect flags and exhaustive IR local/terminator helpers.
//!
//! Used by the pre-RC optimization pipeline (`opt.rs`) to make sound inlining,
//! constant folding, and intra-procedural dead code elimination decisions.

use std::collections::{HashMap, HashSet};

use crate::ir::{BlockId, FuncId, IrBinOp, IrInst, IrModule, IrType, IrUnOp, LocalId, Terminator};

/// Compact conservative effect summary for an `IrFunction` or `IrInst`.
///
/// Soundness rule: flags may safely over-approximate (never clear a flag if an
/// instruction or transitive callee can trigger it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FnEffectFlags(u8);

impl FnEffectFlags {
    /// Observable side effect (host/IO/extern calls, effect dictionary/indirect calls,
    /// in-place mutations, or calls to side-effecting callees).
    pub const HAS_SIDE_EFFECT: Self = Self(1 << 0);
    /// May trap at runtime (division/modulo, checked unsigned overflow/underflow,
    /// signed `MIN` negation, shifts with unknown count, bounds checks, assertions,
    /// explicit `Trap`/`Unreachable`, or calls to trapping callees).
    pub const MAY_TRAP: Self = Self(1 << 1);
    /// May fail to terminate (self/mutual recursion, unknown indirect calls,
    /// or calls to diverging callees).
    pub const MAY_DIVERGE: Self = Self(1 << 2);
    /// Allocates heap/RC-managed values (`StructNew`, `EnumNew`, `Vec*`, `String*`,
    /// `Map*`, `Set*`, `Grid*`, `BigInt*`, etc.).
    pub const ALLOCATES: Self = Self(1 << 3);

    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// True iff the function/instruction has no observable side effects, cannot trap,
    /// and is guaranteed to terminate (safe to drop when its result is unused).
    #[inline]
    pub const fn is_pure_total(self) -> bool {
        (self.0 & (Self::HAS_SIDE_EFFECT.0 | Self::MAY_TRAP.0 | Self::MAY_DIVERGE.0)) == 0
    }

    /// Human-readable summary for IR dumps and diagnostics.
    pub fn format_short(self) -> String {
        if self.is_empty() {
            return "pure".to_string();
        }
        let mut parts = Vec::new();
        if self.contains(Self::HAS_SIDE_EFFECT) {
            parts.push("effect");
        }
        if self.contains(Self::MAY_TRAP) {
            parts.push("trap");
        }
        if self.contains(Self::MAY_DIVERGE) {
            parts.push("diverge");
        }
        if self.contains(Self::ALLOCATES) {
            parts.push("alloc");
        }
        parts.join("|")
    }
}

/// Call-graph Tarjan SCC assignment: `scc_of[fid]` gives the SCC index of function `fid`,
/// and `is_recursive[scc_id]` is `true` for any SCC of size > 1 or with a direct self-edge.
pub struct CallGraphSccs {
    pub scc_of: HashMap<FuncId, usize>,
    pub is_recursive_scc: Vec<bool>,
}

impl CallGraphSccs {
    pub fn in_same_scc(&self, a: FuncId, b: FuncId) -> bool {
        match (self.scc_of.get(&a), self.scc_of.get(&b)) {
            (Some(sa), Some(sb)) => sa == sb,
            _ => false,
        }
    }

    pub fn is_recursive(&self, f: FuncId) -> bool {
        self.scc_of
            .get(&f)
            .and_then(|&s| self.is_recursive_scc.get(s).copied())
            .unwrap_or(false)
    }
}

/// Computes Tarjan SCCs over direct `IrInst::Call` edges in `module`.
pub fn compute_call_graph_sccs(module: &IrModule) -> CallGraphSccs {
    let valid_ids: HashSet<FuncId> = module.functions.iter().map(|f| f.id).collect();
    let mut adj: HashMap<FuncId, Vec<FuncId>> = HashMap::new();
    let mut has_self_edge: HashSet<FuncId> = HashSet::new();

    for f in &module.functions {
        let mut callees = Vec::new();
        let mut seen = HashSet::new();
        for bb in &f.blocks {
            for inst in &bb.insts {
                if let IrInst::Call { func: callee, .. } | IrInst::CallMulti { func: callee, .. } =
                    inst
                    && valid_ids.contains(callee)
                {
                    if *callee == f.id {
                        has_self_edge.insert(f.id);
                    }
                    if seen.insert(*callee) {
                        callees.push(*callee);
                    }
                }
            }
        }
        adj.insert(f.id, callees);
    }

    // Iterative Tarjan's SCC algorithm to avoid deep recursion on large stdlib call graphs.
    let mut next_idx = 0usize;
    let mut index: HashMap<FuncId, usize> = HashMap::new();
    let mut lowlink: HashMap<FuncId, usize> = HashMap::new();
    let mut on_stack: HashSet<FuncId> = HashSet::new();
    let mut tarjan_stack: Vec<FuncId> = Vec::new();
    let mut sccs: Vec<Vec<FuncId>> = Vec::new();
    let mut work: Vec<(FuncId, usize)> = Vec::new();

    for f in &module.functions {
        if index.contains_key(&f.id) {
            continue;
        }
        let root = f.id;
        index.insert(root, next_idx);
        lowlink.insert(root, next_idx);
        next_idx += 1;
        tarjan_stack.push(root);
        on_stack.insert(root);
        work.push((root, 0));

        while let Some((v, ei)) = work.last_mut() {
            let v = *v;
            let next_edge = adj.get(&v).and_then(|edges| edges.get(*ei).copied());
            if let Some(w) = next_edge {
                *ei += 1;
                if !index.contains_key(&w) {
                    index.insert(w, next_idx);
                    lowlink.insert(w, next_idx);
                    next_idx += 1;
                    tarjan_stack.push(w);
                    on_stack.insert(w);
                    work.push((w, 0));
                } else if on_stack.contains(&w) {
                    let iw = index[&w];
                    let lv = lowlink[&v];
                    if iw < lv {
                        lowlink.insert(v, iw);
                    }
                }
            } else {
                work.pop();
                if let Some(&(parent, _)) = work.last() {
                    let lv = lowlink[&v];
                    let lp = lowlink[&parent];
                    if lv < lp {
                        lowlink.insert(parent, lv);
                    }
                }
                if lowlink[&v] == index[&v] {
                    let mut comp = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack.remove(&w);
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    sccs.push(comp);
                }
            }
        }
    }

    let mut scc_of = HashMap::new();
    let mut is_recursive_scc = Vec::with_capacity(sccs.len());
    for (sid, comp) in sccs.into_iter().enumerate() {
        let rec = comp.len() > 1 || (comp.len() == 1 && has_self_edge.contains(&comp[0]));
        for fid in comp {
            scc_of.insert(fid, sid);
        }
        is_recursive_scc.push(rec);
    }

    CallGraphSccs {
        scc_of,
        is_recursive_scc,
    }
}

/// Computes local effect flags for a single instruction (excluding transitive callee flags
/// for direct `IrInst::Call`, which callers look up separately).
pub fn inst_local_effect_flags(inst: &IrInst) -> FnEffectFlags {
    let e = FnEffectFlags::HAS_SIDE_EFFECT;
    let t = FnEffectFlags::MAY_TRAP;
    let d = FnEffectFlags::MAY_DIVERGE;
    let a = FnEffectFlags::ALLOCATES;

    match inst {
        // Pure constants, copies, conversions, unchecked field/tag reads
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
        | IrInst::ConstStr { .. }
        | IrInst::Copy { .. }
        | IrInst::Bitcast { .. }
        | IrInst::Widen { .. }
        | IrInst::NarrowCast { .. }
        | IrInst::IntCast { .. }
        | IrInst::SaturatingSub { .. }
        | IrInst::StructGet { .. }
        | IrInst::EnumTag { .. }
        | IrInst::EnumPayloadGet { .. }
        | IrInst::InlineArrayNew { .. }
        | IrInst::InlineArrayGetConst { .. }
        | IrInst::StringLen { .. }
        | IrInst::StringEq { .. }
        | IrInst::StringCmp { .. }
        | IrInst::HashPrim { .. }
        | IrInst::HashCombine { .. }
        | IrInst::VecLen { .. }
        | IrInst::SliceLen { .. }
        | IrInst::DequeLen { .. }
        | IrInst::MapLen { .. }
        | IrInst::MapUsedEntries { .. }
        | IrInst::MapEntryLive { .. }
        | IrInst::MapEntryKey { .. }
        | IrInst::MapEntryVal { .. }
        | IrInst::SortedMapLen { .. }
        | IrInst::SortedMapEntryKey { .. }
        | IrInst::SortedMapEntryVal { .. }
        | IrInst::HeapLen { .. }
        | IrInst::GridWidth { .. }
        | IrInst::GridHeight { .. }
        | IrInst::GridGet { .. }
        | IrInst::GridGetRaw { .. }
        | IrInst::BitSetContains { .. }
        | IrInst::BitSetLen { .. }
        | IrInst::BitUnary { .. }
        | IrInst::MathF64Unary { .. }
        | IrInst::MathF64Binary { .. }
        | IrInst::Fma { .. }
        | IrInst::Select { .. }
        | IrInst::RsqrtApprox { .. }
        | IrInst::RcIsUnique { .. } => FnEffectFlags::empty(),

        IrInst::BinOp { op, operand_ty, .. } => {
            if matches!(
                op,
                IrBinOp::Div
                    | IrBinOp::Udiv
                    | IrBinOp::Rem
                    | IrBinOp::Urem
                    | IrBinOp::Shl
                    | IrBinOp::Shr
                    | IrBinOp::Lshr
            ) || (operand_ty.is_unsigned_int()
                && matches!(op, IrBinOp::Add | IrBinOp::Sub | IrBinOp::Mul))
            {
                t
            } else {
                FnEffectFlags::empty()
            }
        }
        IrInst::UnOp { op, operand_ty, .. } => {
            if *op == IrUnOp::Neg && matches!(operand_ty, IrType::I32 | IrType::I64) {
                t
            } else {
                FnEffectFlags::empty()
            }
        }
        IrInst::MulModU64 { .. } | IrInst::FloatFormatFixed { .. } => t,

        // Pure heap/RC allocations (safe to eliminate if result is unused pre-RC)
        IrInst::StructNew { .. }
        | IrInst::FnMake { .. }
        | IrInst::ClosureMake { .. }
        | IrInst::EnumNew { .. }
        | IrInst::DictNew { .. }
        | IrInst::StringConcat { .. }
        | IrInst::StringWithCapacity { .. }
        | IrInst::StringAppend { .. }
        | IrInst::StringPushChar { .. }
        | IrInst::StringFromUtf8Bytes { .. }
        | IrInst::U8VecFromString { .. }
        | IrInst::StringJoin { .. }
        | IrInst::StringLines { .. }
        | IrInst::ShowPrim { .. }
        | IrInst::FromStrPrim { .. }
        | IrInst::VecNew { .. }
        | IrInst::SoaLen { .. }
        | IrInst::SoaColLoad { .. }
        | IrInst::IndexAddNuw { .. }
        | IrInst::VecWithCapacity { .. }
        | IrInst::VecRepeatByte { .. }
        | IrInst::VecFromElems { .. }
        | IrInst::VecFromInlineArray { .. }
        | IrInst::VecPush { .. }
        | IrInst::VecPop { .. }
        | IrInst::VecReverse { .. }
        | IrInst::VecEnsureUnique { .. }
        | IrInst::VecAppend { .. }
        | IrInst::VecTruncate { .. }
        | IrInst::SliceToVec { .. }
        | IrInst::SliceViewAlloc { .. }
        | IrInst::DequeNew { .. }
        | IrInst::DequePush { .. }
        | IrInst::DequePop { .. }
        | IrInst::MapNew { .. }
        | IrInst::MapInsert { .. }
        | IrInst::MapGet { .. }
        | IrInst::MapContains { .. }
        | IrInst::MapRemove { .. }
        | IrInst::MapKeys { .. }
        | IrInst::MapValues { .. }
        | IrInst::SortedMapNew { .. }
        | IrInst::SortedMapInsert { .. }
        | IrInst::SortedMapGet { .. }
        | IrInst::SortedMapMinKey { .. }
        | IrInst::SortedMapKeys { .. }
        | IrInst::HeapNew { .. }
        | IrInst::HeapPush { .. }
        | IrInst::HeapPeek { .. }
        | IrInst::HeapPop { .. }
        | IrInst::BitSetNew { .. }
        | IrInst::BitSetInsert { .. }
        | IrInst::BitSetRemove { .. }
        | IrInst::EffectDictNew { .. }
        | IrInst::BigIntFromI64 { .. }
        | IrInst::BigIntFromU64 { .. }
        | IrInst::BigIntToF64 { .. }
        | IrInst::BigIntUnary { .. }
        | IrInst::BigIntPow { .. }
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
        | IrInst::HobWake { .. }
        | IrInst::BigIntToI64 { .. }
        | IrInst::BigIntToU64 { .. }
        | IrInst::StringParseFloat { .. }
        | IrInst::InlineArrayFromVec { .. }
        | IrInst::VecGetOpt { .. }
        | IrInst::SliceGetOpt { .. }
        | IrInst::DequeGetOpt { .. } => a,

        IrInst::BigIntBinary { op, .. } => match op {
            crate::ir::IrBigIntBinaryOp::Div | crate::ir::IrBigIntBinaryOp::Rem => t.union(a),
            _ => a,
        },
        IrInst::BigIntModPow { .. } | IrInst::GridNew { .. } => t.union(a),

        // Operations that may trap on OOB / invalid range / UTF-8 bounds
        IrInst::InlineArrayGetDyn { .. }
        | IrInst::VecGetRaw { .. }
        | IrInst::SliceGetRaw { .. }
        | IrInst::DequeGetRaw { .. }
        | IrInst::StringByteAt { .. }
        | IrInst::StringDecodeChar { .. } => t,
        IrInst::VecFieldGet { check_bounds, .. } | IrInst::SliceFieldGet { check_bounds, .. } => {
            if *check_bounds {
                t
            } else {
                FnEffectFlags::empty()
            }
        }
        IrInst::VecSetFields {
            check_bounds,
            assume_unique,
            ..
        } => {
            let mut flags = FnEffectFlags::empty();
            if *check_bounds {
                flags = flags.union(t);
            }
            if !*assume_unique {
                flags = flags.union(a);
            }
            flags
        }
        IrInst::InlineArraySet { .. }
        | IrInst::VecSet { .. }
        | IrInst::VecSwap { .. }
        | IrInst::SliceFromVec { .. }
        | IrInst::SliceFromSlice { .. }
        | IrInst::GridSet { .. }
        | IrInst::SoaNew { .. }
        | IrInst::SoaWithCapacity { .. }
        | IrInst::SoaPush { .. }
        | IrInst::SoaSwapRemove { .. }
        | IrInst::SoaColGet { .. }
        | IrInst::SoaColSet { .. }
        | IrInst::SoaMapCol { .. }
        | IrInst::SoaFusedMapCol { .. } => t.union(a),
        IrInst::SoaFusedFold { .. } => t,

        // Assertions and explicit contract traps
        IrInst::Assert { .. } | IrInst::ContractTrap { .. } => t,

        // In-place mutations / RC ops
        IrInst::VecDataPtr { .. } | IrInst::VecGetUnchecked { .. } => FnEffectFlags::empty(),
        IrInst::VecSetUnchecked { .. } => e,
        IrInst::SoaColStore { .. } => e,
        IrInst::StructSetInPlace { .. }
        | IrInst::SliceViewSet { .. }
        | IrInst::VecDropElems { .. }
        | IrInst::InlineArrayDropElems { .. } => e,
        IrInst::RcInc { .. } | IrInst::RcDec { .. } => e,

        // Direct call resolved via callee flags in caller
        IrInst::Call { .. } | IrInst::CallMulti { .. } => FnEffectFlags::empty(),

        // Unknown / indirect / effect / host / extern / concurrency / FFI calls
        IrInst::DictCall { .. }
        | IrInst::CallIndirect { .. }
        | IrInst::EffectCall { .. }
        | IrInst::HostCall { .. }
        | IrInst::ExternCall { .. }
        | IrInst::AsyncOffloadCall { .. }
        | IrInst::AsyncAllCall { .. }
        | IrInst::AsyncRaceCall { .. }
        | IrInst::AsyncTimeoutCall { .. }
        | IrInst::FfiStrToCStr { .. }
        | IrInst::FfiFreeCStr { .. }
        | IrInst::FfiVecDataPtr { .. }
        | IrInst::FfiOutPtr { .. }
        | IrInst::FfiReadOut { .. }
        | IrInst::FfiManage { .. }
        | IrInst::FfiManagedRaw { .. }
        | IrInst::FfiPtrIsNull { .. } => e.union(t).union(d),
    }
}

/// Computes and stores conservative `IrFunction::effects` for every function in `module`
/// using Tarjan SCCs (marking self/mutual recursion as `MAY_DIVERGE`) and fixed-point propagation.
pub fn compute_fn_effect_flags(module: &mut IrModule) -> CallGraphSccs {
    let sccs = compute_call_graph_sccs(module);
    let mut id_to_idx: HashMap<FuncId, usize> = HashMap::new();
    for (idx, f) in module.functions.iter().enumerate() {
        id_to_idx.insert(f.id, idx);
    }

    let mut flags: Vec<FnEffectFlags> = vec![FnEffectFlags::empty(); module.functions.len()];
    let mut direct_callees: Vec<Vec<FuncId>> = vec![Vec::new(); module.functions.len()];

    for (idx, f) in module.functions.iter().enumerate() {
        let mut local = FnEffectFlags::empty();
        if sccs.is_recursive(f.id) {
            local.insert(FnEffectFlags::MAY_DIVERGE);
        }
        let mut has_backedge = false;
        for bb in &f.blocks {
            for inst in &bb.insts {
                local.insert(inst_local_effect_flags(inst));
                if let IrInst::Call { func: callee, .. } | IrInst::CallMulti { func: callee, .. } =
                    inst
                {
                    if id_to_idx.contains_key(callee) {
                        direct_callees[idx].push(*callee);
                    } else {
                        // Unknown callee outside defined module functions
                        local.insert(
                            FnEffectFlags::HAS_SIDE_EFFECT
                                .union(FnEffectFlags::MAY_TRAP)
                                .union(FnEffectFlags::MAY_DIVERGE),
                        );
                    }
                }
            }
            match &bb.term {
                Terminator::Trap { .. } | Terminator::Unreachable => {
                    local.insert(FnEffectFlags::MAY_TRAP);
                }
                Terminator::Jump { target } => {
                    if target.0 <= bb.id.0 {
                        has_backedge = true;
                    }
                }
                Terminator::Branch {
                    then_bb, else_bb, ..
                } => {
                    if then_bb.0 <= bb.id.0 || else_bb.0 <= bb.id.0 {
                        has_backedge = true;
                    }
                }
                Terminator::Switch { cases, default, .. } => {
                    if default.0 <= bb.id.0 || cases.iter().any(|(_, t)| t.0 <= bb.id.0) {
                        has_backedge = true;
                    }
                }
                Terminator::Return { .. } | Terminator::ReturnMulti { .. } => {}
            }
        }
        // Conservatively mark functions containing CFG backedges as potentially non-terminating
        // (safe over-approximation; Phase 1 avoids dropping arbitrary loops anyway).
        if has_backedge {
            local.insert(FnEffectFlags::MAY_DIVERGE);
        }
        flags[idx] = local;
    }

    let mut changed = true;
    while changed {
        changed = false;
        for idx in 0..flags.len() {
            let mut cur = flags[idx];
            for &callee in &direct_callees[idx] {
                if let Some(&cidx) = id_to_idx.get(&callee) {
                    cur.insert(flags[cidx]);
                }
            }
            if cur != flags[idx] {
                flags[idx] = cur;
                changed = true;
            }
        }
    }

    for (idx, f) in module.functions.iter_mut().enumerate() {
        f.effects = flags[idx];
    }
    sccs
}

/// Computes effective flags for a single instruction inside a function, consulting
/// `fn_flags` for direct `IrInst::Call` instructions.
pub fn inst_effect_flags(
    inst: &IrInst,
    fn_flags: &HashMap<FuncId, FnEffectFlags>,
) -> FnEffectFlags {
    if let IrInst::Call { func, .. } | IrInst::CallMulti { func, .. } = inst {
        fn_flags.get(func).copied().unwrap_or_else(|| {
            FnEffectFlags::HAS_SIDE_EFFECT
                .union(FnEffectFlags::MAY_TRAP)
                .union(FnEffectFlags::MAY_DIVERGE)
        })
    } else {
        inst_local_effect_flags(inst)
    }
}

/// Returns all `BlockId` successors of a `Terminator`.
pub fn term_successors(term: &Terminator) -> Vec<BlockId> {
    match term {
        Terminator::Jump { target } => vec![*target],
        Terminator::Branch {
            then_bb, else_bb, ..
        } => vec![*then_bb, *else_bb],
        Terminator::Switch { cases, default, .. } => {
            let mut out: Vec<BlockId> = cases.iter().map(|(_, b)| *b).collect();
            out.push(*default);
            out
        }
        Terminator::Return { .. }
        | Terminator::ReturnMulti { .. }
        | Terminator::Trap { .. }
        | Terminator::Unreachable => Vec::new(),
    }
}

pub fn visit_term_targets_mut(term: &mut Terminator, mut f: impl FnMut(&mut BlockId)) {
    match term {
        Terminator::Jump { target } => f(target),
        Terminator::Branch {
            then_bb, else_bb, ..
        } => {
            f(then_bb);
            f(else_bb);
        }
        Terminator::Switch { cases, default, .. } => {
            for (_, b) in cases {
                f(b);
            }
            f(default);
        }
        Terminator::Return { .. }
        | Terminator::ReturnMulti { .. }
        | Terminator::Trap { .. }
        | Terminator::Unreachable => {}
    }
}

pub fn visit_term_uses_mut(term: &mut Terminator, mut f: impl FnMut(&mut LocalId)) {
    match term {
        Terminator::Branch { cond, .. } => f(cond),
        Terminator::Switch { scrutinee, .. } => f(scrutinee),
        Terminator::Return { value: Some(v) } => f(v),
        Terminator::ReturnMulti { values } => {
            for v in values {
                f(v);
            }
        }
        Terminator::Jump { .. }
        | Terminator::Return { value: None }
        | Terminator::Trap { .. }
        | Terminator::Unreachable => {}
    }
}

/// Exhaustively visits every defined (`dst`) and used (`src`) `LocalId` in an `IrInst`.
/// The `is_def` flag passed to `f(local, is_def)` distinguishes definitions from uses.
/// No wildcard match arm is used so new `IrInst` variants produce a compile error if missed.
pub fn visit_inst_locals_mut(inst: &mut IrInst, mut f: impl FnMut(&mut LocalId, bool)) {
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
        | IrInst::DictNew { dst, .. }
        | IrInst::VecNew { dst, .. }
        | IrInst::SliceViewAlloc { dst }
        | IrInst::DequeNew { dst, .. }
        | IrInst::MapNew { dst, .. }
        | IrInst::SortedMapNew { dst, .. }
        | IrInst::HeapNew { dst, .. }
        | IrInst::BitSetNew { dst }
        | IrInst::FfiOutPtr { dst, .. }
        | IrInst::AsyncAllCall { dst, .. } => f(dst, true),

        IrInst::Copy { dst, src }
        | IrInst::Bitcast { dst, src, .. }
        | IrInst::Widen { dst, src, .. }
        | IrInst::NarrowCast { dst, src, .. }
        | IrInst::IntCast { dst, src, .. }
        | IrInst::UnOp {
            dst, operand: src, ..
        }
        | IrInst::StructGet { dst, base: src, .. }
        | IrInst::EnumTag { dst, base: src, .. }
        | IrInst::EnumPayloadGet { dst, base: src, .. }
        | IrInst::InlineArrayGetConst { dst, base: src, .. }
        | IrInst::InlineArrayFromVec { dst, vec: src, .. }
        | IrInst::StringLen { dst, s: src }
        | IrInst::StringWithCapacity { dst, cap: src }
        | IrInst::StringLines { dst, s: src }
        | IrInst::StringFromUtf8Bytes { dst, vec: src }
        | IrInst::U8VecFromString { dst, s: src }
        | IrInst::ShowPrim { dst, val: src, .. }
        | IrInst::HashPrim { dst, val: src, .. }
        | IrInst::FromStrPrim { dst, s: src, .. }
        | IrInst::VecWithCapacity { dst, cap: src, .. }
        | IrInst::VecFromInlineArray { dst, arr: src, .. }
        | IrInst::VecLen { dst, vec: src }
        | IrInst::VecPop { dst, vec: src, .. }
        | IrInst::VecReverse { dst, vec: src, .. }
        | IrInst::SliceLen { dst, slice: src }
        | IrInst::SliceToVec {
            dst, slice: src, ..
        }
        | IrInst::DequeLen { dst, deque: src }
        | IrInst::DequePop {
            dst, deque: src, ..
        }
        | IrInst::MapLen { dst, map: src }
        | IrInst::MapKeys { dst, map: src, .. }
        | IrInst::MapValues { dst, map: src, .. }
        | IrInst::MapUsedEntries { dst, map: src }
        | IrInst::SortedMapLen { dst, map: src }
        | IrInst::SortedMapMinKey { dst, map: src, .. }
        | IrInst::SortedMapKeys { dst, map: src, .. }
        | IrInst::HeapLen { dst, heap: src }
        | IrInst::HeapPeek { dst, heap: src, .. }
        | IrInst::HeapPop { dst, heap: src, .. }
        | IrInst::GridWidth { dst, grid: src }
        | IrInst::GridHeight { dst, grid: src }
        | IrInst::BitSetLen { dst, bs: src }
        | IrInst::BitUnary { dst, src, .. }
        | IrInst::MathF64Unary { dst, src, .. }
        | IrInst::RcIsUnique { dst, ptr: src }
        | IrInst::FfiStrToCStr { dst, s: src }
        | IrInst::FfiVecDataPtr { dst, vec: src }
        | IrInst::FfiReadOut { dst, buf: src, .. }
        | IrInst::FfiManage {
            dst, raw_ptr: src, ..
        }
        | IrInst::FfiManagedRaw { dst, managed: src }
        | IrInst::FfiPtrIsNull { dst, ptr: src }
        | IrInst::BigIntFromI64 { dst, val: src }
        | IrInst::BigIntFromU64 { dst, val: src }
        | IrInst::BigIntToF64 { dst, src }
        | IrInst::BigIntUnary { dst, src, .. } => {
            f(src, false);
            f(dst, true);
        }

        IrInst::SaturatingSub {
            dst,
            lhs: a,
            rhs: b,
            ..
        }
        | IrInst::BinOp {
            dst,
            lhs: a,
            rhs: b,
            ..
        } => {
            f(a, false);
            f(b, false);
            f(dst, true);
        }
        IrInst::Fma {
            dst, a, b, c, ..
        } => {
            f(a, false);
            f(b, false);
            f(c, false);
            f(dst, true);
        }
        IrInst::Select {
            dst,
            cond,
            then_val,
            else_val,
            ..
        } => {
            f(cond, false);
            f(then_val, false);
            f(else_val, false);
            f(dst, true);
        }
        IrInst::RsqrtApprox { dst, val, .. } => {
            f(val, false);
            f(dst, true);
        }
        | IrInst::InlineArrayGetDyn {
            dst,
            base: a,
            index: b,
            ..
        }
        | IrInst::StringConcat { dst, a, b }
        | IrInst::StringEq { dst, a, b }
        | IrInst::StringCmp { dst, a, b }
        | IrInst::StringAppend {
            dst,
            base: a,
            suffix: b,
        }
        | IrInst::StringPushChar {
            dst,
            base: a,
            ch: b,
        }
        | IrInst::VecRepeatByte {
            dst,
            val: a,
            count: b,
        }
        | IrInst::StringJoin {
            dst,
            vec: a,
            sep: b,
        }
        | IrInst::StringByteAt {
            dst,
            s: a,
            index: b,
        }
        | IrInst::StringDecodeChar { dst, s: a, pos: b }
        | IrInst::HashCombine { dst, h1: a, h2: b }
        | IrInst::VecGetRaw {
            dst,
            vec: a,
            index: b,
            ..
        }
        | IrInst::VecFieldGet {
            dst,
            vec: a,
            index: b,
            ..
        }
        | IrInst::VecGetOpt {
            dst,
            vec: a,
            index: b,
            ..
        }
        | IrInst::VecPush {
            dst,
            vec: a,
            val: b,
            ..
        }
        | IrInst::VecEnsureUnique {
            dst,
            vec: a,
            extra_cap: b,
            ..
        }
        | IrInst::VecAppend {
            dst, xs: a, ys: b, ..
        }
        | IrInst::VecTruncate {
            dst,
            vec: a,
            new_len: b,
            ..
        }
        | IrInst::SliceGetRaw {
            dst,
            slice: a,
            index: b,
            ..
        }
        | IrInst::SliceFieldGet {
            dst,
            slice: a,
            index: b,
            ..
        }
        | IrInst::SliceGetOpt {
            dst,
            slice: a,
            index: b,
            ..
        }
        | IrInst::DequePush {
            dst,
            deque: a,
            val: b,
            ..
        }
        | IrInst::DequeGetRaw {
            dst,
            deque: a,
            index: b,
            ..
        }
        | IrInst::DequeGetOpt {
            dst,
            deque: a,
            index: b,
            ..
        }
        | IrInst::MapGet {
            dst,
            map: a,
            key: b,
            ..
        }
        | IrInst::MapContains {
            dst,
            map: a,
            key: b,
            ..
        }
        | IrInst::MapRemove {
            dst,
            map: a,
            key: b,
            ..
        }
        | IrInst::MapEntryLive {
            dst,
            map: a,
            slot: b,
        }
        | IrInst::MapEntryKey {
            dst,
            map: a,
            slot: b,
            ..
        }
        | IrInst::MapEntryVal {
            dst,
            map: a,
            slot: b,
            ..
        }
        | IrInst::SortedMapGet {
            dst,
            map: a,
            key: b,
            ..
        }
        | IrInst::SortedMapEntryKey {
            dst,
            map: a,
            idx: b,
            ..
        }
        | IrInst::SortedMapEntryVal {
            dst,
            map: a,
            idx: b,
            ..
        }
        | IrInst::HeapPush {
            dst,
            heap: a,
            val: b,
            ..
        }
        | IrInst::GridGetRaw {
            dst,
            grid: a,
            index: b,
            ..
        }
        | IrInst::BitSetInsert { dst, bs: a, bit: b }
        | IrInst::BitSetRemove { dst, bs: a, bit: b }
        | IrInst::BitSetContains { dst, bs: a, bit: b }
        | IrInst::MathF64Binary {
            dst,
            lhs: a,
            rhs: b,
            ..
        }
        | IrInst::FloatFormatFixed {
            dst,
            val: a,
            digits: b,
            ..
        }
        | IrInst::BigIntBinary {
            dst,
            lhs: a,
            rhs: b,
            ..
        }
        | IrInst::BigIntPow {
            dst,
            base: a,
            exp: b,
        } => {
            f(a, false);
            f(b, false);
            f(dst, true);
        }

        IrInst::InlineArraySet {
            dst,
            base: a,
            index: b,
            value: c,
            ..
        }
        | IrInst::VecSet {
            dst,
            vec: a,
            index: b,
            val: c,
            ..
        }
        | IrInst::VecSwap {
            dst,
            vec: a,
            i: b,
            j: c,
            ..
        }
        | IrInst::SliceFromVec {
            dst,
            vec: a,
            start: b,
            end: c,
        }
        | IrInst::SliceFromSlice {
            dst,
            slice: a,
            start: b,
            end: c,
        }
        | IrInst::MapInsert {
            dst,
            map: a,
            key: b,
            val: c,
            ..
        }
        | IrInst::SortedMapInsert {
            dst,
            map: a,
            key: b,
            val: c,
            ..
        }
        | IrInst::GridNew {
            dst,
            width: a,
            height: b,
            fill: c,
            ..
        }
        | IrInst::GridGet {
            dst,
            grid: a,
            x: b,
            y: c,
            ..
        }
        | IrInst::MulModU64 {
            dst,
            a,
            b,
            modulus: c,
        }
        | IrInst::BigIntModPow {
            dst,
            base: a,
            exp: b,
            modulus: c,
        } => {
            f(a, false);
            f(b, false);
            f(c, false);
            f(dst, true);
        }

        IrInst::VecDataPtr {
            dst,
            vec,
            elem_ty: _,
        } => {
            f(vec, false);
            f(dst, true);
        }
        IrInst::VecGetUnchecked {
            dst,
            vec,
            data_ptr,
            index,
            ..
        } => {
            f(vec, false);
            f(data_ptr, false);
            f(index, false);
            f(dst, true);
        }
        IrInst::VecSetUnchecked {
            dst,
            vec,
            data_ptr,
            index,
            val,
            ..
        } => {
            f(vec, false);
            f(data_ptr, false);
            f(index, false);
            f(val, false);
            f(dst, true);
        }
        IrInst::VecSetFields {
            dst,
            vec,
            index,
            fields,
            ..
        } => {
            f(vec, false);
            f(index, false);
            for fl in fields.iter_mut().flatten() {
                f(fl, false);
            }
            f(dst, true);
        }

        IrInst::SoaNew { dst, .. } => f(dst, true),
        IrInst::SoaWithCapacity { dst, cap, .. } => {
            f(cap, false);
            f(dst, true);
        }
        IrInst::SoaLen { dst, vec } => {
            f(vec, false);
            f(dst, true);
        }
        IrInst::SoaPush { dst, vec, vals } => {
            f(vec, false);
            for v in vals.iter_mut() {
                f(v, false);
            }
            f(dst, true);
        }
        IrInst::SoaSwapRemove { dst, vec, index } => {
            f(vec, false);
            f(index, false);
            f(dst, true);
        }
        IrInst::SoaColGet { dst, vec, index, .. } => {
            f(vec, false);
            f(index, false);
            f(dst, true);
        }
        IrInst::SoaColSet { dst, vec, index, val, .. } => {
            f(vec, false);
            f(index, false);
            f(val, false);
            f(dst, true);
        }
        IrInst::SoaMapCol { dst, vec, capture_args, .. } => {
            f(vec, false);
            for a in capture_args.iter_mut() {
                f(a, false);
            }
            f(dst, true);
        }
        IrInst::SoaFusedMapCol {
            dst,
            dst_vec,
            src_vecs,
            ranges,
            capture_args,
            ..
        } => {
            f(dst_vec, false);
            for sv in src_vecs.iter_mut() {
                f(sv, false);
            }
            for (s, e) in ranges.iter_mut() {
                f(s, false);
                f(e, false);
            }
            for a in capture_args.iter_mut() {
                f(a, false);
            }
            f(dst, true);
        }
        IrInst::SoaFusedFold {
            dst,
            src_vecs,
            ranges,
            init,
            capture_args,
            ..
        } => {
            for sv in src_vecs.iter_mut() {
                f(sv, false);
            }
            for (s, e) in ranges.iter_mut() {
                f(s, false);
                f(e, false);
            }
            f(init, false);
            for a in capture_args.iter_mut() {
                f(a, false);
            }
            f(dst, true);
        }
        IrInst::SoaColLoad { dst, ptr, index, .. } => {
            f(ptr, false);
            f(index, false);
            f(dst, true);
        }
        IrInst::SoaColStore { ptr, index, val, .. } => {
            f(ptr, false);
            f(index, false);
            f(val, false);
        }
        IrInst::IndexAddNuw { dst, lhs, rhs } => {
            f(lhs, false);
            f(rhs, false);
            f(dst, true);
        }
        IrInst::GridSet {
            dst,
            grid: a,
            x: b,
            y: c,
            val: d,
            ..
        } => {
            f(a, false);
            f(b, false);
            f(c, false);
            f(d, false);
            f(dst, true);
        }

        IrInst::StructSetInPlace { base, value, .. } => {
            f(base, false);
            f(value, false);
        }
        IrInst::InlineArrayDropElems { arr, .. } => {
            f(arr, false);
        }
        IrInst::SliceViewSet {
            view,
            src,
            start,
            len,
            ..
        } => {
            f(view, false);
            f(src, false);
            f(start, false);
            f(len, false);
        }
        IrInst::Assert { cond, msg } => {
            f(cond, false);
            if let Some(m) = msg {
                f(m, false);
            }
        }
        IrInst::VecDropElems { vec, .. } => f(vec, false),
        IrInst::RcInc { ptr } | IrInst::RcDec { ptr, .. } | IrInst::FfiFreeCStr { ptr } => {
            f(ptr, false)
        }
        IrInst::ContractTrap { .. } => {}

        IrInst::StringParseFloat {
            dst_err,
            dst_val,
            s,
            ..
        } => {
            f(s, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::BigIntToI64 {
            dst_ok,
            dst_val,
            src,
        }
        | IrInst::BigIntToU64 {
            dst_ok,
            dst_val,
            src,
        } => {
            f(src, false);
            f(dst_ok, true);
            f(dst_val, true);
        }
        IrInst::BigIntParseRadix {
            dst_err,
            dst_val,
            s,
            radix,
        } => {
            f(s, false);
            f(radix, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::RegexCompile {
            dst_err,
            dst_val,
            pattern,
        } => {
            f(pattern, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::RegexIsMatch { dst, re, text }
        | IrInst::RegexFindAllPairs { dst, re, text }
        | IrInst::RegexCapturesFlat { dst, re, text }
        | IrInst::RegexSplit { dst, re, text } => {
            f(re, false);
            f(text, false);
            f(dst, true);
        }
        IrInst::RegexFind {
            dst_found,
            dst_start,
            dst_end,
            re,
            text,
        } => {
            f(re, false);
            f(text, false);
            f(dst_found, true);
            f(dst_start, true);
            f(dst_end, true);
        }
        IrInst::RegexCapturesAllFlat {
            dst_vec,
            dst_groups,
            re,
            text,
        } => {
            f(re, false);
            f(text, false);
            f(dst_vec, true);
            f(dst_groups, true);
        }
        IrInst::RegexReplace { dst, re, text, rep }
        | IrInst::RegexReplaceAll { dst, re, text, rep } => {
            f(re, false);
            f(text, false);
            f(rep, false);
            f(dst, true);
        }
        IrInst::RegexEscape { dst, text } => {
            f(text, false);
            f(dst, true);
        }
        IrInst::RegexSliceUtf8 {
            dst,
            text,
            start,
            end,
        } => {
            f(text, false);
            f(start, false);
            f(end, false);
            f(dst, true);
        }
        IrInst::SqliteOpenInMemory { dst_err, dst_val } => {
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::SqliteOpen {
            dst_err,
            dst_val,
            path,
        }
        | IrInst::SqliteOpenCached {
            dst_err,
            dst_val,
            path,
        } => {
            f(path, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::PgConnect {
            dst_err,
            dst_val,
            dsn,
        }
        | IrInst::PgConnectCached {
            dst_err,
            dst_val,
            dsn,
        } => {
            f(dsn, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::SqliteExecute {
            dst_err,
            dst_val,
            db,
            sql,
            params,
        }
        | IrInst::SqliteQuery {
            dst_err,
            dst_val,
            db,
            sql,
            params,
        }
        | IrInst::PgExecute {
            dst_err,
            dst_val,
            db,
            sql,
            params,
        }
        | IrInst::PgQuery {
            dst_err,
            dst_val,
            db,
            sql,
            params,
        } => {
            f(db, false);
            f(sql, false);
            f(params, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::SqliteTx {
            dst_err,
            dst_val,
            db,
            ..
        }
        | IrInst::PgTx {
            dst_err,
            dst_val,
            db,
            ..
        } => {
            f(db, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::SqliteClose { db } | IrInst::PgClose { db } => {
            f(db, false);
        }
        IrInst::HobCreate {
            dst_err,
            dst_val,
            cfg,
        } => {
            f(cfg, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::HobDestroy { h } => {
            f(h, false);
        }
        IrInst::HobPollEvent {
            dst_err,
            dst_val,
            h,
            timeout_ms,
        } => {
            f(h, false);
            f(timeout_ms, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::HobSubmitFrame {
            dst_err,
            dst_val,
            h,
            frame,
        } => {
            f(h, false);
            f(frame, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::HobMeasureText {
            dst_err,
            dst_val,
            h,
            text,
            font_size,
        } => {
            f(h, false);
            f(text, false);
            f(font_size, false);
            f(dst_err, true);
            f(dst_val, true);
        }
        IrInst::HobWake {
            dst_err,
            dst_val,
            h,
        } => {
            f(h, false);
            f(dst_err, true);
            f(dst_val, true);
        }

        IrInst::StructNew {
            dst, fields: elems, ..
        }
        | IrInst::EnumNew {
            dst,
            payloads: elems,
            ..
        }
        | IrInst::InlineArrayNew { dst, elems, .. }
        | IrInst::VecFromElems { dst, elems, .. } => {
            for e in elems {
                f(e, false);
            }
            f(dst, true);
        }

        IrInst::Call { dst, args, .. }
        | IrInst::HostCall { dst, args, .. }
        | IrInst::ExternCall { dst, args, .. } => {
            for a in args {
                f(a, false);
            }
            if let Some(d) = dst {
                f(d, true);
            }
        }
        IrInst::CallMulti { dsts, args, .. } => {
            for a in args {
                f(a, false);
            }
            for d in dsts {
                f(d, true);
            }
        }
        IrInst::DictCall {
            dst, dict, args, ..
        }
        | IrInst::EffectCall {
            dst, dict, args, ..
        } => {
            f(dict, false);
            for a in args {
                f(a, false);
            }
            if let Some(d) = dst {
                f(d, true);
            }
        }
        IrInst::FnMake { dst, .. } => {
            f(dst, true);
        }
        IrInst::ClosureMake { dst, env, .. } => {
            f(env, false);
            f(dst, true);
        }
        IrInst::CallIndirect {
            dst, callee, args, ..
        } => {
            f(callee, false);
            for a in args {
                f(a, false);
            }
            if let Some(d) = dst {
                f(d, true);
            }
        }
        IrInst::EffectDictNew { dst, env_ptr, .. } => {
            if let Some(e) = env_ptr {
                f(e, false);
            }
            f(dst, true);
        }
        IrInst::AsyncOffloadCall { dst, env_ptr, .. } => {
            if let Some(e) = env_ptr {
                f(e, false);
            }
            if let Some(d) = dst {
                f(d, true);
            }
        }
        IrInst::AsyncRaceCall { dst, .. } => {
            if let Some(d) = dst {
                f(d, true);
            }
        }
        IrInst::AsyncTimeoutCall {
            dst, ms, env_ptr, ..
        } => {
            f(ms, false);
            if let Some(e) = env_ptr {
                f(e, false);
            }
            f(dst, true);
        }
    }
}

/// Collects all `LocalId`s defined by `inst` (handles multi-def instructions like `StringParseFloat`).
pub fn inst_defs(inst: &IrInst) -> Vec<LocalId> {
    let mut out = Vec::new();
    let mut copy = inst.clone();
    visit_inst_locals_mut(&mut copy, |id, is_def| {
        if is_def {
            out.push(*id);
        }
    });
    out
}

/// Collects all `LocalId`s read by `inst`.
pub fn inst_uses(inst: &IrInst) -> Vec<LocalId> {
    let mut out = Vec::new();
    let mut copy = inst.clone();
    visit_inst_locals_mut(&mut copy, |id, is_def| {
        if !is_def {
            out.push(*id);
        }
    });
    out
}
