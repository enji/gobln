//! Reducible CFG analysis and zero-duplication WebAssembly stackifier.
//!
//! Converts a multi-block `IrFunction` into well-nested `block`/`loop` frames
//! with direct `br`/`br_if` branches and zero `$bb` state-machine `br_table`.
//! Any irreducible CFG or unexpected nesting returns `None` so codegen falls
//! back cleanly to the existing flat `$bb` dispatcher.

use std::collections::{BTreeMap, BTreeSet};

use gobln_ir::{IrFunction, Terminator};

/// Control-flow frame kind placed at linear emission boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameKind {
    /// Forward join/target frame: closes right before `target_idx`.
    ExitBlock,
    /// Natural loop header frame: opens right before `target_idx` and closes right after the loop body.
    LoopHeader,
}

/// A single structured WebAssembly container (`block` or `loop`) with `BlockType::Empty`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameEvent {
    pub kind: FrameKind,
    /// Original `IrFunction::blocks` index targeted by branches to this frame.
    pub target_bb: usize,
    /// Half-open end boundary in `order` (`0..=order.len()`).
    pub close_pos: usize,
}

/// Validated, well-nested structured lowering plan for a multi-block function.
#[derive(Debug, Clone)]
pub(crate) struct StructuredCfgPlan {
    /// Original `IrFunction::blocks` indices in linear emission order.
    pub order: Vec<usize>,
    /// Frames to close at boundary `i` (before block `order[i]`, or after last block for `i == order.len()`),
    /// in exact LIFO pop order.
    pub close_at: Vec<Vec<FrameEvent>>,
    /// Frames to open at boundary `i` (after `close_at[i]`, before emitting block `order[i]`),
    /// in exact LIFO push order (outermost first).
    pub open_at: Vec<Vec<FrameEvent>>,
    /// Maps `BlockId.0` -> original `IrFunction::blocks` index.
    pub id_to_bb: BTreeMap<u32, usize>,
    /// Maps original `IrFunction::blocks` index -> position in `order` (if reachable).
    pub bb_to_pos: BTreeMap<usize, usize>,
    /// Maps loop header `bb` index -> `(open_pos, close_pos)` in `order`.
    pub loops: BTreeMap<usize, (usize, usize)>,
}

fn succs_of(term: &Terminator, id_to_bb: &BTreeMap<u32, usize>) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    match term {
        Terminator::Jump { target } => {
            out.push(*id_to_bb.get(&target.0)?);
        }
        Terminator::Branch {
            then_bb, else_bb, ..
        } => {
            out.push(*id_to_bb.get(&then_bb.0)?);
            let eb = *id_to_bb.get(&else_bb.0)?;
            if eb != out[0] {
                out.push(eb);
            }
        }
        Terminator::Switch { cases, default, .. } => {
            for &(_, target) in cases {
                let tb = *id_to_bb.get(&target.0)?;
                if !out.contains(&tb) {
                    out.push(tb);
                }
            }
            let db = *id_to_bb.get(&default.0)?;
            if !out.contains(&db) {
                out.push(db);
            }
        }
        Terminator::Return { .. }
        | Terminator::ReturnMulti { .. }
        | Terminator::Trap { .. }
        | Terminator::Unreachable => {}
    }
    Some(out)
}

/// Computes RPO over reachable nodes starting from `entry` (deterministic DFS).
fn compute_rpo(entry: usize, succs: &[Vec<usize>]) -> Vec<usize> {
    let n = succs.len();
    let mut visited = vec![false; n];
    let mut post = Vec::with_capacity(n);
    // Explicit stack to avoid host stack overflow on very large functions.
    let mut stack: Vec<(usize, usize)> = vec![(entry, 0)];
    visited[entry] = true;
    while let Some((u, next_i)) = stack.last_mut() {
        let u = *u;
        if *next_i < succs[u].len() {
            let v = succs[u][*next_i];
            *next_i += 1;
            if !visited[v] {
                visited[v] = true;
                stack.push((v, 0));
            }
        } else {
            post.push(u);
            stack.pop();
        }
    }
    post.reverse();
    post
}

