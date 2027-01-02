use std::collections::{BTreeSet, HashMap, HashSet};

use gobln_syntax::Span;
use gobln_syntax::ast::{BinaryOp, UnaryOp};
use gobln_syntax::diagnostic::{E0208_INVALID_OPERATION, E0212_NON_STRUCTURAL_RECURSION};

use crate::checker::TypeChecker;
use crate::typed_ast::{
    TypedBlock, TypedExpr, TypedExprKind, TypedFn, TypedInterpPart, TypedPattern, TypedPatternKind,
    TypedStmt, TypedTraversal,
};
use crate::types::{FnId, Ty};

/// Relationship of a local binding to an enclosing function parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SubtermRel {
    param_idx: usize,
    /// `true` iff this value is strictly structurally smaller than `param_idx`
    /// (obtained by destructuring an enum / algebraic sum payload via `match`).
    strict: bool,
}

/// Well-founded arithmetic measure strictly decreased on an integer parameter `p_i`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ArithMeasure {
    /// Strictly decreases `|p_i|` toward `0` (e.g. `p_i / C`, `p_i >> K`, `expr % p_i`, or `p_i - 1` with `p_i > 0`).
    Abs,
    /// Strictly decreases `max(p_i, 0)` toward `<= 0` (guarded by `p_i > 0`, e.g. `p_i - C`, `p_i / C`, `p_i >> K`).
    Pos,
}

/// Path-sensitive integer facts known to hold for an enclosing function parameter `p_i`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct IntFacts {
    /// Known `p_i != 0`.
    non_zero: bool,
    /// Known `p_i >= lb` (e.g. `p_i > 0` implies `lower_bound = Some(1)`).
    lower_bound: Option<i128>,
}

impl IntFacts {
    fn is_positive(self) -> bool {
        self.lower_bound.is_some_and(|lb| lb >= 1)
    }

    fn merge(&mut self, other: Self) {
        self.non_zero |= other.non_zero;
        self.lower_bound = match (self.lower_bound, other.lower_bound) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        if self.non_zero && self.lower_bound == Some(0) {
            self.lower_bound = Some(1);
        }
        if self.is_positive() {
            self.non_zero = true;
        }
    }

    fn intersect(self, other: Self) -> Self {
        let lower_bound = match (self.lower_bound, other.lower_bound) {
            (Some(a), Some(b)) => Some(a.min(b)),
            _ => None,
        };
        let non_zero = (self.non_zero && other.non_zero) || lower_bound.is_some_and(|lb| lb >= 1);
        let mut out = Self {
            non_zero,
            lower_bound,
        };
        if out.non_zero && out.lower_bound == Some(0) {
            out.lower_bound = Some(1);
        }
        out
    }
}

/// Immutable per-function metadata shared during path-sensitive traversal.
struct FnAnalysisMeta<'a> {
    fn_id: FnId,
    param_tys: Vec<Ty>,
    fn_map: &'a HashMap<FnId, &'a TypedFn>,
}

/// Path-sensitive environment cloned across scopes and conditional branches.
#[derive(Debug, Clone)]
struct PathEnv {
    subterms: HashMap<String, SubtermRel>,
    /// Maps a currently unshadowed local name to the enclosing integer parameter index it aliases.
    param_aliases: HashMap<String, usize>,
    /// Local bindings known to hold an arithmetic-shrinking expression of `(param_idx, measure)`.
    arith_locals: HashMap<String, BTreeSet<(usize, ArithMeasure)>>,
    /// Integer constraints known to hold for original parameter `param_idx` along this control-flow path.
    guards: HashMap<usize, IntFacts>,
}

impl PathEnv {
    fn remove_binding(&mut self, name: &str) {
        self.subterms.remove(name);
        self.param_aliases.remove(name);
        self.arith_locals.remove(name);
    }

    fn merge_guards(&mut self, extra: &HashMap<usize, IntFacts>) {
        for (&pidx, &facts) in extra {
            self.guards.entry(pidx).or_default().merge(facts);
        }
    }
}

/// Edge in a size-change graph: caller param `src` relates to callee param `dst`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ScEdge {
    src: usize,
    dst: usize,
    strict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct CallEdge {
    caller: FnId,
    callee: FnId,
    edges: BTreeSet<ScEdge>,
}

#[derive(Debug, Clone)]
struct RecordedCall {
    callee: FnId,
    edges: BTreeSet<ScEdge>,
    /// For direct self-recursive calls, the set of `(param_idx, measure)` pairs that strictly decrease.
    arith_decreases: BTreeSet<(usize, ArithMeasure)>,
    span: Span,
}

impl<'a> TypeChecker<'a> {
    /// Verifies totality (structural recursion + provably terminating integer arithmetic shrinking)
    /// across all self-recursive and mutually-recursive functions that do NOT declare `with(Diverge)`.
    pub(crate) fn check_totality(&mut self, functions: &[TypedFn]) {
        self.check_unbounded_traversals(functions);
        let fn_map: HashMap<FnId, &TypedFn> = functions.iter().map(|f| (f.id, f)).collect();
        let mut calls_by_fn: HashMap<FnId, Vec<RecordedCall>> = HashMap::new();

        for f in functions {
            // Skip compiler-generated derive / context helpers (always structurally bounded on finite types).
            if f.name.starts_with("__derive_")
                || f.name.starts_with("__ctx_show_")
                || f.name.starts_with("__gob_test_")
            {
                continue;
            }
            let mut subterms: HashMap<String, SubtermRel> = HashMap::new();
            let mut param_aliases: HashMap<String, usize> = HashMap::new();
            let mut guards: HashMap<usize, IntFacts> = HashMap::new();
            let mut param_tys: Vec<Ty> = Vec::with_capacity(f.params.len());
            for (idx, (pname, pty)) in f.params.iter().enumerate() {
                param_tys.push(pty.clone());
                if pname != "_" {
                    subterms.insert(
                        pname.clone(),
                        SubtermRel {
                            param_idx: idx,
                            strict: false,
                        },
                    );
                    if pty.is_integer() {
                        param_aliases.insert(pname.clone(), idx);
                        if pty.is_unsigned_integer() {
                            guards.insert(
                                idx,
                                IntFacts {
                                    non_zero: false,
                                    lower_bound: Some(0),
                                },
                            );
                        }
                    }
                }
            }
            let meta = FnAnalysisMeta {
                fn_id: f.id,
                param_tys,
                fn_map: &fn_map,
            };
            let env = PathEnv {
                subterms,
                param_aliases,
                arith_locals: HashMap::new(),
                guards,
            };
            let mut calls = Vec::new();
            collect_calls_block(&f.body, &env, &meta, &mut calls);
            calls_by_fn.insert(f.id, calls);
        }

        // Build adjacency list for Tarjan SCC.
        let all_ids: Vec<FnId> = calls_by_fn.keys().copied().collect();
        let sccs = tarjan_scc(&all_ids, &calls_by_fn);

        for scc in sccs {
            // Check if this SCC actually contains recursion (either >1 fn or a self-call).
            let is_recursive = if scc.len() > 1 {
                true
            } else {
                let fid = scc[0];
                calls_by_fn
                    .get(&fid)
                    .is_some_and(|cs| cs.iter().any(|c| c.callee == fid))
            };
            if !is_recursive {
                continue;
            }

            // Filter out functions that explicitly declare `with(Diverge)`.
            let checked_scc: HashSet<FnId> = scc
                .iter()
                .copied()
                .filter(|fid| {
                    fn_map
                        .get(fid)
                        .is_some_and(|f| !f.effects.iter().any(|e| e == "Diverge"))
                })
                .collect();
            if checked_scc.is_empty() {
                continue;
            }

            // Direct self-recursion: accept if ALL self-recursive calls shrink the SAME integer
            // parameter `p_i` under a consistent well-founded measure (`Abs` or `Pos`).
            if checked_scc.len() == 1 {
                let fid = *checked_scc.iter().next().expect("checked_scc len 1");
                if let (Some(f), Some(cs)) = (fn_map.get(&fid), calls_by_fn.get(&fid)) {
                    let self_calls: Vec<&RecordedCall> =
                        cs.iter().filter(|c| c.callee == fid).collect();
                    if !self_calls.is_empty() {
                        let mut has_consistent_arith = false;
                        for pidx in 0..f.params.len() {
                            for measure in [ArithMeasure::Abs, ArithMeasure::Pos] {
                                if self_calls
                                    .iter()
                                    .all(|c| c.arith_decreases.contains(&(pidx, measure)))
                                {
                                    has_consistent_arith = true;
                                    break;
                                }
                            }
                            if has_consistent_arith {
                                break;
                            }
                        }
                        if has_consistent_arith {
                            continue;
                        }
                    }
                }
            }

            // Collect all internal SCC calls among non-`Diverge` functions.
            let mut initial_edges: BTreeSet<CallEdge> = BTreeSet::new();
            let mut bad_sites: Vec<(FnId, FnId, Span)> = Vec::new();
            for &fid in &checked_scc {
                if let Some(cs) = calls_by_fn.get(&fid) {
                    for c in cs {
                        if checked_scc.contains(&c.callee) {
                            initial_edges.insert(CallEdge {
                                caller: fid,
                                callee: c.callee,
                                edges: c.edges.clone(),
                            });
                            if !c.edges.iter().any(|e| e.strict) {
                                bad_sites.push((fid, c.callee, c.span));
                            }
                        }
                    }
                }
            }
            if initial_edges.is_empty() {
                continue;
            }

            // Size-Change Termination (Lee-Jones-Ben-Amram) transitive closure.
            let closure = compute_sct_closure(&initial_edges);
            let mut failing_fns: HashSet<FnId> = HashSet::new();
            for g in &closure {
                if g.caller == g.callee {
                    let composed = compose_edges(&g.edges, &g.edges);
                    if composed == g.edges {
                        // Idempotent self-loop graph: must contain a strict self-decrease `(i -> i, strict)`.
                        let has_strict_self = g.edges.iter().any(|e| e.src == e.dst && e.strict);
                        if !has_strict_self {
                            failing_fns.insert(g.caller);
                        }
                    }
                }
            }

            if !failing_fns.is_empty() {
                let mut reported = HashSet::new();
                for &(caller, callee, span) in &bad_sites {
                    if failing_fns.contains(&caller) && reported.insert((caller, span)) {
                        let caller_name = fn_map
                            .get(&caller)
                            .map(|f| f.name.as_str())
                            .unwrap_or("<fn>");
                        let callee_name = fn_map
                            .get(&callee)
                            .map(|f| f.name.as_str())
                            .unwrap_or("<fn>");
                        self.ast_path.push(format!("fn:{caller_name}"));
                        self.diagnostics.push(
              self
                .diag(
                  E0212_NON_STRUCTURAL_RECURSION,
                  format!(
                    "recursive call from `{caller_name}` to `{callee_name}` is not provably terminating (no strict structural or guarded arithmetic decrease)"
                  ),
                  span,
                )
                .with_hint(
                  "Pass a strict `match` subterm, a guarded arithmetic reduction (`n / C`, `n >> K`, `n - C` under `n > 0`, or `a % b` under `b != 0`), use `converge(init, max_steps, ...)`, or declare `with(Diverge)`.",
                ),
            );
                        self.ast_path.pop();
                    }
                }
                // Fallback if a cycle failed SCT even though individual calls had some strict edge on mismatched params.
                for &fid in &failing_fns {
                    if !reported.iter().any(|(c, _)| *c == fid)
                        && let Some(f) = fn_map.get(&fid)
                    {
                        self.ast_path.push(format!("fn:{}", f.name));
                        self.diagnostics.push(
              self
                .diag(
                  E0212_NON_STRUCTURAL_RECURSION,
                  format!(
                    "recursive function `{}` is not provably terminating (no consistent strict decrease on a parameter across all recursive cycles)",
                    f.name
                  ),
                  f.span,
                )
                .with_hint(
                  "Ensure the same parameter strictly decreases via `match` destructuring or a guarded arithmetic reduction across every recursive call, or declare `with(Diverge)`.",
                ),
            );
                        self.ast_path.pop();
                    }
                }
            }
        }
    }
}

