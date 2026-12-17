//! Human-readable MIR output used by tests and `aurora mir`.

use crate::mir::{
    AggregateKind, Callee, Constant, Function, Module, Place, Projection, Rvalue, Statement,
    Terminator, VariantKind,
};
use crate::types::MirType;
use std::fmt::{self, Write};

/// Renders a whole module as text.
#[must_use]
pub fn print_module(module: &Module) -> String {
    module.to_string()
}

/// Renders a single function as text.
#[must_use]
pub fn print_function(function: &Function) -> String {
    let mut output = String::new();
    if write_function(&mut output, function).is_err() {
        return String::new();
    }
    output
}

impl fmt::Display for Module {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for structure in &self.structs {
            writeln!(f, "struct {} {{", structure.name)?;
            for field in &structure.fields {
                writeln!(f, "    {}: {},", field.name, field.ty)?;
            }
            writeln!(f, "}}")?;
        }

        for enumeration in &self.enums {
            writeln!(f, "enum {} {{", enumeration.name)?;
            for variant in &enumeration.variants {
                match &variant.kind {
                    VariantKind::Unit => writeln!(f, "    {},", variant.name)?,
                    VariantKind::Tuple(types) => {
                        let payload = types
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        writeln!(f, "    {}({payload}),", variant.name)?;
                    }
                    VariantKind::Struct(fields) => {
                        let payload = fields
                            .iter()
                            .map(|field| format!("{}: {}", field.name, field.ty))
                            .collect::<Vec<_>>()
                            .join(", ");
                        writeln!(f, "    {} {{ {payload} }},", variant.name)?;
                    }
                }
            }
            writeln!(f, "}}")?;
        }

        for function in &self.functions {
            write_function(f, function)?;
        }

        Ok(())
    }
}

fn write_function(f: &mut impl Write, function: &Function) -> fmt::Result {
    let params = function
        .params
        .iter()
        .map(|local| format!("_{local}: {}", function.local_ty(*local)))
        .collect::<Vec<_>>()
        .join(", ");
    let visibility = if function.is_public { "pub " } else { "" };
    writeln!(
        f,
        "{visibility}def {}({params}) -> {} {{",
        function.name, function.return_ty
    )?;

    if function.locals.is_empty() {
        writeln!(f, "    locals {{}}")?;
    } else {
        writeln!(f, "    locals {{")?;
        for (index, local) in function.locals.iter().enumerate() {
            let mut suffix = String::new();
            if local.is_param {
                suffix.push_str(" (param)");
            }
            if local.mutable {
                suffix.push_str(" (mut)");
            }
            if !local.is_param && !is_internal_name(&local.name) {
                suffix.push_str(" // ");
                suffix.push_str(&local.name);
            }
            writeln!(f, "        _{index}: {}{suffix};", local.ty)?;
        }
        writeln!(f, "    }}")?;
    }

    for (index, block) in function.blocks.iter().enumerate() {
        writeln!(f, "    bb{index}:")?;
        for statement in &block.statements {
            match statement {
                Statement::Assign { place, value, .. } => {
                    writeln!(f, "        {place} = {value}")?;
                }
                Statement::Nop { .. } => writeln!(f, "        nop")?,
            }
        }
        match &block.terminator {
            Some(terminator) => writeln!(f, "        {terminator}")?,
            None => writeln!(f, "        <missing terminator>")?,
        }
    }

    writeln!(f, "}}")
}

impl fmt::Display for Rvalue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Use(operand) => write!(f, "{operand}"),
            Self::Binary { op, left, right } => write!(f, "{left} {} {right}", op.as_str()),
            Self::Unary { op, operand } => write!(f, "{}{operand}", op.as_str()),
            Self::Call { callee, args } => {
                let args = args
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                match callee {
                    Callee::Function(name) => write!(f, "call {name}({args})"),
                    Callee::Method { receiver, name } => {
                        write!(f, "call {receiver}.{name}({args})")
                    }
                    Callee::Indirect(callee) => write!(f, "call ({callee})({args})"),
                    Callee::Intrinsic(name) => write!(f, "call intrinsic {name}({args})"),
                }
            }
            Self::Cast { operand, target } => write!(f, "cast({operand} as {target})"),
            Self::AddressOf { place, mutable } => {
                if *mutable {
                    write!(f, "ref mut {place}")
                } else {
                    write!(f, "ref {place}")
                }
            }
            Self::Aggregate { kind, fields } => {
                let fields = fields
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                match kind {
                    AggregateKind::Struct(name) => write!(f, "struct {name}({fields})"),
                    AggregateKind::EnumVariant {
                        enum_name, variant, ..
                    } => write!(f, "variant {enum_name}.{variant}({fields})"),
                    AggregateKind::Tuple => write!(f, "tuple({fields})"),
                    AggregateKind::Array => write!(f, "array[{fields}]"),
                    AggregateKind::Range => write!(f, "range({fields})"),
                }
            }
            Self::Discriminant(place) => write!(f, "discriminant({place})"),
            Self::WrapProtocol {
                operand,
                protocol,
                tag,
            } => write!(f, "wrap {protocol}#{tag}({operand})"),
            Self::ProtocolTag(operand) => write!(f, "protocol_tag({operand})"),
            Self::UnwrapProtocol { operand, target } => {
                write!(f, "unwrap({operand} as {target})")
            }
            Self::Closure {
                function,
                env_struct,
                captures,
            } => {
                let captures = captures
                    .iter()
                    .map(|(name, operand)| format!("{name}: {operand}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                match env_struct {
                    Some(env) => write!(f, "closure {function}@{env} {{{captures}}}"),
                    None => write!(f, "closure {function} {{{captures}}}"),
                }
            }
            Self::Phi(edges) => {
                write!(f, "phi [")?;
                for (index, (pred, operand)) in edges.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "bb{pred}: {operand}")?;
                }
                write!(f, "]")
            }
            Self::SizeOf(ty) => write!(f, "sizeof({ty})"),
            Self::AlignOf(ty) => write!(f, "alignof({ty})"),
        }
    }
}