/// Cooper-Harvey-Kennedy iterative dominator algorithm over RPO indices.
/// Returns `idom_rpo[r] = Some(dom_r)` for every reachable RPO index `r`.
fn compute_idom(
    rpo: &[usize],
    preds: &[Vec<usize>],
    bb_to_rpo: &[Option<usize>],
) -> Vec<Option<usize>> {
    let m = rpo.len();
    let mut idom: Vec<Option<usize>> = vec![None; m];
    idom[0] = Some(0);

    let intersect = |mut a: usize, mut b: usize, idom: &[Option<usize>]| -> usize {
        while a != b {
            while a > b {
                a = idom[a].unwrap_or(0);
            }
            while b > a {
                b = idom[b].unwrap_or(0);
            }
        }
        a
    };

    let mut changed = true;
    while changed {
        changed = false;
        for r in 1..m {
            let bb = rpo[r];
            let mut new_idom: Option<usize> = None;
            for &p in &preds[bb] {
                let Some(pr) = bb_to_rpo[p] else {
                    continue;
                };
                if idom[pr].is_some() {
                    new_idom = Some(match new_idom {
                        None => pr,
                        Some(cur) => intersect(pr, cur, &idom),
                    });
                }
            }
            if new_idom != idom[r] {
                idom[r] = new_idom;
                changed = true;
            }
        }
    }
    idom
}

fn dominates(
    a: usize,
    mut b: usize,
    bb_to_rpo: &[Option<usize>],
    idom_rpo: &[Option<usize>],
) -> bool {
    let (Some(ar), Some(mut br)) = (bb_to_rpo[a], bb_to_rpo[b]) else {
        return false;
    };
    let _ = &mut b;
    while br != ar {
        let Some(next) = idom_rpo[br] else {
            return false;
        };
        if next == br {
            return false;
        }
        br = next;
    }
    true
}

/// Builds a loop-contiguous RPO emission order where every natural loop occupies
/// a single contiguous slice `[pos[h], end[h]]`.
fn build_loop_contiguous_order(
    entry: usize,
    rpo: &[usize],
    succs: &[Vec<usize>],
    loop_bodies: &BTreeMap<usize, BTreeSet<usize>>,
) -> Option<Vec<usize>> {
    let mut rpo_rank = BTreeMap::new();
    for (i, &bb) in rpo.iter().enumerate() {
        rpo_rank.insert(bb, i);
    }
    let mut order = Vec::with_capacity(rpo.len());
    let mut emitted = BTreeSet::new();
    let mut remaining: BTreeSet<usize> = rpo.iter().copied().collect();

    // Active loop stack (outer -> inner). When inside a loop, we only emit blocks belonging to it.
    // Pick the next unemitted reachable block inside the active scope with lowest RPO rank.
    let mut active_loops: Vec<usize> = Vec::new();

    // Precompute DFS reachability from already-emitted frontier so we always respect control order.
    let mut frontier: BTreeSet<usize> = BTreeSet::new();
    frontier.insert(entry);

    while !remaining.is_empty() {
        // Pop completed loops whose body has no remaining blocks.
        while let Some(&hdr) = active_loops.last() {
            let body = &loop_bodies[&hdr];
            if body.iter().all(|b| emitted.contains(b)) {
                active_loops.pop();
            } else {
                break;
            }
        }

        let cur_scope = active_loops.last().map(|h| &loop_bodies[h]);
        let in_scope = |bb: usize| cur_scope.is_none_or(|s| s.contains(&bb));

        // Prefer a frontier block in the current scope with minimum RPO rank.
        let next_bb = frontier
            .iter()
            .copied()
            .filter(|&bb| !emitted.contains(&bb) && in_scope(bb))
            .min_by_key(|&bb| rpo_rank[&bb])
            .or_else(|| {
                // Fallback inside scope (e.g., sibling reachable only via an unemitted edge):
                remaining
                    .iter()
                    .copied()
                    .filter(|&bb| in_scope(bb))
                    .min_by_key(|&bb| rpo_rank[&bb])
            })?;

        frontier.remove(&next_bb);
        remaining.remove(&next_bb);
        emitted.insert(next_bb);
        order.push(next_bb);

        if loop_bodies.contains_key(&next_bb) {
            active_loops.push(next_bb);
        }

        for &s in &succs[next_bb] {
            if !emitted.contains(&s) && remaining.contains(&s) {
                frontier.insert(s);
            }
        }
    }

    // Verify every loop body occupies a contiguous range starting at its header.
    let mut bb_to_pos = BTreeMap::new();
    for (i, &bb) in order.iter().enumerate() {
        bb_to_pos.insert(bb, i);
    }
    for (&hdr, body) in loop_bodies {
        let hp = bb_to_pos[&hdr];
        let max_p = body.iter().map(|b| bb_to_pos[b]).max()?;
        let min_p = body.iter().map(|b| bb_to_pos[b]).min()?;
        if min_p != hp || max_p - min_p + 1 != body.len() {
            return None;
        }
    }

    Some(order)
}