fn compose_edges(a: &BTreeSet<ScEdge>, b: &BTreeSet<ScEdge>) -> BTreeSet<ScEdge> {
    // Keep strongest relation (strict > non-strict) for each `(src, dst)` pair.
    let mut best: HashMap<(usize, usize), bool> = HashMap::new();
    for e1 in a {
        for e2 in b {
            if e1.dst == e2.src {
                let strict = e1.strict || e2.strict;
                best.entry((e1.src, e2.dst))
                    .and_modify(|s| *s = *s || strict)
                    .or_insert(strict);
            }
        }
    }
    best.into_iter()
        .map(|((src, dst), strict)| ScEdge { src, dst, strict })
        .collect()
}

fn compute_sct_closure(initial: &BTreeSet<CallEdge>) -> BTreeSet<CallEdge> {
    let mut set = initial.clone();
    // Cap iterations defensively so pathological huge SCCs stay instantaneous.
    for _ in 0..64 {
        let mut additions = Vec::new();
        for g1 in &set {
            for g2 in &set {
                if g1.callee == g2.caller {
                    let composed = CallEdge {
                        caller: g1.caller,
                        callee: g2.callee,
                        edges: compose_edges(&g1.edges, &g2.edges),
                    };
                    if !set.contains(&composed) {
                        additions.push(composed);
                    }
                }
            }
        }
        if additions.is_empty() {
            break;
        }
        for a in additions {
            set.insert(a);
        }
    }
    set
}

fn tarjan_scc(nodes: &[FnId], calls: &HashMap<FnId, Vec<RecordedCall>>) -> Vec<Vec<FnId>> {
    struct State<'a> {
        calls: &'a HashMap<FnId, Vec<RecordedCall>>,
        index: usize,
        indices: HashMap<FnId, usize>,
        lowlink: HashMap<FnId, usize>,
        stack: Vec<FnId>,
        on_stack: HashSet<FnId>,
        sccs: Vec<Vec<FnId>>,
    }

    fn strongconnect(v: FnId, st: &mut State<'_>) {
        st.indices.insert(v, st.index);
        st.lowlink.insert(v, st.index);
        st.index += 1;
        st.stack.push(v);
        st.on_stack.insert(v);

        let mut neighbors = Vec::new();
        if let Some(cs) = st.calls.get(&v) {
            for c in cs {
                neighbors.push(c.callee);
            }
        }
        for w in neighbors {
            if !st.calls.contains_key(&w) {
                continue;
            }
            if !st.indices.contains_key(&w) {
                strongconnect(w, st);
                let lw = st.lowlink[&w];
                let lv = st.lowlink[&v];
                if lw < lv {
                    st.lowlink.insert(v, lw);
                }
            } else if st.on_stack.contains(&w) {
                let iw = st.indices[&w];
                let lv = st.lowlink[&v];
                if iw < lv {
                    st.lowlink.insert(v, iw);
                }
            }
        }

        if st.lowlink[&v] == st.indices[&v] {
            let mut scc = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack.remove(&w);
                scc.push(w);
                if w == v {
                    break;
                }
            }
            st.sccs.push(scc);
        }
    }

    let mut st = State {
        calls,
        index: 0,
        indices: HashMap::new(),
        lowlink: HashMap::new(),
        stack: Vec::new(),
        on_stack: HashSet::new(),
        sccs: Vec::new(),
    };
    for &n in nodes {
        if !st.indices.contains_key(&n) {
            strongconnect(n, &mut st);
        }
    }
    st.sccs
}

fn expr_subterm_rel(expr: &TypedExpr, env: &HashMap<String, SubtermRel>) -> Option<SubtermRel> {
    match &expr.kind {
        TypedExprKind::Var(name) => env.get(name).copied(),
        TypedExprKind::FieldAccess { base, .. } | TypedExprKind::TupleIndex { base, .. } => {
            // Extracting a field from a value preserves its parameter relation (strict if base was strict).
            expr_subterm_rel(base, env)
        }
        TypedExprKind::Bitcast { expr: inner } | TypedExprKind::Retag { expr: inner } => {
            expr_subterm_rel(inner, env)
        }
        _ => None,
    }
}

fn eval_const_int(expr: &TypedExpr) -> Option<i128> {
    match &expr.kind {
        TypedExprKind::IntLit(v) => {
            if expr.ty.is_unsigned_integer() {
                Some((*v as u64) as i128)
            } else {
                Some(*v as i128)
            }
        }
        TypedExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
        } => eval_const_int(operand).map(|x| -x),
        TypedExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref().and_then(eval_const_int),
        _ => None,
    }
}

fn int_bit_width(ty: &Ty) -> Option<i128> {
    match ty {
        Ty::U8 => Some(8),
        Ty::U16 => Some(16),
        Ty::I32 | Ty::U32 => Some(32),
        Ty::I64 | Ty::U64 | Ty::Usize => Some(64),
        _ => None,
    }
}

fn resolve_param_alias(expr: &TypedExpr, env: &PathEnv) -> Option<usize> {
    match &expr.kind {
        TypedExprKind::Var(name) => env.param_aliases.get(name).copied(),
        TypedExprKind::Block(b) if b.stmts.is_empty() => {
            b.tail.as_deref().and_then(|t| resolve_param_alias(t, env))
        }
        _ => None,
    }
}

fn is_pure_terminating_block(block: &TypedBlock, meta: &FnAnalysisMeta<'_>) -> bool {
    for stmt in &block.stmts {
        match stmt {
            TypedStmt::Let { value, .. } => {
                if !is_pure_terminating_expr(value, meta) {
                    return false;
                }
            }
            TypedStmt::Guard { cond, .. } => {
                if !is_pure_terminating_expr(cond, meta) {
                    return false;
                }
            }
            TypedStmt::Expr { expr, .. } => {
                if !is_pure_terminating_expr(expr, meta) {
                    return false;
                }
            }
        }
    }
    block
        .tail
        .as_deref()
        .is_none_or(|t| is_pure_terminating_expr(t, meta))
}

