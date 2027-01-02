use gobln_ir::{EnumLayout, IrModule, IrType, StructLayout};

/// 16-byte 64-bit native heap header: `[rc: i64 (+0), meta_or_tag: i64 (+8)]`.
pub const NATIVE_HDR_SIZE: u64 = 16;

pub fn align_up(val: u64, align: u64) -> u64 {
    if align <= 1 {
        return val;
    }
    (val + align - 1) & !(align - 1)
}

pub fn native_size(ty: IrType) -> u64 {
    match ty {
        IrType::Unit => 0,
        IrType::U8 => 1,
        IrType::U16 => 2,
        IrType::I32 | IrType::U32 | IrType::F32 | IrType::Bool | IrType::EnumScalar(_) => 4,
        IrType::I64
        | IrType::U64
        | IrType::Usize
        | IrType::F64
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
        | IrType::HobPtr => 8,
        IrType::FnPtr => 16,
    }
}

pub fn native_align(ty: IrType) -> u64 {
    match ty {
        IrType::Unit | IrType::U8 => 1,
        IrType::U16 => 2,
        IrType::I32 | IrType::U32 | IrType::F32 | IrType::Bool | IrType::EnumScalar(_) => 4,
        _ => 8,
    }
}

pub fn llvm_ty(ty: IrType) -> &'static str {
    match ty {
        IrType::Unit => "void",
        IrType::U8 => "i8",
        IrType::U16 => "i16",
        IrType::I32 | IrType::U32 | IrType::EnumScalar(_) => "i32",
        IrType::Bool => "i1",
        IrType::I64 | IrType::U64 | IrType::Usize => "i64",
        IrType::F32 => "float",
        IrType::F64 => "double",
        IrType::StringPtr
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
        | IrType::HobPtr => "ptr",
        IrType::FnPtr => "{ ptr, ptr }",
    }
}

/// LLVM storage type in memory slots (booleans are stored as 4-byte `i32` for uniform ABI).
pub fn llvm_mem_ty(ty: IrType) -> &'static str {
    match ty {
        IrType::Bool => "i32",
        other => llvm_ty(other),
    }
}

pub fn is_ptr_ty(ty: IrType) -> bool {
    llvm_ty(ty) == "ptr"
}

#[derive(Debug, Clone)]
pub struct NativeStructLayout {
    pub is_c_repr: bool,
    pub is_closure_env: bool,
    pub has_rc_fields: bool,
    pub total_size: u64,
    pub field_offsets: Vec<u64>,
    /// C ABI struct layout (no 16B RC header) for `derive(CRepr)` structs.
    pub c_total_size: u64,
    pub c_align: u64,
    pub c_field_offsets: Vec<u64>,
}

#[derive(Debug, Clone)]
pub struct NativeVariantLayout {
    pub total_size: u64,
    pub payload_offsets: Vec<u64>,
}

#[derive(Debug, Clone)]
pub struct NativeEnumLayout {
    pub is_unit_only: bool,
    pub max_size: u64,
    pub variants: Vec<NativeVariantLayout>,
}

pub struct NativeLayouts {
    pub structs: Vec<NativeStructLayout>,
    pub enums: Vec<NativeEnumLayout>,
}

impl NativeLayouts {
    pub fn compute(ir: &IrModule) -> Self {
        let structs = ir.structs.iter().map(compute_struct).collect();
        let enums = ir.enums.iter().map(compute_enum).collect();
        Self { structs, enums }
    }
}

