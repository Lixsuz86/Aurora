//! Types used by the typed mid-level intermediate representation (MIR).

use aurora_ast::{TypeExpr, TypeExprKind};
use std::fmt;

/// An MIR value type.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MirType {
    /// Unit / no value.
    Unit,
    /// A value that never returns (for example `return` or `break`).
    Never,
    /// Boolean.
    Bool,
    /// Integer with an explicit signedness and bit width.
    Int { signed: bool, bits: u16 },
    /// Floating point value with an explicit bit width.
    Float { bits: u16 },
    /// Unicode scalar character.
    Char,
    /// Immutable UTF-8 string.
    String,
    /// Raw pointer.
    Ptr { inner: Box<MirType>, mutable: bool },
    /// Optional value (`T?`).
    Optional(Box<MirType>),
    /// Array with an optional fixed size.
    Array {
        element: Box<MirType>,
        size: Option<usize>,
    },
    /// Tuple with a fixed number of element types.
    Tuple(Vec<MirType>),
    /// Integer range used by `for` loops.
    Range(Box<MirType>),
    /// Named struct.
    Struct(String),
    /// Named enum.
    Enum(String),
    /// Protocol object (type-erased value with a runtime tag).
    Protocol(String),
    /// Callable function value with a fixed signature.
    Function {
        params: Vec<MirType>,
        return_type: Box<MirType>,
    },
    /// The type checker could not determine a precise type.
    Unknown,
}

impl MirType {
    /// The default integer type used for integer literals.
    #[must_use]
    pub const fn i64() -> Self {
        Self::Int {
            signed: true,
            bits: 64,
        }
    }

    /// The default float type used for float literals.
    #[must_use]
    pub const fn f64() -> Self {
        Self::Float { bits: 64 }
    }

    /// Returns true when this is an integer type.
    #[must_use]
    pub const fn is_integer(&self) -> bool {
        matches!(self, Self::Int { .. })
    }

    /// Returns true when this is a floating point type.
    #[must_use]
    pub const fn is_float(&self) -> bool {
        matches!(self, Self::Float { .. })
    }

    /// Returns true when arithmetic operators apply.
    #[must_use]
    pub const fn is_numeric(&self) -> bool {
        self.is_integer() || self.is_float()
    }

    /// Returns the unsigned integer type of the same width.
    #[must_use]
    pub fn to_unsigned(&self) -> Self {
        match self {
            Self::Int { bits, .. } => Self::Int {
                signed: false,
                bits: *bits,
            },
            other => other.clone(),
        }
    }

    /// Returns true when this is a unit-like type.
    #[must_use]
    pub const fn is_unit(&self) -> bool {
        matches!(self, Self::Unit)
    }

    /// Chooses a common type for two numeric operands.
    #[must_use]
    pub fn promote_numeric(left: &Self, right: &Self) -> Self {
        if left.is_float() || right.is_float() {
            let bits = match (left, right) {
                (Self::Float { bits: a }, Self::Float { bits: b }) => (*a).max(*b),
                (Self::Float { bits }, _) | (_, Self::Float { bits }) => *bits,
                _ => 64,
            };
            return Self::Float { bits };
        }

        match (left, right) {
            (
                Self::Int {
                    signed: a,
                    bits: ab,
                },
                Self::Int {
                    signed: b,
                    bits: bb,
                },
            ) => Self::Int {
                signed: *a && *b,
                bits: (*ab).max(*bb),
            },
            (Self::Int { .. }, _) => left.clone(),
            (_, Self::Int { .. }) => right.clone(),
            _ => Self::Unknown,
        }
    }
}

impl fmt::Display for MirType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit => write!(f, "unit"),
            Self::Never => write!(f, "never"),
            Self::Bool => write!(f, "bool"),
            Self::Int { signed, bits } => {
                write!(f, "{}{}", if *signed { 'i' } else { 'u' }, bits)
            }
            Self::Float { bits } => write!(f, "f{bits}"),
            Self::Char => write!(f, "char"),
            Self::String => write!(f, "string"),
            Self::Ptr { inner, mutable } => {
                write!(f, "{}<{inner}>", if *mutable { "MutPtr" } else { "Ptr" })
            }
            Self::Optional(inner) => write!(f, "{inner}?"),
            Self::Array { element, size } => match size {
                Some(size) => write!(f, "[{element}; {size}]"),
                None => write!(f, "[{element}]"),
            },
            Self::Tuple(items) => {
                write!(f, "(")?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{item}")?;
                }
                write!(f, ")")
            }
            Self::Range(inner) => write!(f, "range<{inner}>"),
            Self::Struct(name) | Self::Enum(name) | Self::Protocol(name) => write!(f, "{name}"),
            Self::Function {
                params,
                return_type,
            } => {
                write!(f, "def(")?;
                for (index, param) in params.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{param}")?;
                }
                write!(f, ") -> {return_type}")
            }
            Self::Unknown => write!(f, "?"),
        }
    }
}

