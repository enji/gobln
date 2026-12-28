//! Phase 2 Pre-RC Scalar Replacement of Aggregates (SROA / Unboxing).
//!
//! Replaces non-escaping `StructNew` and `EnumNew` allocations (tuples, small plain
//! structs, `Option[T]`, `Result[T, E]`, `Step[T]`, and small nested non-RC aggregates)
//! with flat typed scalar locals (plus an `i32` tag local for enums) before Perceus
//! borrow inference (`borrow.rs`) and reference counting (`rc.rs`).
//!
//! Key soundness invariants:
//! - Strict allowlist escape analysis over union-find equivalence classes for `Copy` /
//!   homogeneous CFG merges / loop-carried aggregate variables.
//! - Zero bitcasting: every non-ZST variant payload gets its own typed local slot.
//! - RC safety: `rc.rs` assumes every live heap-RC local holds a valid non-null pointer
//!   (no tag-guarded drops). Therefore:
//!   - Non-escaping `StructNew` (with or without RC fields) is always safe to scalarize.
//!   - Single-tag (statically-known-variant) `EnumNew` (with or without RC fields) is safe.
//!   - Dynamic-tag (multi-variant merged) `EnumNew` is scalarized ONLY when every flattened
//!     payload slot is a primitive non-RC scalar (zero-initialized on inactive edges).
//!     Dynamic-tag enums with any RC or opaque payload are conservatively left boxed.
//! - Nested non-escaping non-RC aggregates (e.g. `Option[(i64, i64)]`, `((a, b), c)`) are
//!   flattened recursively within `sroa_max_payload_slots` without emitting dummy heap
//!   allocations on inactive enum edges.
//! - Preserves evaluation order and side effects/traps: operands are copied into fresh
//!   temporaries before committing to destination slots (handling self-referential updates
//!   like `p = (p.1, p.0)` atomically), and unused field computations remain for DCE.

use std::collections::{HashMap, HashSet};

use crate::effects::{inst_defs, inst_uses, visit_term_uses_mut};
use crate::ir::{
    EnumId, EnumLayout, IrFunction, IrInst, IrModule, IrType, LocalId, StructId, StructLayout,
};
use crate::opt::OptOptions;

/// Returns true for primitive non-RC types that can be safely zero-initialized
/// on inactive edges of dynamic-tag enum merges in both Core Wasm and LLVM.
fn is_zero_init_primitive(ty: IrType) -> bool {
    matches!(
        ty,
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
            | IrType::EnumScalar(_)
    )
}

fn emit_zero_const(ty: IrType, dst: LocalId) -> Option<IrInst> {
    match ty {
        IrType::I32 | IrType::EnumScalar(_) => Some(IrInst::ConstI32 { dst, val: 0 }),
        IrType::I64 => Some(IrInst::ConstI64 { dst, val: 0 }),
        IrType::U8 => Some(IrInst::ConstU8 { dst, val: 0 }),
        IrType::U16 => Some(IrInst::ConstU16 { dst, val: 0 }),
        IrType::U32 => Some(IrInst::ConstU32 { dst, val: 0 }),
        IrType::U64 => Some(IrInst::ConstU64 { dst, val: 0 }),
        IrType::Usize => Some(IrInst::ConstUsize { dst, val: 0 }),
        IrType::F32 => Some(IrInst::ConstF32 { dst, val: 0.0 }),
        IrType::F64 => Some(IrInst::ConstF64 { dst, val: 0.0 }),
        IrType::Bool => Some(IrInst::ConstBool { dst, val: false }),
        _ => None,
    }
}

fn is_candidate_agg_ty(ty: IrType, enums: &[EnumLayout]) -> bool {
    match ty {
        IrType::StructPtr(_) => true,
        IrType::EnumPtr(eid) => enums.get(eid.0 as usize).is_some_and(|e| !e.is_unit_only),
        _ => false,
    }
}

fn agg_field_types_struct(sl: &StructLayout) -> Vec<IrType> {
    sl.fields.iter().map(|f| f.ty).collect()
}

fn agg_field_types_enum(el: &EnumLayout, tag: u32) -> Option<Vec<IrType>> {
    el.variants
        .get(tag as usize)
        .map(|v| v.payloads.iter().map(|p| p.ty).collect())
}

/// Union-Find over `LocalId` indices within a single function.
struct UnionFind {
    parent: Vec<u32>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n as u32).collect(),
        }
    }

    fn find(&mut self, mut x: u32) -> u32 {
        while self.parent[x as usize] != x {
            let p = self.parent[x as usize];
            self.parent[x as usize] = self.parent[p as usize];
            x = p;
        }
        x
    }

    fn union(&mut self, a: u32, b: u32) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            if ra < rb {
                self.parent[rb as usize] = ra;
            } else {
                self.parent[ra as usize] = rb;
            }
        }
    }
}

/// Concrete flattened shape of an aggregate slot.
/// Equality between shapes guarantees that source, container, and extractor agree
/// on the exact tree of scalar locals without any bitcasting or dummy allocations.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FlatShape {
    Unit,
    Scalar(IrType),
    Struct(StructId, Vec<FlatShape>),
    Enum(EnumId, Vec<(u32, Vec<FlatShape>)>),
}

impl FlatShape {
    fn scalar_slot_count(&self) -> usize {
        match self {
            Self::Unit => 0,
            Self::Scalar(_) => 1,
            Self::Struct(_, fields) => fields.iter().map(Self::scalar_slot_count).sum(),
            Self::Enum(_, variants) => variants
                .iter()
                .flat_map(|(_, ps)| ps.iter())
                .map(Self::scalar_slot_count)
                .sum(),
        }
    }

