use crate::ir::{EnumId, EnumLayout, FieldLayout, IrType, StructId, StructLayout, VariantLayout};

/// Common 8-byte heap object header `[rc: i32, meta_or_tag: i32]` for GC-free precise RC.
pub const HEAP_HEADER_SIZE: u32 = 8;

pub fn align_up(value: u32, align: u32) -> u32 {
    if align <= 1 {
        return value;
    }
    (value + align - 1) & !(align - 1)
}

pub fn compute_fields_layout(fields: Vec<(String, IrType)>) -> (Vec<FieldLayout>, u32) {
    let mut offset = HEAP_HEADER_SIZE;
    let mut layouts = Vec::with_capacity(fields.len());
    for (name, ty) in fields {
        let size = ty.storage_size();
        let align = ty.storage_align();
        offset = align_up(offset, align);
        layouts.push(FieldLayout {
            name,
            ty,
            offset,
            size,
        });
        offset += size;
    }
    let total_size = align_up(offset, 8);
    (layouts, total_size)
}

pub fn build_struct_layout(
    id: StructId,
    name: String,
    fields: Vec<(String, IrType)>,
) -> StructLayout {
    let (fields, total_size) = compute_fields_layout(fields);
    StructLayout {
        id,
        name,
        is_c_repr: false,
        is_closure_env: false,
        total_size,
        fields,
    }
}

/// Target pointer/width profile for unboxed inline POD `Vec[T]` element layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PodTarget {
    /// Core Wasm (`wasm32`): `Usize` is 4 bytes / 4-byte aligned; 64-bit scalars remain 8-byte aligned.
    Wasm32,
    /// Native 64-bit LLVM (`x86_64` / `aarch64`): `Usize` is 8 bytes / 8-byte aligned.
    Native64,
}

/// Conservative upper bound on inline POD struct stride inside `Vec[T]`.
pub const MAX_INLINE_POD_BYTES: usize = 128;

/// Conservative upper bound on inline POD struct field count inside `Vec[T]`.
pub const MAX_INLINE_POD_FIELDS: usize = 16;

/// Unboxed inline element layout for a pure-scalar POD struct stored contiguously inside `Vec[T]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodVecLayout {
    pub stride: usize,
    pub align: usize,
    pub size: usize,
    pub field_offsets: Vec<usize>,
}

/// Returns `(size, align)` using C-style natural alignment matching `NativeStructLayout`'s
/// `c_field_offsets` / `c_total_size` rules (with target-aware `Usize`).
fn pod_scalar_size_align(ty: IrType, target: PodTarget) -> Option<(usize, usize)> {
    match ty {
        IrType::U8 => Some((1, 1)),
        IrType::U16 => Some((2, 2)),
        IrType::I32 | IrType::U32 | IrType::F32 | IrType::Bool | IrType::EnumScalar(_) => {
            Some((4, 4))
        }
        IrType::I64 | IrType::U64 | IrType::F64 => Some((8, 8)),
        IrType::Usize => match target {
            PodTarget::Wasm32 => Some((4, 4)),
            PodTarget::Native64 => Some((8, 8)),
        },
        // Excluded: Unit, RC/heap types, nested StructPtr/EnumPtr, InlineArray, FnPtr, raw/opaque pointers.
        IrType::Unit
        | IrType::StringPtr
        | IrType::StructPtr(_)
        | IrType::EnumPtr(_)
        | IrType::InlineArray(_)
        | IrType::VecPtr
        | IrType::SlicePtr
        | IrType::DequePtr
        | IrType::MapPtr
        | IrType::SortedMapPtr
        | IrType::HeapPtr
        | IrType::GridPtr
        | IrType::SoaVecPtr
        | IrType::SoaColPtr
        | IrType::BitSetPtr
        | IrType::DictPtr
        | IrType::EffectDictPtr
        | IrType::RawPtr
        | IrType::OutBufPtr
        | IrType::ManagedPtr
        | IrType::BigIntPtr
        | IrType::RegexPtr
        | IrType::SqlitePtr
        | IrType::PgPtr
        | IrType::HobPtr
        | IrType::FnPtr => None,
    }
}