fn compute_struct(s: &StructLayout) -> NativeStructLayout {
    let mut off = NATIVE_HDR_SIZE;
    let mut field_offsets = Vec::with_capacity(s.fields.len());
    for f in &s.fields {
        let a = native_align(f.ty);
        let sz = native_size(f.ty);
        off = align_up(off, a);
        field_offsets.push(off);
        off += sz;
    }
    let total_size = align_up(off.max(NATIVE_HDR_SIZE), 16);

    // Pure C ABI layout (no RC header)
    let mut c_off = 0u64;
    let mut c_align = 1u64;
    let mut c_field_offsets = Vec::with_capacity(s.fields.len());
    for f in &s.fields {
        let a = native_align(f.ty);
        let sz = native_size(f.ty);
        c_align = c_align.max(a);
        c_off = align_up(c_off, a);
        c_field_offsets.push(c_off);
        c_off += sz;
    }
    let c_total_size = align_up(c_off.max(1), c_align);

    let has_rc_fields = s
        .fields
        .iter()
        .any(|f| f.ty.is_heap_rc() || matches!(f.ty, IrType::InlineArray(_)));

    NativeStructLayout {
        is_c_repr: s.is_c_repr,
        is_closure_env: s.is_closure_env,
        has_rc_fields,
        total_size,
        field_offsets,
        c_total_size,
        c_align,
        c_field_offsets,
    }
}

fn compute_enum(e: &EnumLayout) -> NativeEnumLayout {
    let mut max_size = NATIVE_HDR_SIZE;
    let mut variants = Vec::with_capacity(e.variants.len());
    for v in &e.variants {
        let mut off = NATIVE_HDR_SIZE;
        let mut payload_offsets = Vec::with_capacity(v.payloads.len());
        for p in &v.payloads {
            let a = native_align(p.ty);
            let sz = native_size(p.ty);
            off = align_up(off, a);
            payload_offsets.push(off);
            off += sz;
        }
        let total_size = if e.is_unit_only {
            0
        } else {
            align_up(off.max(NATIVE_HDR_SIZE), 16)
        };
        max_size = max_size.max(total_size);
        variants.push(NativeVariantLayout {
            total_size,
            payload_offsets,
        });
    }
    NativeEnumLayout {
        is_unit_only: e.is_unit_only,
        max_size,
        variants,
    }
}

#[cfg(test)]
mod tests {
    use gobln_ir::layout::build_struct_layout;
    use gobln_ir::{EnumId, PodTarget, StructId, pod_vec_elem_layout};

    use super::*;

    #[test]
    fn pod_vec_layout_matches_native_c_layout_and_boxed_payload_offsets() {
        let structs = vec![
            build_struct_layout(
                StructId(0),
                "Body".to_string(),
                vec![
                    ("x".to_string(), IrType::F64),
                    ("y".to_string(), IrType::F64),
                    ("z".to_string(), IrType::F64),
                    ("vx".to_string(), IrType::F64),
                    ("vy".to_string(), IrType::F64),
                    ("vz".to_string(), IrType::F64),
                    ("mass".to_string(), IrType::F64),
                ],
            ),
            build_struct_layout(
                StructId(1),
                "Mixed".to_string(),
                vec![
                    ("a".to_string(), IrType::U8),
                    ("b".to_string(), IrType::I64),
                    ("c".to_string(), IrType::I32),
                    ("d".to_string(), IrType::Bool),
                    ("e".to_string(), IrType::EnumScalar(EnumId(0))),
                ],
            ),
            build_struct_layout(
                StructId(2),
                "WithUsize".to_string(),
                vec![
                    ("h".to_string(), IrType::U16),
                    ("n".to_string(), IrType::Usize),
                ],
            ),
        ];

        for sl in &structs {
            let native = compute_struct(sl);
            let pod = pod_vec_elem_layout(&structs, sl.id, PodTarget::Native64).expect("valid POD");
            assert_eq!(pod.size as u64, native.c_total_size, "{}", sl.name);
            assert_eq!(pod.align as u64, native.c_align, "{}", sl.name);
            let c_offsets: Vec<usize> =
                native.c_field_offsets.iter().map(|&o| o as usize).collect();
            assert_eq!(pod.field_offsets, c_offsets, "{}", sl.name);
            let boxed_shifted: Vec<usize> = native
                .field_offsets
                .iter()
                .map(|&o| (o - NATIVE_HDR_SIZE) as usize)
                .collect();
            assert_eq!(
                pod.field_offsets, boxed_shifted,
                "{} boxed payload",
                sl.name
            );
        }
    }
}