/// Attempts to build a validated, zero-duplication structured CFG plan for `ir_fn`.
/// Returns `None` for irreducible CFGs, unknown block references, or non-nestable plans
/// (caller must fall back to the flat `$bb` `br_table` dispatcher).
pub(crate) fn plan_structured_cfg(ir_fn: &IrFunction) -> Option<StructuredCfgPlan> {
    let n = ir_fn.blocks.len();
    if n <= 1 {
        return None;
    }

    let mut id_to_bb = BTreeMap::new();
    for (i, bb) in ir_fn.blocks.iter().enumerate() {
        id_to_bb.insert(bb.id.0, i);
    }
    // Entry block convention matches the flat dispatcher (`bb_var = 0`).
    let entry = *id_to_bb.get(&0)?;

    let mut succs = Vec::with_capacity(n);
    for bb in &ir_fn.blocks {
        succs.push(succs_of(&bb.term, &id_to_bb)?);
    }
    let mut preds = vec![Vec::new(); n];
    for (u, list) in succs.iter().enumerate() {
        for &v in list {
            preds[v].push(u);
        }
    }

    let rpo = compute_rpo(entry, &succs);
    let m = rpo.len();
    let mut bb_to_rpo = vec![None; n];
    for (r, &bb) in rpo.iter().enumerate() {
        bb_to_rpo[bb] = Some(r);
    }
    let reachable: BTreeSet<usize> = rpo.iter().copied().collect();
    let idom_rpo = compute_idom(&rpo, &preds, &bb_to_rpo);

    // Discover natural loops and verify reducibility (every back-edge target must dominate its source).
    let mut loop_bodies: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for &u in &rpo {
        let ur = bb_to_rpo[u]?;
        for &v in &succs[u] {
            let vr = bb_to_rpo[v]?;
            if vr <= ur {
                if !dominates(v, u, &bb_to_rpo, &idom_rpo) {
                    // Irreducible cycle (back-edge to non-dominator).
                    return None;
                }
                let body = loop_bodies.entry(v).or_insert_with(|| {
                    let mut s = BTreeSet::new();
                    s.insert(v);
                    s
                });
                let mut work = vec![u];
                while let Some(w) = work.pop() {
                    if body.insert(w) {
                        for &p in &preds[w] {
                            if reachable.contains(&p) && !body.contains(&p) {
                                work.push(p);
                            }
                        }
                    }
                }
            }
        }
    }

    // Additional reducibility guard: no external edge may enter a loop body except at its header.
    for (&hdr, body) in &loop_bodies {
        for &y in body {
            if y == hdr {
                continue;
            }
            for &x in &preds[y] {
                if reachable.contains(&x) && !body.contains(&x) {
                    return None;
                }
            }
        }
    }

    let order = build_loop_contiguous_order(entry, &rpo, &succs, &loop_bodies)?;
    let mut bb_to_pos = BTreeMap::new();
    for (pos, &bb) in order.iter().enumerate() {
        bb_to_pos.insert(bb, pos);
    }

    let mut loops: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
    for (&hdr, body) in &loop_bodies {
        let start = bb_to_pos[&hdr];
        let max_p = body.iter().map(|b| bb_to_pos[b]).max()?;
        loops.insert(hdr, (start, max_p + 1));
    }

    // Validate edge classification: every edge u -> t is either a loop back-edge to an enclosing
    // loop header `t` (with u in L_t) or a strictly forward edge `pos[t] > pos[u]`.
    // Also record earliest forward-branch predecessor for every target needing an explicit `br`.
    let mut forward_min_pred: BTreeMap<usize, usize> = BTreeMap::new();
    for (pos, &u) in order.iter().enumerate() {
        let next_bb = order.get(pos + 1).copied();
        let record_target =
            |t: usize, force_br: bool, fmp: &mut BTreeMap<usize, usize>| -> Option<()> {
                let tp = *bb_to_pos.get(&t)?;
                let is_back = loop_bodies.get(&t).is_some_and(|body| body.contains(&u));
                if is_back {
                    return Some(());
                }
                if tp <= pos {
                    return None;
                }
                if force_br || Some(t) != next_bb {
                    fmp.entry(t)
                        .and_modify(|e| *e = (*e).min(pos))
                        .or_insert(pos);
                }
                Some(())
            };

        match &ir_fn.blocks[u].term {
            Terminator::Jump { target } => {
                let t = id_to_bb[&target.0];
                record_target(t, false, &mut forward_min_pred)?;
            }
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                let tb = id_to_bb[&then_bb.0];
                let eb = id_to_bb[&else_bb.0];
                if tb == eb {
                    record_target(tb, false, &mut forward_min_pred)?;
                } else if Some(tb) == next_bb {
                    record_target(tb, false, &mut forward_min_pred)?;
                    record_target(eb, true, &mut forward_min_pred)?;
                } else if Some(eb) == next_bb {
                    record_target(tb, true, &mut forward_min_pred)?;
                    record_target(eb, false, &mut forward_min_pred)?;
                } else {
                    record_target(tb, true, &mut forward_min_pred)?;
                    record_target(eb, true, &mut forward_min_pred)?;
                }
            }
            Terminator::Switch { cases, default, .. } => {
                let db = id_to_bb[&default.0];
                for &(_, target) in cases {
                    let tb = id_to_bb[&target.0];
                    // Case checks run before default fallthrough, so only skip `br` when default == next_bb.
                    record_target(tb, true, &mut forward_min_pred)?;
                }
                record_target(db, false, &mut forward_min_pred)?;
            }
            Terminator::Return { .. }
            | Terminator::ReturnMulti { .. }
            | Terminator::Trap { .. }
            | Terminator::Unreachable => {}
        }
    }

    // Place `ExitBlock(t)` intervals `[start, pos[t])` in ascending `pos[t]` order,
    // lifting `start` outward until all `ExitBlock` and `LoopHeader` intervals strictly nest.
    let mut exit_targets: Vec<(usize, usize)> = forward_min_pred
        .iter()
        .map(|(&t, &min_u)| (bb_to_pos[&t], min_u))
        .collect();
    exit_targets.sort_unstable();

    let mut placed_exits: Vec<(usize, usize, usize)> = Vec::with_capacity(exit_targets.len()); // (start, end, target_bb)
    for (end, min_u) in exit_targets {
        let target_bb = order[end];
        let mut start = min_u;
        let mut changed = true;
        while changed {
            changed = false;
            for &(ls, le) in loops.values() {
                if ls < start && start < le && end > le {
                    start = ls;
                    changed = true;
                }
            }
            for &(es, ee, _) in &placed_exits {
                if es < start && start < ee {
                    start = es;
                    changed = true;
                }
            }
        }
        placed_exits.push((start, end, target_bb));
    }

    // Build open/close event buckets per boundary `0..=m`.
    let mut open_at: Vec<Vec<(usize, FrameEvent)>> = vec![Vec::new(); m + 1];
    let mut close_at: Vec<Vec<(usize, FrameEvent)>> = vec![Vec::new(); m + 1];

    for (&hdr, &(ls, le)) in &loops {
        let ev = FrameEvent {
            kind: FrameKind::LoopHeader,
            target_bb: hdr,
            close_pos: le,
        };
        open_at[ls].push((ls, ev));
        close_at[le].push((ls, ev));
    }
    for &(es, ee, target_bb) in &placed_exits {
        let ev = FrameEvent {
            kind: FrameKind::ExitBlock,
            target_bb,
            close_pos: ee,
        };
        open_at[es].push((es, ev));
        close_at[ee].push((es, ev));
    }

    // Sort opens: outermost (larger `close_pos`) first; on tie, `ExitBlock` wraps `LoopHeader`.
    for bucket in &mut open_at {
        bucket.sort_by_key(|&(_, ev)| {
            (
                std::cmp::Reverse(ev.close_pos),
                ev.kind == FrameKind::LoopHeader,
            )
        });
    }
    // Sort closes: exact LIFO mirror (innermost / later `open_pos` first; on tie, `LoopHeader` pops before `ExitBlock`).
    for bucket in &mut close_at {
        bucket.sort_by_key(|&(open_pos, ev)| {
            (std::cmp::Reverse(open_pos), ev.kind == FrameKind::ExitBlock)
        });
    }

    // Dry-run validate LIFO frame nesting and branch target resolution!
    let mut sim_stack: Vec<FrameEvent> = Vec::new();
    for i in 0..=m {
        for &(_, ev) in &close_at[i] {
            let top = sim_stack.pop()?;
            if top != ev {
                return None;
            }
        }
        for &(_, ev) in &open_at[i] {
            sim_stack.push(ev);
        }
        if i < m {
            let u = order[i];
            let next_bb = order.get(i + 1).copied();
            let check_target = |t: usize, force_br: bool, st: &[FrameEvent]| -> bool {
                if !force_br && Some(t) == next_bb {
                    return true;
                }
                let is_back = loop_bodies.get(&t).is_some_and(|body| body.contains(&u));
                let want = if is_back {
                    FrameKind::LoopHeader
                } else {
                    FrameKind::ExitBlock
                };
                st.iter().rev().any(|f| f.kind == want && f.target_bb == t)
            };
            match &ir_fn.blocks[u].term {
                Terminator::Jump { target } => {
                    if !check_target(id_to_bb[&target.0], false, &sim_stack) {
                        return None;
                    }
                }
                Terminator::Branch {
                    then_bb, else_bb, ..
                } => {
                    let tb = id_to_bb[&then_bb.0];
                    let eb = id_to_bb[&else_bb.0];
                    if tb == eb {
                        if !check_target(tb, false, &sim_stack) {
                            return None;
                        }
                    } else if Some(tb) == next_bb {
                        if !check_target(eb, true, &sim_stack) {
                            return None;
                        }
                    } else if Some(eb) == next_bb {
                        if !check_target(tb, true, &sim_stack) {
                            return None;
                        }
                    } else if !check_target(tb, true, &sim_stack)
                        || !check_target(eb, true, &sim_stack)
                    {
                        return None;
                    }
                }
                Terminator::Switch { cases, default, .. } => {
                    for &(_, target) in cases {
                        if !check_target(id_to_bb[&target.0], true, &sim_stack) {
                            return None;
                        }
                    }
                    if !check_target(id_to_bb[&default.0], false, &sim_stack) {
                        return None;
                    }
                }
                Terminator::Return { .. }
                | Terminator::ReturnMulti { .. }
                | Terminator::Trap { .. }
                | Terminator::Unreachable => {}
            }
        }
    }
    if !sim_stack.is_empty() {
        return None;
    }

    Some(StructuredCfgPlan {
        order,
        close_at: close_at
            .into_iter()
            .map(|b| b.into_iter().map(|(_, ev)| ev).collect())
            .collect(),
        open_at: open_at
            .into_iter()
            .map(|b| b.into_iter().map(|(_, ev)| ev).collect())
            .collect(),
        id_to_bb,
        bb_to_pos,
        loops,
    })
}

