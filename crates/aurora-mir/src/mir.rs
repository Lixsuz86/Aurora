//! Core data structures for Aurora's typed mid-level intermediate
//! representation (MIR).
//!
//! MIR is a control-flow graph of basic blocks. Locals are typed slots rather
//! than SSA values: every assignment writes a place, and reads copy a place.
//! This keeps lowering simple and lets later passes introduce SSA form with
//! `mem2reg` once the representation is stable.

use crate::types::MirType;
use aurora_ast::Span;
use std::fmt;

/// Index of a local slot inside a function.
pub type LocalId = usize;

/// Index of a basic block inside a function.
pub type BlockId = usize;

/// A lowered Aurora program.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Module {
    pub functions: Vec<Function>,
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
}

impl Module {
    /// Looks up a struct definition by name.
    #[must_use]
    pub fn struct_def(&self, name: &str) -> Option<&StructDef> {
        self.structs.iter().find(|item| item.name == name)
    }

    /// Looks up an enum definition by name.
    #[must_use]
    pub fn enum_def(&self, name: &str) -> Option<&EnumDef> {
        self.enums.iter().find(|item| item.name == name)
    }

    /// Looks up a function by name.
    #[must_use]
    pub fn function(&self, name: &str) -> Option<&Function> {
        self.functions.iter().find(|item| item.name == name)
    }
}

/// A struct definition carried into MIR for field type queries.
#[derive(Debug, Clone, PartialEq)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<Field>,
}

/// A named field with its resolved type.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub ty: MirType,
}

/// An enum definition carried into MIR for variant construction.
#[derive(Debug, Clone, PartialEq)]
pub struct EnumDef {
    pub name: String,
    pub variants: Vec<VariantDef>,
}

impl EnumDef {
    /// Looks up a variant by name.
    #[must_use]
    pub fn variant(&self, name: &str) -> Option<&VariantDef> {
        self.variants.iter().find(|item| item.name == name)
    }
}

/// A single enum variant.
#[derive(Debug, Clone, PartialEq)]
pub struct VariantDef {
    pub name: String,
    pub kind: VariantKind,
}

/// The payload shape of an enum variant.
#[derive(Debug, Clone, PartialEq)]
pub enum VariantKind {
    Unit,
    Tuple(Vec<MirType>),
    Struct(Vec<Field>),
}

impl VariantKind {
    /// Returns the corresponding aggregate shape.
    #[must_use]
    pub const fn shape(&self) -> VariantShape {
        match self {
            Self::Unit => VariantShape::Unit,
            Self::Tuple(_) => VariantShape::Tuple,
            Self::Struct(_) => VariantShape::Struct,
        }
    }
}

/// A typed function in MIR.
#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    pub name: String,
    /// Locals that receive the function parameters, in declaration order.
    pub params: Vec<LocalId>,
    pub return_ty: MirType,
    pub locals: Vec<LocalDecl>,
    pub blocks: Vec<BasicBlock>,
    pub entry: BlockId,
    pub is_public: bool,
}

impl Function {
    /// Returns the declaration of `local`, if it exists.
    #[must_use]
    pub fn local(&self, local: LocalId) -> Option<&LocalDecl> {
        self.locals.get(local)
    }

    /// Returns the type of `local`, or `MirType::Unknown` for invalid ids.
    #[must_use]
    pub fn local_ty(&self, local: LocalId) -> MirType {
        self.locals
            .get(local)
            .map_or(MirType::Unknown, |decl| decl.ty.clone())
    }

    /// Returns the block with the given id, if it exists.
    #[must_use]
    pub fn block(&self, block: BlockId) -> Option<&BasicBlock> {
        self.blocks.get(block)
    }
}

/// A local slot declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalDecl {
    pub name: String,
    pub ty: MirType,
    pub mutable: bool,
    pub is_param: bool,
}

/// A basic block: a straight-line list of statements and one terminator.
#[derive(Debug, Clone, PartialEq)]
pub struct BasicBlock {
    pub statements: Vec<Statement>,
    /// Always `Some` in verified MIR. Lowering fills missing terminators with
    /// `Unreachable` before verification.
    pub terminator: Option<Terminator>,
}

