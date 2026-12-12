//! Semantic analysis and type checker implementation for Aurora.

use crate::error::SemanticError;
use crate::symbol::{Symbol, SymbolKind, SymbolTable};
use crate::types::Type;
use aurora_ast::{
    BinaryOp, Block, EnumVariantKind, Expr, ExprKind, FunctionDecl, Item, ItemKind, Literal,
    MatchArm, Pattern, PatternKind, Program, Stmt, StmtKind, TypeExpr, TypeExprKind, TypeParam,
    UnaryOp,
};
use std::collections::{HashMap, HashSet};

/// Signature of a method declared by a trait.
#[derive(Debug, Clone)]
struct TraitMethod {
    name: String,
    params: Vec<Type>,
    return_type: Type,
    is_unsafe: bool,
    /// `true` when the trait supplies a default implementation body.
    has_body: bool,
}

/// Metadata collected for a trait declaration.
#[derive(Debug, Clone)]
struct TraitInfo {
    type_params: Vec<String>,
    methods: Vec<TraitMethod>,
}

/// Semantic analyzer that validates types, scoping, mutability, and safety rules.
#[derive(Debug, Clone)]
pub struct SemanticAnalyzer {
    symbol_table: SymbolTable,
    struct_defs: HashMap<String, Vec<(String, Type)>>,
    /// Generic parameter names for each struct, in declaration order.
    struct_params: HashMap<String, Vec<String>>,
    /// Raw field type syntax, used to instantiate generic structs.
    struct_field_asts: HashMap<String, Vec<(String, TypeExpr)>>,
    enum_defs: HashMap<String, Vec<(String, Vec<Type>)>>,
    /// Generic parameter names for each enum, in declaration order.
    enum_params: HashMap<String, Vec<String>>,
    /// Raw variant syntax, used to instantiate generic enums.
    enum_variant_asts: HashMap<String, Vec<(String, EnumVariantKind)>>,
    /// Traits declared in the program, keyed by name.
    trait_defs: HashMap<String, TraitInfo>,
    /// `trait name -> set of types` that implement it.
    trait_impls: HashMap<String, HashSet<String>>,
    /// Methods declared in `impl` blocks, keyed by target type and method name.
    methods: HashMap<String, HashMap<String, Type>>,
    /// Type parameters active while resolving a declaration (treated as unknown).
    active_type_params: Vec<String>,
    current_return_type: Option<Type>,
    unsafe_depth: usize,
    errors: Vec<SemanticError>,
}

impl Default for SemanticAnalyzer {
    fn default() -> Self {
        Self {
            symbol_table: SymbolTable::new(),
            struct_defs: HashMap::new(),
            struct_params: HashMap::new(),
            struct_field_asts: HashMap::new(),
            enum_defs: HashMap::new(),
            enum_params: HashMap::new(),
            enum_variant_asts: HashMap::new(),
            trait_defs: HashMap::new(),
            trait_impls: HashMap::new(),
            methods: HashMap::new(),
            active_type_params: Vec::new(),
            current_return_type: None,
            unsafe_depth: 0,
            errors: Vec::new(),
        }
    }
}