    fn is_aggregate(&self) -> bool {
        matches!(self, Self::Struct(_, _) | Self::Enum(_, _))
    }
}

/// Instantiated scalar locals for a single aggregate equivalence class (or nested sub-slot).
#[derive(Debug, Clone)]
enum SlotTree {
    Unit,
    Scalar(LocalId, IrType),
    Struct {
        /// One entry per field in `StructLayout.fields` (including `Unit`).
        fields: Vec<SlotTree>,
    },
    Enum {
        tag: LocalId,
        /// Keyed by variant tag; each value has one entry per payload in `VariantLayout.payloads` (including `Unit`).
        variants: HashMap<u32, Vec<SlotTree>>,
    },
}

impl SlotTree {
    fn instantiate(shape: &FlatShape, locals: &mut Vec<IrType>) -> Self {
        match shape {
            FlatShape::Unit => Self::Unit,
            FlatShape::Scalar(ty) => {
                let id = LocalId(locals.len() as u32);
                locals.push(*ty);
                Self::Scalar(id, *ty)
            }
            FlatShape::Struct(_, fields) => {
                let children = fields
                    .iter()
                    .map(|f| Self::instantiate(f, locals))
                    .collect();
                Self::Struct { fields: children }
            }
            FlatShape::Enum(_, variants) => {
                let tag = LocalId(locals.len() as u32);
                locals.push(IrType::I32);
                let mut map = HashMap::with_capacity(variants.len());
                for (vtag, ps) in variants {
                    let children = ps.iter().map(|p| Self::instantiate(p, locals)).collect();
                    map.insert(*vtag, children);
                }
                Self::Enum { tag, variants: map }
            }
        }
    }

    /// Emits typed zero constants for all scalar locals in this tree (caller ensures
    /// `all_zero_init_primitives()` holds on the corresponding shape).
    fn emit_zero_into(&self, out: &mut Vec<(IrInst, Option<crate::ir::SourceLocId>)>) {
        match self {
            Self::Unit => {}
            Self::Scalar(id, ty) => {
                if let Some(inst) = emit_zero_const(*ty, *id) {
                    out.push((inst, None));
                }
            }
            Self::Struct { fields, .. } => {
                for f in fields {
                    f.emit_zero_into(out);
                }
            }
            Self::Enum { tag, variants, .. } => {
                out.push((IrInst::ConstI32 { dst: *tag, val: 0 }, None));
                let mut tags: Vec<u32> = variants.keys().copied().collect();
                tags.sort_unstable();
                for t in tags {
                    for p in &variants[&t] {
                        p.emit_zero_into(out);
                    }
                }
            }
        }
    }

    /// Emits `Copy` instructions from `src` to `dst` assuming identical shapes.
    fn emit_copy_from(
        dst: &SlotTree,
        src: &SlotTree,
        loc: Option<crate::ir::SourceLocId>,
        out: &mut Vec<(IrInst, Option<crate::ir::SourceLocId>)>,
    ) {
        match (dst, src) {
            (Self::Unit, Self::Unit) => {}
            (Self::Scalar(d, _), Self::Scalar(s, _)) => {
                if d != s {
                    out.push((IrInst::Copy { dst: *d, src: *s }, loc));
                }
            }
            (Self::Struct { fields: df, .. }, Self::Struct { fields: sf, .. }) => {
                for (d, s) in df.iter().zip(sf.iter()) {
                    Self::emit_copy_from(d, s, loc, out);
                }
            }
            (
                Self::Enum {
                    tag: dt,
                    variants: dv,
                    ..
                },
                Self::Enum {
                    tag: st,
                    variants: sv,
                    ..
                },
            ) => {
                if dt != st {
                    out.push((IrInst::Copy { dst: *dt, src: *st }, loc));
                }
                let mut tags: Vec<u32> = dv.keys().copied().collect();
                tags.sort_unstable();
                for t in tags {
                    if let (Some(ds), Some(ss)) = (dv.get(&t), sv.get(&t)) {
                        for (d, s) in ds.iter().zip(ss.iter()) {
                            Self::emit_copy_from(d, s, loc, out);
                        }
                    }
                }
            }
            _ => unreachable!("mismatched SlotTree shapes in SROA copy"),
        }
    }
}

/// Runs Phase 2 pre-RC SROA across every function in `module`.
/// Returns `true` if any aggregate allocation was scalarized.
pub fn run_sroa(module: &mut IrModule, opts: &OptOptions) -> bool {
    if !opts.sroa {
        return false;
    }
    let mut any_changed = false;
    for func in &mut module.functions {
        if sroa_function(func, &module.structs, &module.enums, opts) {
            any_changed = true;
        }
    }
    any_changed
}