/// Returns `Some(sid)` when `ty` is a non-empty, non-closure-env, non-`CRepr`, flat pure-scalar
/// POD struct eligible for unboxed inline storage inside `Vec[T]` (within size/field caps).
pub fn is_inline_pod_struct(structs: &[StructLayout], ty: IrType) -> Option<StructId> {
    let IrType::StructPtr(sid) = ty else {
        return None;
    };
    let sl = structs.get(sid.0 as usize)?;
    if sl.is_closure_env
        || sl.is_c_repr
        || sl.fields.is_empty()
        || sl.fields.len() > MAX_INLINE_POD_FIELDS
    {
        return None;
    }
    if sl
        .fields
        .iter()
        .any(|f| pod_scalar_size_align(f.ty, PodTarget::Native64).is_none())
    {
        return None;
    }
    // Require the worst-case (Native64) stride to fit within the cap.
    let layout = pod_vec_elem_layout(structs, sid, PodTarget::Native64)?;
    if layout.size == 0 || layout.stride > MAX_INLINE_POD_BYTES {
        return None;
    }
    Some(sid)
}

/// Computes the unboxed C-style element layout for `sid` inside `Vec[T]` on `target`.
/// Returns `None` if `sid` is ineligible or exceeds `MAX_INLINE_POD_BYTES` / `u16::MAX`.
/// Note: `stride` is floored at 4 bytes (`.max(4)`) to match `gob_vec_new`'s minimum element size.
pub fn pod_vec_elem_layout(
    structs: &[StructLayout],
    sid: StructId,
    target: PodTarget,
) -> Option<PodVecLayout> {
    let sl = structs.get(sid.0 as usize)?;
    if sl.is_closure_env
        || sl.is_c_repr
        || sl.fields.is_empty()
        || sl.fields.len() > MAX_INLINE_POD_FIELDS
    {
        return None;
    }
    let mut off = 0usize;
    let mut max_align = 1usize;
    let mut field_offsets = Vec::with_capacity(sl.fields.len());
    for f in &sl.fields {
        let (sz, align) = pod_scalar_size_align(f.ty, target)?;
        max_align = max_align.max(align);
        off = align_up(off as u32, align as u32) as usize;
        field_offsets.push(off);
        off += sz;
    }
    if off == 0 {
        return None;
    }
    let size = align_up(off as u32, max_align as u32) as usize;
    let stride = align_up(size.max(4) as u32, max_align as u32) as usize;
    if stride > MAX_INLINE_POD_BYTES || stride > u16::MAX as usize {
        return None;
    }
    Some(PodVecLayout {
        stride,
        align: max_align,
        size,
        field_offsets,
    })
}