impl SemanticAnalyzer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a slice of all accumulated semantic errors.
    #[must_use]
    pub fn errors(&self) -> &[SemanticError] {
        &self.errors
    }

    /// Consumes the analyzer and returns all collected semantic errors.
    #[must_use]
    pub fn into_errors(self) -> Vec<SemanticError> {
        self.errors
    }

    /// Performs full 2-pass semantic analysis on a Program AST.
    ///
    /// The analyzer can be reused across calls (for example by an interactive
    /// REPL): previously declared symbols stay visible and any errors collected
    /// by an earlier run are discarded at the start of the new analysis.
    pub fn analyze_program(&mut self, program: &Program) -> Result<(), Vec<SemanticError>> {
        self.errors.clear();

        // Pass 1a: Collect nominal struct/enum declarations first so type
        // parameters, fields, methods, and trait signatures can resolve them.
        for item in &program.items {
            if matches!(
                item.kind,
                ItemKind::Struct(_) | ItemKind::Enum(_) | ItemKind::TypeAlias(_)
            ) {
                self.collect_declaration(item);
            }
        }

        // Pass 1b: Collect trait declarations once all nominal types are known.
        for item in &program.items {
            if matches!(item.kind, ItemKind::Trait(_)) {
                self.collect_declaration(item);
            }
        }

        // Pass 1c: Collect functions, impl methods, and foreign declarations.
        for item in &program.items {
            if !matches!(
                item.kind,
                ItemKind::Struct(_)
                    | ItemKind::Enum(_)
                    | ItemKind::TypeAlias(_)
                    | ItemKind::Trait(_)
            ) {
                self.collect_declaration(item);
            }
        }

        // Pass 2: Type check item bodies
        for item in &program.items {
            self.check_item_body(item);
        }

        // Pass 2b: Type check top-level statements
        for stmt in &program.statements {
            self.check_stmt(stmt);
        }

        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(self.errors.clone())
        }
    }

    // =========================================================================
    // Pass 1: Declaration Discovery
    // =========================================================================

    fn collect_declaration(&mut self, item: &Item) {
        match &item.kind {
            ItemKind::Struct(st) => {
                let params = type_param_names(&st.type_params);
                let old = std::mem::replace(&mut self.active_type_params, params.clone());
                let fields = st
                    .fields
                    .iter()
                    .map(|f| (f.name.name.clone(), self.resolve_type(&f.ty)))
                    .collect::<Vec<_>>();
                self.active_type_params = old;

                self.struct_defs
                    .insert(st.name.name.clone(), fields.clone());
                self.struct_params.insert(st.name.name.clone(), params);
                self.struct_field_asts.insert(
                    st.name.name.clone(),
                    st.fields
                        .iter()
                        .map(|f| (f.name.name.clone(), f.ty.clone()))
                        .collect(),
                );
                self.symbol_table.insert(Symbol {
                    name: st.name.name.clone(),
                    ty: Type::Struct {
                        name: st.name.name.clone(),
                        fields: fields.clone(),
                    },
                    kind: SymbolKind::Struct { fields },
                    is_mutable: false,
                    span: st.name.span,
                });
            }
            ItemKind::Enum(en) => {
                let params = type_param_names(&en.type_params);
                let old = std::mem::replace(&mut self.active_type_params, params.clone());
                let variants = en
                    .variants
                    .iter()
                    .map(|v| {
                        let types = match &v.kind {
                            EnumVariantKind::Unit => Vec::new(),
                            EnumVariantKind::Tuple(types) => {
                                types.iter().map(|ty| self.resolve_type(ty)).collect()
                            }
                            EnumVariantKind::Struct(fields) => {
                                fields.iter().map(|f| self.resolve_type(&f.ty)).collect()
                            }
                        };
                        (v.name.name.clone(), types)
                    })
                    .collect::<Vec<_>>();
                self.active_type_params = old;

                self.enum_defs
                    .insert(en.name.name.clone(), variants.clone());
                self.enum_params.insert(en.name.name.clone(), params);
                self.enum_variant_asts.insert(
                    en.name.name.clone(),
                    en.variants
                        .iter()
                        .map(|v| (v.name.name.clone(), v.kind.clone()))
                        .collect(),
                );
                self.symbol_table.insert(Symbol {
                    name: en.name.name.clone(),
                    ty: Type::Enum {
                        name: en.name.name.clone(),
                        variants: variants.clone(),
                    },
                    kind: SymbolKind::Enum { variants },
                    is_mutable: false,
                    span: en.name.span,
                });
            }
            ItemKind::Function(func) => {
                let old = std::mem::replace(
                    &mut self.active_type_params,
                    type_param_names(&func.type_params),
                );
                let params = func
                    .params
                    .iter()
                    .map(|p| self.resolve_type(&p.type_annotation))
                    .collect::<Vec<_>>();
                let return_type = func
                    .return_type
                    .as_ref()
                    .map_or(Type::Unit, |ty| self.resolve_type(ty));
                self.active_type_params = old;

                self.symbol_table.insert(Symbol::new_fn(
                    func.name.name.clone(),
                    params,
                    return_type,
                    func.is_unsafe,
                    func.name.span,
                ));
            }
            ItemKind::TypeAlias(ta) => {
                let target = Type::from_ast(&ta.target);
                self.symbol_table.insert(Symbol {
                    name: ta.name.name.clone(),
                    ty: target,
                    kind: SymbolKind::TypeAlias,
                    is_mutable: false,
                    span: ta.name.span,
                });
            }
            ItemKind::Trait(tr) => {
                let params = type_param_names(&tr.type_params);
                let mut trait_methods = Vec::new();
                let mut signatures = Vec::new();

                for method in &tr.methods {
                    let has_self = method
                        .params
                        .first()
                        .is_some_and(|param| param.name.name == "self");
                    let mut active = params.clone();
                    active.extend(type_param_names(&method.type_params));
                    let old = std::mem::replace(&mut self.active_type_params, active);

                    let param_types = method
                        .params
                        .iter()
                        .skip(usize::from(has_self))
                        .map(|p| self.resolve_type(&p.type_annotation))
                        .collect::<Vec<_>>();
                    let return_type = method
                        .return_type
                        .as_ref()
                        .map_or(Type::Unit, |ty| self.resolve_type(ty));
                    self.active_type_params = old;

                    trait_methods.push(TraitMethod {
                        name: method.name.name.clone(),
                        params: param_types.clone(),
                        return_type: return_type.clone(),
                        is_unsafe: method.is_unsafe,
                        has_body: method.has_body,
                    });
                    signatures.push((
                        method.name.name.clone(),
                        Type::Function {
                            params: param_types,
                            return_type: Box::new(return_type),
                            is_unsafe: method.is_unsafe,
                        },
                    ));
                }

                self.trait_defs.insert(
                    tr.name.name.clone(),
                    TraitInfo {
                        type_params: params,
                        methods: trait_methods,
                    },
                );
                let methods = self.methods.entry(tr.name.name.clone()).or_default();
                for (name, ty) in signatures {
                    methods.insert(name, ty);
                }
            }
            ItemKind::ExternBlock(block) => {
                // Foreign functions follow the C ABI and are inherently unsafe
                // to call: the host cannot guarantee their memory or type
                // contracts.
                for func in &block.functions {
                    let params = func
                        .params
                        .iter()
                        .map(|p| self.resolve_type(&p.type_annotation))
                        .collect::<Vec<_>>();
                    let return_type = func
                        .return_type
                        .as_ref()
                        .map_or(Type::Unit, |ty| self.resolve_type(ty));
                    self.symbol_table.insert(Symbol::new_fn(
                        func.name.name.clone(),
                        params,
                        return_type,
                        true,
                        func.name.span,
                    ));
                }
            }
            ItemKind::Use(_) => {
                // Imports are resolved by the runtime/module loader.
            }
            ItemKind::Impl(impl_decl) => {
                let Some(type_name) = impl_target_name(&impl_decl.target_type) else {
                    return;
                };
                let impl_params = type_param_names(&impl_decl.type_params);
                let mut provided: HashMap<String, Type> = HashMap::new();

                for method in &impl_decl.methods {
                    let has_self = method
                        .params
                        .first()
                        .is_some_and(|param| param.name.name == "self");
                    let mut active = impl_params.clone();
                    active.extend(type_param_names(&method.type_params));
                    let old = std::mem::replace(&mut self.active_type_params, active);

                    let param_types = method
                        .params
                        .iter()
                        .skip(usize::from(has_self))
                        .map(|p| self.resolve_type(&p.type_annotation))
                        .collect::<Vec<_>>();
                    let return_type = method
                        .return_type
                        .as_ref()
                        .map_or(Type::Unit, |ty| self.resolve_type(ty));
                    self.active_type_params = old;

                    provided.insert(
                        method.name.name.clone(),
                        Type::Function {
                            params: param_types,
                            return_type: Box::new(return_type),
                            is_unsafe: method.is_unsafe,
                        },
                    );
                }

                if let Some(trait_ident) = &impl_decl.trait_name {
                    match self.trait_defs.get(&trait_ident.name).cloned() {
                        None => {
                            self.errors.push(SemanticError::Custom {
                                message: format!("unknown trait '{}'", trait_ident.name),
                                span: trait_ident.span,
                            });
                        }
                        Some(trait_info) => {
                            if trait_info.type_params.len() != impl_decl.type_params.len() {
                                self.errors.push(SemanticError::ArityMismatch {
                                    expected: trait_info.type_params.len(),
                                    found: impl_decl.type_params.len(),
                                    span: impl_decl.target_type.span,
                                });
                            }
                            for trait_method in &trait_info.methods {
                                match provided.get(&trait_method.name) {
                                    Some(Type::Function {
                                        params,
                                        return_type,
                                        ..
                                    }) => {
                                        if params.len() != trait_method.params.len() {
                                            self.errors.push(SemanticError::ArityMismatch {
                                                expected: trait_method.params.len(),
                                                found: params.len(),
                                                span: impl_decl.target_type.span,
                                            });
                                            continue;
                                        }
                                        for (found, expected) in
                                            params.iter().zip(trait_method.params.iter())
                                        {
                                            if !self.can_assign(found, expected)
                                                && !self.can_assign(expected, found)
                                            {
                                                self.errors.push(SemanticError::TypeMismatch {
                                                    expected: expected.clone(),
                                                    found: found.clone(),
                                                    span: impl_decl.target_type.span,
                                                });
                                            }
                                        }
                                        if !self.can_assign(return_type, &trait_method.return_type)
                                            && !self
                                                .can_assign(&trait_method.return_type, return_type)
                                        {
                                            self.errors.push(SemanticError::TypeMismatch {
                                                expected: trait_method.return_type.clone(),
                                                found: (**return_type).clone(),
                                                span: impl_decl.target_type.span,
                                            });
                                        }
                                    }
                                    None => {
                                        if trait_method.has_body {
                                            // Use the trait's default implementation.
                                            provided.insert(
                                                trait_method.name.clone(),
                                                Type::Function {
                                                    params: trait_method.params.clone(),
                                                    return_type: Box::new(
                                                        trait_method.return_type.clone(),
                                                    ),
                                                    is_unsafe: trait_method.is_unsafe,
                                                },
                                            );
                                        } else {
                                            self.errors.push(SemanticError::Custom {
                                                message: format!(
                                                    "missing implementation of trait method '{}.{}' for type '{}'",
                                                    trait_ident.name,
                                                    trait_method.name,
                                                    type_name
                                                ),
                                                span: impl_decl.target_type.span,
                                            });
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            self.trait_impls
                                .entry(trait_ident.name.clone())
                                .or_default()
                                .insert(type_name.clone());
                        }
                    }
                }

                let methods = self.methods.entry(type_name).or_default();
                for (name, ty) in provided {
                    methods.insert(name, ty);
                }
            }
        }
    }

    /// Resolves a syntactic type, replacing bare custom names with the full
    /// struct, enum, or trait definition collected in pass 1.
    fn resolve_type(&self, ty: &TypeExpr) -> Type {
        match &ty.kind {
            TypeExprKind::Named(id) => {
                if id.name == "Self" || self.active_type_params.iter().any(|p| p == &id.name) {
                    return Type::Unknown;
                }
                match id.name.as_str() {
                    "i8" | "i16" | "i32" | "i64" | "int" | "i128" | "isize" | "u8" | "byte"
                    | "u16" | "u32" | "u64" | "uint" | "u128" | "usize" | "f32" | "f64"
                    | "float" | "bool" | "char" | "string" | "str" | "void" | "unit" | "auto" => {
                        Type::from_ast(ty)
                    }
                    name => {
                        if let Some(fields) = self.struct_defs.get(name) {
                            Type::Struct {
                                name: name.to_string(),
                                fields: fields.clone(),
                            }
                        } else if let Some(variants) = self.enum_defs.get(name) {
                            Type::Enum {
                                name: name.to_string(),
                                variants: variants.clone(),
                            }
                        } else if self.trait_defs.contains_key(name) {
                            Type::Trait {
                                name: name.to_string(),
                            }
                        } else {
                            Type::from_ast(ty)
                        }
                    }
                }
            }
            TypeExprKind::Generic { name, args } => {
                let resolved_args: Vec<Type> =
                    args.iter().map(|arg| self.resolve_type(arg)).collect();
                match name.name.as_str() {
                    "Option" if resolved_args.len() == 1 => {
                        Type::Optional(Box::new(resolved_args[0].clone()))
                    }
                    "Array" if resolved_args.len() == 1 => Type::Array {
                        element: Box::new(resolved_args[0].clone()),
                        size: None,
                    },
                    _ => self
                        .instantiate_struct(&name.name, &resolved_args)
                        .or_else(|| self.instantiate_enum(&name.name, &resolved_args))
                        .unwrap_or(Type::Unknown),
                }
            }
            TypeExprKind::Optional(inner) => Type::Optional(Box::new(self.resolve_type(inner))),
            TypeExprKind::Array { element, size } => Type::Array {
                element: Box::new(self.resolve_type(element)),
                size: *size,
            },
            TypeExprKind::Tuple(types) => {
                Type::Tuple(types.iter().map(|ty| self.resolve_type(ty)).collect())
            }
            TypeExprKind::Pointer { inner, is_mutable } => Type::Pointer {
                inner: Box::new(self.resolve_type(inner)),
                is_mutable: *is_mutable,
            },
            TypeExprKind::Reference { inner, is_mutable } => Type::Reference {
                inner: Box::new(self.resolve_type(inner)),
                is_mutable: *is_mutable,
            },
            TypeExprKind::Function {
                params,
                return_type,
            } => Type::Function {
                params: params.iter().map(|ty| self.resolve_type(ty)).collect(),
                return_type: Box::new(self.resolve_type(return_type)),
                is_unsafe: false,
            },
            TypeExprKind::Unit => Type::Unit,
        }
    }

    /// Instantiates a generic struct with the supplied type arguments.
    fn instantiate_struct(&self, name: &str, args: &[Type]) -> Option<Type> {
        let params = self.struct_params.get(name)?;
        let fields_ast = self.struct_field_asts.get(name)?;
        let subst: HashMap<String, Type> =
            params.iter().cloned().zip(args.iter().cloned()).collect();
        let fields = fields_ast
            .iter()
            .map(|(field, ty)| (field.clone(), substitute_ast(ty, &subst)))
            .collect();
        Some(Type::Struct {
            name: name.to_string(),
            fields,
        })
    }

    /// Instantiates a generic enum with the supplied type arguments.
    fn instantiate_enum(&self, name: &str, args: &[Type]) -> Option<Type> {
        let params = self.enum_params.get(name)?;
        let variants_ast = self.enum_variant_asts.get(name)?;
        let subst: HashMap<String, Type> =
            params.iter().cloned().zip(args.iter().cloned()).collect();
        let variants = variants_ast
            .iter()
            .map(|(variant, kind)| {
                let types = match kind {
                    EnumVariantKind::Unit => Vec::new(),
                    EnumVariantKind::Tuple(types) => {
                        types.iter().map(|ty| substitute_ast(ty, &subst)).collect()
                    }
                    EnumVariantKind::Struct(fields) => fields
                        .iter()
                        .map(|field| substitute_ast(&field.ty, &subst))
                        .collect(),
                };
                (variant.clone(), types)
            })
            .collect();
        Some(Type::Enum {
            name: name.to_string(),
            variants,
        })
    }

    /// Returns whether a value of `from` may be used where `to` is expected.
    ///
    /// In addition to the normal coercion rules this accepts a concrete type
    /// where a trait is expected when the type has a matching `impl`.
    fn can_assign(&self, from: &Type, to: &Type) -> bool {
        if from.can_coerce_to(to) {
            return true;
        }
        if let Type::Trait { name: trait_name } = to {
            match from {
                Type::Trait { name } => return name == trait_name,
                Type::Struct { name, .. } | Type::Enum { name, .. } => {
                    return self
                        .trait_impls
                        .get(trait_name)
                        .is_some_and(|impls| impls.contains(name));
                }
                _ => {}
            }
        }
        false
    }

    // =========================================================================
    // Pass 2: Type and Safety Checking
    // =========================================================================
    fn check_item_body(&mut self, item: &Item) {
        match &item.kind {
            ItemKind::Function(func) => self.check_function(func),
            ItemKind::Impl(impl_decl) => {
                let old = std::mem::replace(
                    &mut self.active_type_params,
                    type_param_names(&impl_decl.type_params),
                );
                for method in &impl_decl.methods {
                    if method.has_body {
                        self.check_function(method);
                    }
                }
                self.active_type_params = old;
            }
            ItemKind::Trait(tr) => {
                let old = std::mem::replace(
                    &mut self.active_type_params,
                    type_param_names(&tr.type_params),
                );
                // Only default implementations have a body to check.
                for method in &tr.methods {
                    if method.has_body {
                        self.check_function(method);
                    }
                }
                self.active_type_params = old;
            }
            _ => {}
        }
    }

    fn check_function(&mut self, func: &FunctionDecl) {
        let mut active = self.active_type_params.clone();
        active.extend(type_param_names(&func.type_params));
        let old_active = std::mem::replace(&mut self.active_type_params, active);

        let return_type = func
            .return_type
            .as_ref()
            .map_or(Type::Unit, |ty| self.resolve_type(ty));

        let old_return_type = self.current_return_type.replace(return_type.clone());
        let old_unsafe = self.unsafe_depth;
        if func.is_unsafe {
            self.unsafe_depth += 1;
        }

        self.symbol_table.enter_scope();

        // Register parameters in function scope
        for param in &func.params {
            let pty = self.resolve_type(&param.type_annotation);
            self.symbol_table.insert(Symbol::new_var(
                param.name.name.clone(),
                pty,
                false,
                param.name.span,
            ));
        }

        // Check body
        self.check_block(&func.body);

        self.symbol_table.exit_scope();
        self.unsafe_depth = old_unsafe;
        self.current_return_type = old_return_type;
        self.active_type_params = old_active;
    }

    fn check_block(&mut self, block: &Block) -> Type {
        self.symbol_table.enter_scope();
        let mut last_type = Type::Unit;

        for stmt in &block.statements {
            last_type = self.check_stmt(stmt);
        }

        self.symbol_table.exit_scope();
        last_type
    }

    fn check_stmt(&mut self, stmt: &Stmt) -> Type {
        match &stmt.kind {
            StmtKind::Expr(expr) => self.check_expr(expr),
            StmtKind::Let {
                name,
                type_annotation,
                initializer,
                is_mutable,
            } => {
                let declared_type = type_annotation.as_ref().map(|ty| self.resolve_type(ty));
                let init_type = initializer.as_ref().map(|e| self.check_expr(e));

                let final_type = match (declared_type, init_type) {
                    (Some(expected), Some(actual)) => {
                        if !self.can_assign(&actual, &expected) {
                            self.errors.push(SemanticError::TypeMismatch {
                                expected: expected.clone(),
                                found: actual,
                                span: name.span,
                            });
                        }
                        expected
                    }
                    (Some(expected), None) => expected,
                    (None, Some(actual)) => actual,
                    (None, None) => Type::Unknown,
                };

                self.symbol_table.insert(Symbol::new_var(
                    name.name.clone(),
                    final_type,
                    *is_mutable,
                    name.span,
                ));
                Type::Unit
            }
            StmtKind::Const {
                name,
                type_annotation,
                initializer,
            } => {
                let declared_type = type_annotation.as_ref().map(|ty| self.resolve_type(ty));
                let actual = self.check_expr(initializer);

                let final_type = match declared_type {
                    Some(expected) => {
                        if !self.can_assign(&actual, &expected) {
                            self.errors.push(SemanticError::TypeMismatch {
                                expected: expected.clone(),
                                found: actual,
                                span: name.span,
                            });
                        }
                        expected
                    }
                    None => actual,
                };

                self.symbol_table.insert(Symbol::new_const(
                    name.name.clone(),
                    final_type,
                    name.span,
                ));
                Type::Unit
            }
            StmtKind::Return(expr) => {
                let actual = expr.as_ref().map_or(Type::Unit, |e| self.check_expr(e));

                if let Some(expected) = &self.current_return_type {
                    if !self.can_assign(&actual, expected) {
                        self.errors.push(SemanticError::TypeMismatch {
                            expected: expected.clone(),
                            found: actual,
                            span: stmt.span,
                        });
                    }
                }
                Type::Never
            }
            StmtKind::Item(item) => {
                self.collect_declaration(item);
                self.check_item_body(item);
                Type::Unit
            }
        }
    }

    /// Evaluates and type-checks an expression, returning its inferred or verified Type.
    pub fn check_expr(&mut self, expr: &Expr) -> Type {
        match &expr.kind {
            ExprKind::Literal(lit) => match lit {
                Literal::Int(_) => Type::I64,
                Literal::Float(_) => Type::F64,
                Literal::String(_) | Literal::RawString(_) => Type::String,
                Literal::Char(_) => Type::Char,
                Literal::Bool(_) => Type::Bool,
                Literal::Nil => Type::Optional(Box::new(Type::Unknown)),
            },
            ExprKind::Variable(ident) => {
                if let Some(sym) = self.symbol_table.lookup(&ident.name) {
                    sym.ty.clone()
                } else {
                    self.errors.push(SemanticError::UndefinedVariable {
                        name: ident.name.clone(),
                        span: ident.span,
                    });
                    Type::Unknown
                }
            }
            ExprKind::Path(path) => {
                // Unit enum variants (`Shape.Empty`) and enum constructors
                // (`Shape.Circle`) are not variables.
                if path.len() >= 2 {
                    if let Some(variants) = self.enum_defs.get(&path[0].name) {
                        if variants.iter().any(|(name, _)| name == &path[1].name) {
                            return Type::Enum {
                                name: path[0].name.clone(),
                                variants: variants.clone(),
                            };
                        }
                    }
                }
                if let Some(first) = path.first() {
                    if let Some(sym) = self.symbol_table.lookup(&first.name) {
                        sym.ty.clone()
                    } else {
                        self.errors.push(SemanticError::UndefinedVariable {
                            name: first.name.clone(),
                            span: first.span,
                        });
                        Type::Unknown
                    }
                } else {
                    Type::Unknown
                }
            }
            ExprKind::Binary { op, left, right } => {
                // Pipeline operator: left |> right
                if *op == BinaryOp::Pipe {
                    return self.check_pipeline(left, right, expr.span);
                }

                let left_ty = self.check_expr(left);
                let right_ty = self.check_expr(right);

                match op {
                    BinaryOp::Add
                    | BinaryOp::Sub
                    | BinaryOp::Mul
                    | BinaryOp::Div
                    | BinaryOp::Mod
                    | BinaryOp::Power => {
                        // Dynamically typed standard-library calls yield `Unknown`;
                        // defer the operator check to runtime instead of erroring.
                        if left_ty == Type::Unknown || right_ty == Type::Unknown {
                            return Type::Unknown;
                        }

                        // String concatenation with '+'
                        if *op == BinaryOp::Add
                            && (left_ty == Type::String || right_ty == Type::String)
                        {
                            return Type::String;
                        }

                        if left_ty.is_numeric() && right_ty.is_numeric() {
                            if left_ty == right_ty {
                                left_ty
                            } else if left_ty.is_float() || right_ty.is_float() {
                                Type::F64
                            } else {
                                Type::I64
                            }
                        } else {
                            self.errors.push(SemanticError::InvalidBinaryOp {
                                op: *op,
                                left: left_ty,
                                right: right_ty,
                                span: expr.span,
                            });
                            Type::Unknown
                        }
                    }
                    BinaryOp::Eq | BinaryOp::NotEq => {
                        if left_ty != Type::Unknown
                            && right_ty != Type::Unknown
                            && !left_ty.can_coerce_to(&right_ty)
                            && !right_ty.can_coerce_to(&left_ty)
                        {
                            self.errors.push(SemanticError::TypeMismatch {
                                expected: left_ty,
                                found: right_ty,
                                span: expr.span,
                            });
                        }
                        Type::Bool
                    }
                    BinaryOp::Lt | BinaryOp::LtEq | BinaryOp::Gt | BinaryOp::GtEq => {
                        if left_ty != Type::Unknown
                            && right_ty != Type::Unknown
                            && (!left_ty.is_numeric() || !right_ty.is_numeric())
                        {
                            self.errors.push(SemanticError::InvalidBinaryOp {
                                op: *op,
                                left: left_ty,
                                right: right_ty,
                                span: expr.span,
                            });
                        }
                        Type::Bool
                    }
                    BinaryOp::And | BinaryOp::Or => {
                        if left_ty != Type::Unknown
                            && right_ty != Type::Unknown
                            && (left_ty != Type::Bool || right_ty != Type::Bool)
                        {
                            self.errors.push(SemanticError::InvalidBinaryOp {
                                op: *op,
                                left: left_ty,
                                right: right_ty,
                                span: expr.span,
                            });
                        }
                        Type::Bool
                    }
                    BinaryOp::BitAnd
                    | BinaryOp::BitOr
                    | BinaryOp::BitXor
                    | BinaryOp::Shl
                    | BinaryOp::Shr => {
                        if left_ty != Type::Unknown
                            && right_ty != Type::Unknown
                            && (!left_ty.is_integer() || !right_ty.is_integer())
                        {
                            self.errors.push(SemanticError::InvalidBinaryOp {
                                op: *op,
                                left: left_ty.clone(),
                                right: right_ty,
                                span: expr.span,
                            });
                        }
                        left_ty
                    }
                    BinaryOp::NullCoalesce => {
                        if let Type::Optional(inner) = left_ty {
                            if right_ty.can_coerce_to(&inner) {
                                *inner
                            } else {
                                self.errors.push(SemanticError::TypeMismatch {
                                    expected: *inner,
                                    found: right_ty,
                                    span: expr.span,
                                });
                                Type::Unknown
                            }
                        } else {
                            left_ty
                        }
                    }
                    BinaryOp::Pipe => unreachable!(),
                }
            }
            ExprKind::Unary { op, operand } => {
                let op_ty = self.check_expr(operand);
                match op {
                    UnaryOp::Neg => {
                        if !op_ty.is_numeric() {
                            self.errors.push(SemanticError::InvalidUnaryOp {
                                op: *op,
                                operand: op_ty.clone(),
                                span: expr.span,
                            });
                        }
                        op_ty
                    }
                    UnaryOp::Not => {
                        if op_ty != Type::Bool {
                            self.errors.push(SemanticError::InvalidUnaryOp {
                                op: *op,
                                operand: op_ty,
                                span: expr.span,
                            });
                        }
                        Type::Bool
                    }
                    UnaryOp::BitNot => {
                        if !op_ty.is_integer() {
                            self.errors.push(SemanticError::InvalidUnaryOp {
                                op: *op,
                                operand: op_ty.clone(),
                                span: expr.span,
                            });
                        }
                        op_ty
                    }
                    UnaryOp::Deref => {
                        // Raw pointer dereferencing requires unsafe!
                        if self.unsafe_depth == 0 {
                            self.errors.push(SemanticError::UnsafeRequired {
                                operation: "dereference of raw pointer".into(),
                                span: expr.span,
                            });
                        }

                        match op_ty {
                            Type::Pointer { inner, .. } | Type::Reference { inner, .. } => *inner,
                            _ => {
                                self.errors.push(SemanticError::InvalidUnaryOp {
                                    op: *op,
                                    operand: op_ty,
                                    span: expr.span,
                                });
                                Type::Unknown
                            }
                        }
                    }
                    UnaryOp::AddressOfMut => {
                        if let ExprKind::Variable(ident) = &operand.kind {
                            if let Some(sym) = self.symbol_table.lookup(&ident.name) {
                                if !sym.is_mutable {
                                    self.errors.push(SemanticError::Custom {
                                        message: format!(
                                            "cannot take a mutable reference to immutable variable '{}'",
                                            ident.name
                                        ),
                                        span: ident.span,
                                    });
                                }
                            }
                        }
                        Type::Pointer {
                            inner: Box::new(op_ty),
                            is_mutable: true,
                        }
                    }
                    UnaryOp::AddressOf => Type::Pointer {
                        inner: Box::new(op_ty),
                        is_mutable: false,
                    },
                }
            }
            ExprKind::Assignment {
                target,
                op: _,
                value,
            } => {
                // Mutability check: if target is a variable, it MUST be declared as mutable
                if let ExprKind::Variable(ident) = &target.kind {
                    if let Some(sym) = self.symbol_table.lookup(&ident.name) {
                        if !sym.is_mutable {
                            self.errors.push(SemanticError::CannotAssignImmutable {
                                name: ident.name.clone(),
                                span: ident.span,
                            });
                        }
                    }
                } else if let ExprKind::Unary {
                    op: UnaryOp::Deref, ..
                } = &target.kind
                {
                    if self.unsafe_depth == 0 {
                        self.errors.push(SemanticError::UnsafeRequired {
                            operation: "assignment through raw pointer dereference".into(),
                            span: target.span,
                        });
                    }
                }

                // Writing through an immutable raw pointer is rejected.
                if let ExprKind::Index {
                    target: indexed, ..
                } = &target.kind
                {
                    if let ExprKind::Variable(ident) = &indexed.kind {
                        if let Some(sym) = self.symbol_table.lookup(&ident.name) {
                            if matches!(
                                &sym.ty,
                                Type::Pointer {
                                    is_mutable: false,
                                    ..
                                }
                            ) {
                                self.errors.push(SemanticError::Custom {
                                    message: format!(
                                        "cannot write through immutable pointer '{}'",
                                        ident.name
                                    ),
                                    span: target.span,
                                });
                            }
                        }
                    }
                }

                let target_ty = self.check_expr(target);
                let value_ty = self.check_expr(value);

                if !self.can_assign(&value_ty, &target_ty) {
                    self.errors.push(SemanticError::TypeMismatch {
                        expected: target_ty,
                        found: value_ty,
                        span: expr.span,
                    });
                }
                Type::Unit
            }
            ExprKind::Call { callee, args } => {
                // `mem.*` intrinsics are provided by the runtime.
                if let Some((op, type_args)) = mem_call_parts(callee) {
                    for arg in args {
                        self.check_expr(&arg.value);
                    }
                    return if op == "alloc" {
                        let inner = type_args
                            .first()
                            .map_or(Type::Unknown, |ty| self.resolve_type(ty));
                        Type::Pointer {
                            inner: Box::new(inner),
                            is_mutable: true,
                        }
                    } else {
                        Type::Unit
                    };
                }

                // Runtime namespaces use a dot: `math.sqrt`, `cpu.arch`.
                if namespace_call_parts(callee).is_some() {
                    for arg in args {
                        self.check_expr(&arg.value);
                    }
                    return Type::Unknown;
                }

                // Built-in print/println/assert are special forms
                if let ExprKind::Variable(ident) = &callee.kind {
                    if ident.name == "println" || ident.name == "print" {
                        for arg in args {
                            self.check_expr(&arg.value);
                        }
                        return Type::Unit;
                    }
                    if ident.name == "assert" {
                        if args.is_empty() || args.len() > 2 {
                            self.errors.push(SemanticError::ArityMismatch {
                                expected: 1,
                                found: args.len(),
                                span: expr.span,
                            });
                        }
                        for arg in args {
                            self.check_expr(&arg.value);
                        }
                        return Type::Unit;
                    }
                    if ident.name == "assert_eq" {
                        if args.len() != 2 {
                            self.errors.push(SemanticError::ArityMismatch {
                                expected: 2,
                                found: args.len(),
                                span: expr.span,
                            });
                        }
                        for arg in args {
                            self.check_expr(&arg.value);
                        }
                        return Type::Unit;
                    }
                    if ident.name == "len" {
                        if args.len() != 1 {
                            self.errors.push(SemanticError::ArityMismatch {
                                expected: 1,
                                found: args.len(),
                                span: expr.span,
                            });
                        }
                        for arg in args {
                            self.check_expr(&arg.value);
                        }
                        return Type::I64;
                    }
                }

                // Method call: `receiver.method(args)`.
                if let ExprKind::MemberAccess { object, member } = &callee.kind {
                    let obj_ty = self.check_expr(object);
                    let type_name = match &obj_ty {
                        Type::Struct { name, .. }
                        | Type::Enum { name, .. }
                        | Type::Trait { name } => Some(name.clone()),
                        _ => None,
                    };
                    if let Some(type_name) = type_name {
                        let method = self
                            .methods
                            .get(&type_name)
                            .and_then(|methods| methods.get(&member.name))
                            .cloned();
                        if let Some(Type::Function {
                            params,
                            return_type,
                            is_unsafe,
                        }) = method
                        {
                            if is_unsafe && self.unsafe_depth == 0 {
                                self.errors.push(SemanticError::UnsafeRequired {
                                    operation: "call to unsafe method".into(),
                                    span: expr.span,
                                });
                            }
                            if args.len() != params.len() {
                                self.errors.push(SemanticError::ArityMismatch {
                                    expected: params.len(),
                                    found: args.len(),
                                    span: expr.span,
                                });
                            }
                            for (arg, param_ty) in args.iter().zip(params.iter()) {
                                let arg_ty = self.check_expr(&arg.value);
                                if !self.can_assign(&arg_ty, param_ty) {
                                    self.errors.push(SemanticError::TypeMismatch {
                                        expected: param_ty.clone(),
                                        found: arg_ty,
                                        span: arg.span,
                                    });
                                }
                            }
                            return *return_type;
                        }
                    }
                }

                // Tuple / unit enum variant construction: `Enum::Variant(args)`.
                if let ExprKind::Path(path) = &callee.kind {
                    if path.len() >= 2 {
                        let variants = self.enum_defs.get(&path[0].name).cloned();
                        if let Some(variants) = variants {
                            let payload = variants
                                .iter()
                                .find(|(name, _)| name == &path[1].name)
                                .map(|(_, payload)| payload.clone());
                            if let Some(payload) = payload {
                                if args.len() != payload.len() {
                                    self.errors.push(SemanticError::ArityMismatch {
                                        expected: payload.len(),
                                        found: args.len(),
                                        span: expr.span,
                                    });
                                }
                                for (arg, param_ty) in args.iter().zip(payload.iter()) {
                                    let arg_ty = self.check_expr(&arg.value);
                                    if !self.can_assign(&arg_ty, param_ty) {
                                        self.errors.push(SemanticError::TypeMismatch {
                                            expected: param_ty.clone(),
                                            found: arg_ty,
                                            span: arg.span,
                                        });
                                    }
                                }
                                return Type::Enum {
                                    name: path[0].name.clone(),
                                    variants,
                                };
                            }
                        }
                    }
                }

                let callee_ty = self.check_expr(callee);
                match callee_ty {
                    Type::Function {
                        params,
                        return_type,
                        is_unsafe,
                    } => {
                        if is_unsafe && self.unsafe_depth == 0 {
                            self.errors.push(SemanticError::UnsafeRequired {
                                operation: "call to unsafe function".into(),
                                span: expr.span,
                            });
                        }

                        if args.len() != params.len() {
                            self.errors.push(SemanticError::ArityMismatch {
                                expected: params.len(),
                                found: args.len(),
                                span: expr.span,
                            });
                        }

                        for (arg, param_ty) in args.iter().zip(params.iter()) {
                            let arg_ty = self.check_expr(&arg.value);
                            if !self.can_assign(&arg_ty, param_ty) {
                                self.errors.push(SemanticError::TypeMismatch {
                                    expected: param_ty.clone(),
                                    found: arg_ty,
                                    span: arg.span,
                                });
                            }
                        }
                        *return_type
                    }
                    Type::Unknown => {
                        // Still visit the arguments so undefined variables and
                        // nested type errors are reported for dynamic calls.
                        for arg in args {
                            self.check_expr(&arg.value);
                        }
                        Type::Unknown
                    }
                    other => {
                        self.errors.push(SemanticError::NotCallable {
                            ty: other,
                            span: callee.span,
                        });
                        Type::Unknown
                    }
                }
            }
            ExprKind::TypeApply { callee, .. } => self.check_expr(callee),
            ExprKind::MemberAccess { object, member } => {
                // Unit enum variants are written `Shape.Empty` and behave like
                // a value of the enum type.
                if let ExprKind::Variable(ident) = &object.kind {
                    if let Some(variants) = self.enum_defs.get(&ident.name) {
                        if let Some((_, payload)) =
                            variants.iter().find(|(name, _)| name == &member.name)
                        {
                            if payload.is_empty() {
                                return Type::Enum {
                                    name: ident.name.clone(),
                                    variants: variants.clone(),
                                };
                            }
                        }
                    }
                }

                let obj_ty = self.check_expr(object);
                match &obj_ty {
                    Type::Struct { name, fields } => {
                        let lookup_fields = if fields.is_empty() {
                            self.struct_defs.get(name)
                        } else {
                            Some(fields)
                        };

                        if let Some(f_list) = lookup_fields {
                            if let Some((_, fty)) = f_list.iter().find(|(n, _)| n == &member.name) {
                                return fty.clone();
                            }
                        }

                        self.errors.push(SemanticError::NoSuchField {
                            struct_name: name.clone(),
                            field_name: member.name.clone(),
                            span: member.span,
                        });
                        Type::Unknown
                    }
                    _ => Type::Unknown,
                }
            }
            ExprKind::Index { target, index } => {
                let target_ty = self.check_expr(target);
                let idx_ty = self.check_expr(index);

                if !idx_ty.is_integer() {
                    self.errors.push(SemanticError::TypeMismatch {
                        expected: Type::USize,
                        found: idx_ty,
                        span: index.span,
                    });
                }

                match target_ty {
                    Type::Array { element, .. } => *element,
                    Type::Pointer { inner, .. } | Type::Reference { inner, .. } => {
                        if self.unsafe_depth == 0 {
                            self.errors.push(SemanticError::UnsafeRequired {
                                operation: "pointer indexing".into(),
                                span: target.span,
                            });
                        }
                        *inner
                    }
                    Type::String => Type::Char,
                    _ => {
                        self.errors.push(SemanticError::CannotIndex {
                            target_type: target_ty,
                            span: target.span,
                        });
                        Type::Unknown
                    }
                }
            }
            ExprKind::Array(elements) => {
                if let Some(first) = elements.first() {
                    let elem_ty = self.check_expr(first);
                    for elem in &elements[1..] {
                        let ty = self.check_expr(elem);
                        if !self.can_assign(&ty, &elem_ty) {
                            self.errors.push(SemanticError::TypeMismatch {
                                expected: elem_ty.clone(),
                                found: ty,
                                span: elem.span,
                            });
                        }
                    }
                    Type::Array {
                        element: Box::new(elem_ty),
                        size: Some(elements.len()),
                    }
                } else {
                    Type::Array {
                        element: Box::new(Type::Unknown),
                        size: Some(0),
                    }
                }
            }
            ExprKind::Tuple(elements) => {
                let types = elements.iter().map(|e| self.check_expr(e)).collect();
                Type::Tuple(types)
            }
            ExprKind::StructLiteral { path, fields } => {
                let name = path.first().map_or_else(String::new, |id| id.name.clone());

                if path.len() >= 2 {
                    // Struct enum variant: `Enum::Variant { field: value }`.
                    let variants = self.enum_defs.get(&name).cloned();
                    if let Some(variants) = variants {
                        if variants.iter().any(|(variant, _)| variant == &path[1].name) {
                            for (_, value) in fields {
                                self.check_expr(value);
                            }
                            return Type::Enum { name, variants };
                        }
                    }
                    self.errors.push(SemanticError::UndefinedVariable {
                        name,
                        span: path[0].span,
                    });
                    return Type::Unknown;
                }

                let declared = self.struct_defs.get(&name).cloned();
                if let Some(declared) = declared {
                    for (field_name, value) in fields {
                        let value_ty = self.check_expr(value);
                        match declared.iter().find(|(n, _)| n == &field_name.name) {
                            Some((_, field_ty)) => {
                                if !self.can_assign(&value_ty, field_ty) {
                                    self.errors.push(SemanticError::TypeMismatch {
                                        expected: field_ty.clone(),
                                        found: value_ty,
                                        span: value.span,
                                    });
                                }
                            }
                            None => self.errors.push(SemanticError::NoSuchField {
                                struct_name: name.clone(),
                                field_name: field_name.name.clone(),
                                span: field_name.span,
                            }),
                        }
                    }
                    Type::Struct {
                        name,
                        fields: declared,
                    }
                } else {
                    for (_, value) in fields {
                        self.check_expr(value);
                    }
                    Type::Struct {
                        name,
                        fields: Vec::new(),
                    }
                }
            }
            ExprKind::Block(block) => self.check_block(block),
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond_ty = self.check_expr(condition);
                if cond_ty != Type::Bool {
                    self.errors.push(SemanticError::TypeMismatch {
                        expected: Type::Bool,
                        found: cond_ty,
                        span: condition.span,
                    });
                }

                let then_ty = self.check_block(then_branch);
                if let Some(else_expr) = else_branch {
                    let else_ty = self.check_expr(else_expr);
                    if !self.can_assign(&else_ty, &then_ty) && !self.can_assign(&then_ty, &else_ty)
                    {
                        self.errors.push(SemanticError::TypeMismatch {
                            expected: then_ty.clone(),
                            found: else_ty,
                            span: else_expr.span,
                        });
                    }
                }
                then_ty
            }
            ExprKind::Match { value, arms } => {
                let val_ty = self.check_expr(value);
                let mut return_type = Type::Unknown;

                for (idx, arm) in arms.iter().enumerate() {
                    self.check_match_arm(arm, &val_ty);
                    let arm_body_ty = self.check_expr(&arm.body);
                    if idx == 0 {
                        return_type = arm_body_ty;
                    } else if !self.can_assign(&arm_body_ty, &return_type) {
                        self.errors.push(SemanticError::TypeMismatch {
                            expected: return_type.clone(),
                            found: arm_body_ty,
                            span: arm.body.span,
                        });
                    }
                }
                return_type
            }
            ExprKind::While { condition, body } => {
                let cond_ty = self.check_expr(condition);
                if cond_ty != Type::Bool {
                    self.errors.push(SemanticError::TypeMismatch {
                        expected: Type::Bool,
                        found: cond_ty,
                        span: condition.span,
                    });
                }
                self.check_block(body);
                Type::Unit
            }
            ExprKind::For {
                pattern,
                iter,
                body,
            } => {
                let iter_ty = self.check_expr(iter);
                let elem_ty = match iter_ty {
                    Type::Array { element, .. } => *element,
                    _ => Type::I64,
                };

                self.symbol_table.enter_scope();
                if let PatternKind::Variable(var) = &pattern.kind {
                    self.symbol_table.insert(Symbol::new_var(
                        var.name.clone(),
                        elem_ty,
                        false,
                        var.span,
                    ));
                } else {
                    self.bind_pattern_variables(pattern);
                }
                self.check_block(body);
                self.symbol_table.exit_scope();

                Type::Unit
            }
            ExprKind::Loop { body } => {
                self.check_block(body);
                Type::Unit
            }
            ExprKind::Break(expr) => {
                if let Some(e) = expr {
                    self.check_expr(e);
                }
                Type::Never
            }
            ExprKind::Continue => Type::Never,
            ExprKind::Return(ret_expr) => {
                let actual = ret_expr.as_ref().map_or(Type::Unit, |e| self.check_expr(e));
                if let Some(expected) = &self.current_return_type {
                    if !self.can_assign(&actual, expected) {
                        let span = ret_expr.as_ref().map_or(expr.span, |e| e.span);
                        self.errors.push(SemanticError::TypeMismatch {
                            expected: expected.clone(),
                            found: actual,
                            span,
                        });
                    }
                }
                Type::Never
            }
            ExprKind::Lambda {
                params,
                return_type,
                body,
            } => {
                let p_types = params
                    .iter()
                    .map(|p| Type::from_ast(&p.type_annotation))
                    .collect::<Vec<_>>();
                let declared_ret = return_type.as_ref().map(Type::from_ast);

                self.symbol_table.enter_scope();
                for (p, pty) in params.iter().zip(p_types.iter()) {
                    self.symbol_table.insert(Symbol::new_var(
                        p.name.name.clone(),
                        pty.clone(),
                        false,
                        p.name.span,
                    ));
                }

                let body_ty = self.check_expr(body);
                self.symbol_table.exit_scope();

                let ret_ty = declared_ret.unwrap_or(body_ty);
                Type::Function {
                    params: p_types,
                    return_type: Box::new(ret_ty),
                    is_unsafe: false,
                }
            }
            ExprKind::Range { start, end, .. } => {
                if let Some(s) = start {
                    self.check_expr(s);
                }
                if let Some(e) = end {
                    self.check_expr(e);
                }
                Type::Array {
                    element: Box::new(Type::I64),
                    size: None,
                }
            }
            ExprKind::Cast { expr, target_type } => {
                self.check_expr(expr);
                Type::from_ast(target_type)
            }
            ExprKind::RawBlock(block) => {
                self.unsafe_depth += 1;
                let ty = self.check_block(block);
                self.unsafe_depth -= 1;
                ty
            }
            ExprKind::Sizeof(_) | ExprKind::Alignof(_) => Type::USize,
        }
    }

    fn check_pipeline(&mut self, left: &Expr, right: &Expr, span: aurora_ast::Span) -> Type {
        let left_ty = self.check_expr(left);

        // Desugar pipeline `left |> f(args...)` -> calls f(left, args...)
        if let ExprKind::Call { callee, args } = &right.kind {
            let callee_ty = self.check_expr(callee);
            match callee_ty {
                Type::Function {
                    params,
                    return_type,
                    is_unsafe,
                } => {
                    if is_unsafe && self.unsafe_depth == 0 {
                        self.errors.push(SemanticError::UnsafeRequired {
                            operation: "unsafe function call in pipeline".into(),
                            span,
                        });
                    }

                    if params.is_empty() {
                        self.errors.push(SemanticError::ArityMismatch {
                            expected: 1,
                            found: 0,
                            span,
                        });
                    } else if !self.can_assign(&left_ty, &params[0]) {
                        self.errors.push(SemanticError::TypeMismatch {
                            expected: params[0].clone(),
                            found: left_ty,
                            span: left.span,
                        });
                    }

                    // Check remaining args
                    for (arg, param_ty) in args.iter().zip(params[1..].iter()) {
                        let arg_ty = self.check_expr(&arg.value);
                        if !self.can_assign(&arg_ty, param_ty) {
                            self.errors.push(SemanticError::TypeMismatch {
                                expected: param_ty.clone(),
                                found: arg_ty,
                                span: arg.span,
                            });
                        }
                    }

                    *return_type
                }
                _ => Type::Unknown,
            }
        } else {
            // Pipeline to function value `left |> func`
            let right_ty = self.check_expr(right);
            match right_ty {
                Type::Function {
                    params,
                    return_type,
                    ..
                } => {
                    if let Some(first_param) = params.first() {
                        if !self.can_assign(&left_ty, first_param) {
                            self.errors.push(SemanticError::TypeMismatch {
                                expected: first_param.clone(),
                                found: left_ty,
                                span: left.span,
                            });
                        }
                    }
                    *return_type
                }
                _ => Type::Unknown,
            }
        }
    }

    fn check_match_arm(&mut self, arm: &MatchArm, expected_ty: &Type) {
        match &arm.pattern.kind {
            aurora_ast::PatternKind::Literal(lit) => {
                let lit_ty = match lit {
                    Literal::Int(_) => Type::I64,
                    Literal::Float(_) => Type::F64,
                    Literal::String(_) | Literal::RawString(_) => Type::String,
                    Literal::Char(_) => Type::Char,
                    Literal::Bool(_) => Type::Bool,
                    Literal::Nil => Type::Optional(Box::new(Type::Unknown)),
                };
                if !self.can_assign(&lit_ty, expected_ty) {
                    self.errors.push(SemanticError::TypeMismatch {
                        expected: expected_ty.clone(),
                        found: lit_ty,
                        span: arm.pattern.span,
                    });
                }
            }
            aurora_ast::PatternKind::Variable(ident) => {
                self.symbol_table.insert(Symbol::new_var(
                    ident.name.clone(),
                    expected_ty.clone(),
                    false,
                    ident.span,
                ));
            }
            aurora_ast::PatternKind::Tuple(patterns)
            | aurora_ast::PatternKind::EnumTuple { patterns, .. }
            | aurora_ast::PatternKind::Or(patterns) => {
                for pattern in patterns {
                    self.bind_pattern_variables(pattern);
                }
            }
            aurora_ast::PatternKind::EnumStruct { fields, .. } => {
                for (_, pattern) in fields {
                    self.bind_pattern_variables(pattern);
                }
            }
            _ => {}
        }

        if let Some(guard) = &arm.guard {
            let guard_ty = self.check_expr(guard);
            if guard_ty != Type::Bool {
                self.errors.push(SemanticError::TypeMismatch {
                    expected: Type::Bool,
                    found: guard_ty,
                    span: guard.span,
                });
            }
        }
    }

    /// Registers every variable bound by a (possibly nested) pattern.
    fn bind_pattern_variables(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            aurora_ast::PatternKind::Variable(ident) => {
                self.symbol_table.insert(Symbol::new_var(
                    ident.name.clone(),
                    Type::Unknown,
                    false,
                    ident.span,
                ));
            }
            aurora_ast::PatternKind::Tuple(patterns)
            | aurora_ast::PatternKind::EnumTuple { patterns, .. }
            | aurora_ast::PatternKind::Or(patterns) => {
                for pattern in patterns {
                    self.bind_pattern_variables(pattern);
                }
            }
            aurora_ast::PatternKind::EnumStruct { fields, .. } => {
                for (_, pattern) in fields {
                    self.bind_pattern_variables(pattern);
                }
            }
            aurora_ast::PatternKind::Wildcard
            | aurora_ast::PatternKind::Literal(_)
            | aurora_ast::PatternKind::Path(_) => {}
        }
    }
}

/// Recognises calls into runtime namespaces such as `math.sqrt`.
fn namespace_call_parts(callee: &Expr) -> Option<(&str, &str)> {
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

/// Recognises `mem.<op>` and `mem.<op>::<T>` call targets.
fn mem_call_parts(callee: &Expr) -> Option<(&str, &[aurora_ast::TypeExpr])> {
    match &callee.kind {
        ExprKind::MemberAccess { object, member } => match &object.kind {
            ExprKind::Variable(id) if id.name == "mem" => Some((member.name.as_str(), &[])),
            _ => None,
        },
        ExprKind::TypeApply { callee, type_args } => {
            let (op, _) = mem_call_parts(callee)?;
            Some((op, type_args))
        }
        _ => None,
    }
}

/// Extracts the nominal type name from an impl target type.
fn impl_target_name(ty: &aurora_ast::TypeExpr) -> Option<String> {
    use aurora_ast::TypeExprKind;
    match &ty.kind {
        TypeExprKind::Named(ident) => Some(ident.name.clone()),
        TypeExprKind::Generic { name, .. } => Some(name.name.clone()),
        _ => None,
    }
}

/// Collects the names of declared generic parameters in source order.
fn type_param_names(params: &[TypeParam]) -> Vec<String> {
    params.iter().map(|param| param.name.name.clone()).collect()
}

/// Substitutes generic parameters inside a field/variant type expression.
fn substitute_ast(ty: &TypeExpr, subst: &HashMap<String, Type>) -> Type {
    match &ty.kind {
        TypeExprKind::Named(id) => subst
            .get(&id.name)
            .cloned()
            .unwrap_or_else(|| Type::from_ast(ty)),
        TypeExprKind::Generic { name, args } => {
            let resolved: Vec<Type> = args.iter().map(|arg| substitute_ast(arg, subst)).collect();
            match name.name.as_str() {
                "Option" if resolved.len() == 1 => Type::Optional(Box::new(resolved[0].clone())),
                "Array" if resolved.len() == 1 => Type::Array {
                    element: Box::new(resolved[0].clone()),
                    size: None,
                },
                // Nested user generics are erased to keep resolution finite
                // for recursive definitions.
                _ => Type::Unknown,
            }
        }
        TypeExprKind::Optional(inner) => Type::Optional(Box::new(substitute_ast(inner, subst))),
        TypeExprKind::Array { element, size } => Type::Array {
            element: Box::new(substitute_ast(element, subst)),
            size: *size,
        },
        TypeExprKind::Tuple(types) => {
            Type::Tuple(types.iter().map(|ty| substitute_ast(ty, subst)).collect())
        }
        TypeExprKind::Pointer { inner, is_mutable } => Type::Pointer {
            inner: Box::new(substitute_ast(inner, subst)),
            is_mutable: *is_mutable,
        },
        TypeExprKind::Reference { inner, is_mutable } => Type::Reference {
            inner: Box::new(substitute_ast(inner, subst)),
            is_mutable: *is_mutable,
        },
        TypeExprKind::Function {
            params,
            return_type,
        } => Type::Function {
            params: params.iter().map(|ty| substitute_ast(ty, subst)).collect(),
            return_type: Box::new(substitute_ast(return_type, subst)),
            is_unsafe: false,
        },
        TypeExprKind::Unit => Type::Unit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_lexer::Lexer;
    use aurora_parser::Parser;

    #[test]
    fn test_typecheck_valid_program() {
        let code = r"
            let x: i64 = 42;
            let y = 10;
            let z = x + y;
        ";
        let mut lexer = Lexer::new(code);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let program = parser.parse_program().unwrap();

        let mut analyzer = SemanticAnalyzer::new();
        assert!(analyzer.analyze_program(&program).is_ok());
    }

    #[test]
    fn test_typecheck_detects_mismatch() {
        let code = r#"
            let x: i64 = "wrong type";
        "#;
        let mut lexer = Lexer::new(code);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let program = parser.parse_program().unwrap();

        let mut analyzer = SemanticAnalyzer::new();
        let result = analyzer.analyze_program(&program);
        assert!(result.is_err());
        let errs = result.unwrap_err();
        assert!(matches!(errs[0], SemanticError::TypeMismatch { .. }));
    }

    #[test]
    fn test_typecheck_detects_immutable_reassignment() {
        let code = r"
            let x = 10;
            x = 20;
        ";
        let mut lexer = Lexer::new(code);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let program = parser.parse_program().unwrap();

        let mut analyzer = SemanticAnalyzer::new();
        let result = analyzer.analyze_program(&program);
        assert!(result.is_err());
        let errs = result.unwrap_err();
        assert!(matches!(
            errs[0],
            SemanticError::CannotAssignImmutable { .. }
        ));
    }

    #[test]
    fn test_typecheck_unsafe_context_required() {
        let code = r"
            def illegal_deref(ptr: Ptr<i32>) -> i32 {
                ptr[0]
            }
        ";
        let mut lexer = Lexer::new(code);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let program = parser.parse_program().unwrap();

        let mut analyzer = SemanticAnalyzer::new();
        let result = analyzer.analyze_program(&program);
        assert!(result.is_err());
        let errs = result.unwrap_err();
        assert!(matches!(errs[0], SemanticError::UnsafeRequired { .. }));
    }

    #[test]
    fn test_typecheck_allowed_in_unsafe_block() {
        let code = r"
            def legal_deref(ptr: Ptr<i32>) -> i32 {
                let val = raw { ptr[0] }
                val
            }
        ";
        let mut lexer = Lexer::new(code);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let program = parser.parse_program().unwrap();

        let mut analyzer = SemanticAnalyzer::new();
        let res = analyzer.analyze_program(&program);
        if let Err(ref errs) = res {
            panic!("Errors encountered: {errs:?}");
        }
        assert!(res.is_ok());
    }
}
