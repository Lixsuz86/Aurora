//! Type layout queries for the x86-64 backend.
//!
//! The rules mirror the LLVM backend's `mir_type_size` / `mir_type_align`
//! helpers and LLVM's default struct layout so both native paths agree on
//! `sizeof`, `alignof`, field offsets and enum payload storage.

use aurora_mir::{EnumDef, MirType, Module, VariantKind};

/// Size and alignment of a type in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub size: u64,
    pub align: u64,
}

/// Returns true when `ty` is a floating-point scalar.
pub const fn is_float(ty: &MirType) -> bool {
    matches!(ty, MirType::Float { .. })
}

/// Computes the layout of `ty` in `module`, if it has a finite native layout.
///
/// Structs and enums require their module definitions; recursive structs have
/// no finite layout and return `None`.
pub fn layout_of(module: &Module, ty: &MirType) -> Option<Layout> {
    layout_inner(module, ty, &mut Vec::new())
}

/// Returns the size of `ty` in bytes.
pub fn size_of(module: &Module, ty: &MirType) -> Option<u64> {
    layout_of(module, ty).map(|layout| layout.size)
}

/// Returns the natural alignment of `ty` in bytes.
pub fn align_of(module: &Module, ty: &MirType) -> Option<u64> {
    layout_of(module, ty).map(|layout| layout.align)
}

fn layout_inner(module: &Module, ty: &MirType, visiting: &mut Vec<String>) -> Option<Layout> {
    let layout = match ty {
        MirType::Bool => Layout { size: 1, align: 1 },
        MirType::Char => Layout { size: 4, align: 4 },
        MirType::Int { bits, .. } | MirType::Float { bits } => {
            if matches!(*bits, 8 | 16 | 32 | 64 | 128) {
                let bytes = u64::from(*bits) / 8;
                Layout {
                    size: bytes,
                    align: bytes,
                }
            } else {
                return None;
            }
        }
        MirType::String | MirType::Ptr { .. } | MirType::Array { size: None, .. } => {
            Layout { size: 8, align: 8 }
        }
        MirType::Protocol(_) | MirType::Function { .. } => Layout { size: 16, align: 8 },
        MirType::Array {
            element,
            size: Some(size),
        } => {
            let element = layout_inner(module, element, visiting)?;
            Layout {
                size: element.size.checked_mul(u64::try_from(*size).ok()?)?,
                align: element.align,
            }
        }
        MirType::Tuple(items) => {
            let mut fields = Vec::with_capacity(items.len());
            for item in items {
                let field = layout_inner(module, item, visiting)?;
                fields.push((field.size, field.align));
            }
            aggregate_layout(&fields)
        }
        MirType::Struct(name) => {
            if visiting.contains(name) {
                return None;
            }
            let definition = module.struct_def(name)?;
            visiting.push(name.clone());
            let mut fields = Vec::with_capacity(definition.fields.len());
            for field in &definition.fields {
                let field_layout = layout_inner(module, &field.ty, visiting)?;
                fields.push((field_layout.size, field_layout.align));
            }
            visiting.pop();
            aggregate_layout(&fields)
        }
        MirType::Enum(name) => {
            let definition = module.enum_def(name)?;
            enum_layout(definition)
        }
        MirType::Unit
        | MirType::Never
        | MirType::Optional(_)
        | MirType::Range(_)
        | MirType::Unknown => {
            return None;
        }
    };
    Some(layout)
}

fn aggregate_layout(fields: &[(u64, u64)]) -> Layout {
    let mut offset = 0u64;
    let mut align = 1u64;
    for &(size, field_align) in fields {
        let field_align = field_align.max(1);
        align = align.max(field_align);
        offset = align_up(offset, field_align) + size;
    }
    Layout {
        size: align_up(offset, align),
        align,
    }
}

fn align_up(value: u64, align: u64) -> u64 {
    if align <= 1 {
        value
    } else {
        let remainder = value % align;
        if remainder == 0 {
            value
        } else {
            value + (align - remainder)
        }
    }
}