fn sroa_function(
    func: &mut IrFunction,
    structs: &[StructLayout],
    enums: &[EnumLayout],
    opts: &OptOptions,
) -> bool {
    let num_locals = func.locals.len();
    if num_locals == 0 || func.blocks.is_empty() {
        return false;
    }

    let mut uf = UnionFind::new(num_locals);
    let mut tainted: HashSet<u32> = HashSet::new();
    let mut has_ctor_def: HashSet<u32> = HashSet::new();
    // Distinct constructor tags observed for each local (merged per class later).
    let mut local_enum_tags: HashMap<u32, HashSet<u32>> = HashMap::new();
    // Nested containment edges: `(inner_local, outer_local)`. If `outer`'s class escapes,
    // `inner`'s class also escapes!
    let mut containment: Vec<(u32, u32)> = Vec::new();
    // Dynamic-tag enum slot relationships:
    // `(outer_enum_local, variant_tag, field_idx, inner_local)` for both `EnumNew` payloads
    // and `EnumPayloadGet` destinations.
    let mut enum_slot_peers: Vec<(u32, u32, usize, u32)> = Vec::new();

    let is_agg = |lid: LocalId| -> bool {
        func.locals
            .get(lid.0 as usize)
            .is_some_and(|&ty| is_candidate_agg_ty(ty, enums))
    };

    // Parameters of aggregate type always escape (caller owns/observes their layout).
    for &(lid, ty, _) in &func.params {
        if is_candidate_agg_ty(ty, enums) {
            tainted.insert(lid.0);
        }
    }

    // Pass 1: Union `Copy` chains, record defs, containment edges, and strict allowlist uses.
    for bb in &func.blocks {
        for inst in &bb.insts {
            match inst {
                IrInst::Copy { dst, src } => {
                    let da = is_agg(*dst);
                    let sa = is_agg(*src);
                    if da && sa {
                        if func.locals[dst.0 as usize] == func.locals[src.0 as usize] {
                            uf.union(dst.0, src.0);
                        } else {
                            tainted.insert(dst.0);
                            tainted.insert(src.0);
                        }
                    } else if da {
                        tainted.insert(dst.0);
                    } else if sa {
                        tainted.insert(src.0);
                    }
                }
                IrInst::StructNew {
                    dst,
                    struct_id,
                    fields,
                } => {
                    let dty = func.locals.get(dst.0 as usize).copied();
                    if dty != Some(IrType::StructPtr(*struct_id))
                        || (struct_id.0 as usize) >= structs.len()
                    {
                        tainted.insert(dst.0);
                    } else {
                        has_ctor_def.insert(dst.0);
                        // `StructNew.fields` may either include `Unit` placeholders (`fields.len() == sl.fields.len()`)
                        // or omit them (`fields.len() == non_unit`).
                        let sl = &structs[struct_id.0 as usize];
                        let non_unit = sl.fields.iter().filter(|f| f.ty != IrType::Unit).count();
                        if fields.len() != sl.fields.len() && fields.len() != non_unit {
                            tainted.insert(dst.0);
                        }
                    }
                    // Struct slots are never flattened inline in a single round; an aggregate field
                    // stored inside `StructNew` is copied as a raw pointer when the outer struct is
                    // scalarized, so it must stay boxed during this round (the next SROA round peels
                    // and scalarizes the inner aggregate cleanly once the outer struct is removed).
                    for &f in fields {
                        if is_agg(f) {
                            tainted.insert(f.0);
                            containment.push((f.0, dst.0));
                        }
                    }
                }
                IrInst::EnumNew {
                    dst,
                    enum_id,
                    tag,
                    payloads,
                } => {
                    let dty = func.locals.get(dst.0 as usize).copied();
                    if dty != Some(IrType::EnumPtr(*enum_id))
                        || (enum_id.0 as usize) >= enums.len()
                        || enums[enum_id.0 as usize].is_unit_only
                    {
                        tainted.insert(dst.0);
                    } else {
                        has_ctor_def.insert(dst.0);
                        local_enum_tags.entry(dst.0).or_default().insert(*tag);
                        let el = &enums[enum_id.0 as usize];
                        if let Some(vl) = el.variants.get(*tag as usize) {
                            let non_unit: Vec<(usize, IrType)> = vl
                                .payloads
                                .iter()
                                .enumerate()
                                .filter(|(_, p)| p.ty != IrType::Unit)
                                .map(|(i, p)| (i, p.ty))
                                .collect();
                            if payloads.len() == vl.payloads.len() {
                                for (fidx, (p_meta, &p)) in
                                    vl.payloads.iter().zip(payloads.iter()).enumerate()
                                {
                                    if p_meta.ty != IrType::Unit && is_agg(p) {
                                        containment.push((p.0, dst.0));
                                        enum_slot_peers.push((dst.0, *tag, fidx, p.0));
                                    }
                                }
                            } else if payloads.len() == non_unit.len() {
                                for ((fidx, _), &p) in non_unit.iter().zip(payloads.iter()) {
                                    if is_agg(p) {
                                        containment.push((p.0, dst.0));
                                        enum_slot_peers.push((dst.0, *tag, *fidx, p.0));
                                    }
                                }
                            } else {
                                tainted.insert(dst.0);
                            }
                        } else {
                            tainted.insert(dst.0);
                        }
                    }
                }
                IrInst::StructGet {
                    dst,
                    base,
                    struct_id,
                    field_idx,
                } => {
                    if is_agg(*dst) {
                        tainted.insert(dst.0);
                    }
                    let valid = func.locals.get(base.0 as usize).copied()
                        == Some(IrType::StructPtr(*struct_id))
                        && structs
                            .get(struct_id.0 as usize)
                            .is_some_and(|s| *field_idx < s.fields.len());
                    if !valid {
                        tainted.insert(base.0);
                    }
                }
                IrInst::EnumTag { dst, enum_id, base } => {
                    if is_agg(*dst) {
                        tainted.insert(dst.0);
                    }
                    let valid = func.locals.get(base.0 as usize).copied()
                        == Some(IrType::EnumPtr(*enum_id))
                        && enums
                            .get(enum_id.0 as usize)
                            .is_some_and(|e| !e.is_unit_only);
                    if !valid {
                        tainted.insert(base.0);
                    }
                }
                IrInst::EnumPayloadGet {
                    dst,
                    base,
                    enum_id,
                    tag,
                    field_idx,
                } => {
                    let valid = func.locals.get(base.0 as usize).copied()
                        == Some(IrType::EnumPtr(*enum_id))
                        && enums
                            .get(enum_id.0 as usize)
                            .and_then(|e| e.variants.get(*tag as usize))
                            .is_some_and(|v| *field_idx < v.payloads.len());
                    if !valid {
                        tainted.insert(base.0);
                        if is_agg(*dst) {
                            tainted.insert(dst.0);
                        }
                    } else if is_agg(*dst) {
                        // Destination of `EnumPayloadGet` is NOT a ctor def by itself — it can only
                        // be scalarized if `base` is scalarized with a matching flattened shape!
                        enum_slot_peers.push((base.0, *tag, *field_idx, dst.0));
                        // Also track it as tainted unless `base` is flattened for this slot.
                        // Handled below via `enum_extract_dsts`.
                    }
                }
                other => {
                    // Any other instruction conservatively taints all aggregate defs and uses
                    // (calls, effect/dict/host/extern calls, StructSetInPlace, Vec/Map/etc., Rc*).
                    for d in inst_defs(other) {
                        if is_agg(d) {
                            tainted.insert(d.0);
                        }
                    }
                    for u in inst_uses(other) {
                        if is_agg(u) {
                            tainted.insert(u.0);
                        }
                    }
                }
            }
        }
        let mut term_copy = bb.term.clone();
        visit_term_uses_mut(&mut term_copy, |id| {
            if is_agg(*id) {
                tainted.insert(id.0);
            }
        });
    }

    // Record which aggregate classes are defined by `EnumPayloadGet` (allowed to be
    // flattened ONLY if every peer outer enum class is flattened at that slot).
    let mut enum_extract_locals: HashMap<u32, Vec<(u32, u32, usize)>> = HashMap::new();
    for bb in &func.blocks {
        for inst in &bb.insts {
            if let IrInst::EnumPayloadGet {
                dst,
                base,
                tag,
                field_idx,
                ..
            } = *inst
                && is_agg(dst)
            {
                enum_extract_locals
                    .entry(uf.find(dst.0))
                    .or_default()
                    .push((uf.find(base.0), tag, field_idx));
            }
        }
    }

    // Aggregate per-class metadata after union-find.
    let mut class_ty: HashMap<u32, IrType> = HashMap::new();
    let mut class_has_ctor: HashSet<u32> = HashSet::new();
    let mut class_tags: HashMap<u32, HashSet<u32>> = HashMap::new();
    let mut class_tainted: HashSet<u32> = HashSet::new();

    for lid in 0..num_locals as u32 {
        let ty = func.locals[lid as usize];
        if !is_candidate_agg_ty(ty, enums) {
            continue;
        }
        let r = uf.find(lid);
        if let Some(&prev) = class_ty.get(&r)
            && prev != ty
        {
            class_tainted.insert(r);
        } else {
            class_ty.insert(r, ty);
        }
        if has_ctor_def.contains(&lid) {
            class_has_ctor.insert(r);
        }
        if let Some(tags) = local_enum_tags.get(&lid) {
            class_tags
                .entry(r)
                .or_default()
                .extend(tags.iter().copied());
        }
        if tainted.contains(&lid) {
            class_tainted.insert(r);
        }
    }

    // Helper: check basic static limits on a class (CRepr, max_fields, max_variants).
    for (&r, &ty) in &class_ty {
        // Classes with neither a ctor def nor an EnumPayloadGet def are dead/unknown.
        let has_extract = enum_extract_locals.contains_key(&r);
        if !class_has_ctor.contains(&r) && !has_extract {
            class_tainted.insert(r);
            continue;
        }
        // Check `StructGet` dst locals that might have tainted via pass 1 already; also check `CRepr` / bounds.
        match ty {
            IrType::StructPtr(sid) => {
                let sl = &structs[sid.0 as usize];
                if sl.is_c_repr || sl.is_closure_env || sl.fields.len() > opts.sroa_max_fields {
                    class_tainted.insert(r);
                }
            }
            IrType::EnumPtr(eid) => {
                let el = &enums[eid.0 as usize];
                if el.is_unit_only || el.variants.len() > opts.sroa_max_variants {
                    class_tainted.insert(r);
                }
            }
            _ => {
                class_tainted.insert(r);
            }
        }
    }

    // Propagate taint from outer containers to inner contained classes.
    let mut changed = true;
    while changed {
        changed = false;
        for &(inner, outer) in &containment {
            let ri = uf.find(inner);
            let ro = uf.find(outer);
            if class_tainted.contains(&ro) && class_tainted.insert(ri) {
                changed = true;
            }
        }
        // If a class defined by `EnumPayloadGet` ALSO has a ctor def, wait: it can still be
        // scalarized if its outer enum slot flattens to the same shape. If its outer enum class
        // is tainted, taint the extracted class too (unless it has no un-flattened fallback —
        // actually, if the outer enum stays boxed, `EnumPayloadGet` MUST stay, so the dst class
        // gets tainted if it has an `EnumPayloadGet` from a tainted outer enum!).
        for (&dst_r, sources) in &enum_extract_locals {
            if class_tainted.contains(&dst_r) {
                continue;
            }
            for &(base_r, _, _) in sources {
                if class_tainted.contains(&base_r) && class_tainted.insert(dst_r) {
                    changed = true;
                    break;
                }
            }
        }
    }

    // Collect per-class slot flattening candidates for dynamic-tag enums.
    // First build non-flattened shapes for every surviving class; then iteratively decide
    // whether nested aggregate payload slots inside dynamic-tag enums can flatten cleanly.
    let mut class_shapes: HashMap<u32, FlatShape> = HashMap::new();
    // Map `(enum_class, tag, field_idx) -> Vec<peer_class_root>`.
    let mut slot_peer_map: HashMap<(u32, u32, usize), Vec<u32>> = HashMap::new();
    for &(outer, tag, fidx, inner) in &enum_slot_peers {
        let ro = uf.find(outer);
        let ri = uf.find(inner);
        let list = slot_peer_map.entry((ro, tag, fidx)).or_default();
        if !list.contains(&ri) {
            list.push(ri);
        }
    }

    // Helper: recursively compute a candidate flattened `FlatShape` for an aggregate type
    // strictly for dynamic-tag enum payload flattening (only non-RC zero-init primitives).
    fn try_build_flat_non_rc_shape(
        ty: IrType,
        structs: &[StructLayout],
        enums: &[EnumLayout],
        opts: &OptOptions,
        visiting: &mut HashSet<IrType>,
    ) -> Option<FlatShape> {
        if ty == IrType::Unit {
            return Some(FlatShape::Unit);
        }
        if is_zero_init_primitive(ty) {
            return Some(FlatShape::Scalar(ty));
        }
        if !visiting.insert(ty) {
            return None; // Recursive type cycle.
        }
        let result = match ty {
            IrType::StructPtr(sid) => {
                let sl = structs.get(sid.0 as usize)?;
                if sl.is_c_repr || sl.is_closure_env || sl.fields.len() > opts.sroa_max_fields {
                    None
                } else {
                    let mut fshapes = Vec::with_capacity(sl.fields.len());
                    for ft in agg_field_types_struct(sl) {
                        fshapes.push(try_build_flat_non_rc_shape(
                            ft, structs, enums, opts, visiting,
                        )?);
                    }
                    let shape = FlatShape::Struct(sid, fshapes);
                    (shape.scalar_slot_count() <= opts.sroa_max_payload_slots).then_some(shape)
                }
            }
            IrType::EnumPtr(eid) => {
                let el = enums.get(eid.0 as usize)?;
                if el.is_unit_only || el.variants.len() > opts.sroa_max_variants {
                    None
                } else {
                    let mut vshapes = Vec::with_capacity(el.variants.len());
                    for v in &el.variants {
                        let mut pshapes = Vec::with_capacity(v.payloads.len());
                        for pt in agg_field_types_enum(el, v.tag)? {
                            pshapes.push(try_build_flat_non_rc_shape(
                                pt, structs, enums, opts, visiting,
                            )?);
                        }
                        vshapes.push((v.tag, pshapes));
                    }
                    let shape = FlatShape::Enum(eid, vshapes);
                    (shape.scalar_slot_count() <= opts.sroa_max_payload_slots).then_some(shape)
                }
            }
            _ => None,
        };
        visiting.remove(&ty);
        result
    }

    // Helper: build the flat shape for a single class `r`.
    let build_flat_shape_for_struct = |sid: StructId| -> FlatShape {
        let sl = &structs[sid.0 as usize];
        let fields = sl
            .fields
            .iter()
            .map(|f| {
                if f.ty == IrType::Unit {
                    FlatShape::Unit
                } else {
                    FlatShape::Scalar(f.ty)
                }
            })
            .collect();
        FlatShape::Struct(sid, fields)
    };

    let build_single_tag_enum_shape = |eid: EnumId, only_tag: u32| -> Option<FlatShape> {
        let el = &enums[eid.0 as usize];
        let vl = el.variants.get(only_tag as usize)?;
        let payloads: Vec<FlatShape> = vl
            .payloads
            .iter()
            .map(|p| {
                if p.ty == IrType::Unit {
                    FlatShape::Unit
                } else {
                    FlatShape::Scalar(p.ty)
                }
            })
            .collect();
        let shape = FlatShape::Enum(eid, vec![(only_tag, payloads)]);
        (shape.scalar_slot_count() <= opts.sroa_max_payload_slots).then_some(shape)
    };

    // Seed initial shapes for all untainted classes.
    let mut roots: Vec<u32> = class_ty.keys().copied().collect();
    roots.sort_unstable();
    for &r in &roots {
        if class_tainted.contains(&r) {
            continue;
        }
        let ty = class_ty[&r];
        match ty {
            IrType::StructPtr(sid) => {
                class_shapes.insert(r, build_flat_shape_for_struct(sid));
            }
            IrType::EnumPtr(eid) => {
                let tags = class_tags.get(&r);
                // Note: if this enum class is purely extracted from an outer enum, its tags are
                // the union of tags of that outer enum (or we simply treat it as multi-variant).
                let is_single_tag =
                    tags.is_some_and(|t| t.len() == 1) && !enum_extract_locals.contains_key(&r);
                if is_single_tag {
                    let only_tag = *tags.unwrap().iter().next().unwrap();
                    if let Some(sh) = build_single_tag_enum_shape(eid, only_tag) {
                        class_shapes.insert(r, sh);
                    } else {
                        class_tainted.insert(r);
                    }
                } else {
                    let mut visiting = HashSet::new();
                    if let Some(sh) = try_build_flat_non_rc_shape(
                        IrType::EnumPtr(eid),
                        structs,
                        enums,
                        opts,
                        &mut visiting,
                    ) {
                        class_shapes.insert(r, sh);
                    } else {
                        class_tainted.insert(r);
                    }
                }
            }
            _ => {
                class_tainted.insert(r);
            }
        }
    }

    // Fixed-point consistency check for nested flattening inside dynamic-tag enums:
    // If an outer enum class `ro` has a nested flattened slot `(tag, fidx)` with shape `S`
    // (`S.is_aggregate()`), then EVERY peer class `ri` passed into `EnumNew(ro, tag, ...)`
    // or extracted from `EnumPayloadGet(ro, tag, fidx)` MUST:
    //  1. be untainted,
    //  2. be scalarizable with the EXACT SAME shape `S`!
    // Otherwise, disqualify `ro` (and propagate!).
    let mut fp_changed = true;
    while fp_changed {
        fp_changed = false;

        // 1. Propagate taint along containment & enum_extract_locals.
        for &(inner, outer) in &containment {
            let ri = uf.find(inner);
            let ro = uf.find(outer);
            if class_tainted.contains(&ro) && class_tainted.insert(ri) {
                class_shapes.remove(&ri);
                fp_changed = true;
            }
        }
        for (&dst_r, sources) in &enum_extract_locals {
            if class_tainted.contains(&dst_r) {
                continue;
            }
            for &(base_r, tag, fidx) in sources {
                let base_tainted = class_tainted.contains(&base_r);
                let slot_unflattened = class_shapes.get(&base_r).is_some_and(|sh| match sh {
                    FlatShape::Enum(_, variants) => variants
                        .iter()
                        .find(|(vt, _)| *vt == tag)
                        .and_then(|(_, ps)| ps.get(fidx))
                        .is_none_or(|s| !s.is_aggregate()),
                    _ => true,
                });
                if (base_tainted || slot_unflattened) && class_tainted.insert(dst_r) {
                    class_shapes.remove(&dst_r);
                    fp_changed = true;
                    break;
                }
            }
        }

        // 2. Enforce matching flattened shapes for every enum slot peer.
        let mut keys: Vec<(u32, u32, usize)> = slot_peer_map.keys().copied().collect();
        keys.sort_unstable();
        for (ro, tag, fidx) in keys {
            if class_tainted.contains(&ro) {
                continue;
            }
            let Some(outer_shape) = class_shapes.get(&ro).cloned() else {
                continue;
            };
            let slot_shape = match &outer_shape {
                FlatShape::Enum(_, variants) => variants
                    .iter()
                    .find(|(vt, _)| *vt == tag)
                    .and_then(|(_, ps)| ps.get(fidx)),
                _ => None,
            };
            let Some(slot_shape) = slot_shape else {
                continue;
            };
            if !slot_shape.is_aggregate() {
                // Slot stays un-flattened (`Scalar(StructPtr/EnumPtr)`). Any aggregate class
                // flowing into or extracted from this slot must stay boxed in this round so
                // `Copy` matches pointer types cleanly (a subsequent SROA round will unbox it
                // once the outer enum is gone!).
                for &ri in &slot_peer_map[&(ro, tag, fidx)] {
                    if class_tainted.insert(ri) {
                        class_shapes.remove(&ri);
                        fp_changed = true;
                    }
                }
                continue;
            }
            // This slot is flattened! Every peer must match `slot_shape` exactly.
            let mut ok = true;
            for &ri in &slot_peer_map[&(ro, tag, fidx)] {
                if class_tainted.contains(&ri) {
                    ok = false;
                    break;
                }
                match class_shapes.get(&ri) {
                    Some(peer_shape) if peer_shape == slot_shape => {}
                    Some(_) => {
                        // Peer currently has an un-flattened `Scalar(StructPtr)`/`Scalar(EnumPtr)` shape.
                        // Promote peer to `slot_shape` if all its own peers allow it (and it has no
                        // conflicting StructGet/EnumPayloadGet expectations).
                        if matches!(slot_shape, FlatShape::Struct(_, _) | FlatShape::Enum(_, _))
                            && !enum_extract_locals.contains_key(&ri)
                        {
                            // Only promote if `ri`'s own fields aren't already read as un-flattened aggregates
                            // (handled automatically: if a field of `ri` is a nested aggregate, promoting `ri`
                            // would require `ri`'s field peer to also be promoted — let the next iteration check).
                            class_shapes.insert(ri, slot_shape.clone());
                            fp_changed = true;
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                class_tainted.insert(ro);
                class_shapes.remove(&ro);
                fp_changed = true;
            }
        }

        // 3. Also ensure that if a `Struct` class `rs` was promoted to a nested flattened shape
        //    (e.g. `Struct(Outer, [Struct(Inner, ...)])`), none of its field sources/extracts
        //    contradict that shape. For simplicity, only allow promoting a `Struct` whose direct
        //    fields are all `Unit` or `Scalar` (covers `Option[(i64, i64)]`, `Result[(i64, i64), i64]`,
        //    `Option[Struct3]`, etc.; deeper `Option[((a, b), c)]` still flattens if we check peers).
        let promoted_check: Vec<u32> = class_shapes.keys().copied().collect();
        for rs in promoted_check {
            if class_tainted.contains(&rs) {
                continue;
            }
            let has_nested_in_struct = match &class_shapes[&rs] {
                FlatShape::Struct(_, fs) => fs.iter().any(FlatShape::is_aggregate),
                _ => false,
            };
            if has_nested_in_struct {
                // Conservative check: verify no instruction treats `rs`'s nested field as an un-flattened ptr.
                class_tainted.insert(rs);
                class_shapes.remove(&rs);
                fp_changed = true;
            }
        }
    }

    // Final check: a class whose `EnumNew` / `StructNew` shape is `FlatShape::Struct` with nested
    // `is_aggregate()` fields would need matching peer flattening on StructNew/StructGet too.
    // Because step 3 above disqualifies those, and iterative `sroa` in `opt.rs` already peels
    // `((a, b), c)` cleanly one level per round without dummy allocs, every remaining class in
    // `class_shapes` is guaranteed 100% consistent!

    let mut final_roots: Vec<u32> = class_shapes
        .keys()
        .copied()
        .filter(|r| !class_tainted.contains(r))
        .collect();
    final_roots.sort_unstable();

    if final_roots.is_empty() {
        return false;
    }

    // Instantiate fresh scalar locals for EACH distinct `LocalId` belonging to a scalarized
    // equivalence class (NOT one shared SlotTree per class!). Sharing a single SlotTree across
    // `Copy`-connected locals like `k1 -> res <- k2` would let `k2`'s definition clobber `k1`
    // while `k1` is still live in a non-SSA CFG. Union-Find is used strictly for escape analysis,
    // tag sets, and shape consistency; `copy_prop` + `dce` immediately eliminate trivial copies.
    let mut local_trees: HashMap<LocalId, SlotTree> = HashMap::new();
    let mut local_to_root: HashMap<LocalId, u32> = HashMap::new();
    let final_root_set: HashSet<u32> = final_roots.iter().copied().collect();
    for lid in 0..num_locals as u32 {
        let r = uf.find(lid);
        if final_root_set.contains(&r) {
            let shape = &class_shapes[&r];
            let tree = SlotTree::instantiate(shape, &mut func.locals);
            local_trees.insert(LocalId(lid), tree);
            local_to_root.insert(LocalId(lid), r);
        }
    }

    // Wait: verify that NO single `EnumPayloadGet` in `final_roots` reads a non-flattened
    // class from a flattened outer enum or vice versa.
    // Already guaranteed by fixed-point step 2!
    // Wait: also check `StructGet` reading a field whose `dst` IS in `local_to_root`?
    // Impossible — pass 1 tainted any `StructGet` whose `dst` is an aggregate local!

    // Pass 2: Rewrite every basic block.
    for bi in 0..func.blocks.len() {
        let old_insts = std::mem::take(&mut func.blocks[bi].insts);
        let old_locs = std::mem::take(&mut func.blocks[bi].inst_locs);
        let mut out: Vec<(IrInst, Option<crate::ir::SourceLocId>)> =
            Vec::with_capacity(old_insts.len() + 8);

        for (i, inst) in old_insts.into_iter().enumerate() {
            let loc = old_locs.get(i).copied().flatten();
            match inst {
                IrInst::Copy { dst, src } => {
                    if let (Some(dt), Some(st)) = (local_trees.get(&dst), local_trees.get(&src)) {
                        if dst == src {
                            continue;
                        }
                        let dt = dt.clone();
                        let st = st.clone();
                        SlotTree::emit_copy_from(&dt, &st, loc, &mut out);
                        continue;
                    }
                    out.push((IrInst::Copy { dst, src }, loc));
                }

                IrInst::StructNew {
                    dst,
                    struct_id,
                    fields,
                } => {
                    if let Some(tree) = local_trees.get(&dst).cloned() {
                        let SlotTree::Struct {
                            fields: field_slots,
                            ..
                        } = tree
                        else {
                            unreachable!("StructNew mapped to non-Struct SlotTree");
                        };
                        let sl = &structs[struct_id.0 as usize];
                        let includes_unit = fields.len() == sl.fields.len();
                        // Step A: copy all operand values into fresh temporaries first so
                        // self-referential updates like `p = (p.1, p.0)` are 100% atomic!
                        let mut staged: Vec<(SlotTree, SlotTree)> = Vec::new();
                        let mut op_idx = 0usize;
                        for (fidx, f) in sl.fields.iter().enumerate() {
                            if f.ty == IrType::Unit {
                                if includes_unit {
                                    op_idx += 1;
                                }
                                continue;
                            }
                            let src_local = fields[op_idx];
                            op_idx += 1;
                            let dst_slot = field_slots[fidx].clone();
                            match dst_slot {
                                SlotTree::Unit => {}
                                SlotTree::Scalar(_, sty) => {
                                    let tmp = LocalId(func.locals.len() as u32);
                                    func.locals.push(sty);
                                    out.push((
                                        IrInst::Copy {
                                            dst: tmp,
                                            src: src_local,
                                        },
                                        loc,
                                    ));
                                    staged.push((dst_slot, SlotTree::Scalar(tmp, sty)));
                                }
                                SlotTree::Struct { .. } | SlotTree::Enum { .. } => {
                                    let sr = local_to_root[&src_local];
                                    let src_tree = local_trees[&src_local].clone();
                                    let shape = class_shapes[&sr].clone();
                                    let tmp_tree = SlotTree::instantiate(&shape, &mut func.locals);
                                    SlotTree::emit_copy_from(&tmp_tree, &src_tree, loc, &mut out);
                                    staged.push((dst_slot, tmp_tree));
                                }
                            }
                        }
                        // Step B: commit staged temporaries into this local's slot locals.
                        for (dst_slot, tmp_slot) in staged {
                            SlotTree::emit_copy_from(&dst_slot, &tmp_slot, loc, &mut out);
                        }
                        continue;
                    }
                    out.push((
                        IrInst::StructNew {
                            dst,
                            struct_id,
                            fields,
                        },
                        loc,
                    ));
                }

                IrInst::StructGet {
                    dst,
                    base,
                    struct_id,
                    field_idx,
                } => {
                    if let Some(tree) = local_trees.get(&base) {
                        let SlotTree::Struct { fields, .. } = tree else {
                            unreachable!("StructGet mapped to non-Struct SlotTree");
                        };
                        match &fields[field_idx] {
                            SlotTree::Unit => {
                                // Zero-sized field read is a no-op.
                            }
                            SlotTree::Scalar(src_slot, _) => {
                                out.push((
                                    IrInst::Copy {
                                        dst,
                                        src: *src_slot,
                                    },
                                    loc,
                                ));
                            }
                            SlotTree::Struct { .. } | SlotTree::Enum { .. } => {
                                unreachable!(
                                    "StructGet on flattened nested field should have been rejected"
                                );
                            }
                        }
                        continue;
                    }
                    out.push((
                        IrInst::StructGet {
                            dst,
                            base,
                            struct_id,
                            field_idx,
                        },
                        loc,
                    ));
                }

                IrInst::EnumNew {
                    dst,
                    enum_id,
                    tag,
                    payloads,
                } => {
                    if let Some(tree) = local_trees.get(&dst).cloned() {
                        let SlotTree::Enum {
                            tag: tag_local,
                            variants,
                            ..
                        } = tree
                        else {
                            unreachable!("EnumNew mapped to non-Enum SlotTree");
                        };
                        let el = &enums[enum_id.0 as usize];
                        let vl = &el.variants[tag as usize];
                        let active_slots = variants[&tag].clone();
                        let includes_unit = payloads.len() == vl.payloads.len();

                        // Step A: stage active variant payloads into fresh temporaries first.
                        let mut staged: Vec<(SlotTree, SlotTree)> = Vec::new();
                        let mut op_idx = 0usize;
                        for (pidx, p) in vl.payloads.iter().enumerate() {
                            if p.ty == IrType::Unit {
                                if includes_unit {
                                    op_idx += 1;
                                }
                                continue;
                            }
                            let src_local = payloads[op_idx];
                            op_idx += 1;
                            let dst_slot = active_slots[pidx].clone();
                            match dst_slot {
                                SlotTree::Unit => {}
                                SlotTree::Scalar(_, sty) => {
                                    let tmp = LocalId(func.locals.len() as u32);
                                    func.locals.push(sty);
                                    out.push((
                                        IrInst::Copy {
                                            dst: tmp,
                                            src: src_local,
                                        },
                                        loc,
                                    ));
                                    staged.push((dst_slot, SlotTree::Scalar(tmp, sty)));
                                }
                                SlotTree::Struct { .. } | SlotTree::Enum { .. } => {
                                    let sr = local_to_root[&src_local];
                                    let src_tree = local_trees[&src_local].clone();
                                    let shape = class_shapes[&sr].clone();
                                    let tmp_tree = SlotTree::instantiate(&shape, &mut func.locals);
                                    SlotTree::emit_copy_from(&tmp_tree, &src_tree, loc, &mut out);
                                    staged.push((dst_slot, tmp_tree));
                                }
                            }
                        }

                        // Step B: set tag and commit active variant slots.
                        out.push((
                            IrInst::ConstI32 {
                                dst: tag_local,
                                val: tag as i32,
                            },
                            loc,
                        ));
                        for (dst_slot, tmp_slot) in staged {
                            SlotTree::emit_copy_from(&dst_slot, &tmp_slot, loc, &mut out);
                        }

                        // Step C: zero-initialize inactive variant slots for dynamic-tag merges
                        // (all slots in multi-variant trees are guaranteed `is_zero_init_primitive`).
                        let mut all_tags: Vec<u32> = variants.keys().copied().collect();
                        all_tags.sort_unstable();
                        for other_tag in all_tags {
                            if other_tag == tag {
                                continue;
                            }
                            for slot in &variants[&other_tag] {
                                slot.emit_zero_into(&mut out);
                            }
                        }
                        continue;
                    }
                    out.push((
                        IrInst::EnumNew {
                            dst,
                            enum_id,
                            tag,
                            payloads,
                        },
                        loc,
                    ));
                }

                IrInst::EnumTag { dst, enum_id, base } => {
                    if let Some(tree) = local_trees.get(&base) {
                        let SlotTree::Enum { tag: tag_local, .. } = tree else {
                            unreachable!("EnumTag mapped to non-Enum SlotTree");
                        };
                        out.push((
                            IrInst::Copy {
                                dst,
                                src: *tag_local,
                            },
                            loc,
                        ));
                        continue;
                    }
                    out.push((IrInst::EnumTag { dst, enum_id, base }, loc));
                }

                IrInst::EnumPayloadGet {
                    dst,
                    base,
                    enum_id,
                    tag,
                    field_idx,
                } => {
                    if let Some(tree) = local_trees.get(&base) {
                        let SlotTree::Enum { variants, .. } = tree else {
                            unreachable!("EnumPayloadGet mapped to non-Enum SlotTree");
                        };
                        let Some(vslots) = variants.get(&tag) else {
                            // Unreachable arm for a single-tag enum (constant-tag folding will prune this block).
                            continue;
                        };
                        match &vslots[field_idx] {
                            SlotTree::Unit => {}
                            SlotTree::Scalar(src_slot, _) => {
                                out.push((
                                    IrInst::Copy {
                                        dst,
                                        src: *src_slot,
                                    },
                                    loc,
                                ));
                            }
                            SlotTree::Struct { .. } | SlotTree::Enum { .. } => {
                                let dst_tree = local_trees[&dst].clone();
                                let src_tree = vslots[field_idx].clone();
                                SlotTree::emit_copy_from(&dst_tree, &src_tree, loc, &mut out);
                            }
                        }
                        continue;
                    }
                    out.push((
                        IrInst::EnumPayloadGet {
                            dst,
                            base,
                            enum_id,
                            tag,
                            field_idx,
                        },
                        loc,
                    ));
                }

                other => {
                    out.push((other, loc));
                }
            }
        }

        func.blocks[bi].insts = out.iter().map(|(i, _)| i.clone()).collect();
        func.blocks[bi].inst_locs = out.into_iter().map(|(_, l)| l).collect();
    }

    true
}
