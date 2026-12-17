//! Bytecode Compiler transforming Aurora AST into executable VM Bytecode Chunks.

use crate::opcode::{CastKind, Chunk, OpCode};
use crate::value::{CompiledFunction, Value};
use aurora_ast::ast::{
    AssignOp, BinaryOp, Block, Expr, ExprKind, FunctionDecl, Ident, ItemKind, Literal, Pattern,
    PatternKind, Program, Stmt, StmtKind, TypeExpr, TypeExprKind, UnaryOp,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use thiserror::Error;

/// Compilation errors during AST to Bytecode transformation.
#[derive(Debug, Error, PartialEq, Clone)]
pub enum CompileError {
    #[error("Too many constants in chunk (maximum 65536)")]
    TooManyConstants,
    #[error("Too many local variables in scope (maximum 256)")]
    TooManyLocals,
    #[error("Variable '{0}' is already defined in this scope")]
    VariableAlreadyDefined(String),
    #[error("Cannot use 'break' outside of a loop")]
    BreakOutsideLoop,
    #[error("Cannot use 'continue' outside of a loop")]
    ContinueOutsideLoop,
    #[error("Unsupported syntax: {0}")]
    UnsupportedSyntax(String),
}

/// Information about a local variable on the stack frame.
#[derive(Debug, Clone)]
struct Local {
    name: String,
    depth: usize,
    #[allow(dead_code)]
    is_mutable: bool,
}

/// Loop context tracking jump locations for `break` and `continue`.
#[derive(Debug, Clone)]
struct LoopContext {
    start_ip: usize,
    break_jumps: Vec<usize>,
}

/// Compile-time shape of an enum variant.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EnumVariantShape {
    Unit,
    Tuple(usize),
    Struct(Vec<String>),
}

/// Declaration metadata collected before bytecode emission so literals,
/// enum variants, and match patterns can be resolved without re-walking the
/// whole program for every expression.
#[derive(Debug, Default, Clone)]
struct ProgramTypes {
    structs: HashMap<String, Vec<String>>,
    enums: HashMap<String, HashMap<String, EnumVariantShape>>,
    /// Default method bodies supplied by traits, keyed by trait then method.
    trait_defaults: HashMap<String, HashMap<String, FunctionDecl>>,
}

impl ProgramTypes {
    fn collect(program: &Program) -> Self {
        let mut types = Self::default();
        for item in &program.items {
            match &item.kind {
                ItemKind::Struct(decl) => {
                    types.structs.insert(
                        decl.name.name.clone(),
                        decl.fields.iter().map(|f| f.name.name.clone()).collect(),
                    );
                }
                ItemKind::Enum(decl) => {
                    let variants = decl
                        .variants
                        .iter()
                        .map(|variant| {
                            let shape = match &variant.kind {
                                aurora_ast::ast::EnumVariantKind::Unit => EnumVariantShape::Unit,
                                aurora_ast::ast::EnumVariantKind::Tuple(payload) => {
                                    EnumVariantShape::Tuple(payload.len())
                                }
                                aurora_ast::ast::EnumVariantKind::Struct(fields) => {
                                    EnumVariantShape::Struct(
                                        fields.iter().map(|f| f.name.name.clone()).collect(),
                                    )
                                }
                            };
                            (variant.name.name.clone(), shape)
                        })
                        .collect();
                    types.enums.insert(decl.name.name.clone(), variants);
                }
                ItemKind::Trait(decl) => {
                    let defaults = decl
                        .methods
                        .iter()
                        .filter(|method| method.has_body)
                        .map(|method| (method.name.name.clone(), method.clone()))
                        .collect();
                    types
                        .trait_defaults
                        .insert(decl.name.name.clone(), defaults);
                }
                _ => {}
            }
        }
        types
    }

    fn enum_variant(&self, path: &[Ident]) -> Option<(String, EnumVariantShape)> {
        let [enum_name, variant_name] = path else {
            return None;
        };
        let variants = self.enums.get(&enum_name.name)?;
        let shape = variants.get(&variant_name.name)?.clone();
        Some((enum_name.name.clone(), shape))
    }
}

/// Compiles an individual function declaration into a `CompiledFunction`.
#[derive(Debug)]
pub struct FunctionCompiler {
    pub name: String,
    pub arity: usize,
    pub chunk: Chunk,
    pub is_unsafe: bool,
    locals: Vec<Local>,
    scope_depth: usize,
    loop_stack: Vec<LoopContext>,
    types: Rc<ProgramTypes>,
}

/// Recognises `mem.<op>` and `mem.<op>::<T>` call targets.
fn mem_intrinsic(callee: &Expr) -> Option<(String, Vec<TypeExpr>)> {
    match &callee.kind {
        ExprKind::MemberAccess { object, member } if is_mem_namespace(object) => {
            Some((member.name.clone(), Vec::new()))
        }
        ExprKind::TypeApply { callee, type_args } if mem_intrinsic(callee).is_some() => {
            let (op, _) = mem_intrinsic(callee)?;
            Some((op, type_args.clone()))
        }
        _ => None,
    }
}

fn is_mem_namespace(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::Variable(id) if id.name == "mem")
}

/// Recognises calls into runtime namespaces (`math.sqrt`, `str.trim`, ...).
fn namespace_call(callee: &Expr) -> Option<(&str, &str)> {
    const NAMESPACES: &[&str] = &[
        "math", "str", "array", "map", "set", "channel", "time", "cpu", "bit", "ptr", "io",
    ];
    let ExprKind::MemberAccess { object, member } = &callee.kind else {
        return None;
    };
    let ExprKind::Variable(ns) = &object.kind else {
        return None;
    };
    if NAMESPACES.contains(&ns.name.as_str()) {
        Some((ns.name.as_str(), member.name.as_str()))
    } else {
        None
    }
}

/// Byte size of a primitive type expression used by `mem.alloc::<T>`.
fn type_expr_size(ty: &TypeExpr) -> i64 {
    match &ty.kind {
        TypeExprKind::Named(id) => match id.name.as_str() {
            "i8" | "u8" | "bool" => 1,
            "i16" | "u16" => 2,
            "i32" | "u32" | "f32" | "char" => 4,
            "i128" | "u128" => 16,
            _ => 8,
        },
        _ => 8,
    }
}

impl FunctionCompiler {
    #[must_use]
    pub fn new(name: impl Into<String>, arity: usize, is_unsafe: bool) -> Self {
        let mut compiler = Self {
            name: name.into(),
            arity,
            chunk: Chunk::new(),
            is_unsafe,
            locals: Vec::with_capacity(32),
            scope_depth: 0,
            loop_stack: Vec::new(),
            types: Rc::new(ProgramTypes::default()),
        };

        // Stack slot 0 is reserved for the function / callee
        compiler.locals.push(Local {
            name: compiler.name.clone(),
            depth: 0,
            is_mutable: false,
        });

        compiler
    }

    /// Emits an opcode with the given line number.
    pub fn emit_op(&mut self, op: OpCode, line: usize) {
        self.chunk.write_opcode(op, line);
    }

    /// Adds a value to the constant pool and returns its index.
    pub fn add_constant(&mut self, value: Value) -> Result<usize, CompileError> {
        let idx = self.chunk.add_constant(value);
        if idx > 65535 {
            return Err(CompileError::TooManyConstants);
        }
        Ok(idx)
    }