fn is_pure_terminating_expr(expr: &TypedExpr, meta: &FnAnalysisMeta<'_>) -> bool {
    match &expr.kind {
        TypedExprKind::IntLit(_)
        | TypedExprKind::FloatLit(_)
        | TypedExprKind::CharLit(_)
        | TypedExprKind::BoolLit(_)
        | TypedExprKind::StringLit(_)
        | TypedExprKind::UnitLit
        | TypedExprKind::Var(_)
        | TypedExprKind::FnRef(_)
        | TypedExprKind::OptionNone
        | TypedExprKind::Error => true,
        TypedExprKind::ClosureNew { captures, .. } => {
            captures.iter().all(|c| is_pure_terminating_expr(c, meta))
        }
        TypedExprKind::ClosureCall { env, args, .. } => {
            is_pure_terminating_expr(env, meta)
                && args.iter().all(|a| is_pure_terminating_expr(a, meta))
        }
        TypedExprKind::ClosureErase { closure, .. } => is_pure_terminating_expr(closure, meta),
        TypedExprKind::CallIndirect(_) => false,
        TypedExprKind::Unary { operand, .. }
        | TypedExprKind::OptionSome(operand)
        | TypedExprKind::ResultOk(operand)
        | TypedExprKind::ResultErr(operand)
        | TypedExprKind::StepContinue(operand)
        | TypedExprKind::StepStop(operand)
        | TypedExprKind::Bitcast { expr: operand }
        | TypedExprKind::Retag { expr: operand }
        | TypedExprKind::Widen { expr: operand }
        | TypedExprKind::Narrow { expr: operand }
        | TypedExprKind::Cast { expr: operand, .. }
        | TypedExprKind::FieldAccess { base: operand, .. }
        | TypedExprKind::TupleIndex { base: operand, .. }
        | TypedExprKind::RangeFrom { start: operand } => is_pure_terminating_expr(operand, meta),
        TypedExprKind::Binary { lhs, rhs, .. }
        | TypedExprKind::OptionOkOr {
            opt: lhs, err: rhs, ..
        }
        | TypedExprKind::OptionGetOr {
            opt: lhs,
            default: rhs,
            ..
        }
        | TypedExprKind::ResultGetOr {
            res: lhs,
            default: rhs,
            ..
        }
        | TypedExprKind::Index {
            base: lhs,
            index: rhs,
        }
        | TypedExprKind::Range {
            start: lhs,
            end: rhs,
            ..
        } => is_pure_terminating_expr(lhs, meta) && is_pure_terminating_expr(rhs, meta),
        TypedExprKind::OptionGetOrElse {
            opt: src, fallback, ..
        }
        | TypedExprKind::ResultGetOrElse {
            res: src, fallback, ..
        }
        | TypedExprKind::OptionOrElse {
            opt: src, fallback, ..
        }
        | TypedExprKind::ResultOrElse {
            res: src, fallback, ..
        }
        | TypedExprKind::OptionAndThen {
            opt: src,
            f: fallback,
            ..
        }
        | TypedExprKind::ResultAndThen {
            res: src,
            f: fallback,
            ..
        }
        | TypedExprKind::OptionMap {
            opt: src,
            f: fallback,
            ..
        }
        | TypedExprKind::ResultMap {
            res: src,
            f: fallback,
            ..
        }
        | TypedExprKind::ResultMapErr {
            res: src,
            f: fallback,
            ..
        } => is_pure_terminating_expr(src, meta) && is_pure_terminating_block(&fallback.body, meta),
        TypedExprKind::VecUpdate { vec, index, body } => {
            is_pure_terminating_expr(vec, meta)
                && is_pure_terminating_expr(index, meta)
                && is_pure_terminating_block(&body.body, meta)
        }
        TypedExprKind::SoaColAccess { vec, .. } => is_pure_terminating_expr(vec, meta),
        TypedExprKind::SoaMapCol { vec, body, .. } => {
            is_pure_terminating_expr(vec, meta) && is_pure_terminating_block(&body.body, meta)
        }
        TypedExprKind::SoaZip { left, right } => {
            is_pure_terminating_expr(left, meta) && is_pure_terminating_expr(right, meta)
        }
        TypedExprKind::SoaMap { input, body, .. } => {
            is_pure_terminating_expr(input, meta) && is_pure_terminating_block(&body.body, meta)
        }
        TypedExprKind::SoaWriteCol {
            stream, dst_vec, ..
        }
        | TypedExprKind::SoaWriteVec {
            stream, dst_vec, ..
        } => is_pure_terminating_expr(stream, meta) && is_pure_terminating_expr(dst_vec, meta),
        TypedExprKind::SoaFilter { input, pred, .. } => {
            is_pure_terminating_expr(input, meta) && is_pure_terminating_block(&pred.body, meta)
        }
        TypedExprKind::SoaFold {
            stream, init, step, ..
        } => {
            is_pure_terminating_expr(stream, meta)
                && is_pure_terminating_expr(init, meta)
                && is_pure_terminating_block(&step.body, meta)
        }
        TypedExprKind::MapUpdate {
            map,
            key,
            default,
            body,
        } => {
            is_pure_terminating_expr(map, meta)
                && is_pure_terminating_expr(key, meta)
                && is_pure_terminating_expr(default, meta)
                && is_pure_terminating_block(&body.body, meta)
        }
        TypedExprKind::VecSortByKey { vec, key, cmp } => {
            is_pure_terminating_expr(vec, meta)
                && is_pure_terminating_block(&key.body, meta)
                && is_pure_terminating_block(&cmp.body, meta)
        }
        TypedExprKind::VecDedup { vec, eq } => {
            is_pure_terminating_expr(vec, meta) && is_pure_terminating_block(&eq.body, meta)
        }
        TypedExprKind::VecBinarySearch { vec, target, cmp } => {
            is_pure_terminating_expr(vec, meta)
                && is_pure_terminating_expr(target, meta)
                && is_pure_terminating_block(&cmp.body, meta)
        }
        TypedExprKind::VecNextPermutation { vec, cmp } => {
            is_pure_terminating_expr(vec, meta) && is_pure_terminating_block(&cmp.body, meta)
        }
        TypedExprKind::Tuple(es)
        | TypedExprKind::NominalTuple { fields: es, .. }
        | TypedExprKind::ArrayLit { elems: es, .. }
        | TypedExprKind::EnumCtor { args: es, .. }
        | TypedExprKind::IntrinsicCall { args: es, .. } => {
            es.iter().all(|e| is_pure_terminating_expr(e, meta))
        }
        TypedExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            is_pure_terminating_expr(cond, meta)
                && is_pure_terminating_block(then_branch, meta)
                && is_pure_terminating_expr(else_branch, meta)
        }
        TypedExprKind::Block(b) => is_pure_terminating_block(b, meta),
        TypedExprKind::Return { value } => value
            .as_deref()
            .is_none_or(|v| is_pure_terminating_expr(v, meta)),
        TypedExprKind::Match { scrutinee, arms } => {
            is_pure_terminating_expr(scrutinee, meta)
                && arms.iter().all(|a| is_pure_terminating_expr(&a.body, meta))
        }
        TypedExprKind::Call { func, args } | TypedExprKind::TraitMethodCall { func, args, .. } => {
            *func != meta.fn_id
                && meta.fn_map.get(func).is_some_and(|f| f.effects.is_empty())
                && args.iter().all(|a| is_pure_terminating_expr(a, meta))
        }
        _ => false,
    }
}

fn merge_fact_maps(
    mut a: HashMap<usize, IntFacts>,
    b: HashMap<usize, IntFacts>,
) -> HashMap<usize, IntFacts> {
    for (k, v) in b {
        a.entry(k).or_default().merge(v);
    }
    a
}

fn intersect_fact_maps(
    a: &HashMap<usize, IntFacts>,
    b: &HashMap<usize, IntFacts>,
) -> HashMap<usize, IntFacts> {
    let mut out = HashMap::new();
    for (&k, &va) in a {
        if let Some(&vb) = b.get(&k) {
            let inter = va.intersect(vb);
            if inter.non_zero || inter.lower_bound.is_some() {
                out.insert(k, inter);
            }
        }
    }
    out
}

