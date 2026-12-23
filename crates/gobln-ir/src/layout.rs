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
    layouts.push(FieldLayout { name, ty, offset, size });
    offset += size;
  }
  let total_size = align_up(offset, 8);
  (layouts, total_size)
}

pub fn build_struct_layout(id: StructId, name: String, fields: Vec<(String, IrType)>) -> StructLayout {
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

pub fn build_enum_layout(id: EnumId, name: String, variants: Vec<(u32, String, Vec<IrType>)>) -> EnumLayout {
  let is_unit_only = variants.iter().all(|(_, _, payload_tys)| payload_tys.iter().all(|&t| t == IrType::Unit));
  let variants = variants
    .into_iter()
    .map(|(tag, vname, payload_tys)| {
      let numbered_fields = payload_tys.into_iter().enumerate().map(|(i, ty)| (format!("_{i}"), ty)).collect();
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