    /// Emits a constant loading instruction.
    pub fn emit_constant(&mut self, value: Value, line: usize) -> Result<(), CompileError> {
        let idx = self.add_constant(value)?;
        self.emit_op(OpCode::Constant(idx), line);
        Ok(())
    }

    /// Emits a string constant (used for struct field names and enum tags).
    fn emit_push_string(&mut self, value: &str, line: usize) -> Result<(), CompileError> {
        let idx = self.add_constant(Value::from(value.to_string()))?;
        self.emit_op(OpCode::Constant(idx), line);
        Ok(())
    }

    /// Emits a `MakeStruct` instruction for a named struct/enum value.
    fn emit_make_struct(
        &mut self,
        name: &str,
        field_count: usize,
        line: usize,
    ) -> Result<(), CompileError> {
        let name_idx = self.add_constant(Value::from(name.to_string()))?;
        self.emit_op(
            OpCode::MakeStruct {
                name_idx,
                field_count,
            },
            line,
        );
        Ok(())
    }

    /// Emits the constant loading sequence for a match literal.
    fn emit_literal(&mut self, lit: &Literal, line: usize) -> Result<(), CompileError> {
        match lit {
            Literal::Int(i) => self.emit_constant(Value::Int(*i), line),
            Literal::Float(f) => self.emit_constant(Value::Float(*f), line),
            Literal::String(s) | Literal::RawString(s) => {
                self.emit_constant(Value::from(s.clone()), line)
            }
            Literal::Bool(b) => self.emit_constant(Value::Bool(*b), line),
            Literal::Char(c) => self.emit_constant(Value::from(c.to_string()), line),
            Literal::Nil => {
                self.emit_op(OpCode::Nil, line);
                Ok(())
            }
        }
    }

    /// Emits a check that the value in `val_slot` carries `variant` and
    /// returns the index of a `JumpIfFalse` that should target the next arm.
    fn emit_variant_check(
        &mut self,
        val_slot: usize,
        variant: &str,
        line: usize,
    ) -> Result<usize, CompileError> {
        self.emit_op(OpCode::GetLocal(val_slot), line);
        let tag_idx = self.add_constant(Value::from("__variant".to_string()))?;
        self.emit_op(OpCode::GetField(tag_idx), line);
        self.emit_push_string(variant, line)?;
        self.emit_op(OpCode::Equal, line);
        let jump = self.chunk.code.len();
        self.emit_op(OpCode::JumpIfFalse(0), line);
        Ok(jump)
    }

    /// Binds a payload field of an enum value to a simple sub-pattern.
    fn bind_match_payload(
        &mut self,
        val_slot: usize,
        field: &str,
        pattern: &Pattern,
        line: usize,
    ) -> Result<(), CompileError> {
        match &pattern.kind {
            PatternKind::Wildcard => Ok(()),
            PatternKind::Variable(ident) => {
                self.add_local(ident.name.clone(), false)?;
                self.emit_op(OpCode::GetLocal(val_slot), line);
                let field_idx = self.add_constant(Value::from(field.to_string()))?;
                self.emit_op(OpCode::GetField(field_idx), line);
                Ok(())
            }
            _ => Err(CompileError::UnsupportedSyntax(
                "nested patterns inside enum variants are not yet supported".into(),
            )),
        }
    }

    /// Enters a new block scope.
    pub fn begin_scope(&mut self) {
        self.scope_depth += 1;
    }

    /// Exits a block scope, popping all local variables declared within it.
    pub fn end_scope(&mut self, line: usize) {
        self.scope_depth -= 1;
        while let Some(top) = self.locals.last() {
            if top.depth > self.scope_depth {
                self.emit_op(OpCode::Pop, line);
                self.locals.pop();
            } else {
                break;
            }
        }
    }

    /// Exits a block scope while keeping the block's result value on top of the
    /// stack. Locals live below that result, so each one is removed with a
    /// `Swap`/`Pop` pair instead of a plain `Pop`.
    pub fn end_scope_preserving_value(&mut self, line: usize) {
        self.scope_depth -= 1;
        let mut locals_to_pop = 0;
        while let Some(top) = self.locals.last() {
            if top.depth > self.scope_depth {
                self.locals.pop();
                locals_to_pop += 1;
            } else {
                break;
            }
        }
        for _ in 0..locals_to_pop {
            self.emit_op(OpCode::Swap, line);
            self.emit_op(OpCode::Pop, line);
        }
    }

    /// Adds a local variable to the current scope.
    pub fn add_local(
        &mut self,
        name: impl Into<String>,
        is_mutable: bool,
    ) -> Result<usize, CompileError> {
        if self.locals.len() >= 256 {
            return Err(CompileError::TooManyLocals);
        }
        let slot = self.locals.len();
        self.locals.push(Local {
            name: name.into(),
            depth: self.scope_depth,
            is_mutable,
        });
        Ok(slot)
    }

    /// Resolves a local variable by name searching from the innermost scope backwards.
    #[must_use]
    pub fn resolve_local(&self, name: &str) -> Option<usize> {
        for (i, local) in self.locals.iter().enumerate().rev() {
            if local.name == name {
                return Some(i);
            }
        }
        None
    }

    /// Compiles one of the `mem.*` intrinsics.
    fn compile_mem_intrinsic(
        &mut self,
        op: &str,
        type_args: &[TypeExpr],
        args: &[aurora_ast::CallArg],
        line: usize,
    ) -> Result<(), CompileError> {
        let global = match op {
            "alloc" => "alloc",
            "free" => "free",
            "copy" => "mem::copy",
            "fill" => "mem::fill",
            other => {
                return Err(CompileError::UnsupportedSyntax(format!(
                    "unknown memory intrinsic 'mem.{other}'"
                )))
            }
        };

        if op == "alloc" {
            let [count] = args else {
                return Err(CompileError::UnsupportedSyntax(
                    "mem.alloc expects a single element count".into(),
                ));
            };
            let name_idx = self.add_constant(Value::from(global))?;
            self.emit_op(OpCode::GetGlobal(name_idx), line);
            self.compile_expr(&count.value)?;
            let elem_size = type_args.first().map_or(8, type_expr_size);
            if elem_size != 1 {
                self.emit_constant(Value::Int(elem_size), line)?;
                self.emit_op(OpCode::Mul, line);
            }
            self.emit_op(OpCode::Call(1), line);
            return Ok(());
        }

        let name_idx = self.add_constant(Value::from(global))?;
        self.emit_op(OpCode::GetGlobal(name_idx), line);
        for arg in args {
            self.compile_expr(&arg.value)?;
        }
        self.emit_op(OpCode::Call(args.len()), line);
        Ok(())
    }