impl fmt::Display for Terminator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Goto(target) => write!(f, "goto -> bb{target}"),
            Self::If {
                cond,
                then_block,
                else_block,
            } => write!(f, "if {cond} then -> bb{then_block} else -> bb{else_block}"),
            Self::SwitchInt {
                discr,
                targets,
                otherwise,
            } => {
                write!(f, "switch {discr} {{ ")?;
                for (value, target) in targets {
                    write!(f, "{value} => bb{target}, ")?;
                }
                write!(f, "_ => bb{otherwise} }}")
            }
            Self::Return(None) => write!(f, "return"),
            Self::Return(Some(operand)) => write!(f, "return {operand}"),
            Self::Unreachable => write!(f, "unreachable"),
        }
    }
}

/// Resolves the MIR type of a place by walking projections.
#[must_use]
pub fn place_type(function: &Function, module: &Module, place: &Place) -> MirType {
    let mut ty = function.local_ty(place.local);
    let mut variant: Option<(String, String)> = None;
    for projection in &place.projections {
        ty = match projection {
            Projection::Downcast(name) => {
                if let MirType::Enum(enum_name) = &ty {
                    variant = Some((enum_name.clone(), name.clone()));
                    MirType::Enum(enum_name.clone())
                } else {
                    MirType::Unknown
                }
            }
            Projection::Field(name) => match &ty {
                MirType::Struct(struct_name) => module
                    .struct_def(struct_name)
                    .and_then(|definition| {
                        definition.fields.iter().find(|field| &field.name == name)
                    })
                    .map_or(MirType::Unknown, |field| field.ty.clone()),
                MirType::Enum(_) => match &variant {
                    Some((enum_name, variant_name)) => module
                        .enum_def(enum_name)
                        .and_then(|definition| definition.variant(variant_name))
                        .and_then(|definition| match &definition.kind {
                            VariantKind::Struct(fields) => {
                                fields.iter().find(|field| &field.name == name)
                            }
                            _ => None,
                        })
                        .map_or(MirType::Unknown, |field| field.ty.clone()),
                    None => MirType::Unknown,
                },
                _ => MirType::Unknown,
            },
            Projection::Index(index) => match &ty {
                MirType::Array { element, .. } => (**element).clone(),
                MirType::Ptr { inner, .. } => (**inner).clone(),
                MirType::String => MirType::Char,
                MirType::Tuple(items) => match index {
                    crate::mir::Operand::Const(Constant::Int(i)) => usize::try_from(*i)
                        .ok()
                        .and_then(|i| items.get(i))
                        .cloned()
                        .unwrap_or(MirType::Unknown),
                    _ => MirType::Unknown,
                },
                MirType::Enum(_) => match (&variant, index) {
                    (
                        Some((enum_name, variant_name)),
                        crate::mir::Operand::Const(Constant::Int(i)),
                    ) => module
                        .enum_def(enum_name)
                        .and_then(|definition| definition.variant(variant_name))
                        .and_then(|definition| match &definition.kind {
                            VariantKind::Tuple(types) => {
                                usize::try_from(*i).ok().and_then(|i| types.get(i)).cloned()
                            }
                            VariantKind::Struct(fields) => usize::try_from(*i)
                                .ok()
                                .and_then(|i| fields.get(i))
                                .map(|field| field.ty.clone()),
                            VariantKind::Unit => None,
                        })
                        .unwrap_or(MirType::Unknown),
                    _ => MirType::Unknown,
                },
                _ => MirType::Unknown,
            },
            Projection::Deref => match &ty {
                MirType::Ptr { inner, .. } => (**inner).clone(),
                _ => MirType::Unknown,
            },
        };
    }
    ty
}

fn is_internal_name(name: &str) -> bool {
    name.starts_with('_')
        || matches!(
            name,
            "return"
                | "stmt"
                | "discard"
                | "operand"
                | "base"
                | "tmp"
                | "if_result"
                | "loop_value"
                | "for_cond"
                | "block"
                | "break_value"
        )
}
