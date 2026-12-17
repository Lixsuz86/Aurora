//! Scalar layout queries for the x86-64 backend.

use aurora_mir::MirType;

/// Returns true when values of `ty` are represented in a single scalar slot by
/// the P2.1 backend.
pub fn is_scalar_value_type(ty: &MirType) -> bool {
    match ty {
        MirType::Bool
        | MirType::Char
        | MirType::String
        | MirType::Ptr { .. }
        | MirType::Array { size: None, .. } => true,
        MirType::Int { bits, .. } => matches!(*bits, 8 | 16 | 32 | 64),
        MirType::Float { bits } => matches!(*bits, 32 | 64),
        _ => false,
    }
}

/// Returns true when `ty` is a floating-point scalar.
pub const fn is_float(ty: &MirType) -> bool {
    matches!(ty, MirType::Float { .. })
}

/// Returns the size of a scalar or aggregate type in bytes, if known.
///
/// Struct and enum layouts require the module definition; those return `None`
/// until the aggregate layout module lands in P2.2.
pub fn size_of(ty: &MirType) -> Option<u64> {
    match ty {
        MirType::Unit | MirType::Never => Some(0),
        MirType::Bool => Some(1),
        MirType::Char => Some(4),
        MirType::Int { bits, .. } | MirType::Float { bits } => {
            matches!(*bits, 8 | 16 | 32 | 64).then(|| u64::from(*bits) / 8)
        }
        MirType::String | MirType::Ptr { .. } | MirType::Array { size: None, .. } => Some(8),
        MirType::Protocol(_) | MirType::Function { .. } => Some(16),
        MirType::Tuple(items) => {
            let mut offset = 0u64;
            let mut max_align = 1u64;
            for item in items {
                let size = size_of(item)?;
                let align = align_of(item)?;
                max_align = max_align.max(align);
                offset = align_up_u64(offset, align) + size;
            }
            Some(align_up_u64(offset, max_align))
        }
        MirType::Array {
            element,
            size: Some(size),
        } => Some(size_of(element)? * u64::try_from(*size).unwrap_or(0)),
        _ => None,
    }
}

/// Returns the natural alignment of a scalar or aggregate type in bytes.
pub const fn align_of(ty: &MirType) -> Option<u64> {
    match ty {
        MirType::Unit | MirType::Never | MirType::Bool => Some(1),
        MirType::Char => Some(4),
        MirType::Int { bits, .. } | MirType::Float { bits } => match *bits {
            8 => Some(1),
            16 => Some(2),
            32 => Some(4),
            64 => Some(8),
            _ => None,
        },
        MirType::String
        | MirType::Ptr { .. }
        | MirType::Array { size: None, .. }
        | MirType::Protocol(_)
        | MirType::Function { .. } => Some(8),
        _ => None,
    }
}

const fn align_up_u64(value: u64, align: u64) -> u64 {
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