    /// Compiles a statement inside the function body.
    pub fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), CompileError> {
        let line = 1; // Default line index if span unavailable
        match &stmt.kind {
            StmtKind::Let {
                name,
                initializer,
                is_mutable,
                ..
            } => {
                if let Some(init) = initializer {
                    self.compile_expr(init)?;
                } else {
                    self.emit_op(OpCode::Nil, line);
                }

                if self.scope_depth > 0 {
                    self.add_local(name.name.clone(), *is_mutable)?;
                } else {
                    let name_idx = self.add_constant(Value::from(name.name.clone()))?;
                    self.emit_op(OpCode::DefineGlobal(name_idx), line);
                }
            }
            StmtKind::Const {
                name, initializer, ..
            } => {
                self.compile_expr(initializer)?;
                if self.scope_depth > 0 {
                    self.add_local(name.name.clone(), false)?;
                } else {
                    let name_idx = self.add_constant(Value::from(name.name.clone()))?;
                    self.emit_op(OpCode::DefineGlobal(name_idx), line);
                }
            }
            StmtKind::Expr(expr) => {
                self.compile_expr(expr)?;
                self.emit_op(OpCode::Pop, line);
            }
            StmtKind::Return(expr_opt) => {
                if let Some(expr) = expr_opt {
                    self.compile_expr(expr)?;
                } else {
                    self.emit_op(OpCode::Nil, line);
                }
                self.emit_op(OpCode::Return, line);
            }
            StmtKind::Item(_) => {
                // Top-level or nested items handled in pass 1
            }
        }
        Ok(())
    }

    /// Compiles an expression.
    #[allow(clippy::missing_panics_doc, clippy::too_many_lines)]
    pub fn compile_expr(&mut self, expr: &Expr) -> Result<(), CompileError> {
        let line = 1;
        match &expr.kind {
            ExprKind::Literal(lit) => match lit {
                Literal::Int(i) => self.emit_constant(Value::Int(*i), line)?,
                Literal::Float(f) => self.emit_constant(Value::Float(*f), line)?,
                Literal::String(s) | Literal::RawString(s) => {
                    self.emit_constant(Value::from(s.clone()), line)?;
                }
                Literal::Char(c) => {
                    self.emit_constant(Value::from(c.to_string()), line)?;
                }
                Literal::Bool(true) => self.emit_op(OpCode::True, line),
                Literal::Bool(false) => self.emit_op(OpCode::False, line),
                Literal::Nil => self.emit_op(OpCode::Nil, line),
            },
            ExprKind::Variable(ident) => {
                if let Some(slot) = self.resolve_local(&ident.name) {
                    self.emit_op(OpCode::GetLocal(slot), line);
                } else {
                    let name_idx = self.add_constant(Value::from(ident.name.clone()))?;
                    self.emit_op(OpCode::GetGlobal(name_idx), line);
                }
            }
            ExprKind::Path(idents) => {
                if let Some((enum_name, EnumVariantShape::Unit)) = self.types.enum_variant(idents) {
                    self.emit_push_string("__variant", line)?;
                    self.emit_push_string(&idents[1].name, line)?;
                    self.emit_make_struct(&enum_name, 1, line)?;
                    return Ok(());
                }

                let full_name = idents
                    .iter()
                    .map(|id| id.name.as_str())
                    .collect::<Vec<_>>()
                    .join("::");
                if let Some(slot) = self.resolve_local(&full_name) {
                    self.emit_op(OpCode::GetLocal(slot), line);
                } else {
                    let name_idx = self.add_constant(Value::from(full_name))?;
                    self.emit_op(OpCode::GetGlobal(name_idx), line);
                }
            }
            ExprKind::Assignment { target, op, value } => {
                match &target.kind {
                    ExprKind::Variable(ident) => {
                        let is_local = self.resolve_local(&ident.name);
                        if *op == AssignOp::Assign {
                            self.compile_expr(value)?;
                            if let Some(slot) = is_local {
                                self.emit_op(OpCode::SetLocal(slot), line);
                            } else {
                                let name_idx =
                                    self.add_constant(Value::from(ident.name.clone()))?;
                                self.emit_op(OpCode::SetGlobal(name_idx), line);
                            }
                        } else {
                            // Compound assignment (e.g. +=, -=)
                            if let Some(slot) = is_local {
                                self.emit_op(OpCode::GetLocal(slot), line);
                            } else {
                                let name_idx =
                                    self.add_constant(Value::from(ident.name.clone()))?;
                                self.emit_op(OpCode::GetGlobal(name_idx), line);
                            }
                            self.compile_expr(value)?;
                            match op {
                                AssignOp::AddAssign => self.emit_op(OpCode::Add, line),
                                AssignOp::SubAssign => self.emit_op(OpCode::Sub, line),
                                AssignOp::MulAssign => self.emit_op(OpCode::Mul, line),
                                AssignOp::DivAssign => self.emit_op(OpCode::Div, line),
                                AssignOp::ModAssign => self.emit_op(OpCode::Mod, line),
                                AssignOp::BitAndAssign => self.emit_op(OpCode::BitAnd, line),
                                AssignOp::BitOrAssign => self.emit_op(OpCode::BitOr, line),
                                AssignOp::BitXorAssign => self.emit_op(OpCode::BitXor, line),
                                AssignOp::ShlAssign => self.emit_op(OpCode::Shl, line),
                                AssignOp::ShrAssign => self.emit_op(OpCode::Shr, line),
                                AssignOp::Assign => unreachable!(),
                            }
                            if let Some(slot) = is_local {
                                self.emit_op(OpCode::SetLocal(slot), line);
                            } else {
                                let name_idx =
                                    self.add_constant(Value::from(ident.name.clone()))?;
                                self.emit_op(OpCode::SetGlobal(name_idx), line);
                            }
                        }
                    }
                    ExprKind::Index {
                        target: base,
                        index,
                    } => {
                        self.compile_expr(base)?;
                        self.compile_expr(index)?;
                        self.compile_expr(value)?;
                        self.emit_op(OpCode::SetIndex, line);
                    }
                    ExprKind::MemberAccess { object, member } => {
                        self.compile_expr(object)?;
                        self.compile_expr(value)?;
                        let name_idx = self.add_constant(Value::from(member.name.clone()))?;
                        self.emit_op(OpCode::SetField(name_idx), line);
                    }
                    ExprKind::Unary {
                        op: UnaryOp::Deref,
                        operand,
                    } => {
                        self.compile_expr(operand)?;
                        self.compile_expr(value)?;
                        self.emit_op(OpCode::StoreDeref, line);
                    }
                    _ => {
                        return Err(CompileError::UnsupportedSyntax(
                            "Invalid assignment target".into(),
                        ))
                    }
                }
            }
            ExprKind::Binary { op, left, right } => {
                match op {
                    BinaryOp::And => {
                        // Short-circuiting logical AND
                        self.compile_expr(left)?;
                        self.emit_op(OpCode::Dup, line);
                        let jump_idx = self.chunk.code.len();
                        self.emit_op(OpCode::JumpIfFalse(0), line);
                        self.emit_op(OpCode::Pop, line);
                        self.compile_expr(right)?;
                        let target = self.chunk.code.len();
                        self.chunk.code[jump_idx] = OpCode::JumpIfFalse(target);
                    }
                    BinaryOp::Or => {
                        // Short-circuiting logical OR
                        self.compile_expr(left)?;
                        self.emit_op(OpCode::Dup, line);
                        let jump_idx = self.chunk.code.len();
                        self.emit_op(OpCode::JumpIfTrue(0), line);
                        self.emit_op(OpCode::Pop, line);
                        self.compile_expr(right)?;
                        let target = self.chunk.code.len();
                        self.chunk.code[jump_idx] = OpCode::JumpIfTrue(target);
                    }
                    BinaryOp::Pipe => {
                        // Desugar left |> right(...) => right(left, ...)
                        if let ExprKind::Call { callee, args } = &right.kind {
                            self.compile_expr(callee)?;
                            self.compile_expr(left)?;
                            for arg in args {
                                self.compile_expr(&arg.value)?;
                            }
                            self.emit_op(OpCode::Call(args.len() + 1), line);
                        } else {
                            self.compile_expr(right)?;
                            self.compile_expr(left)?;
                            self.emit_op(OpCode::Call(1), line);
                        }
                    }
                    BinaryOp::NullCoalesce => {
                        // `left ?? right`: keep `left` when it is not nil,
                        // otherwise discard it and evaluate `right`.
                        self.compile_expr(left)?;
                        self.emit_op(OpCode::Dup, line);
                        let jump_idx = self.chunk.code.len();
                        self.emit_op(OpCode::JumpIfNotNil(0), line);
                        self.emit_op(OpCode::Pop, line);
                        self.compile_expr(right)?;
                        let target = self.chunk.code.len();
                        self.chunk.code[jump_idx] = OpCode::JumpIfNotNil(target);
                    }
                    _ => {
                        self.compile_expr(left)?;
                        self.compile_expr(right)?;
                        match op {
                            BinaryOp::Add => self.emit_op(OpCode::Add, line),
                            BinaryOp::Sub => self.emit_op(OpCode::Sub, line),
                            BinaryOp::Mul => self.emit_op(OpCode::Mul, line),
                            BinaryOp::Div => self.emit_op(OpCode::Div, line),
                            BinaryOp::Mod => self.emit_op(OpCode::Mod, line),
                            BinaryOp::BitAnd => self.emit_op(OpCode::BitAnd, line),
                            BinaryOp::BitOr => self.emit_op(OpCode::BitOr, line),
                            BinaryOp::BitXor => self.emit_op(OpCode::BitXor, line),
                            BinaryOp::Shl => self.emit_op(OpCode::Shl, line),
                            BinaryOp::Shr => self.emit_op(OpCode::Shr, line),
                            BinaryOp::Eq => self.emit_op(OpCode::Equal, line),
                            BinaryOp::NotEq => self.emit_op(OpCode::NotEqual, line),
                            BinaryOp::Lt => self.emit_op(OpCode::Less, line),
                            BinaryOp::LtEq => self.emit_op(OpCode::LessEqual, line),
                            BinaryOp::Gt => self.emit_op(OpCode::Greater, line),
                            BinaryOp::GtEq => self.emit_op(OpCode::GreaterEqual, line),
                            BinaryOp::Power => self.emit_op(OpCode::Pow, line),
                            BinaryOp::And
                            | BinaryOp::Or
                            | BinaryOp::Pipe
                            | BinaryOp::NullCoalesce => unreachable!(),
                        }
                    }
                }
            }
            ExprKind::Unary { op, operand } => {
                self.compile_expr(operand)?;
                match op {
                    UnaryOp::Neg => self.emit_op(OpCode::Neg, line),
                    UnaryOp::Not => self.emit_op(OpCode::Not, line),
                    UnaryOp::BitNot => self.emit_op(OpCode::BitNot, line),
                    UnaryOp::Deref => self.emit_op(OpCode::LoadDeref, line),
                    UnaryOp::AddressOf | UnaryOp::AddressOfMut => {
                        // Materialise the value in a fresh linear-memory cell
                        // and yield its address. The simulated VM has
                        // value-semantics pointers, so writes through the
                        // resulting pointer do not alias the original variable.
                        self.emit_op(OpCode::AddressOf, line);
                    }
                }
            }
            ExprKind::Call { callee, args } => {
                // Special case built-in functions
                if let ExprKind::Variable(ident) = &callee.kind {
                    if ident.name == "println" {
                        for arg in args {
                            self.compile_expr(&arg.value)?;
                        }
                        self.emit_op(OpCode::Println(args.len()), line);
                        return Ok(());
                    } else if ident.name == "print" {
                        for arg in args {
                            self.compile_expr(&arg.value)?;
                        }
                        self.emit_op(OpCode::Print(args.len()), line);
                        return Ok(());
                    }
                }

                // `mem.*` intrinsic namespace.
                if let Some((op, type_args)) = mem_intrinsic(callee) {
                    return self.compile_mem_intrinsic(&op, &type_args, args, line);
                }

                // Runtime namespaces use a dot: `math.sqrt`, `cpu.arch`.
                if let Some((ns, member)) = namespace_call(callee) {
                    let name_idx = self.add_constant(Value::from(format!("{ns}::{member}")))?;
                    self.emit_op(OpCode::GetGlobal(name_idx), line);
                    for arg in args {
                        self.compile_expr(&arg.value)?;
                    }
                    self.emit_op(OpCode::Call(args.len()), line);
                    return Ok(());
                }

                // Method call: resolve `Type::method` dynamically at runtime.
                if let ExprKind::MemberAccess { object, member } = &callee.kind {
                    self.compile_expr(object)?;
                    for arg in args {
                        self.compile_expr(&arg.value)?;
                    }
                    let name_idx = self.add_constant(Value::from(member.name.clone()))?;
                    self.emit_op(
                        OpCode::InvokeMethod {
                            name_idx,
                            arity: args.len(),
                        },
                        line,
                    );
                    return Ok(());
                }

                // Tuple / unit enum variant construction: `Enum::Variant(args)`.
                if let ExprKind::Path(path) = &callee.kind {
                    if let Some((enum_name, shape)) = self.types.enum_variant(path) {
                        match shape {
                            EnumVariantShape::Tuple(expected) => {
                                if expected != args.len() {
                                    return Err(CompileError::UnsupportedSyntax(format!(
                                        "enum variant '{}::{}' expects {expected} arguments, found {}",
                                        path[0].name,
                                        path[1].name,
                                        args.len()
                                    )));
                                }
                                self.emit_push_string("__variant", line)?;
                                self.emit_push_string(&path[1].name, line)?;
                                for (index, arg) in args.iter().enumerate() {
                                    self.emit_push_string(&index.to_string(), line)?;
                                    self.compile_expr(&arg.value)?;
                                }
                                self.emit_make_struct(&enum_name, args.len() + 1, line)?;
                                return Ok(());
                            }
                            EnumVariantShape::Unit => {
                                if !args.is_empty() {
                                    return Err(CompileError::UnsupportedSyntax(format!(
                                        "unit enum variant '{}::{}' takes no arguments",
                                        path[0].name, path[1].name
                                    )));
                                }
                                self.emit_push_string("__variant", line)?;
                                self.emit_push_string(&path[1].name, line)?;
                                self.emit_make_struct(&enum_name, 1, line)?;
                                return Ok(());
                            }
                            EnumVariantShape::Struct(_) => {
                                return Err(CompileError::UnsupportedSyntax(format!(
                                    "struct enum variant '{}::{}' must be built with '{{ }}'",
                                    path[0].name, path[1].name
                                )));
                            }
                        }
                    }
                }

                self.compile_expr(callee)?;
                for arg in args {
                    self.compile_expr(&arg.value)?;
                }
                self.emit_op(OpCode::Call(args.len()), line);
            }
            ExprKind::TypeApply { callee, .. } => {
                // Type arguments are erased in the bytecode backend.
                self.compile_expr(callee)?;
            }
            ExprKind::Block(block) | ExprKind::RawBlock(block) => {
                self.compile_block(block)?;
            }
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.compile_expr(condition)?;
                let then_jump_idx = self.chunk.code.len();
                self.emit_op(OpCode::JumpIfFalse(0), line);

                self.compile_block(then_branch)?;
                let else_jump_idx = self.chunk.code.len();
                self.emit_op(OpCode::Jump(0), line);

                let else_target = self.chunk.code.len();
                self.chunk.code[then_jump_idx] = OpCode::JumpIfFalse(else_target);

                if let Some(else_expr) = else_branch {
                    self.compile_expr(else_expr)?;
                } else {
                    self.emit_op(OpCode::Nil, line);
                }

                let end_target = self.chunk.code.len();
                self.chunk.code[else_jump_idx] = OpCode::Jump(end_target);
            }
            ExprKind::While { condition, body } => {
                let loop_start = self.chunk.code.len();
                self.loop_stack.push(LoopContext {
                    start_ip: loop_start,
                    break_jumps: Vec::new(),
                });

                self.compile_expr(condition)?;
                let exit_jump_idx = self.chunk.code.len();
                self.emit_op(OpCode::JumpIfFalse(0), line);

                self.compile_block(body)?;
                // Pop unused block expression result
                self.emit_op(OpCode::Pop, line);

                self.emit_op(OpCode::Loop(loop_start), line);

                let exit_target = self.chunk.code.len();
                self.chunk.code[exit_jump_idx] = OpCode::JumpIfFalse(exit_target);

                let ctx = self.loop_stack.pop().unwrap();
                for break_jump in ctx.break_jumps {
                    self.chunk.code[break_jump] = OpCode::Jump(exit_target);
                }

                self.emit_op(OpCode::Nil, line);
            }
            ExprKind::Loop { body } => {
                let loop_start = self.chunk.code.len();
                self.loop_stack.push(LoopContext {
                    start_ip: loop_start,
                    break_jumps: Vec::new(),
                });

                self.compile_block(body)?;
                self.emit_op(OpCode::Pop, line);
                self.emit_op(OpCode::Loop(loop_start), line);

                let exit_target = self.chunk.code.len();
                let ctx = self.loop_stack.pop().unwrap();
                for break_jump in ctx.break_jumps {
                    self.chunk.code[break_jump] = OpCode::Jump(exit_target);
                }

                self.emit_op(OpCode::Nil, line);
            }
            ExprKind::For {
                pattern,
                iter,
                body,
            } => {
                let PatternKind::Variable(var) = &pattern.kind else {
                    return Err(CompileError::UnsupportedSyntax(
                        "only identifier patterns are supported in for loops".into(),
                    ));
                };
                // If iterator is a range `start..end`
                if let ExprKind::Range {
                    start,
                    end,
                    inclusive,
                } = &iter.kind
                {
                    self.begin_scope();

                    // Evaluate start bound
                    if let Some(s) = start {
                        self.compile_expr(s)?;
                    } else {
                        self.emit_constant(Value::Int(0), line)?;
                    }
                    let var_slot = self.add_local(var.name.clone(), true)?;

                    // Evaluate end bound
                    if let Some(e) = end {
                        self.compile_expr(e)?;
                    } else {
                        self.emit_constant(Value::Int(i64::MAX), line)?;
                    }
                    let end_slot = self.add_local("__range_end", false)?;

                    let loop_start = self.chunk.code.len();
                    self.loop_stack.push(LoopContext {
                        start_ip: loop_start,
                        break_jumps: Vec::new(),
                    });

                    // Condition: var < end (or var <= end)
                    self.emit_op(OpCode::GetLocal(var_slot), line);
                    self.emit_op(OpCode::GetLocal(end_slot), line);
                    if *inclusive {
                        self.emit_op(OpCode::LessEqual, line);
                    } else {
                        self.emit_op(OpCode::Less, line);
                    }

                    let exit_jump_idx = self.chunk.code.len();
                    self.emit_op(OpCode::JumpIfFalse(0), line);

                    // Body
                    self.compile_block(body)?;
                    self.emit_op(OpCode::Pop, line);

                    // Step: var += 1
                    self.emit_op(OpCode::GetLocal(var_slot), line);
                    self.emit_constant(Value::Int(1), line)?;
                    self.emit_op(OpCode::Add, line);
                    self.emit_op(OpCode::SetLocal(var_slot), line);

                    self.emit_op(OpCode::Loop(loop_start), line);

                    let exit_target = self.chunk.code.len();
                    self.chunk.code[exit_jump_idx] = OpCode::JumpIfFalse(exit_target);

                    let ctx = self.loop_stack.pop().unwrap();
                    for break_jump in ctx.break_jumps {
                        self.chunk.code[break_jump] = OpCode::Jump(exit_target);
                    }

                    self.end_scope(line);
                    self.emit_op(OpCode::Nil, line);
                } else {
                    return Err(CompileError::UnsupportedSyntax(
                        "Only range-based for loops are currently supported in VM".into(),
                    ));
                }
            }
            ExprKind::Break(expr_opt) => {
                if let Some(val) = expr_opt {
                    self.compile_expr(val)?;
                }
                if self.loop_stack.is_empty() {
                    return Err(CompileError::BreakOutsideLoop);
                }
                let jump_idx = self.chunk.code.len();
                self.emit_op(OpCode::Jump(0), line);
                self.loop_stack
                    .last_mut()
                    .unwrap()
                    .break_jumps
                    .push(jump_idx);
            }
            ExprKind::Continue => {
                if let Some(ctx) = self.loop_stack.last() {
                    self.emit_op(OpCode::Loop(ctx.start_ip), line);
                } else {
                    return Err(CompileError::ContinueOutsideLoop);
                }
            }
            ExprKind::Return(expr_opt) => {
                if let Some(val) = expr_opt {
                    self.compile_expr(val)?;
                } else {
                    self.emit_op(OpCode::Nil, line);
                }
                self.emit_op(OpCode::Return, line);
            }
            ExprKind::Array(elements) => {
                for elem in elements {
                    self.compile_expr(elem)?;
                }
                self.emit_op(OpCode::MakeArray(elements.len()), line);
            }
            ExprKind::StructLiteral { path, fields } => {
                if path.len() >= 2 {
                    let Some((enum_name, EnumVariantShape::Struct(field_names))) =
                        self.types.enum_variant(path)
                    else {
                        return Err(CompileError::UnsupportedSyntax(format!(
                            "unknown struct enum variant '{}'",
                            path.iter()
                                .map(|id| id.name.as_str())
                                .collect::<Vec<_>>()
                                .join("::")
                        )));
                    };
                    if fields.len() != field_names.len() {
                        return Err(CompileError::UnsupportedSyntax(format!(
                            "enum variant '{}::{}' requires {} fields, found {}",
                            path[0].name,
                            path[1].name,
                            field_names.len(),
                            fields.len()
                        )));
                    }
                    for (name, _) in fields {
                        if !field_names.iter().any(|field| field == &name.name) {
                            return Err(CompileError::UnsupportedSyntax(format!(
                                "enum variant '{}::{}' has no field '{}'",
                                path[0].name, path[1].name, name.name
                            )));
                        }
                    }

                    self.emit_push_string("__variant", line)?;
                    self.emit_push_string(&path[1].name, line)?;
                    for (name, value) in fields {
                        self.emit_push_string(&name.name, line)?;
                        self.compile_expr(value)?;
                    }
                    self.emit_make_struct(&enum_name, fields.len() + 1, line)?;
                } else if path.len() == 1 {
                    let declared = self
                        .types
                        .structs
                        .get(&path[0].name)
                        .cloned()
                        .unwrap_or_default();
                    if !declared.is_empty() {
                        if fields.len() != declared.len() {
                            return Err(CompileError::UnsupportedSyntax(format!(
                                "struct '{}' requires {} fields, found {}",
                                path[0].name,
                                declared.len(),
                                fields.len()
                            )));
                        }
                        for (name, _) in fields {
                            if !declared.iter().any(|field| field == &name.name) {
                                return Err(CompileError::UnsupportedSyntax(format!(
                                    "struct '{}' has no field '{}'",
                                    path[0].name, name.name
                                )));
                            }
                        }
                    }

                    for (name, value) in fields {
                        self.emit_push_string(&name.name, line)?;
                        self.compile_expr(value)?;
                    }
                    self.emit_make_struct(&path[0].name, fields.len(), line)?;
                } else {
                    return Err(CompileError::UnsupportedSyntax(
                        "empty struct literal type path".into(),
                    ));
                }
            }
            ExprKind::Index { target, index } => {
                self.compile_expr(target)?;
                self.compile_expr(index)?;
                self.emit_op(OpCode::GetIndex, line);
            }
            ExprKind::MemberAccess { object, member } => {
                // Unit enum variants are written `Shape.Empty`.
                if let ExprKind::Variable(ns) = &object.kind {
                    let path = [ns.clone(), member.clone()];
                    if let Some((enum_name, EnumVariantShape::Unit)) =
                        self.types.enum_variant(&path)
                    {
                        self.emit_push_string("__variant", line)?;
                        self.emit_push_string(&member.name, line)?;
                        self.emit_make_struct(&enum_name, 1, line)?;
                        return Ok(());
                    }
                }
                self.compile_expr(object)?;
                let name_idx = self.add_constant(Value::from(member.name.clone()))?;
                self.emit_op(OpCode::GetField(name_idx), line);
            }
            ExprKind::Match { value, arms } => {
                self.compile_expr(value)?;
                self.begin_scope();
                let val_slot = self.add_local("__match_val", false)?;
                let base_locals = self.locals.len();

                let mut end_jumps = Vec::new();

                for arm in arms {
                    let arm_locals = self.locals.len();
                    let mut fail_jumps = Vec::new();
                    let irrefutable = matches!(
                        arm.pattern.kind,
                        PatternKind::Wildcard | PatternKind::Variable(_)
                    );

                    match &arm.pattern.kind {
                        PatternKind::Wildcard => {}
                        PatternKind::Literal(lit) => {
                            self.emit_op(OpCode::GetLocal(val_slot), line);
                            self.emit_literal(lit, line)?;
                            self.emit_op(OpCode::Equal, line);
                            let jump = self.chunk.code.len();
                            self.emit_op(OpCode::JumpIfFalse(0), line);
                            fail_jumps.push(jump);
                        }
                        PatternKind::Variable(ident) => {
                            self.add_local(ident.name.clone(), false)?;
                            self.emit_op(OpCode::GetLocal(val_slot), line);
                        }
                        PatternKind::Path(path) => {
                            let variant = self.types.enum_variant(path).map(|(_, shape)| shape);
                            if variant != Some(EnumVariantShape::Unit) {
                                return Err(CompileError::UnsupportedSyntax(format!(
                                    "'{}' is not a unit enum variant",
                                    path.iter()
                                        .map(|id| id.name.as_str())
                                        .collect::<Vec<_>>()
                                        .join("::")
                                )));
                            }
                            let jump = self.emit_variant_check(val_slot, &path[1].name, line)?;
                            fail_jumps.push(jump);
                        }
                        PatternKind::EnumTuple { path, patterns } => {
                            let variant = self.types.enum_variant(path).map(|(_, shape)| shape);
                            // Positional patterns bind tuple payloads by index and
                            // named payloads by declaration order.
                            let payload_keys: Vec<String> = match variant {
                                Some(EnumVariantShape::Tuple(expected))
                                    if expected == patterns.len() =>
                                {
                                    (0..expected).map(|i| i.to_string()).collect()
                                }
                                Some(EnumVariantShape::Tuple(expected)) => {
                                    return Err(CompileError::UnsupportedSyntax(format!(
                                        "enum variant '{}::{}' expects {expected} fields, found {}",
                                        path[0].name,
                                        path[1].name,
                                        patterns.len()
                                    )));
                                }
                                Some(EnumVariantShape::Struct(fields))
                                    if fields.len() == patterns.len() =>
                                {
                                    fields
                                }
                                Some(EnumVariantShape::Struct(fields)) => {
                                    return Err(CompileError::UnsupportedSyntax(format!(
                                        "enum variant '{}::{}' expects {} fields, found {}",
                                        path[0].name,
                                        path[1].name,
                                        fields.len(),
                                        patterns.len()
                                    )));
                                }
                                _ => {
                                    return Err(CompileError::UnsupportedSyntax(format!(
                                        "'{}::{}' is not an enum variant with a payload",
                                        path[0].name, path[1].name
                                    )));
                                }
                            };
                            let jump = self.emit_variant_check(val_slot, &path[1].name, line)?;
                            fail_jumps.push(jump);
                            for (key, pattern) in payload_keys.iter().zip(patterns.iter()) {
                                self.bind_match_payload(val_slot, key, pattern, line)?;
                            }
                        }
                        PatternKind::EnumStruct { path, fields } => {
                            let variant = self.types.enum_variant(path).map(|(_, shape)| shape);
                            let Some(EnumVariantShape::Struct(field_names)) = variant else {
                                return Err(CompileError::UnsupportedSyntax(format!(
                                    "'{}::{}' is not a struct enum variant",
                                    path[0].name, path[1].name
                                )));
                            };
                            let jump = self.emit_variant_check(val_slot, &path[1].name, line)?;
                            fail_jumps.push(jump);
                            for (field_name, pattern) in fields {
                                if !field_names.iter().any(|name| name == &field_name.name) {
                                    return Err(CompileError::UnsupportedSyntax(format!(
                                        "enum variant '{}::{}' has no field '{}'",
                                        path[0].name, path[1].name, field_name.name
                                    )));
                                }
                                self.bind_match_payload(val_slot, &field_name.name, pattern, line)?;
                            }
                        }
                        PatternKind::Tuple(_) | PatternKind::Or(_) => {
                            return Err(CompileError::UnsupportedSyntax(
                                "tuple and or-patterns are not yet supported in match arms".into(),
                            ));
                        }
                    }

                    self.compile_expr(&arm.body)?;

                    let binding_count = self.locals.len() - arm_locals;
                    for _ in 0..binding_count {
                        self.emit_op(OpCode::Swap, line);
                        self.emit_op(OpCode::Pop, line);
                    }
                    let end_jump = self.chunk.code.len();
                    self.emit_op(OpCode::Jump(0), line);
                    end_jumps.push(end_jump);

                    let next_target = self.chunk.code.len();
                    for jump in fail_jumps {
                        self.chunk.code[jump] = OpCode::JumpIfFalse(next_target);
                    }
                    self.locals.truncate(arm_locals);

                    if irrefutable {
                        break;
                    }
                }

                // No arm matched: yield nil.
                self.emit_op(OpCode::Nil, line);
                let end_target = self.chunk.code.len();
                for jump in end_jumps {
                    self.chunk.code[jump] = OpCode::Jump(end_target);
                }

                // Stack is [.., __match_val, result]; drop the matched value.
                self.emit_op(OpCode::Swap, line);
                self.emit_op(OpCode::Pop, line);
                self.locals.truncate(base_locals - 1);
                self.scope_depth -= 1;
            }
            ExprKind::Sizeof(ty) => {
                let (size, _) = type_layout(ty);
                #[allow(clippy::cast_possible_wrap)]
                self.emit_constant(Value::Int(size as i64), line)?;
            }
            ExprKind::Alignof(ty) => {
                let (_, align) = type_layout(ty);
                #[allow(clippy::cast_possible_wrap)]
                self.emit_constant(Value::Int(align as i64), line)?;
            }
            ExprKind::Cast { expr, target_type } => {
                self.compile_expr(expr)?;
                self.emit_op(OpCode::Cast(cast_kind(target_type)), line);
            }
            other => {
                return Err(CompileError::UnsupportedSyntax(format!("{other:?}")));
            }
        }
        Ok(())
    }

    /// Compiles a block of statements.
    pub fn compile_block(&mut self, block: &Block) -> Result<(), CompileError> {
        let line = 1;
        self.begin_scope();
        let stmt_count = block.statements.len();
        if stmt_count == 0 {
            self.emit_op(OpCode::Nil, line);
        } else {
            for (i, stmt) in block.statements.iter().enumerate() {
                if i == stmt_count - 1 {
                    // Last statement in block provides block value if it is an Expr
                    if let StmtKind::Expr(expr) = &stmt.kind {
                        self.compile_expr(expr)?;
                    } else {
                        self.compile_stmt(stmt)?;
                        self.emit_op(OpCode::Nil, line);
                    }
                } else {
                    self.compile_stmt(stmt)?;
                }
            }
        }
        self.end_scope_preserving_value(line);
        Ok(())
    }

    /// Finishes function compilation and returns the `CompiledFunction`.
    pub fn finish(mut self) -> CompiledFunction {
        // Guarantee return at end of function. The block value (or `nil` for a
        // statement-terminated block) is already on the stack.
        if !matches!(self.chunk.code.last(), Some(OpCode::Return)) {
            self.emit_op(OpCode::Return, 1);
        }

        CompiledFunction {
            name: self.name,
            arity: self.arity,
            chunk: self.chunk,
            is_unsafe: self.is_unsafe,
        }
    }
}