/// Computes the WebAssembly relative `br` depth for jumping to `target_bb` from `cur_bb`
/// given the live control-flow stack.
pub(crate) fn resolve_br_depth(
    stack: &[FrameEvent],
    cur_bb: usize,
    target_bb: usize,
    loops: &BTreeMap<usize, (usize, usize)>,
    bb_to_pos: &BTreeMap<usize, usize>,
) -> u32 {
    let cur_pos = bb_to_pos[&cur_bb];
    let is_back = loops
        .get(&target_bb)
        .is_some_and(|&(ls, le)| ls <= cur_pos && cur_pos < le);
    let want = if is_back {
        FrameKind::LoopHeader
    } else {
        FrameKind::ExitBlock
    };
    stack
        .iter()
        .rev()
        .position(|f| f.kind == want && f.target_bb == target_bb)
        .expect("validated StructuredCfgPlan guarantees target frame is live") as u32
}

#[cfg(test)]
mod tests {
    use gobln_ir::{
        BasicBlock, BlockId, FnEffectFlags, FuncId, IrFunction, IrType, LocalId, Terminator,
    };

    use super::*;

    fn mk_fn(blocks: Vec<BasicBlock>) -> IrFunction {
        IrFunction {
            id: FuncId(0),
            name: "test".to_string(),
            params: vec![],
            ret_type: IrType::Unit,
            locals: vec![IrType::Bool, IrType::I64],
            blocks,
            effects: FnEffectFlags::empty(),
        }
    }