impl BasicBlock {
    /// Returns true when the block already ends control flow.
    #[must_use]
    pub const fn is_terminated(&self) -> bool {
        self.terminator.is_some()
    }
}

/// A statement writes an rvalue into a place.
#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    Assign {
        span: Span,
        place: Place,
        value: Rvalue,
    },
    /// Kept for source-level debug information; has no runtime effect.
    Nop { span: Span },
}

impl Statement {
    /// Returns the source span associated with this statement.
    #[must_use]
    pub const fn span(&self) -> Span {
        match self {
            Self::Assign { span, .. } | Self::Nop { span } => *span,
        }
    }
}

/// A memory location: a local plus zero or more projections.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub local: LocalId,
    pub projections: Vec<Projection>,
}

impl Place {
    /// Creates a place that refers to a whole local.
    #[must_use]
    pub const fn local(local: LocalId) -> Self {
        Self {
            local,
            projections: Vec::new(),
        }
    }

    /// Appends a field projection.
    #[must_use]
    pub fn field(mut self, name: impl Into<String>) -> Self {
        self.projections.push(Projection::Field(name.into()));
        self
    }

    /// Appends an index projection.
    #[must_use]
    pub fn index(mut self, index: Operand) -> Self {
        self.projections.push(Projection::Index(index));
        self
    }

    /// Appends a dereference projection.
    #[must_use]
    pub fn deref(mut self) -> Self {
        self.projections.push(Projection::Deref);
        self
    }

    /// Appends a downcast to an enum variant.
    #[must_use]
    pub fn downcast(mut self, variant: impl Into<String>) -> Self {
        self.projections.push(Projection::Downcast(variant.into()));
        self
    }
}

/// A projection applied to a place.
#[derive(Debug, Clone, PartialEq)]
pub enum Projection {
    /// Named struct field or enum payload field.
    Field(String),
    /// Array, slice or pointer index.
    Index(Operand),
    /// Dereference a raw pointer.
    Deref,
    /// Select the payload of an enum variant (`value as Variant`).
    Downcast(String),
}

/// A value used as an input to an operation.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    /// Reads the current value of a place.
    Copy(Place),
    /// An immediate constant.
    Const(Constant),
}

impl Operand {
    /// Creates a copy operand for a whole local.
    #[must_use]
    pub const fn local(local: LocalId) -> Self {
        Self::Copy(Place::local(local))
    }
}

/// An immediate constant value.
#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    Unit,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Char(char),
    Str(String),
    Nil,
}

impl Constant {
    /// Returns the MIR type of this constant.
    #[must_use]
    pub fn ty(&self) -> MirType {
        match self {
            Self::Unit => MirType::Unit,
            Self::Bool(_) => MirType::Bool,
            Self::Int(_) => MirType::i64(),
            Self::UInt(_) => MirType::Int {
                signed: false,
                bits: 64,
            },
            Self::Float(_) => MirType::f64(),
            Self::Char(_) => MirType::Char,
            Self::Str(_) => MirType::String,
            Self::Nil => MirType::Unknown,
        }
    }
}

/// A computation that produces a value.
#[derive(Debug, Clone, PartialEq)]
pub enum Rvalue {
    Use(Operand),
    Binary {
        op: BinOp,
        left: Operand,
        right: Operand,
    },
    Unary {
        op: UnOp,
        operand: Operand,
    },
    Call {
        callee: Callee,
        args: Vec<Operand>,
    },
    Cast {
        operand: Operand,
        target: MirType,
    },
    /// Takes the address of a place (`ref place` / `ref mut place`).
    AddressOf {
        place: Place,
        mutable: bool,
    },
    Aggregate {
        kind: AggregateKind,
        fields: Vec<Operand>,
    },
    /// Reads the discriminant (variant index) of an enum place as `i64`.
    Discriminant(Place),
    /// Boxes a concrete value as a protocol object with the given tag.
    WrapProtocol {
        operand: Operand,
        protocol: String,
        tag: i64,
    },
    /// Reads the runtime implementor tag of a protocol object as `i64`.
    ProtocolTag(Operand),
    /// Extracts the concrete boxed value from a protocol object.
    UnwrapProtocol {
        operand: Operand,
        target: MirType,
    },
    Phi(Vec<(BlockId, Operand)>),
    /// Creates a callable closure value `{ fn, env }`.
    ///
    /// `env_struct` is `Some` when the closure captures values; the captured
    /// operands are stored in a heap-allocated env struct of that name. When
    /// `env_struct` is `None`, the function is invoked with a null env pointer.
    Closure {
        function: String,
        env_struct: Option<String>,
        captures: Vec<(String, Operand)>,
    },
    SizeOf(MirType),
    AlignOf(MirType),
}