/// Main Bytecode Compiler managing whole-program translation.
#[derive(Debug, Default)]
pub struct BytecodeCompiler;

impl BytecodeCompiler {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Compiles an entire AST `Program` into a top-level executable function.
    pub fn compile(&mut self, program: &Program) -> Result<Rc<CompiledFunction>, CompileError> {
        Self::compile_program(program, false)
    }

    /// Compiles a single interactive REPL chunk.
    ///
    /// Unlike [`Self::compile`], the value of a trailing expression statement is
    /// kept as the chunk result (so the REPL can print it) and a `main`
    /// function is never invoked automatically.
    pub fn compile_repl(
        &mut self,
        program: &Program,
    ) -> Result<Rc<CompiledFunction>, CompileError> {
        Self::compile_program(program, true)
    }

    /// Shared implementation for script and REPL compilation.
    fn compile_program(
        program: &Program,
        repl_mode: bool,
    ) -> Result<Rc<CompiledFunction>, CompileError> {
        let types = Rc::new(ProgramTypes::collect(program));
        let mut script_compiler = FunctionCompiler::new("<script>", 0, false);
        script_compiler.types = Rc::clone(&types);
        let line = 1;

        // Pass 1: Compile all free functions and impl methods, then expose
        // them as globals. Methods are registered as `Type::method`.
        for item in &program.items {
            match &item.kind {
                ItemKind::Function(func_decl) => {
                    let compiled_fn = Self::compile_function(func_decl, &types)?;
                    let f_const =
                        script_compiler.add_constant(Value::Function(Rc::new(compiled_fn)))?;
                    let name_const =
                        script_compiler.add_constant(Value::from(func_decl.name.name.clone()))?;

                    script_compiler.emit_op(OpCode::Constant(f_const), line);
                    script_compiler.emit_op(OpCode::DefineGlobal(name_const), line);
                }
                ItemKind::Impl(impl_decl) => {
                    let type_name = type_name_of(&impl_decl.target_type).ok_or_else(|| {
                        CompileError::UnsupportedSyntax(
                            "impl blocks require a named target type".into(),
                        )
                    })?;
                    let provided: HashSet<String> = impl_decl
                        .methods
                        .iter()
                        .map(|method| method.name.name.clone())
                        .collect();

                    for method in &impl_decl.methods {
                        let compiled = Self::compile_method(method, &type_name, &types)?;
                        let f_const =
                            script_compiler.add_constant(Value::Function(Rc::new(compiled)))?;
                        let method_name = format!("{type_name}::{}", method.name.name);
                        let name_const = script_compiler.add_constant(Value::from(method_name))?;
                        script_compiler.emit_op(OpCode::Constant(f_const), line);
                        script_compiler.emit_op(OpCode::DefineGlobal(name_const), line);
                    }

                    // Compile trait default implementations that the impl
                    // block did not override, under the concrete target type.
                    if let Some(trait_ident) = &impl_decl.trait_name {
                        if let Some(defaults) = types.trait_defaults.get(&trait_ident.name) {
                            for (name, method) in defaults {
                                if provided.contains(name) {
                                    continue;
                                }
                                let compiled = Self::compile_method(method, &type_name, &types)?;
                                let f_const = script_compiler
                                    .add_constant(Value::Function(Rc::new(compiled)))?;
                                let method_name = format!("{type_name}::{name}");
                                let name_const =
                                    script_compiler.add_constant(Value::from(method_name))?;
                                script_compiler.emit_op(OpCode::Constant(f_const), line);
                                script_compiler.emit_op(OpCode::DefineGlobal(name_const), line);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Pass 2: Compile top-level statements. In REPL mode the final
        // expression statement becomes the chunk result instead of being
        // discarded.
        let stmt_count = program.statements.len();
        let mut has_result = false;

        for (i, stmt) in program.statements.iter().enumerate() {
            if repl_mode && i + 1 == stmt_count {
                if let StmtKind::Expr(expr) = &stmt.kind {
                    script_compiler.compile_expr(expr)?;
                    has_result = true;
                    break;
                }
            }
            script_compiler.compile_stmt(stmt)?;
        }

        if repl_mode {
            if !has_result {
                script_compiler.emit_op(OpCode::Nil, line);
            }
            script_compiler.emit_op(OpCode::Return, line);
            return Ok(Rc::new(script_compiler.finish()));
        }

        // Pass 3: If a `main` function is defined and not explicitly called, invoke it
        let has_main = program.items.iter().any(|item| {
            if let ItemKind::Function(f) = &item.kind {
                f.name.name == "main"
            } else {
                false
            }
        });

        if has_main && program.statements.is_empty() {
            let main_idx = script_compiler.add_constant(Value::from("main".to_string()))?;
            script_compiler.emit_op(OpCode::GetGlobal(main_idx), line);
            script_compiler.emit_op(OpCode::Call(0), line);
            script_compiler.emit_op(OpCode::Return, line);
        } else {
            script_compiler.emit_op(OpCode::Nil, line);
            script_compiler.emit_op(OpCode::Return, line);
        }

        Ok(Rc::new(script_compiler.finish()))
    }

    /// Compiles a function declaration into a `CompiledFunction`.
    fn compile_function(
        decl: &FunctionDecl,
        types: &Rc<ProgramTypes>,
    ) -> Result<CompiledFunction, CompileError> {
        let mut compiler =
            FunctionCompiler::new(decl.name.name.clone(), decl.params.len(), decl.is_unsafe);
        compiler.types = Rc::clone(types);

        // Parameters populate slots 1..=arity
        for param in &decl.params {
            compiler.add_local(param.name.name.clone(), false)?;
        }

        compiler.compile_block(&decl.body)?;

        Ok(compiler.finish())
    }

    /// Compiles an `impl` method under the name `Type::method`.
    fn compile_method(
        decl: &FunctionDecl,
        type_name: &str,
        types: &Rc<ProgramTypes>,
    ) -> Result<CompiledFunction, CompileError> {
        let mut compiler = FunctionCompiler::new(
            format!("{type_name}::{}", decl.name.name),
            decl.params.len(),
            decl.is_unsafe,
        );
        compiler.types = Rc::clone(types);

        for param in &decl.params {
            compiler.add_local(param.name.name.clone(), false)?;
        }

        compiler.compile_block(&decl.body)?;

        Ok(compiler.finish())
    }
}

/// Extracts the nominal type name from an impl target type.
fn type_name_of(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Named(ident) => Some(ident.name.clone()),
        TypeExprKind::Generic { name, .. } => Some(name.name.clone()),
        _ => None,
    }
}

/// Maps a target type expression to the runtime conversion category used by
/// `OpCode::Cast`.
fn cast_kind(ty: &TypeExpr) -> CastKind {
    match &ty.kind {
        TypeExprKind::Named(ident) => match ident.name.as_str() {
            "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64"
            | "u128" | "usize" | "int" | "uint" | "byte" => CastKind::Int,
            "f32" | "f64" | "float" => CastKind::Float,
            "bool" => CastKind::Bool,
            _ => CastKind::String,
        },
        TypeExprKind::Pointer { .. } | TypeExprKind::Reference { .. } => CastKind::Pointer,
        TypeExprKind::Optional(inner) => cast_kind(inner),
        TypeExprKind::Generic { .. }
        | TypeExprKind::Array { .. }
        | TypeExprKind::Tuple(_)
        | TypeExprKind::Function { .. }
        | TypeExprKind::Unit => CastKind::String,
    }
}

/// Rounds `value` up to the next multiple of `align`.
fn align_up(value: usize, align: usize) -> usize {
    let align = align.max(1);
    value.div_ceil(align) * align
}

/// Computes the `(size, alignment)` of a type in bytes for the simulated
/// 64-bit target used by the VM.
fn type_layout(ty: &TypeExpr) -> (usize, usize) {
    match &ty.kind {
        TypeExprKind::Named(ident) => match ident.name.as_str() {
            "bool" | "i8" | "u8" | "byte" => (1, 1),
            "i16" | "u16" => (2, 2),
            "i32" | "u32" | "f32" | "char" => (4, 4),
            "i128" | "u128" => (16, 16),
            "string" | "str" => (16, 8),
            // `i64`, `u64`, `isize`, `usize`, floats and unresolved names all
            // occupy a single machine word on the simulated 64-bit target.
            _ => (8, 8),
        },
        TypeExprKind::Pointer { .. }
        | TypeExprKind::Reference { .. }
        | TypeExprKind::Function { .. } => (8, 8),
        TypeExprKind::Optional(inner) => {
            let (inner_size, inner_align) = type_layout(inner);
            (align_up(inner_size, 8) + 8, inner_align.max(8))
        }
        TypeExprKind::Array { element, size } => {
            let (elem_size, elem_align) = type_layout(element);
            (elem_size * size.unwrap_or(1), elem_align)
        }
        TypeExprKind::Tuple(types) => {
            let mut size = 0;
            let mut align = 1;
            for element in types {
                let (elem_size, elem_align) = type_layout(element);
                size = align_up(size, elem_align) + elem_size;
                align = align.max(elem_align);
            }
            (align_up(size, align), align)
        }
        TypeExprKind::Generic { name, .. } => match name.name.as_str() {
            "Option" | "Array" => (16, 8),
            _ => (8, 8),
        },
        TypeExprKind::Unit => (0, 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::Vm;
    use aurora_ast::ast::Ident;
    use aurora_ast::span::Span;

    #[test]
    fn test_compile_and_execute_simple_addition() {
        let mut compiler = BytecodeCompiler::new();
        let dummy_span = Span::new(0, 0);

        // let x = 10; let y = 32; x + y
        let program = Program {
            items: vec![],
            statements: vec![
                Stmt::new(
                    StmtKind::Let {
                        name: Ident::new("x", dummy_span),
                        type_annotation: None,
                        initializer: Some(Expr::new(
                            ExprKind::Literal(Literal::Int(10)),
                            dummy_span,
                        )),
                        is_mutable: false,
                    },
                    dummy_span,
                ),
                Stmt::new(
                    StmtKind::Let {
                        name: Ident::new("y", dummy_span),
                        type_annotation: None,
                        initializer: Some(Expr::new(
                            ExprKind::Literal(Literal::Int(32)),
                            dummy_span,
                        )),
                        is_mutable: false,
                    },
                    dummy_span,
                ),
            ],
        };

        let compiled = compiler.compile(&program).unwrap();
        let mut vm = Vm::new();
        let result = vm.run_main(compiled).unwrap();
        assert_eq!(result, Value::Nil);
        assert_eq!(vm.globals.get("x"), Some(&Value::Int(10)));
        assert_eq!(vm.globals.get("y"), Some(&Value::Int(32)));
    }

    #[test]
    fn test_compile_repl_returns_trailing_expression() {
        let mut compiler = BytecodeCompiler::new();
        let dummy_span = Span::new(0, 0);

        // let x = 10; x + 32
        let program = Program {
            items: vec![],
            statements: vec![
                Stmt::new(
                    StmtKind::Let {
                        name: Ident::new("x", dummy_span),
                        type_annotation: None,
                        initializer: Some(Expr::new(
                            ExprKind::Literal(Literal::Int(10)),
                            dummy_span,
                        )),
                        is_mutable: false,
                    },
                    dummy_span,
                ),
                Stmt::new(
                    StmtKind::Expr(Expr::new(
                        ExprKind::Binary {
                            op: BinaryOp::Add,
                            left: Box::new(Expr::new(
                                ExprKind::Variable(Ident::new("x", dummy_span)),
                                dummy_span,
                            )),
                            right: Box::new(Expr::new(
                                ExprKind::Literal(Literal::Int(32)),
                                dummy_span,
                            )),
                        },
                        dummy_span,
                    )),
                    dummy_span,
                ),
            ],
        };

        let compiled = compiler.compile_repl(&program).unwrap();
        let mut vm = Vm::new();
        let result = vm.run_main(compiled).unwrap();
        assert_eq!(result, Value::Int(42));
    }
}
