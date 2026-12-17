//! Structural and type checks for lowered MIR.
//!
//! Verification is intentionally conservative: a type of `Unknown` is accepted
//! because the first lowering slice cannot resolve every stdlib signature yet.
//! Concrete mismatches are reported with the function and basic block where
//! they occur.

use crate::mir::{
    AggregateKind, BinOp, BlockId, Callee, Function, Module, Operand, Place, Projection, Rvalue,
    Statement, Terminator, UnOp,
};
use crate::types::MirType;
use std::fmt;

/// A verification diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirError {
    pub function: Option<String>,
    pub block: Option<BlockId>,
    pub message: String,
}

impl fmt::Display for MirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.function, self.block) {
            (Some(function), Some(block)) => {
                write!(f, "in def {function} (bb{block}): {}", self.message)
            }
            (Some(function), None) => write!(f, "in def {function}: {}", self.message),
            _ => write!(f, "{}", self.message),
        }
    }
}

/// Verifies every function in `module`.
///
/// # Errors
///
/// Returns the full diagnostic list when the module is malformed.
pub fn verify_module(module: &Module) -> Result<(), Vec<MirError>> {
    let mut errors = Vec::new();

    for structure in &module.structs {
        for field in &structure.fields {
            if field.ty.is_unit() {
                errors.push(MirError {
                    function: None,
                    block: None,
                    message: format!(
                        "struct `{}` has a unit-typed field `{}`",
                        structure.name, field.name
                    ),
                });
            }
        }
    }

    for function in &module.functions {
        verify_function(function, module, &mut errors);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn verify_function(function: &Function, module: &Module, errors: &mut Vec<MirError>) {
    if function.entry >= function.blocks.len() {
        errors.push(MirError {
            function: Some(function.name.clone()),
            block: None,
            message: format!("entry block bb{} does not exist", function.entry),
        });
    }

    for param in &function.params {
        match function.locals.get(*param) {
            Some(local) if local.is_param => {}
            Some(_) => errors.push(MirError {
                function: Some(function.name.clone()),
                block: None,
                message: format!("parameter local _{param} is not marked as a parameter"),
            }),
            None => errors.push(MirError {
                function: Some(function.name.clone()),
                block: None,
                message: format!("parameter local _{param} does not exist"),
            }),
        }
    }

    for (index, block) in function.blocks.iter().enumerate() {
        for statement in &block.statements {
            match statement {
                Statement::Assign { place, value, .. } => {
                    let place_ty = check_place(function, module, place, index, errors);
                    let value_ty = check_rvalue(function, module, value, index, errors);
                    if !compatible(&place_ty, &value_ty) {
                        errors.push(MirError {
                            function: Some(function.name.clone()),
                            block: Some(index),
                            message: format!(
                                "cannot assign `{value_ty}` to place `{place}` of type `{place_ty}`"
                            ),
                        });
                    }
                }
                Statement::Nop { .. } => {}
            }
        }

        match &block.terminator {
            None => errors.push(MirError {
                function: Some(function.name.clone()),
                block: Some(index),
                message: "basic block has no terminator".to_string(),
            }),
            Some(terminator) => verify_terminator(function, module, terminator, index, errors),
        }
    }
}

fn verify_terminator(
    function: &Function,
    module: &Module,
    terminator: &Terminator,
    block: BlockId,
    errors: &mut Vec<MirError>,
) {
    match terminator {
        Terminator::Goto(target) => {
            check_target(function, *target, block, errors);
        }
        Terminator::If {
            cond,
            then_block,
            else_block,
        } => {
            let ty = check_operand(function, module, cond, block, errors);
            if ty != MirType::Bool && ty != MirType::Unknown {
                errors.push(MirError {
                    function: Some(function.name.clone()),
                    block: Some(block),
                    message: format!("`if` condition has type `{ty}`, expected `bool`"),
                });
            }
            check_target(function, *then_block, block, errors);
            check_target(function, *else_block, block, errors);
        }
        Terminator::SwitchInt {
            discr,
            targets,
            otherwise,
        } => {
            let ty = check_operand(function, module, discr, block, errors);
            if !ty.is_integer() && ty != MirType::Unknown {
                errors.push(MirError {
                    function: Some(function.name.clone()),
                    block: Some(block),
                    message: format!("`switch` discriminant has type `{ty}`, expected an integer"),
                });
            }
            for (_, target) in targets {
                check_target(function, *target, block, errors);
            }
            check_target(function, *otherwise, block, errors);
        }
        Terminator::Return(value) => match (value, &function.return_ty) {
            (None, ty) if !ty.is_unit() && *ty != MirType::Unknown && *ty != MirType::Never => {
                errors.push(MirError {
                    function: Some(function.name.clone()),
                    block: Some(block),
                    message: format!("missing return value, expected `{ty}`"),
                });
            }
            (Some(operand), ty) => {
                let ty = ty.clone();
                let found = check_operand(function, module, operand, block, errors);
                if !compatible(&ty, &found) {
                    errors.push(MirError {
                        function: Some(function.name.clone()),
                        block: Some(block),
                        message: format!("return value has type `{found}`, expected `{ty}`"),
                    });
                }
            }
            _ => {}
        },
        Terminator::Unreachable => {}
    }
}

fn check_target(function: &Function, target: BlockId, block: BlockId, errors: &mut Vec<MirError>) {
    if target >= function.blocks.len() {
        errors.push(MirError {
            function: Some(function.name.clone()),
            block: Some(block),
            message: format!("branch target bb{target} does not exist"),
        });
    }
}

fn check_place(
    function: &Function,
    module: &Module,
    place: &Place,
    block: BlockId,
    errors: &mut Vec<MirError>,
) -> MirType {
    if place.local >= function.locals.len() {
        errors.push(MirError {
            function: Some(function.name.clone()),
            block: Some(block),
            message: format!("local _{} does not exist", place.local),
        });
        return MirType::Unknown;
    }

    let mut ty = function.local_ty(place.local);
    let mut variant: Option<(String, String)> = None;
    for projection in &place.projections {
        ty = match projection {
            Projection::Downcast(name) => {
                if let MirType::Enum(enum_name) = &ty {
                    variant = Some((enum_name.clone(), name.clone()));
                    MirType::Enum(enum_name.clone())
                } else if ty == MirType::Unknown {
                    MirType::Unknown
                } else {
                    errors.push(MirError {
                        function: Some(function.name.clone()),
                        block: Some(block),
                        message: format!("cannot downcast `{ty}` to variant `{name}`"),
                    });
                    MirType::Unknown
                }
            }
            Projection::Field(name) => match &ty {
                MirType::Struct(struct_name) => {
                    if let Some(definition) = module.struct_def(struct_name) {
                        if let Some(field) =
                            definition.fields.iter().find(|field| &field.name == name)
                        {
                            field.ty.clone()
                        } else {
                            errors.push(MirError {
                                function: Some(function.name.clone()),
                                block: Some(block),
                                message: format!("struct `{struct_name}` has no field `{name}`"),
                            });
                            MirType::Unknown
                        }
                    } else {
                        MirType::Unknown
                    }
                }
                MirType::Enum(_) => {
                    if let Some((enum_name, variant_name)) = &variant {
                        module
                            .enum_def(enum_name)
                            .and_then(|definition| definition.variant(variant_name))
                            .and_then(|definition| match &definition.kind {
                                crate::mir::VariantKind::Struct(fields) => {
                                    fields.iter().find(|field| &field.name == name)
                                }
                                _ => None,
                            })
                            .map_or_else(
                                || {
                                    errors.push(MirError {
                                        function: Some(function.name.clone()),
                                        block: Some(block),
                                        message: format!(
                                            "variant `{enum_name}.{variant_name}` has no field `{name}`"
                                        ),
                                    });
                                    MirType::Unknown
                                },
                                |field| field.ty.clone(),
                            )
                    } else {
                        errors.push(MirError {
                            function: Some(function.name.clone()),
                            block: Some(block),
                            message: format!("field `{name}` requires an enum downcast"),
                        });
                        MirType::Unknown
                    }
                }
                MirType::Unknown => MirType::Unknown,
                other => {
                    errors.push(MirError {
                        function: Some(function.name.clone()),
                        block: Some(block),
                        message: format!("cannot project field `{name}` from `{other}`"),
                    });
                    MirType::Unknown
                }
            },
            Projection::Index(index) => {
                let index_ty = check_operand(function, module, index, block, errors);
                if !index_ty.is_integer()
                    && index_ty != MirType::Unknown
                    && index_ty != MirType::i64()
                {
                    errors.push(MirError {
                        function: Some(function.name.clone()),
                        block: Some(block),
                        message: format!(
                            "index expression has type `{index_ty}`, expected an integer"
                        ),
                    });
                }
                match &ty {
                    MirType::Array { element, .. } => (**element).clone(),
                    MirType::Ptr { inner, .. } => (**inner).clone(),
                    MirType::String => MirType::Char,
                    MirType::Tuple(items) => match index {
                        Operand::Const(crate::mir::Constant::Int(i)) => usize::try_from(*i)
                            .ok()
                            .and_then(|i| items.get(i))
                            .cloned()
                            .unwrap_or(MirType::Unknown),
                        _ => MirType::Unknown,
                    },
                    MirType::Enum(_) => match (&variant, index) {
                        (
                            Some((enum_name, variant_name)),
                            Operand::Const(crate::mir::Constant::Int(i)),
                        ) => module
                            .enum_def(enum_name)
                            .and_then(|definition| definition.variant(variant_name))
                            .and_then(|definition| match &definition.kind {
                                crate::mir::VariantKind::Tuple(types) => {
                                    usize::try_from(*i).ok().and_then(|i| types.get(i)).cloned()
                                }
                                crate::mir::VariantKind::Struct(fields) => usize::try_from(*i)
                                    .ok()
                                    .and_then(|i| fields.get(i))
                                    .map(|field| field.ty.clone()),
                                crate::mir::VariantKind::Unit => None,
                            })
                            .unwrap_or(MirType::Unknown),
                        _ => MirType::Unknown,
                    },
                    MirType::Unknown => MirType::Unknown,
                    other => {
                        errors.push(MirError {
                            function: Some(function.name.clone()),
                            block: Some(block),
                            message: format!("cannot index into `{other}`"),
                        });
                        MirType::Unknown
                    }
                }
            }
            Projection::Deref => match &ty {
                MirType::Ptr { inner, .. } => (**inner).clone(),
                MirType::Unknown => MirType::Unknown,
                other => {
                    errors.push(MirError {
                        function: Some(function.name.clone()),
                        block: Some(block),
                        message: format!("cannot dereference `{other}`"),
                    });
                    MirType::Unknown
                }
            },
        };
    }

    ty
}

fn check_operand(
    function: &Function,
    module: &Module,
    operand: &Operand,
    block: BlockId,
    errors: &mut Vec<MirError>,
) -> MirType {
    match operand {
        Operand::Copy(place) => check_place(function, module, place, block, errors),
        Operand::Const(constant) => constant.ty(),
    }
}

fn check_rvalue(
    function: &Function,
    module: &Module,
    value: &Rvalue,
    block: BlockId,
    errors: &mut Vec<MirError>,
) -> MirType {
    match value {
        Rvalue::Use(operand) => check_operand(function, module, operand, block, errors),
        Rvalue::Binary { op, left, right } => {
            let left_ty = check_operand(function, module, left, block, errors);
            let right_ty = check_operand(function, module, right, block, errors);
            if !compatible(&left_ty, &right_ty) {
                errors.push(MirError {
                    function: Some(function.name.clone()),
                    block: Some(block),
                    message: format!(
                        "binary `{}` has mismatched operand types `{left_ty}` and `{right_ty}`",
                        op.as_str()
                    ),
                });
            }
            if op.is_comparison() {
                MirType::Bool
            } else if *op == BinOp::NullCoalesce {
                match left_ty {
                    MirType::Optional(inner) => *inner,
                    other => other,
                }
            } else {
                MirType::promote_numeric(&left_ty, &right_ty)
            }
        }
        Rvalue::Unary { op, operand } => {
            let ty = check_operand(function, module, operand, block, errors);
            match op {
                UnOp::Not => MirType::Bool,
                UnOp::Neg | UnOp::BitNot => ty,
                UnOp::Deref => match ty {
                    MirType::Ptr { inner, .. } => *inner,
                    _ => MirType::Unknown,
                },
            }
        }
        Rvalue::Call { callee, args } => {
            if let Callee::Method { receiver, .. } = callee {
                check_operand(function, module, receiver, block, errors);
            }
            if let Callee::Indirect(callee) = callee {
                check_operand(function, module, callee, block, errors);
            }
            for arg in args {
                check_operand(function, module, arg, block, errors);
            }
            MirType::Unknown
        }
        Rvalue::Phi(edges) => {
            if let Some((pred, _)) = edges.first() {
                if *pred >= function.blocks.len() {
                    errors.push(MirError {
                        function: Some(function.name.clone()),
                        block: Some(block),
                        message: format!("phi references missing predecessor block bb{pred}"),
                    });
                }
            }
            let mut ty = MirType::Unknown;
            for (pred, operand) in edges {
                if *pred >= function.blocks.len() {
                    errors.push(MirError {
                        function: Some(function.name.clone()),
                        block: Some(block),
                        message: format!("phi references missing predecessor block bb{pred}"),
                    });
                }
                let operand_ty = check_operand(function, module, operand, block, errors);
                if ty == MirType::Unknown {
                    ty = operand_ty;
                } else if !compatible(&ty, &operand_ty) {
                    errors.push(MirError {
                        function: Some(function.name.clone()),
                        block: Some(block),
                        message: format!(
                            "phi operand from bb{pred} has type `{operand_ty}`, expected `{ty}`"
                        ),
                    });
                }
            }
            ty
        }
        Rvalue::Cast { operand, target } => {
            check_operand(function, module, operand, block, errors);
            target.clone()
        }
        Rvalue::AddressOf { place, mutable } => {
            let ty = check_place(function, module, place, block, errors);
            MirType::Ptr {
                inner: Box::new(ty),
                mutable: *mutable,
            }
        }
        Rvalue::Aggregate { kind, fields } => {
            let field_types = fields
                .iter()
                .map(|field| check_operand(function, module, field, block, errors))
                .collect::<Vec<_>>();
            match kind {
                AggregateKind::Struct(name) => {
                    if let Some(definition) = module.struct_def(name) {
                        if definition.fields.len() == fields.len() {
                            for (expected, found) in definition.fields.iter().zip(&field_types) {
                                if !compatible(&expected.ty, found) {
                                    errors.push(MirError {
                                        function: Some(function.name.clone()),
                                        block: Some(block),
                                        message: format!(
                                            "field `{}` of `{name}` expects `{}`, found `{found}`",
                                            expected.name, expected.ty
                                        ),
                                    });
                                }
                            }
                        } else {
                            errors.push(MirError {
                                function: Some(function.name.clone()),
                                block: Some(block),
                                message: format!(
                                    "struct `{name}` expects {} fields, found {}",
                                    definition.fields.len(),
                                    fields.len()
                                ),
                            });
                        }
                    }
                    MirType::Struct(name.clone())
                }
                AggregateKind::EnumVariant {
                    enum_name, variant, ..
                } => {
                    if let Some(definition) = module.enum_def(enum_name) {
                        if definition.variant(variant).is_none() {
                            errors.push(MirError {
                                function: Some(function.name.clone()),
                                block: Some(block),
                                message: format!("enum `{enum_name}` has no variant `{variant}`"),
                            });
                        }
                    }
                    MirType::Enum(enum_name.clone())
                }
                AggregateKind::Tuple => MirType::Tuple(field_types),
                AggregateKind::Array => MirType::Array {
                    element: Box::new(field_types.first().cloned().unwrap_or(MirType::Unknown)),
                    size: Some(field_types.len()),
                },
                AggregateKind::Range => MirType::Range(Box::new(
                    field_types.first().cloned().unwrap_or_else(MirType::i64),
                )),
            }
        }
        Rvalue::Discriminant(place) => {
            let place_ty = check_place(function, module, place, block, errors);
            match place_ty {
                MirType::Enum(_) | MirType::Unknown => {}
                other => errors.push(MirError {
                    function: Some(function.name.clone()),
                    block: Some(block),
                    message: format!("cannot read the discriminant of `{other}`"),
                }),
            }
            MirType::i64()
        }
        Rvalue::WrapProtocol {
            operand, protocol, ..
        } => {
            let found = check_operand(function, module, operand, block, errors);
            if matches!(found, MirType::Protocol(_)) {
                errors.push(MirError {
                    function: Some(function.name.clone()),
                    block: Some(block),
                    message: format!("cannot wrap protocol `{found}` into `{protocol}`"),
                });
            }
            MirType::Protocol(protocol.clone())
        }
        Rvalue::ProtocolTag(operand) => {
            let found = check_operand(function, module, operand, block, errors);
            if !matches!(found, MirType::Protocol(_) | MirType::Unknown) {
                errors.push(MirError {
                    function: Some(function.name.clone()),
                    block: Some(block),
                    message: format!("protocol tag requires a protocol value, found `{found}`"),
                });
            }
            MirType::i64()
        }
        Rvalue::UnwrapProtocol { operand, target } => {
            let found = check_operand(function, module, operand, block, errors);
            if !matches!(found, MirType::Protocol(_) | MirType::Unknown) {
                errors.push(MirError {
                    function: Some(function.name.clone()),
                    block: Some(block),
                    message: format!("protocol unwrap requires a protocol value, found `{found}`"),
                });
            }
            target.clone()
        }
        Rvalue::Closure { captures, .. } => {
            for (_, operand) in captures {
                check_operand(function, module, operand, block, errors);
            }
            MirType::Unknown
        }
        Rvalue::SizeOf(_) | Rvalue::AlignOf(_) => MirType::Int {
            signed: false,
            bits: 64,
        },
    }
}

#[allow(clippy::match_same_arms)] // Cross-type arms intentionally stay separate.
fn compatible(expected: &MirType, found: &MirType) -> bool {
    if expected == found
        || matches!(expected, MirType::Unknown | MirType::Never)
        || matches!(found, MirType::Unknown | MirType::Never)
    {
        return true;
    }

    if expected.is_numeric() && found.is_numeric() {
        return true;
    }

    match (expected, found) {
        (
            MirType::Ptr {
                inner: expected, ..
            },
            MirType::Ptr { inner: found, .. },
        ) => compatible(expected, found),
        (MirType::Optional(expected), MirType::Optional(found)) => compatible(expected, found),
        (
            MirType::Array {
                element: expected, ..
            },
            MirType::Array { element: found, .. },
        ) => compatible(expected, found),
        (
            MirType::Function {
                params: expected_params,
                return_type: expected_return,
            },
            MirType::Function {
                params: found_params,
                return_type: found_return,
            },
        ) => {
            expected_params.len() == found_params.len()
                && expected_params
                    .iter()
                    .zip(found_params)
                    .all(|(expected, found)| compatible(expected, found))
                && compatible(expected_return, found_return)
        }
        (MirType::Tuple(expected), MirType::Tuple(found)) => {
            expected.len() == found.len()
                && expected
                    .iter()
                    .zip(found)
                    .all(|(expected, found)| compatible(expected, found))
        }
        _ => false,
    }
}