pub fn build_enum_layout(
    id: EnumId,
    name: String,
    variants: Vec<(u32, String, Vec<IrType>)>,
) -> EnumLayout {
    let is_unit_only = variants
        .iter()
        .all(|(_, _, payload_tys)| payload_tys.iter().all(|&t| t == IrType::Unit));
    let variants = variants
        .into_iter()
        .map(|(tag, vname, payload_tys)| {
            let numbered_fields = payload_tys
                .into_iter()
                .enumerate()
                .map(|(i, ty)| (format!("_{i}"), ty))
                .collect();
            let (payloads, total_size) = compute_fields_layout(numbered_fields);
            VariantLayout {
                tag,
                name: vname,
                total_size: if is_unit_only { 0 } else { total_size },
                payloads,
            }
        })
        .collect();
    EnumLayout {
        id,
        name,
        is_unit_only,
        variants,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_struct(id: u32, fields: Vec<(&str, IrType)>) -> StructLayout {
        build_struct_layout(
            StructId(id),
            format!("S{id}"),
            fields
                .into_iter()
                .map(|(n, t)| (n.to_string(), t))
                .collect(),
        )
    }

    #[test]
    fn pod_body_layout_matches_both_targets() {
        let body = mk_struct(
            0,
            vec![
                ("x", IrType::F64),
                ("y", IrType::F64),
                ("z", IrType::F64),
                ("vx", IrType::F64),
                ("vy", IrType::F64),
                ("vz", IrType::F64),
                ("mass", IrType::F64),
            ],
        );
        let structs = [body];
        assert_eq!(
            is_inline_pod_struct(&structs, IrType::StructPtr(StructId(0))),
            Some(StructId(0))
        );
        for target in [PodTarget::Wasm32, PodTarget::Native64] {
            let l = pod_vec_elem_layout(&structs, StructId(0), target).expect("Body is POD");
            assert_eq!(l.size, 56);
            assert_eq!(l.stride, 56);
            assert_eq!(l.align, 8);
            assert_eq!(l.field_offsets, vec![0, 8, 16, 24, 32, 40, 48]);
        }
    }

    #[test]
    fn pod_usize_differs_between_wasm32_and_native64() {
        let s = mk_struct(0, vec![("tag", IrType::U8), ("n", IrType::Usize)]);
        let structs = [s];
        let w = pod_vec_elem_layout(&structs, StructId(0), PodTarget::Wasm32).expect("Wasm32 POD");
        assert_eq!(w.field_offsets, vec![0, 4]);
        assert_eq!(w.align, 4);
        assert_eq!(w.size, 8);
        assert_eq!(w.stride, 8);

        let n =
            pod_vec_elem_layout(&structs, StructId(0), PodTarget::Native64).expect("Native64 POD");
        assert_eq!(n.field_offsets, vec![0, 8]);
        assert_eq!(n.align, 8);
        assert_eq!(n.size, 16);
        assert_eq!(n.stride, 16);
    }

    #[test]
    fn pod_mixed_alignment_and_small_struct_floor() {
        let mixed = mk_struct(
            0,
            vec![("a", IrType::U8), ("b", IrType::I64), ("c", IrType::I32)],
        );
        let tiny = mk_struct(1, vec![("flag", IrType::Bool)]);
        let byte_only = mk_struct(2, vec![("b", IrType::U8)]);
        let structs = [mixed, tiny, byte_only];

        let ml =
            pod_vec_elem_layout(&structs, StructId(0), PodTarget::Native64).expect("mixed POD");
        assert_eq!(ml.field_offsets, vec![0, 8, 16]);
        assert_eq!(ml.align, 8);
        assert_eq!(ml.size, 24);
        assert_eq!(ml.stride, 24);

        let tl = pod_vec_elem_layout(&structs, StructId(1), PodTarget::Native64).expect("bool POD");
        assert_eq!(tl.field_offsets, vec![0]);
        assert_eq!(tl.size, 4);
        assert_eq!(tl.stride, 4);

        let bl = pod_vec_elem_layout(&structs, StructId(2), PodTarget::Native64).expect("u8 POD");
        assert_eq!(bl.field_offsets, vec![0]);
        assert_eq!(bl.size, 1);
        assert_eq!(bl.align, 1);
        assert_eq!(
            bl.stride, 4,
            "stride floors at 4B to match gob_vec_new minimum"
        );
    }

    #[test]
    fn pod_exclusions_reject_invalid_structs() {
        let empty = mk_struct(0, vec![]);
        let mut env = mk_struct(1, vec![("x", IrType::I64)]);
        env.is_closure_env = true;
        let mut crepr = mk_struct(2, vec![("x", IrType::I64)]);
        crepr.is_c_repr = true;
        let too_many_fields = mk_struct(3, (0..17).map(|_| ("f", IrType::I32)).collect());
        let too_big = mk_struct(
            4,
            (0..17).map(|_| ("f", IrType::F64)).collect(), // 136B > 128B (and 17 fields)
        );
        let big_16 = mk_struct(
            5,
            (0..16).map(|_| ("f", IrType::F64)).collect(), // exactly 128B, 16 fields -> ALLOWED
        );
        let with_str = mk_struct(6, vec![("s", IrType::StringPtr)]);
        let with_vec = mk_struct(7, vec![("v", IrType::VecPtr)]);
        let with_nested = mk_struct(8, vec![("p", IrType::StructPtr(StructId(5)))]);
        let with_enum_ptr = mk_struct(9, vec![("e", IrType::EnumPtr(EnumId(0)))]);
        let with_fn = mk_struct(10, vec![("f", IrType::FnPtr)]);
        let with_map = mk_struct(11, vec![("m", IrType::MapPtr)]);
        let with_smap = mk_struct(12, vec![("m", IrType::SortedMapPtr)]);
        let with_deque = mk_struct(13, vec![("d", IrType::DequePtr)]);
        let with_bigint = mk_struct(14, vec![("b", IrType::BigIntPtr)]);
        let with_arr = mk_struct(
            15,
            vec![("a", IrType::InlineArray(crate::ir::ArrayLayoutId(0)))],
        );
        let with_unit = mk_struct(16, vec![("u", IrType::Unit)]);
        let with_dict = mk_struct(17, vec![("d", IrType::EffectDictPtr)]);
        let structs = vec![
            empty,
            env,
            crepr,
            too_many_fields,
            too_big,
            big_16,
            with_str,
            with_vec,
            with_nested,
            with_enum_ptr,
            with_fn,
            with_map,
            with_smap,
            with_deque,
            with_bigint,
            with_arr,
            with_unit,
            with_dict,
        ];

        assert_eq!(is_inline_pod_struct(&structs, IrType::I64), None);
        for sid in [0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17] {
            assert_eq!(
                is_inline_pod_struct(&structs, IrType::StructPtr(StructId(sid))),
                None,
                "struct {sid} must be excluded"
            );
        }
        assert_eq!(
            is_inline_pod_struct(&structs, IrType::StructPtr(StructId(5))),
            Some(StructId(5))
        );
        assert_eq!(
            pod_vec_elem_layout(&structs, StructId(5), PodTarget::Native64)
                .unwrap()
                .stride,
            128
        );
    }
}