/// Layout of an enum: `{ i32 tag, [words x i64] payload }`.
fn enum_layout(definition: &EnumDef) -> Layout {
    let words = u64::try_from(enum_payload_words(definition)).unwrap_or(0);
    Layout {
        size: 8 + 8 * words,
        align: 8,
    }
}

/// Number of 8-byte payload words reserved by an enum definition.
pub fn enum_payload_words(definition: &EnumDef) -> usize {
    definition
        .variants
        .iter()
        .map(|variant| match &variant.kind {
            VariantKind::Unit => 0,
            VariantKind::Tuple(types) => types.len(),
            VariantKind::Struct(fields) => fields.len(),
        })
        .max()
        .unwrap_or(0)
}

/// Offset and type of a struct field by index.
pub fn struct_field_offset(
    module: &Module,
    struct_name: &str,
    field_index: usize,
) -> Option<(u64, MirType)> {
    let definition = module.struct_def(struct_name)?;
    let field = definition.fields.get(field_index)?;
    let mut offset = 0u64;
    for (index, candidate) in definition.fields.iter().enumerate() {
        let candidate_layout = layout_of(module, &candidate.ty)?;
        let candidate_align = candidate_layout.align.max(1);
        offset = align_up(offset, candidate_align);
        if index == field_index {
            return Some((offset, field.ty.clone()));
        }
        offset += candidate_layout.size;
    }
    None
}

/// Offset and type of a tuple field by index.
pub fn tuple_field_offset(
    module: &Module,
    items: &[MirType],
    field_index: usize,
) -> Option<(u64, MirType)> {
    let target = items.get(field_index)?;
    let mut offset = 0u64;
    for (index, item) in items.iter().enumerate() {
        let item_layout = layout_of(module, item)?;
        let item_align = item_layout.align.max(1);
        offset = align_up(offset, item_align);
        if index == field_index {
            return Some((offset, target.clone()));
        }
        offset += item_layout.size;
    }
    None
}

/// Index of a struct field by name.
pub fn struct_field_index(module: &Module, struct_name: &str, field_name: &str) -> Option<usize> {
    module
        .struct_def(struct_name)?
        .fields
        .iter()
        .position(|field| field.name == field_name)
}

/// Index of an enum variant by name.
pub fn enum_variant_index(definition: &EnumDef, variant: &str) -> Option<usize> {
    definition
        .variants
        .iter()
        .position(|candidate| candidate.name == variant)
}

/// Payload types of an enum variant in construction/projection order.
pub fn enum_payload_types(definition: &EnumDef, variant: &str) -> Option<Vec<MirType>> {
    Some(match &definition.variant(variant)?.kind {
        VariantKind::Unit => Vec::new(),
        VariantKind::Tuple(types) => types.clone(),
        VariantKind::Struct(fields) => fields.iter().map(|field| field.ty.clone()).collect(),
    })
}

/// Type of a named struct-variant enum payload field.
pub fn enum_payload_field_type(definition: &EnumDef, variant: &str, name: &str) -> Option<MirType> {
    match &definition.variant(variant)?.kind {
        VariantKind::Struct(fields) => fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.ty.clone()),
        _ => None,
    }
}

/// Index of a named struct-variant enum payload field.
pub fn enum_payload_field_index(definition: &EnumDef, variant: &str, name: &str) -> Option<usize> {
    match &definition.variant(variant)?.kind {
        VariantKind::Struct(fields) => fields.iter().position(|field| field.name == name),
        _ => None,
    }
}

/// Type of an enum payload field by index.
pub fn enum_payload_index_type(
    definition: &EnumDef,
    variant: &str,
    index: usize,
) -> Option<MirType> {
    match &definition.variant(variant)?.kind {
        VariantKind::Tuple(types) => types.get(index).cloned(),
        VariantKind::Struct(fields) => fields.get(index).map(|field| field.ty.clone()),
        VariantKind::Unit => None,
    }
}