/// A binary operator in MIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// `left ?? right`: use `right` when `left` is nil.
    NullCoalesce,
}

impl BinOp {
    /// Returns true when the operator produces a boolean.
    #[must_use]
    pub const fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge
        )
    }

    /// Returns the canonical source spelling of the operator.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
            Self::Pow => "**",
            Self::BitAnd => "&",
            Self::BitOr => "|",
            Self::BitXor => "^",
            Self::Shl => "<<",
            Self::Shr => ">>",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::NullCoalesce => "??",
        }
    }
}

/// A unary operator in MIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
    /// Reads through a raw pointer (`*ptr`).
    Deref,
}

impl UnOp {
    /// Returns the canonical source spelling of the operator.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Neg => "-",
            Self::Not => "!",
            Self::BitNot => "~",
            Self::Deref => "*",
        }
    }
}

/// The target of a call.
#[derive(Debug, Clone, PartialEq)]
pub enum Callee {
    /// A free function or runtime intrinsic, addressed by its source name.
    Function(String),
    /// A method call on a receiver value.
    Method { receiver: Operand, name: String },
    /// An indirect call through a function value (closure or function pointer).
    Indirect(Operand),
    /// A compiler intrinsic such as `mem.copy`.
    Intrinsic(String),
}

/// The shape of an aggregate construction.
#[derive(Debug, Clone, PartialEq)]
pub enum AggregateKind {
    Struct(String),
    EnumVariant {
        enum_name: String,
        variant: String,
        shape: VariantShape,
    },
    Tuple,
    Array,
    Range,
}

/// The payload shape of an enum variant at a construction site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariantShape {
    Unit,
    Tuple,
    Struct,
}

/// The terminator that ends a basic block.
#[derive(Debug, Clone, PartialEq)]
pub enum Terminator {
    Goto(BlockId),
    If {
        cond: Operand,
        then_block: BlockId,
        else_block: BlockId,
    },
    /// Multi-way integer dispatch, used for `match` and enum discriminants.
    SwitchInt {
        discr: Operand,
        targets: Vec<(i64, BlockId)>,
        otherwise: BlockId,
    },
    Return(Option<Operand>),
    Unreachable,
}

impl fmt::Display for Constant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit => write!(f, "()"),
            Self::Bool(value) => write!(f, "{value}"),
            Self::Int(value) => write!(f, "{value}"),
            Self::UInt(value) => write!(f, "{value}u"),
            Self::Float(value) => {
                if value.fract() == 0.0 && value.is_finite() {
                    write!(f, "{value:.1}")
                } else {
                    write!(f, "{value}")
                }
            }
            Self::Char(value) => write!(f, "'{}'", value.escape_default()),
            Self::Str(value) => write!(f, "{value:?}"),
            Self::Nil => write!(f, "nil"),
        }
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "_{}", self.local)?;
        for projection in &self.projections {
            match projection {
                Projection::Field(name) => write!(f, ".{name}")?,
                Projection::Index(index) => write!(f, "[{index}]")?,
                Projection::Deref => write!(f, ".*")?,
                Projection::Downcast(variant) => write!(f, " as {variant}")?,
            }
        }
        Ok(())
    }
}

impl fmt::Display for Operand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Copy(place) => write!(f, "{place}"),
            Self::Const(value) => write!(f, "{value}"),
        }
    }
}