/// Extracts path-sensitive integer parameter facts guaranteed when `cond` evaluates to `truth`.
fn extract_branch_facts(
    cond: &TypedExpr,
    truth: bool,
    env: &PathEnv,
    meta: &FnAnalysisMeta<'_>,
) -> HashMap<usize, IntFacts> {
    match &cond.kind {
        TypedExprKind::Block(b) if b.stmts.is_empty() => b
            .tail
            .as_deref()
            .map(|t| extract_branch_facts(t, truth, env, meta))
            .unwrap_or_default(),
        TypedExprKind::Unary {
            op: UnaryOp::Not,
            operand,
        } => extract_branch_facts(operand, !truth, env, meta),
        TypedExprKind::Binary {
            op: BinaryOp::And,
            lhs,
            rhs,
        } => {
            let fa = extract_branch_facts(lhs, truth, env, meta);
            let fb = extract_branch_facts(rhs, truth, env, meta);
            if truth {
                merge_fact_maps(fa, fb)
            } else {
                intersect_fact_maps(&fa, &fb)
            }
        }
        TypedExprKind::Binary {
            op: BinaryOp::Or,
            lhs,
            rhs,
        } => {
            let fa = extract_branch_facts(lhs, truth, env, meta);
            let fb = extract_branch_facts(rhs, truth, env, meta);
            if truth {
                intersect_fact_maps(&fa, &fb)
            } else {
                merge_fact_maps(fa, fb)
            }
        }
        TypedExprKind::Binary { op, lhs, rhs }
            if matches!(
                op,
                BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge
            ) =>
        {
            let normalized = if let (Some(pidx), Some(c)) =
                (resolve_param_alias(lhs, env), eval_const_int(rhs))
            {
                Some((pidx, *op, c))
            } else if let (Some(c), Some(pidx)) =
                (eval_const_int(lhs), resolve_param_alias(rhs, env))
            {
                let flipped = match op {
                    BinaryOp::Eq => BinaryOp::Eq,
                    BinaryOp::Ne => BinaryOp::Ne,
                    BinaryOp::Lt => BinaryOp::Gt,
                    BinaryOp::Le => BinaryOp::Ge,
                    BinaryOp::Gt => BinaryOp::Lt,
                    BinaryOp::Ge => BinaryOp::Le,
                    _ => unreachable!(),
                };
                Some((pidx, flipped, c))
            } else {
                None
            };

            let Some((pidx, raw_op, c)) = normalized else {
                return HashMap::new();
            };
            let eff_op = if truth {
                raw_op
            } else {
                match raw_op {
                    BinaryOp::Eq => BinaryOp::Ne,
                    BinaryOp::Ne => BinaryOp::Eq,
                    BinaryOp::Lt => BinaryOp::Ge,
                    BinaryOp::Le => BinaryOp::Gt,
                    BinaryOp::Gt => BinaryOp::Le,
                    BinaryOp::Ge => BinaryOp::Lt,
                    _ => unreachable!(),
                }
            };

            let is_unsigned = meta
                .param_tys
                .get(pidx)
                .is_some_and(Ty::is_unsigned_integer);
            let mut facts = IntFacts::default();
            match eff_op {
                BinaryOp::Eq => {
                    if c > 0 {
                        facts.non_zero = true;
                        facts.lower_bound = Some(c);
                    } else if c < 0 {
                        facts.non_zero = true;
                    }
                }
                BinaryOp::Ne => {
                    if c == 0 {
                        facts.non_zero = true;
                        if is_unsigned {
                            facts.lower_bound = Some(1);
                        }
                    }
                }
                BinaryOp::Gt => {
                    if let Some(lb) = c.checked_add(1) {
                        facts.lower_bound = Some(lb);
                        if lb >= 1 {
                            facts.non_zero = true;
                        }
                    }
                }
                BinaryOp::Ge => {
                    facts.lower_bound = Some(c);
                    if c >= 1 {
                        facts.non_zero = true;
                    }
                }
                BinaryOp::Lt if c <= 0 => {
                    facts.non_zero = true;
                }
                BinaryOp::Le if c <= -1 => {
                    facts.non_zero = true;
                }
                _ => {}
            }
            let mut map = HashMap::new();
            if facts.non_zero || facts.lower_bound.is_some() {
                map.insert(pidx, facts);
            }
            map
        }
        _ => HashMap::new(),
    }
}