/// Resolves an AST type expression into an MIR type.
///
/// # Errors
///
/// Returns an error string for type forms the MIR layer does not model yet.
pub fn mir_type_from_ast(ty: &TypeExpr) -> Result<MirType, String> {
    match &ty.kind {
        TypeExprKind::Named(id) => Ok(mir_type_from_name(&id.name)),
        TypeExprKind::Generic { name, args } => match name.name.as_str() {
            "Ptr" | "MutPtr" => {
                let Some(inner) = args.first() else {
                    return Err(format!("`{}` requires a type argument", name.name));
                };
                Ok(MirType::Ptr {
                    inner: Box::new(mir_type_from_ast(inner)?),
                    mutable: name.name == "MutPtr",
                })
            }
            "Option" => {
                let Some(inner) = args.first() else {
                    return Err("`Option` requires a type argument".to_string());
                };
                Ok(MirType::Optional(Box::new(mir_type_from_ast(inner)?)))
            }
            other => Ok(MirType::Struct(other.to_string())),
        },
        TypeExprKind::Pointer { inner, is_mutable }
        | TypeExprKind::Reference { inner, is_mutable } => Ok(MirType::Ptr {
            inner: Box::new(mir_type_from_ast(inner)?),
            mutable: *is_mutable,
        }),
        TypeExprKind::Optional(inner) => Ok(MirType::Optional(Box::new(mir_type_from_ast(inner)?))),
        TypeExprKind::Array { element, size } => Ok(MirType::Array {
            element: Box::new(mir_type_from_ast(element)?),
            size: *size,
        }),
        TypeExprKind::Unit => Ok(MirType::Unit),
        TypeExprKind::Tuple(items) if items.is_empty() => Ok(MirType::Unit),
        TypeExprKind::Tuple(items) => {
            let mut resolved = Vec::with_capacity(items.len());
            for item in items {
                resolved.push(mir_type_from_ast(item)?);
            }
            Ok(MirType::Tuple(resolved))
        }
        TypeExprKind::Function {
            params,
            return_type,
        } => {
            let mut resolved = Vec::with_capacity(params.len());
            for param in params {
                resolved.push(mir_type_from_ast(param)?);
            }
            Ok(MirType::Function {
                params: resolved,
                return_type: Box::new(mir_type_from_ast(return_type)?),
            })
        }
    }
}

/// Resolves a named source type into an MIR type.
#[must_use]
pub fn mir_type_from_name(name: &str) -> MirType {
    match name {
        "i8" => MirType::Int {
            signed: true,
            bits: 8,
        },
        "i16" => MirType::Int {
            signed: true,
            bits: 16,
        },
        "i32" => MirType::Int {
            signed: true,
            bits: 32,
        },
        "i64" => MirType::i64(),
        "i128" => MirType::Int {
            signed: true,
            bits: 128,
        },
        "isize" => MirType::Int {
            signed: true,
            bits: 64,
        },
        "u8" => MirType::Int {
            signed: false,
            bits: 8,
        },
        "u16" => MirType::Int {
            signed: false,
            bits: 16,
        },
        "u32" => MirType::Int {
            signed: false,
            bits: 32,
        },
        "u64" | "usize" => MirType::Int {
            signed: false,
            bits: 64,
        },
        "u128" => MirType::Int {
            signed: false,
            bits: 128,
        },
        "f32" => MirType::Float { bits: 32 },
        "f64" => MirType::f64(),
        "bool" => MirType::Bool,
        "char" => MirType::Char,
        "string" => MirType::String,
        "unit" => MirType::Unit,
        "auto" => MirType::Unknown,
        other => MirType::Struct(other.to_string()),
    }
}