    fn bb(id: u32, term: Terminator) -> BasicBlock {
        BasicBlock {
            id: BlockId(id),
            insts: vec![],
            inst_locs: vec![],
            term,
        }
    }

    #[test]
    fn diamond_and_unreachable_pruning() {
        let f = mk_fn(vec![
            bb(
                0,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(1),
                    else_bb: BlockId(2),
                },
            ),
            bb(1, Terminator::Jump { target: BlockId(3) }),
            bb(2, Terminator::Jump { target: BlockId(3) }),
            bb(3, Terminator::Return { value: None }),
            bb(4, Terminator::Return { value: None }), // unreachable
        ]);
        let plan = plan_structured_cfg(&f).expect("diamond is reducible");
        assert_eq!(plan.order.len(), 4);
        assert!(plan.loops.is_empty());
        assert!(!plan.bb_to_pos.contains_key(&4));
    }

    #[test]
    fn nested_loops_multi_exit_p12_unfold_shape() {
        // Mirrors p12_unfold.ir solve_once: outer loop (1,2,3,4,5,6,7,8,9,10,11), inner loop (4..11).
        let f = mk_fn(vec![
            bb(0, Terminator::Jump { target: BlockId(1) }),
            bb(1, Terminator::Jump { target: BlockId(4) }),
            bb(2, Terminator::Return { value: None }),
            bb(3, Terminator::Jump { target: BlockId(1) }),
            bb(
                4,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(6),
                    else_bb: BlockId(7),
                },
            ),
            bb(5, Terminator::Jump { target: BlockId(4) }),
            bb(
                6,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(2),
                    else_bb: BlockId(3),
                },
            ),
            bb(
                7,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(8),
                    else_bb: BlockId(9),
                },
            ),
            bb(
                8,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(10),
                    else_bb: BlockId(11),
                },
            ),
            bb(9, Terminator::Jump { target: BlockId(5) }),
            bb(10, Terminator::Jump { target: BlockId(5) }),
            bb(11, Terminator::Jump { target: BlockId(5) }),
        ]);
        let plan = plan_structured_cfg(&f).expect("p12_unfold shape is reducible");
        assert_eq!(plan.order.len(), 12);
        assert_eq!(plan.loops.len(), 2);
        assert!(plan.loops.contains_key(&1));
        assert!(plan.loops.contains_key(&4));
    }

    #[test]
    fn loop_header_with_forward_entry_and_back_edge() {
        let f = mk_fn(vec![
            bb(
                0,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(1),
                    else_bb: BlockId(2),
                },
            ),
            bb(1, Terminator::Jump { target: BlockId(2) }),
            bb(
                2,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(2),
                    else_bb: BlockId(3),
                },
            ),
            bb(3, Terminator::Return { value: None }),
        ]);
        let plan = plan_structured_cfg(&f).expect("header with multiple entries is reducible");
        assert!(plan.loops.contains_key(&2));
    }

    #[test]
    fn irreducible_two_entry_cycle_falls_back() {
        // bb0 -> bb1 or bb2; bb1 <-> bb2 cycle with two entries from outside.
        let f = mk_fn(vec![
            bb(
                0,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(1),
                    else_bb: BlockId(2),
                },
            ),
            bb(
                1,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(2),
                    else_bb: BlockId(3),
                },
            ),
            bb(
                2,
                Terminator::Branch {
                    cond: LocalId(0),
                    then_bb: BlockId(1),
                    else_bb: BlockId(3),
                },
            ),
            bb(3, Terminator::Return { value: None }),
        ]);
        assert!(
            plan_structured_cfg(&f).is_none(),
            "irreducible CFG must fall back to flat dispatcher"
        );
    }
}