/// Checks whether `expr` provably shrinks an integer parameter `p_i` under one of the 4 arithmetic rules:
/// 1. `p_i / C` (`C >= 2`, guarded by `p_i != 0`)
/// 2. `p_i >> K` (`1 <= K < bit_width`, guarded by `p_i != 0` unsigned or `p_i > 0` signed)
/// 3. `p_i - C` (`C >= 1`, guarded by `p_i > 0` signed or `p_i >= C` unsigned)
/// 4. `pure_expr % p_i` (guarded by `p_i != 0`)
fn arith_shrink_measures(
    expr: &TypedExpr,
    target_param: Option<usize>,
    env: &PathEnv,
    meta: &FnAnalysisMeta<'_>,
) -> BTreeSet<(usize, ArithMeasure)> {
    let mut out = BTreeSet::new();
    match &expr.kind {
        TypedExprKind::Block(b) if b.stmts.is_empty() => {
            if let Some(t) = &b.tail {
                return arith_shrink_measures(t, target_param, env, meta);
            }
        }
        TypedExprKind::Var(name) => {
            if let Some(prev) = env.arith_locals.get(name) {
                for &(pidx, m) in prev {
                    if target_param.is_none_or(|tp| tp == pidx) {
                        out.insert((pidx, m));
                    }
                }
            }
        }
        TypedExprKind::Binary {
            op: BinaryOp::Div,
            lhs,
            rhs,
        } => {
            if let (Some(pidx), Some(c)) = (resolve_param_alias(lhs, env), eval_const_int(rhs))
                && target_param.is_none_or(|tp| tp == pidx)
                && c >= 2
            {
                let facts = env.guards.get(&pidx).copied().unwrap_or_default();
                if facts.non_zero {
                    out.insert((pidx, ArithMeasure::Abs));
                }
                if facts.is_positive() {
                    out.insert((pidx, ArithMeasure::Pos));
                }
            }
        }
        TypedExprKind::Binary {
            op: BinaryOp::Shr,
            lhs,
            rhs,
        } => {
            if let (Some(pidx), Some(k)) = (resolve_param_alias(lhs, env), eval_const_int(rhs))
                && target_param.is_none_or(|tp| tp == pidx)
                && let Some(pty) = meta.param_tys.get(pidx)
                && let Some(bw) = int_bit_width(pty)
                && (1..bw).contains(&k)
            {
                let facts = env.guards.get(&pidx).copied().unwrap_or_default();
                let guarded = if pty.is_unsigned_integer() {
                    facts.non_zero
                } else {
                    facts.is_positive()
                };
                if guarded {
                    out.insert((pidx, ArithMeasure::Abs));
                    out.insert((pidx, ArithMeasure::Pos));
                }
            }
        }
        TypedExprKind::Binary {
            op: BinaryOp::Sub,
            lhs,
            rhs,
        } => {
            if let (Some(pidx), Some(c)) = (resolve_param_alias(lhs, env), eval_const_int(rhs))
                && target_param.is_none_or(|tp| tp == pidx)
                && c >= 1
                && let Some(pty) = meta.param_tys.get(pidx)
            {
                let facts = env.guards.get(&pidx).copied().unwrap_or_default();
                if pty.is_unsigned_integer() {
                    if facts.lower_bound.is_some_and(|lb| lb >= c) {
                        out.insert((pidx, ArithMeasure::Pos));
                        out.insert((pidx, ArithMeasure::Abs));
                    }
                } else if facts.is_positive() {
                    out.insert((pidx, ArithMeasure::Pos));
                    if c == 1 || facts.lower_bound.is_some_and(|lb| lb >= c) {
                        out.insert((pidx, ArithMeasure::Abs));
                    }
                }
            }
        }
        TypedExprKind::Binary {
            op: BinaryOp::Rem,
            lhs,
            rhs,
        } => {
            if let Some(pidx) = resolve_param_alias(rhs, env)
                && target_param.is_none_or(|tp| tp == pidx)
            {
                let facts = env.guards.get(&pidx).copied().unwrap_or_default();
                if facts.non_zero && is_pure_terminating_expr(lhs, meta) {
                    out.insert((pidx, ArithMeasure::Abs));
                    if meta
                        .param_tys
                        .get(pidx)
                        .is_some_and(Ty::is_unsigned_integer)
                    {
                        out.insert((pidx, ArithMeasure::Pos));
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn bind_pattern_subterms(
    pat: &TypedPattern,
    base_rel: Option<SubtermRel>,
    inside_enum_payload: bool,
    env: &mut PathEnv,
) {
    match &pat.kind {
        TypedPatternKind::Var(name) => {
            // Any new binding shadows prior parameter aliases / arithmetic locals of the same name.
            env.param_aliases.remove(name);
            env.arith_locals.remove(name);
            if let Some(rel) = base_rel {
                env.subterms.insert(
                    name.clone(),
                    SubtermRel {
                        param_idx: rel.param_idx,
                        strict: rel.strict || inside_enum_payload,
                    },
                );
            } else {
                env.subterms.remove(name);
            }
        }
        TypedPatternKind::Tuple(ps) | TypedPatternKind::NominalTuple { fields: ps, .. } => {
            for p in ps {
                bind_pattern_subterms(p, base_rel, inside_enum_payload, env);
            }
        }
        TypedPatternKind::Enum { args, .. } => {
            // Destructuring an enum variant strictly decreases structural depth!
            for p in args {
                bind_pattern_subterms(p, base_rel, true, env);
            }
        }
        TypedPatternKind::OptionSome(inner)
        | TypedPatternKind::ResultOk(inner)
        | TypedPatternKind::ResultErr(inner)
        | TypedPatternKind::StepContinue(inner)
        | TypedPatternKind::StepStop(inner) => {
            bind_pattern_subterms(inner, base_rel, true, env);
        }
        _ => {}
    }
}

fn collect_calls_block(
    block: &TypedBlock,
    env: &PathEnv,
    meta: &FnAnalysisMeta<'_>,
    out: &mut Vec<RecordedCall>,
) {
    let mut cur_env = env.clone();
    for stmt in &block.stmts {
        match stmt {
            TypedStmt::Let { pattern, value, .. } => {
                collect_calls_expr(value, &cur_env, meta, out);
                let rel = expr_subterm_rel(value, &cur_env.subterms);
                let alias = resolve_param_alias(value, &cur_env);
                let shrink = arith_shrink_measures(value, None, &cur_env, meta);
                bind_pattern_subterms(pattern, rel, false, &mut cur_env);
                if let TypedPatternKind::Var(name) = &pattern.kind {
                    if let Some(pidx) = alias {
                        cur_env.param_aliases.insert(name.clone(), pidx);
                    } else if !shrink.is_empty() {
                        cur_env.arith_locals.insert(name.clone(), shrink);
                    }
                }
            }
            TypedStmt::Guard { cond, .. } => collect_calls_expr(cond, &cur_env, meta, out),
            TypedStmt::Expr { expr, .. } => collect_calls_expr(expr, &cur_env, meta, out),
        }
    }
    if let Some(t) = &block.tail {
        collect_calls_expr(t, &cur_env, meta, out);
    }
}

fn collect_calls_expr(
    expr: &TypedExpr,
    env: &PathEnv,
    meta: &FnAnalysisMeta<'_>,
    out: &mut Vec<RecordedCall>,
) {
    match &expr.kind {
        TypedExprKind::Call { func, args } => {
            let mut edges = BTreeSet::new();
            let mut arith_decreases = BTreeSet::new();
            for (dst_idx, arg) in args.iter().enumerate() {
                collect_calls_expr(arg, env, meta, out);
                if let Some(rel) = expr_subterm_rel(arg, &env.subterms) {
                    edges.insert(ScEdge {
                        src: rel.param_idx,
                        dst: dst_idx,
                        strict: rel.strict,
                    });
                }
                if *func == meta.fn_id {
                    arith_decreases.extend(arith_shrink_measures(arg, Some(dst_idx), env, meta));
                }
            }
            out.push(RecordedCall {
                callee: *func,
                edges,
                arith_decreases,
                span: expr.span,
            });
        }
        TypedExprKind::TraitMethodCall { func, args, .. } => {
            let mut edges = BTreeSet::new();
            let mut arith_decreases = BTreeSet::new();
            for (dst_idx, arg) in args.iter().enumerate() {
                collect_calls_expr(arg, env, meta, out);
                if let Some(rel) = expr_subterm_rel(arg, &env.subterms) {
                    edges.insert(ScEdge {
                        src: rel.param_idx,
                        dst: dst_idx,
                        strict: rel.strict,
                    });
                }
                if *func == meta.fn_id {
                    arith_decreases.extend(arith_shrink_measures(arg, Some(dst_idx), env, meta));
                }
            }
            out.push(RecordedCall {
                callee: *func,
                edges,
                arith_decreases,
                span: expr.span,
            });
        }
        TypedExprKind::AsyncAll { task_a, task_b, .. }
        | TypedExprKind::AsyncRace { task_a, task_b } => {
            out.push(RecordedCall {
                callee: *task_a,
                edges: BTreeSet::new(),
                arith_decreases: BTreeSet::new(),
                span: expr.span,
            });
            out.push(RecordedCall {
                callee: *task_b,
                edges: BTreeSet::new(),
                arith_decreases: BTreeSet::new(),
                span: expr.span,
            });
        }
        TypedExprKind::AsyncTimeout { ms, body } => {
            collect_calls_expr(ms, env, meta, out);
            collect_calls_block(body, env, meta, out);
        }
        TypedExprKind::AsyncOffload { task_fn, body } => {
            if let Some(fid) = task_fn {
                out.push(RecordedCall {
                    callee: *fid,
                    edges: BTreeSet::new(),
                    arith_decreases: BTreeSet::new(),
                    span: expr.span,
                });
            }
            if let Some(b) = body {
                collect_calls_block(b, env, meta, out);
            }
        }
        TypedExprKind::FfiWithCStr { s, ptr_param, body } => {
            collect_calls_expr(s, env, meta, out);
            let mut b_env = env.clone();
            b_env.remove_binding(ptr_param);
            collect_calls_block(body, &b_env, meta, out);
        }
        TypedExprKind::FfiWithSlice {
            vec,
            ptr_param,
            len_param,
            body,
            ..
        } => {
            collect_calls_expr(vec, env, meta, out);
            let mut b_env = env.clone();
            b_env.remove_binding(ptr_param);
            b_env.remove_binding(len_param);
            collect_calls_block(body, &b_env, meta, out);
        }
        TypedExprKind::FfiReadOut { buf: operand, .. }
        | TypedExprKind::FfiManage {
            raw_ptr: operand, ..
        }
        | TypedExprKind::FfiManagedRaw { managed: operand }
        | TypedExprKind::FfiPtrIsNull { ptr: operand } => {
            collect_calls_expr(operand, env, meta, out)
        }
        TypedExprKind::FfiOutPtr { .. } => {}
        TypedExprKind::Match { scrutinee, arms } => {
            collect_calls_expr(scrutinee, env, meta, out);
            let scrut_rel = expr_subterm_rel(scrutinee, &env.subterms);
            let scrut_param = resolve_param_alias(scrutinee, env);
            let mut excluded_zero = false;
            for arm in arms {
                let mut arm_env = env.clone();
                if let Some(pidx) = scrut_param {
                    if excluded_zero {
                        let mut f = IntFacts {
                            non_zero: true,
                            lower_bound: None,
                        };
                        if meta
                            .param_tys
                            .get(pidx)
                            .is_some_and(Ty::is_unsigned_integer)
                        {
                            f.lower_bound = Some(1);
                        }
                        arm_env.guards.entry(pidx).or_default().merge(f);
                    }
                    if matches!(arm.pattern.kind, TypedPatternKind::IntLit(0)) {
                        excluded_zero = true;
                    }
                }
                bind_pattern_subterms(&arm.pattern, scrut_rel, false, &mut arm_env);
                collect_calls_expr(&arm.body, &arm_env, meta, out);
            }
        }
        TypedExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_calls_expr(cond, env, meta, out);
            let mut then_env = env.clone();
            let then_facts = extract_branch_facts(cond, true, env, meta);
            then_env.merge_guards(&then_facts);
            collect_calls_block(then_branch, &then_env, meta, out);

            let mut else_env = env.clone();
            let else_facts = extract_branch_facts(cond, false, env, meta);
            else_env.merge_guards(&else_facts);
            collect_calls_expr(else_branch, &else_env, meta, out);
        }
        TypedExprKind::Block(b) => collect_calls_block(b, env, meta, out),
        TypedExprKind::Return { value } => {
            if let Some(v) = value {
                collect_calls_expr(v, env, meta, out);
            }
        }
        TypedExprKind::Handle {
            body,
            effect_handlers,
            failed_handlers,
        } => {
            collect_calls_expr(body, env, meta, out);
            for eh in effect_handlers {
                for arm in &eh.op_arms {
                    let mut arm_env = env.clone();
                    for (p, _) in &arm.params {
                        arm_env.remove_binding(p);
                    }
                    collect_calls_expr(&arm.body, &arm_env, meta, out);
                }
            }
            for fh in failed_handlers {
                let mut arm_env = env.clone();
                arm_env.remove_binding(&fh.err_param);
                collect_calls_expr(&fh.body, &arm_env, meta, out);
            }
        }
        TypedExprKind::ContextBlock { message, body, .. } => {
            collect_calls_expr(message, env, meta, out);
            collect_calls_block(body, env, meta, out);
        }
        TypedExprKind::CatchBlock { body, .. } => collect_calls_block(body, env, meta, out),
        TypedExprKind::Unary { operand, .. }
        | TypedExprKind::OptionSome(operand)
        | TypedExprKind::ResultOk(operand)
        | TypedExprKind::ResultErr(operand)
        | TypedExprKind::ResultOrFail { res: operand, .. }
        | TypedExprKind::FailedRaise { err: operand, .. }
        | TypedExprKind::StepContinue(operand)
        | TypedExprKind::StepStop(operand)
        | TypedExprKind::Bitcast { expr: operand }
        | TypedExprKind::Retag { expr: operand }
        | TypedExprKind::Widen { expr: operand }
        | TypedExprKind::Narrow { expr: operand }
        | TypedExprKind::Cast { expr: operand, .. }
        | TypedExprKind::FieldAccess { base: operand, .. }
        | TypedExprKind::TupleIndex { base: operand, .. }
        | TypedExprKind::IterableToVec {
            source: operand, ..
        }
        | TypedExprKind::FromIterFromVec { vec: operand, .. }
        | TypedExprKind::RangeFrom { start: operand } => {
            collect_calls_expr(operand, env, meta, out)
        }
        TypedExprKind::Binary { lhs, rhs, .. }
        | TypedExprKind::OptionOkOr {
            opt: lhs, err: rhs, ..
        }
        | TypedExprKind::OptionGetOr {
            opt: lhs,
            default: rhs,
            ..
        }
        | TypedExprKind::ResultGetOr {
            res: lhs,
            default: rhs,
            ..
        }
        | TypedExprKind::Index {
            base: lhs,
            index: rhs,
        }
        | TypedExprKind::Range {
            start: lhs,
            end: rhs,
            ..
        } => {
            collect_calls_expr(lhs, env, meta, out);
            collect_calls_expr(rhs, env, meta, out);
        }
        TypedExprKind::OptionGetOrElse {
            opt: src, fallback, ..
        }
        | TypedExprKind::ResultGetOrElse {
            res: src, fallback, ..
        }
        | TypedExprKind::OptionOrElse {
            opt: src, fallback, ..
        }
        | TypedExprKind::ResultOrElse {
            res: src, fallback, ..
        }
        | TypedExprKind::OptionAndThen {
            opt: src,
            f: fallback,
            ..
        }
        | TypedExprKind::ResultAndThen {
            res: src,
            f: fallback,
            ..
        }
        | TypedExprKind::OptionMap {
            opt: src,
            f: fallback,
            ..
        }
        | TypedExprKind::ResultMap {
            res: src,
            f: fallback,
            ..
        }
        | TypedExprKind::ResultMapErr {
            res: src,
            f: fallback,
            ..
        } => {
            collect_calls_expr(src, env, meta, out);
            let mut lenv = env.clone();
            for (pname, _) in &fallback.params {
                lenv.remove_binding(pname);
            }
            collect_calls_block(&fallback.body, &lenv, meta, out);
        }
        TypedExprKind::VecUpdate { vec, index, body } => {
            collect_calls_expr(vec, env, meta, out);
            collect_calls_expr(index, env, meta, out);
            let mut lenv = env.clone();
            for (pname, _) in &body.params {
                lenv.remove_binding(pname);
            }
            collect_calls_block(&body.body, &lenv, meta, out);
        }
        TypedExprKind::SoaColAccess { vec, .. } => collect_calls_expr(vec, env, meta, out),
        TypedExprKind::SoaMapCol { vec, body, .. } => {
            collect_calls_expr(vec, env, meta, out);
            let mut lenv = env.clone();
            for (pname, _) in &body.params {
                lenv.remove_binding(pname);
            }
            collect_calls_block(&body.body, &lenv, meta, out);
        }
        TypedExprKind::SoaZip { left, right } => {
            collect_calls_expr(left, env, meta, out);
            collect_calls_expr(right, env, meta, out);
        }
        TypedExprKind::SoaMap { input, body, .. } => {
            collect_calls_expr(input, env, meta, out);
            let mut lenv = env.clone();
            for (pname, _) in &body.params {
                lenv.remove_binding(pname);
            }
            collect_calls_block(&body.body, &lenv, meta, out);
        }
        TypedExprKind::SoaWriteCol {
            stream, dst_vec, ..
        }
        | TypedExprKind::SoaWriteVec {
            stream, dst_vec, ..
        } => {
            collect_calls_expr(stream, env, meta, out);
            collect_calls_expr(dst_vec, env, meta, out);
        }
        TypedExprKind::SoaFilter { input, pred, .. } => {
            collect_calls_expr(input, env, meta, out);
            let mut lenv = env.clone();
            for (pname, _) in &pred.params {
                lenv.remove_binding(pname);
            }
            collect_calls_block(&pred.body, &lenv, meta, out);
        }
        TypedExprKind::SoaFold {
            stream, init, step, ..
        } => {
            collect_calls_expr(stream, env, meta, out);
            collect_calls_expr(init, env, meta, out);
            let mut lenv = env.clone();
            for (pname, _) in &step.params {
                lenv.remove_binding(pname);
            }
            collect_calls_block(&step.body, &lenv, meta, out);
        }
        TypedExprKind::MapUpdate {
            map,
            key,
            default,
            body,
        } => {
            collect_calls_expr(map, env, meta, out);
            collect_calls_expr(key, env, meta, out);
            collect_calls_expr(default, env, meta, out);
            let mut lenv = env.clone();
            for (pname, _) in &body.params {
                lenv.remove_binding(pname);
            }
            collect_calls_block(&body.body, &lenv, meta, out);
        }
        TypedExprKind::VecSortByKey { vec, key, cmp } => {
            collect_calls_expr(vec, env, meta, out);
            let mut kenv = env.clone();
            for (pname, _) in &key.params {
                kenv.remove_binding(pname);
            }
            collect_calls_block(&key.body, &kenv, meta, out);
            let mut cenv = env.clone();
            for (pname, _) in &cmp.params {
                cenv.remove_binding(pname);
            }
            collect_calls_block(&cmp.body, &cenv, meta, out);
        }
        TypedExprKind::VecDedup { vec, eq } => {
            collect_calls_expr(vec, env, meta, out);
            let mut eenv = env.clone();
            for (pname, _) in &eq.params {
                eenv.remove_binding(pname);
            }
            collect_calls_block(&eq.body, &eenv, meta, out);
        }
        TypedExprKind::VecBinarySearch { vec, target, cmp } => {
            collect_calls_expr(vec, env, meta, out);
            collect_calls_expr(target, env, meta, out);
            let mut cenv = env.clone();
            for (pname, _) in &cmp.params {
                cenv.remove_binding(pname);
            }
            collect_calls_block(&cmp.body, &cenv, meta, out);
        }
        TypedExprKind::VecNextPermutation { vec, cmp } => {
            collect_calls_expr(vec, env, meta, out);
            let mut cenv = env.clone();
            for (pname, _) in &cmp.params {
                cenv.remove_binding(pname);
            }
            collect_calls_block(&cmp.body, &cenv, meta, out);
        }
        TypedExprKind::Tuple(es)
        | TypedExprKind::NominalTuple { fields: es, .. }
        | TypedExprKind::ArrayLit { elems: es, .. }
        | TypedExprKind::EnumCtor { args: es, .. }
        | TypedExprKind::IntrinsicCall { args: es, .. }
        | TypedExprKind::EffectOpCall { args: es, .. }
        | TypedExprKind::ExternCall { args: es, .. } => {
            for e in es {
                collect_calls_expr(e, env, meta, out);
            }
        }
        TypedExprKind::StringInterp { parts } => {
            for p in parts {
                if let TypedInterpPart::ShowExpr(se) = p {
                    collect_calls_expr(se, env, meta, out);
                }
            }
        }
        TypedExprKind::Traversal(tr) => match tr {
            TypedTraversal::Collect { source, body }
            | TypedTraversal::Map { source, body }
            | TypedTraversal::FilterMap { source, body }
            | TypedTraversal::FlatMap { source, body }
            | TypedTraversal::FindMap { source, body }
            | TypedTraversal::Each { source, body }
            | TypedTraversal::Eachb { source, body } => {
                collect_calls_expr(source, env, meta, out);
                let mut lenv = env.clone();
                for (p, _) in &body.params {
                    lenv.remove_binding(p);
                }
                collect_calls_block(&body.body, &lenv, meta, out);
            }
            TypedTraversal::CollectIdentity { source }
            | TypedTraversal::Flatten { source }
            | TypedTraversal::ZipWithIndex { source }
            | TypedTraversal::Rev { source }
            | TypedTraversal::Sum { source }
            | TypedTraversal::Product { source }
            | TypedTraversal::Count { source }
            | TypedTraversal::StringBytes { source }
            | TypedTraversal::StringChars { source }
            | TypedTraversal::GridCoords { grid: source }
            | TypedTraversal::GridEntries { grid: source } => {
                collect_calls_expr(source, env, meta, out);
            }
            TypedTraversal::Chain { first, second }
            | TypedTraversal::Zip { first, second }
            | TypedTraversal::Cartesian { first, second } => {
                collect_calls_expr(first, env, meta, out);
                collect_calls_expr(second, env, meta, out);
            }
            TypedTraversal::Max { source, cmp } | TypedTraversal::Min { source, cmp } => {
                collect_calls_expr(source, env, meta, out);
                let mut lenv = env.clone();
                for (p, _) in &cmp.params {
                    lenv.remove_binding(p);
                }
                collect_calls_block(&cmp.body, &lenv, meta, out);
            }
            TypedTraversal::Fold { source, init, body }
            | TypedTraversal::Scan { source, init, body }
            | TypedTraversal::Scanb { source, init, body }
            | TypedTraversal::Foldb { source, init, body } => {
                collect_calls_expr(source, env, meta, out);
                collect_calls_expr(init, env, meta, out);
                let elem_subterm = if matches!(
                    source.ty,
                    Ty::Vec(_) | Ty::Array(_, _) | Ty::Slice(_)
                ) {
                    expr_subterm_rel(source, &env.subterms)
                        .filter(|rel| rel.strict)
                        .map(|rel| SubtermRel {
                            param_idx: rel.param_idx,
                            strict: true,
                        })
                } else {
                    None
                };
                let mut lenv = env.clone();
                for (idx, (p, _)) in body.params.iter().enumerate() {
                    lenv.remove_binding(p);
                    if idx == 1
                        && let Some(rel) = elem_subterm
                    {
                        lenv.subterms.insert(p.clone(), rel);
                    }
                }
                collect_calls_block(&body.body, &lenv, meta, out);
            }
            TypedTraversal::Unfold { seed, step } => {
                collect_calls_expr(seed, env, meta, out);
                let mut lenv = env.clone();
                for (p, _) in &step.params {
                    lenv.remove_binding(p);
                }
                collect_calls_block(&step.body, &lenv, meta, out);
            }
            TypedTraversal::Filter { source, pred }
            | TypedTraversal::TakeWhile { source, pred }
            | TypedTraversal::SkipWhile { source, pred }
            | TypedTraversal::Find { source, pred }
            | TypedTraversal::Position { source, pred }
            | TypedTraversal::Any { source, pred }
            | TypedTraversal::All { source, pred } => {
                collect_calls_expr(source, env, meta, out);
                let mut lenv = env.clone();
                for (p, _) in &pred.params {
                    lenv.remove_binding(p);
                }
                collect_calls_block(&pred.body, &lenv, meta, out);
            }
            TypedTraversal::Take { source, count }
            | TypedTraversal::Drop { source, count }
            | TypedTraversal::StepBy {
                source,
                step: count,
            }
            | TypedTraversal::Nth {
                source,
                index: count,
            }
            | TypedTraversal::Windows {
                source,
                size: count,
            }
            | TypedTraversal::Chunks {
                source,
                size: count,
            } => {
                collect_calls_expr(source, env, meta, out);
                collect_calls_expr(count, env, meta, out);
            }
            TypedTraversal::Converge {
                init,
                max_steps,
                body,
            } => {
                collect_calls_expr(init, env, meta, out);
                collect_calls_expr(max_steps, env, meta, out);
                let mut lenv = env.clone();
                for (p, _) in &body.params {
                    lenv.remove_binding(p);
                }
                collect_calls_block(&body.body, &lenv, meta, out);
            }
            TypedTraversal::EventLoop { init, body } => {
                collect_calls_expr(init, env, meta, out);
                let mut lenv = env.clone();
                for (p, _) in &body.params {
                    lenv.remove_binding(p);
                }
                collect_calls_block(&body.body, &lenv, meta, out);
            }
        },
        TypedExprKind::IntLit(_)
        | TypedExprKind::FloatLit(_)
        | TypedExprKind::CharLit(_)
        | TypedExprKind::BoolLit(_)
        | TypedExprKind::StringLit(_)
        | TypedExprKind::UnitLit
        | TypedExprKind::Var(_)
        | TypedExprKind::FnRef(_)
        | TypedExprKind::OptionNone
        | TypedExprKind::Error => {}
        TypedExprKind::ClosureNew { captures, .. } => {
            for c in captures {
                collect_calls_expr(c, env, meta, out);
            }
        }
        TypedExprKind::ClosureCall {
            env: cenv, args, ..
        } => {
            collect_calls_expr(cenv, env, meta, out);
            for a in args {
                collect_calls_expr(a, env, meta, out);
            }
        }
        TypedExprKind::ClosureErase { closure, .. } => {
            collect_calls_expr(closure, env, meta, out);
        }
        TypedExprKind::CallIndirect(ci) => {
            collect_calls_expr(&ci.callee, env, meta, out);
            for a in &ci.args {
                collect_calls_expr(a, env, meta, out);
            }
        }
    }
}

fn traversal_has_unbounded_expand(expr: &TypedExpr) -> bool {
    if !matches!(expr.ty, Ty::RangeFrom(_)) {
        return false;
    }
    match &expr.kind {
        TypedExprKind::Traversal(tr) => match tr {
            TypedTraversal::FlatMap { .. } | TypedTraversal::Flatten { .. } => true,
            TypedTraversal::Map { source, .. }
            | TypedTraversal::Filter { source, .. }
            | TypedTraversal::FilterMap { source, .. }
            | TypedTraversal::StepBy { source, .. }
            | TypedTraversal::ZipWithIndex { source }
            | TypedTraversal::Collect { source, .. }
            | TypedTraversal::CollectIdentity { source }
            | TypedTraversal::Drop { source, .. }
            | TypedTraversal::SkipWhile { source, .. }
            | TypedTraversal::Scan { source, .. } => traversal_has_unbounded_expand(source),
            TypedTraversal::Chain { first, second } | TypedTraversal::Zip { first, second } => {
                traversal_has_unbounded_expand(first) || traversal_has_unbounded_expand(second)
            }
            TypedTraversal::Cartesian { first, .. } => traversal_has_unbounded_expand(first),
            _ => false,
        },
        _ => false,
    }
}

impl<'a> TypeChecker<'a> {
    /// Ensures unbounded `RangeFrom[T]` traversal pipelines cannot be materialized into finite
    /// collections without a bounding stage (`take`, `take_while`, bounded `zip`) or short-circuit consumer.
    fn check_unbounded_traversals(&mut self, functions: &[TypedFn]) {
        for f in functions {
            if f.name.starts_with("__derive_") || f.name.starts_with("__ctx_show_") {
                continue;
            }
            self.ast_path.push(format!("fn:{}", f.name));
            self.check_unbounded_block(&f.body, false);
            self.ast_path.pop();
        }
    }

    fn check_unbounded_block(&mut self, block: &TypedBlock, tail_in_pipeline: bool) {
        for stmt in &block.stmts {
            match stmt {
                TypedStmt::Let { value, .. } => {
                    let is_recipe = matches!(value.ty, Ty::FusedRecipe(_));
                    self.check_unbounded_expr(value, is_recipe);
                }
                TypedStmt::Expr { expr, .. } | TypedStmt::Guard { cond: expr, .. } => {
                    self.check_unbounded_expr(expr, false)
                }
            }
        }
        if let Some(tail) = &block.tail {
            self.check_unbounded_expr(tail, tail_in_pipeline);
        }
    }

    fn check_unbounded_expr(&mut self, expr: &TypedExpr, in_pipeline_source: bool) {
        if !in_pipeline_source
            && matches!(expr.kind, TypedExprKind::Traversal(_))
            && matches!(expr.ty, Ty::RangeFrom(_))
        {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            format!(
              "cannot materialize unbounded traversal `{}` into a finite collection without bounding",
              self.ty_str(&expr.ty)
            ),
            expr.span,
          )
          .with_expected("bounded collection or short-circuiting consumer")
          .with_actual(self.ty_str(&expr.ty))
          .with_hint(
            "Bound the stream first with `.take(n)` / `.take_while(pred)`, pair it with a bounded source via `zip`, or consume it with a short-circuiting consumer (`find`, `find_map`, `position`, `nth`, `any`, `all`, `eachb`, `foldb`, `scanb`).",
          ),
      );
        }

        match &expr.kind {
            TypedExprKind::Block(b) => self.check_unbounded_block(b, false),
            TypedExprKind::Return { value } => {
                if let Some(v) = value {
                    self.check_unbounded_expr(v, false);
                }
            }
            TypedExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_unbounded_expr(cond, false);
                self.check_unbounded_block(then_branch, false);
                self.check_unbounded_expr(else_branch, false);
            }
            TypedExprKind::Match { scrutinee, arms } => {
                self.check_unbounded_expr(scrutinee, false);
                for arm in arms {
                    self.check_unbounded_expr(&arm.body, false);
                }
            }
            TypedExprKind::Call { args, .. }
            | TypedExprKind::TraitMethodCall { args, .. }
            | TypedExprKind::IntrinsicCall { args, .. }
            | TypedExprKind::EffectOpCall { args, .. }
            | TypedExprKind::ExternCall { args, .. }
            | TypedExprKind::EnumCtor { args, .. }
            | TypedExprKind::Tuple(args)
            | TypedExprKind::NominalTuple { fields: args, .. }
            | TypedExprKind::ArrayLit { elems: args, .. } => {
                for a in args {
                    self.check_unbounded_expr(a, false);
                }
            }
            TypedExprKind::AsyncAll { .. } | TypedExprKind::AsyncRace { .. } => {}
            TypedExprKind::AsyncTimeout { ms, body } => {
                self.check_unbounded_expr(ms, false);
                self.check_unbounded_block(body, false);
            }
            TypedExprKind::AsyncOffload { body, .. } => {
                if let Some(b) = body {
                    self.check_unbounded_block(b, false);
                }
            }
            TypedExprKind::FfiWithCStr { s, body, .. }
            | TypedExprKind::FfiWithSlice { vec: s, body, .. } => {
                self.check_unbounded_expr(s, false);
                self.check_unbounded_block(body, false);
            }
            TypedExprKind::FfiReadOut { buf, .. }
            | TypedExprKind::FfiManage { raw_ptr: buf, .. }
            | TypedExprKind::FfiManagedRaw { managed: buf }
            | TypedExprKind::FfiPtrIsNull { ptr: buf } => {
                self.check_unbounded_expr(buf, false);
            }
            TypedExprKind::Handle {
                body,
                effect_handlers,
                failed_handlers,
            } => {
                self.check_unbounded_expr(body, false);
                for eh in effect_handlers {
                    for arm in &eh.op_arms {
                        self.check_unbounded_expr(&arm.body, false);
                    }
                }
                for fh in failed_handlers {
                    self.check_unbounded_expr(&fh.body, false);
                }
            }
            TypedExprKind::ContextBlock { message, body, .. } => {
                self.check_unbounded_expr(message, false);
                self.check_unbounded_block(body, false);
            }
            TypedExprKind::CatchBlock { body, .. } => self.check_unbounded_block(body, false),
            TypedExprKind::Unary { operand, .. }
            | TypedExprKind::OptionSome(operand)
            | TypedExprKind::ResultOk(operand)
            | TypedExprKind::ResultErr(operand)
            | TypedExprKind::ResultOrFail { res: operand, .. }
            | TypedExprKind::FailedRaise { err: operand, .. }
            | TypedExprKind::StepContinue(operand)
            | TypedExprKind::StepStop(operand)
            | TypedExprKind::Bitcast { expr: operand }
            | TypedExprKind::Retag { expr: operand }
            | TypedExprKind::Widen { expr: operand }
            | TypedExprKind::Narrow { expr: operand }
            | TypedExprKind::Cast { expr: operand, .. }
            | TypedExprKind::FieldAccess { base: operand, .. }
            | TypedExprKind::TupleIndex { base: operand, .. }
            | TypedExprKind::IterableToVec {
                source: operand, ..
            }
            | TypedExprKind::FromIterFromVec { vec: operand, .. }
            | TypedExprKind::RangeFrom { start: operand } => {
                self.check_unbounded_expr(operand, false)
            }
            TypedExprKind::Binary { lhs, rhs, .. }
            | TypedExprKind::OptionOkOr {
                opt: lhs, err: rhs, ..
            }
            | TypedExprKind::OptionGetOr {
                opt: lhs,
                default: rhs,
                ..
            }
            | TypedExprKind::ResultGetOr {
                res: lhs,
                default: rhs,
                ..
            }
            | TypedExprKind::Index {
                base: lhs,
                index: rhs,
            }
            | TypedExprKind::Range {
                start: lhs,
                end: rhs,
                ..
            } => {
                self.check_unbounded_expr(lhs, false);
                self.check_unbounded_expr(rhs, false);
            }
            TypedExprKind::OptionGetOrElse {
                opt: src, fallback, ..
            }
            | TypedExprKind::ResultGetOrElse {
                res: src, fallback, ..
            }
            | TypedExprKind::OptionOrElse {
                opt: src, fallback, ..
            }
            | TypedExprKind::ResultOrElse {
                res: src, fallback, ..
            }
            | TypedExprKind::OptionAndThen {
                opt: src,
                f: fallback,
                ..
            }
            | TypedExprKind::ResultAndThen {
                res: src,
                f: fallback,
                ..
            }
            | TypedExprKind::OptionMap {
                opt: src,
                f: fallback,
                ..
            }
            | TypedExprKind::ResultMap {
                res: src,
                f: fallback,
                ..
            }
            | TypedExprKind::ResultMapErr {
                res: src,
                f: fallback,
                ..
            } => {
                self.check_unbounded_expr(src, false);
                self.check_unbounded_block(&fallback.body, false);
            }
            TypedExprKind::VecUpdate { vec, index, body } => {
                self.check_unbounded_expr(vec, false);
                self.check_unbounded_expr(index, false);
                self.check_unbounded_block(&body.body, false);
            }
            TypedExprKind::SoaColAccess { vec, .. } => {
                self.check_unbounded_expr(vec, false);
            }
            TypedExprKind::SoaMapCol { vec, body, .. } => {
                self.check_unbounded_expr(vec, false);
                self.check_unbounded_block(&body.body, false);
            }
            TypedExprKind::SoaZip { left, right } => {
                self.check_unbounded_expr(left, false);
                self.check_unbounded_expr(right, false);
            }
            TypedExprKind::SoaMap { input, body, .. } => {
                self.check_unbounded_expr(input, false);
                self.check_unbounded_block(&body.body, false);
            }
            TypedExprKind::SoaWriteCol {
                stream, dst_vec, ..
            }
            | TypedExprKind::SoaWriteVec {
                stream, dst_vec, ..
            } => {
                self.check_unbounded_expr(stream, false);
                self.check_unbounded_expr(dst_vec, false);
            }
            TypedExprKind::SoaFilter { input, pred, .. } => {
                self.check_unbounded_expr(input, false);
                self.check_unbounded_block(&pred.body, false);
            }
            TypedExprKind::SoaFold {
                stream, init, step, ..
            } => {
                self.check_unbounded_expr(stream, false);
                self.check_unbounded_expr(init, false);
                self.check_unbounded_block(&step.body, false);
            }
            TypedExprKind::MapUpdate {
                map,
                key,
                default,
                body,
            } => {
                self.check_unbounded_expr(map, false);
                self.check_unbounded_expr(key, false);
                self.check_unbounded_expr(default, false);
                self.check_unbounded_block(&body.body, false);
            }
            TypedExprKind::VecSortByKey { vec, key, cmp } => {
                self.check_unbounded_expr(vec, false);
                self.check_unbounded_block(&key.body, false);
                self.check_unbounded_block(&cmp.body, false);
            }
            TypedExprKind::VecDedup { vec, eq } => {
                self.check_unbounded_expr(vec, false);
                self.check_unbounded_block(&eq.body, false);
            }
            TypedExprKind::VecBinarySearch { vec, target, cmp } => {
                self.check_unbounded_expr(vec, false);
                self.check_unbounded_expr(target, false);
                self.check_unbounded_block(&cmp.body, false);
            }
            TypedExprKind::VecNextPermutation { vec, cmp } => {
                self.check_unbounded_expr(vec, false);
                self.check_unbounded_block(&cmp.body, false);
            }
            TypedExprKind::StringInterp { parts } => {
                for p in parts {
                    if let TypedInterpPart::ShowExpr(se) = p {
                        self.check_unbounded_expr(se, false);
                    }
                }
            }
            TypedExprKind::Traversal(tr) => match tr {
                TypedTraversal::FlatMap { source, body } => {
                    self.check_unbounded_expr(source, true);
                    self.check_unbounded_block(&body.body, in_pipeline_source);
                }
                TypedTraversal::Collect { source, body }
                | TypedTraversal::Map { source, body }
                | TypedTraversal::FilterMap { source, body }
                | TypedTraversal::FindMap { source, body }
                | TypedTraversal::Each { source, body }
                | TypedTraversal::Eachb { source, body } => {
                    self.check_unbounded_expr(source, true);
                    self.check_unbounded_block(&body.body, false);
                }
                TypedTraversal::CollectIdentity { source }
                | TypedTraversal::Flatten { source }
                | TypedTraversal::ZipWithIndex { source }
                | TypedTraversal::Rev { source }
                | TypedTraversal::Sum { source }
                | TypedTraversal::Product { source }
                | TypedTraversal::Count { source }
                | TypedTraversal::StringBytes { source }
                | TypedTraversal::StringChars { source }
                | TypedTraversal::GridCoords { grid: source }
                | TypedTraversal::GridEntries { grid: source } => {
                    self.check_unbounded_expr(source, true);
                }
                TypedTraversal::Chain { first, second }
                | TypedTraversal::Cartesian { first, second } => {
                    self.check_unbounded_expr(first, true);
                    self.check_unbounded_expr(second, true);
                }
                TypedTraversal::Unfold { seed, step } => {
                    self.check_unbounded_expr(seed, false);
                    self.check_unbounded_block(&step.body, false);
                }
                TypedTraversal::Zip { first, second } => {
                    if traversal_has_unbounded_expand(first)
                        && traversal_has_unbounded_expand(second)
                    {
                        self.diagnostics.push(
              self
                .diag(
                  E0208_INVALID_OPERATION,
                  "cannot `zip` two unbounded `flat_map`/`flatten` streams directly".to_string(),
                  expr.span,
                )
                .with_hint("Bound at least one side first with `.take(n)` or `.take_while(pred)`."),
            );
                    }
                    self.check_unbounded_expr(first, true);
                    self.check_unbounded_expr(second, true);
                }
                TypedTraversal::Max { source, cmp } | TypedTraversal::Min { source, cmp } => {
                    self.check_unbounded_expr(source, true);
                    self.check_unbounded_block(&cmp.body, false);
                }
                TypedTraversal::Fold { source, init, body }
                | TypedTraversal::Scan { source, init, body }
                | TypedTraversal::Scanb { source, init, body }
                | TypedTraversal::Foldb { source, init, body } => {
                    self.check_unbounded_expr(source, true);
                    self.check_unbounded_expr(init, false);
                    self.check_unbounded_block(&body.body, false);
                }
                TypedTraversal::Filter { source, pred }
                | TypedTraversal::TakeWhile { source, pred }
                | TypedTraversal::SkipWhile { source, pred }
                | TypedTraversal::Find { source, pred }
                | TypedTraversal::Position { source, pred }
                | TypedTraversal::Any { source, pred }
                | TypedTraversal::All { source, pred } => {
                    self.check_unbounded_expr(source, true);
                    self.check_unbounded_block(&pred.body, false);
                }
                TypedTraversal::Take { source, count }
                | TypedTraversal::Drop { source, count }
                | TypedTraversal::StepBy {
                    source,
                    step: count,
                }
                | TypedTraversal::Nth {
                    source,
                    index: count,
                }
                | TypedTraversal::Windows {
                    source,
                    size: count,
                }
                | TypedTraversal::Chunks {
                    source,
                    size: count,
                } => {
                    self.check_unbounded_expr(source, true);
                    self.check_unbounded_expr(count, false);
                }
                TypedTraversal::Converge {
                    init,
                    max_steps,
                    body,
                } => {
                    self.check_unbounded_expr(init, false);
                    self.check_unbounded_expr(max_steps, false);
                    self.check_unbounded_block(&body.body, false);
                }
                TypedTraversal::EventLoop { init, body } => {
                    self.check_unbounded_expr(init, false);
                    self.check_unbounded_block(&body.body, false);
                }
            },
            TypedExprKind::IntLit(_)
            | TypedExprKind::FloatLit(_)
            | TypedExprKind::CharLit(_)
            | TypedExprKind::BoolLit(_)
            | TypedExprKind::StringLit(_)
            | TypedExprKind::UnitLit
            | TypedExprKind::Var(_)
            | TypedExprKind::FnRef(_)
            | TypedExprKind::OptionNone
            | TypedExprKind::FfiOutPtr { .. }
            | TypedExprKind::Error => {}
            TypedExprKind::ClosureNew { captures, .. } => {
                for c in captures {
                    self.check_unbounded_expr(c, false);
                }
            }
            TypedExprKind::ClosureCall { env, args, .. } => {
                self.check_unbounded_expr(env, false);
                for a in args {
                    self.check_unbounded_expr(a, false);
                }
            }
            TypedExprKind::ClosureErase { closure, .. } => {
                self.check_unbounded_expr(closure, false);
            }
            TypedExprKind::CallIndirect(ci) => {
                self.check_unbounded_expr(&ci.callee, false);
                for a in &ci.args {
                    self.check_unbounded_expr(a, false);
                }
            }
        }
    }
}
