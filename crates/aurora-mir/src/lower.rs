//! AST to MIR lowering.
//!
//! The first P1 slice covers the core language: functions, bindings, primitive
//! arithmetic, control flow, ranges, calls, structs and enum construction. A
//! construct that is not lowered yet produces a `LowerError` instead of a
//! silently wrong program.

use crate::mir::{
    AggregateKind, BasicBlock, BinOp, BlockId, Callee, Constant, EnumDef, Field, Function,
    LocalDecl, LocalId, Module, Operand, Place, Projection, Rvalue, Statement, StructDef,
    Terminator, UnOp, VariantDef, VariantKind, VariantShape,
};
use crate::types::{mir_type_from_name, MirType};
use aurora_ast::{
    AssignOp, BinaryOp, Block, CallArg, EnumDecl, EnumVariantKind, Expr, ExprKind, FunctionDecl,
    Ident, ItemKind, Literal, Param, Pattern, PatternKind, Program, Stmt, StmtKind, StructDecl,
    TypeExpr, TypeExprKind, UnaryOp,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;

/// An error produced while lowering an AST into MIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowerError {
    pub message: String,
    pub span: aurora_ast::Span,
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}..{}: {}",
            self.span.start, self.span.end, self.message
        )
    }
}

#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<MirType>,
    ret: MirType,
    type_params: Vec<String>,
    raw_params: Vec<TypeExpr>,
    raw_ret: Option<TypeExpr>,
}

#[derive(Debug, Clone)]
struct MethodSig {
    target: String,
    name: String,
    sig: FnSig,
    bindings: HashMap<String, MirType>,
}

#[derive(Debug, Clone)]
struct DefaultMethodInstance {
    name: String,
    decl: FunctionDecl,
    bindings: HashMap<String, MirType>,
}

#[derive(Debug, Clone)]
struct PendingInstance {
    name: String,
    decl: FunctionDecl,
    bindings: HashMap<String, MirType>,
}

#[derive(Debug, Clone)]
struct GenericMethodTemplate {
    target: String,
    impl_params: Vec<String>,
    name: String,
    decl: FunctionDecl,
    sig: FnSig,
}

#[derive(Debug, Clone)]
struct ResolvedMethod {
    params: Vec<MirType>,
    ret: MirType,
    instance: Option<PendingInstance>,
}

#[derive(Debug, Default)]
struct Signatures {
    functions: HashMap<String, FnSig>,
    methods: Vec<MethodSig>,
    generic_methods: Vec<GenericMethodTemplate>,
    structs: Vec<StructDef>,
    enums: Vec<EnumDef>,
    generic_structs: Vec<StructDecl>,
    generic_enums: Vec<EnumDecl>,
    struct_instances: RefCell<HashMap<String, (String, Vec<MirType>)>>,
    instantiated_structs: RefCell<Vec<StructDef>>,
    enum_instances: RefCell<HashMap<String, (String, Vec<MirType>)>>,
    instantiated_enums: RefCell<Vec<EnumDef>>,
    traits: HashMap<String, aurora_ast::TraitDecl>,
    implementors: Vec<(String, String)>,
    default_instances: Vec<DefaultMethodInstance>,
    generic_functions: Vec<FunctionDecl>,
    pending: RefCell<Vec<PendingInstance>>,
    queued: RefCell<HashSet<String>>,
    lambda_counter: RefCell<usize>,
    closure_functions: RefCell<Vec<Function>>,
    closure_structs: RefCell<Vec<StructDef>>,
    fn_wrappers: RefCell<HashSet<String>>,
}

impl Signatures {
    fn collect(program: &Program) -> Self {
        let mut signatures = Self::default();

        // Definitions first so function signatures can refer to struct and
        // enum names collected in the same pass.
        for item in &program.items {
            match &item.kind {
                ItemKind::Struct(decl) => {
                    if !decl.type_params.is_empty() {
                        signatures.generic_structs.push(decl.clone());
                        continue;
                    }
                    let params = type_param_names(&decl.type_params);
                    let fields = decl
                        .fields
                        .iter()
                        .map(|field| Field {
                            name: field.name.name.clone(),
                            ty: resolve_type_expr(&field.ty, &params),
                        })
                        .collect();
                    signatures.structs.push(StructDef {
                        name: decl.name.name.clone(),
                        fields,
                    });
                }
                ItemKind::Enum(decl) => {
                    let params = type_param_names(&decl.type_params);
                    let variants = enum_variants_with(decl, &|ty| resolve_type_expr(ty, &params));
                    if !decl.type_params.is_empty() {
                        signatures.generic_enums.push(decl.clone());
                        continue;
                    }
                    signatures.enums.push(EnumDef {
                        name: decl.name.name.clone(),
                        variants,
                    });
                }
                _ => {}
            }
        }

        for item in &program.items {
            match &item.kind {
                ItemKind::Function(decl) => {
                    signatures
                        .functions
                        .insert(decl.name.name.clone(), function_signature(decl));
                    if !decl.type_params.is_empty() {
                        signatures.generic_functions.push(decl.clone());
                    }
                }
                ItemKind::Impl(decl) => {
                    let Some(target) = type_expr_name(&decl.target_type) else {
                        continue;
                    };
                    if signatures
                        .generic_structs
                        .iter()
                        .any(|decl| decl.name.name == target)
                    {
                        let mut impl_params = type_param_names(&decl.type_params);
                        if let TypeExprKind::Generic { args, .. } = &decl.target_type.kind {
                            for arg in args {
                                if let TypeExprKind::Named(name) = &arg.kind {
                                    if !is_builtin_type_name(&name.name)
                                        && !impl_params.contains(&name.name)
                                    {
                                        impl_params.push(name.name.clone());
                                    }
                                }
                            }
                        }
                        for method in &decl.methods {
                            signatures.generic_methods.push(GenericMethodTemplate {
                                target: target.clone(),
                                impl_params: impl_params.clone(),
                                name: method.name.name.clone(),
                                decl: method.clone(),
                                sig: function_signature(method),
                            });
                        }
                    } else {
                        for method in &decl.methods {
                            signatures.methods.push(MethodSig {
                                target: target.clone(),
                                name: method.name.name.clone(),
                                sig: function_signature(method),
                                bindings: HashMap::new(),
                            });
                        }
                    }
                }
                ItemKind::Trait(decl) => {
                    signatures
                        .traits
                        .insert(decl.name.name.clone(), decl.clone());
                }
                ItemKind::ExternBlock(block) => {
                    for function in &block.functions {
                        signatures.functions.insert(
                            function.name.name.clone(),
                            FnSig {
                                params: function
                                    .params
                                    .iter()
                                    .map(|param| resolve_type_expr(&param.type_annotation, &[]))
                                    .collect(),
                                ret: function
                                    .return_type
                                    .as_ref()
                                    .map_or(MirType::Unit, |ty| resolve_type_expr(ty, &[])),
                                type_params: Vec::new(),
                                raw_params: function
                                    .params
                                    .iter()
                                    .map(|param| param.type_annotation.clone())
                                    .collect(),
                                raw_ret: function.return_type.clone(),
                            },
                        );
                    }
                }
                _ => {}
            }
        }

        for item in &program.items {
            let ItemKind::Impl(decl) = &item.kind else {
                continue;
            };
            let Some(trait_ident) = &decl.trait_name else {
                continue;
            };
            let Some(target) = type_expr_name(&decl.target_type) else {
                continue;
            };
            if matches!(decl.target_type.kind, TypeExprKind::Generic { .. }) {
                continue;
            }
            let trait_name = trait_ident.name.clone();
            let Some(trait_decl) = signatures.traits.get(&trait_name).cloned() else {
                continue;
            };
            if !signatures
                .implementors
                .iter()
                .any(|(existing_trait, existing_target)| {
                    existing_trait == &trait_name && existing_target == &target
                })
            {
                signatures.implementors.push((trait_name, target.clone()));
            }
            let target_ty = if signatures
                .enums
                .iter()
                .any(|definition| definition.name == target)
            {
                MirType::Enum(target.clone())
            } else {
                MirType::Struct(target.clone())
            };
            for method in &trait_decl.methods {
                if !method.has_body {
                    continue;
                }
                if decl
                    .methods
                    .iter()
                    .any(|explicit| explicit.name.name == method.name.name)
                {
                    continue;
                }
                let mut bindings = HashMap::new();
                bindings.insert("Self".to_string(), target_ty.clone());
                signatures.methods.push(MethodSig {
                    target: target.clone(),
                    name: method.name.name.clone(),
                    sig: function_signature(method),
                    bindings: bindings.clone(),
                });
                signatures.default_instances.push(DefaultMethodInstance {
                    name: format!("{target}.{}", method.name.name),
                    decl: method.clone(),
                    bindings,
                });
            }
        }

        signatures.normalize_named_types();

        signatures
    }

    fn next_lambda_id(&self) -> usize {
        let mut counter = self.lambda_counter.borrow_mut();
        let id = *counter;
        *counter += 1;
        id
    }

    fn resolve_type_bound(&self, ty: &TypeExpr, bindings: &HashMap<String, MirType>) -> MirType {
        let mut resolved = self.resolve_type_expr_bound(ty, bindings);
        self.normalize_named_type(&mut resolved);
        resolved
    }

    fn resolve_type_expr_bound(
        &self,
        ty: &TypeExpr,
        bindings: &HashMap<String, MirType>,
    ) -> MirType {
        match &ty.kind {
            TypeExprKind::Named(name) => bindings.get(&name.name).cloned().unwrap_or_else(|| {
                if self.traits.contains_key(&name.name) {
                    MirType::Protocol(name.name.clone())
                } else {
                    mir_type_from_name(&name.name)
                }
            }),
            TypeExprKind::Generic { name, args } => {
                if let Some(bound) = bindings.get(&name.name) {
                    return bound.clone();
                }
                match name.name.as_str() {
                    "Ptr" | "MutPtr" => {
                        MirType::Ptr {
                            inner: Box::new(args.first().map_or(MirType::Unknown, |ty| {
                                self.resolve_type_bound(ty, bindings)
                            })),
                            mutable: name.name == "MutPtr",
                        }
                    }
                    "Option" => MirType::Optional(Box::new(
                        args.first()
                            .map_or(MirType::Unknown, |ty| self.resolve_type_bound(ty, bindings)),
                    )),
                    other
                        if self
                            .generic_structs
                            .iter()
                            .any(|decl| decl.name.name == other) =>
                    {
                        let resolved_args = args
                            .iter()
                            .map(|arg| self.resolve_type_bound(arg, bindings))
                            .collect::<Vec<_>>();
                        MirType::Struct(self.instantiate_struct(other, &resolved_args))
                    }
                    other
                        if self
                            .generic_enums
                            .iter()
                            .any(|decl| decl.name.name == other) =>
                    {
                        let resolved_args = args
                            .iter()
                            .map(|arg| self.resolve_type_bound(arg, bindings))
                            .collect::<Vec<_>>();
                        MirType::Enum(self.instantiate_enum(other, &resolved_args))
                    }
                    other => MirType::Struct(other.to_string()),
                }
            }
            TypeExprKind::Pointer { inner, is_mutable }
            | TypeExprKind::Reference { inner, is_mutable } => MirType::Ptr {
                inner: Box::new(self.resolve_type_bound(inner, bindings)),
                mutable: *is_mutable,
            },
            TypeExprKind::Optional(inner) => {
                MirType::Optional(Box::new(self.resolve_type_bound(inner, bindings)))
            }
            TypeExprKind::Array { element, size } => MirType::Array {
                element: Box::new(self.resolve_type_bound(element, bindings)),
                size: *size,
            },
            TypeExprKind::Tuple(items) if items.is_empty() => MirType::Unit,
            TypeExprKind::Tuple(items) => MirType::Tuple(
                items
                    .iter()
                    .map(|item| self.resolve_type_bound(item, bindings))
                    .collect(),
            ),
            TypeExprKind::Function {
                params,
                return_type,
            } => MirType::Function {
                params: params
                    .iter()
                    .map(|param| self.resolve_type_bound(param, bindings))
                    .collect(),
                return_type: Box::new(self.resolve_type_bound(return_type, bindings)),
            },
            TypeExprKind::Unit => MirType::Unit,
        }
    }

    fn instantiate_struct(&self, name: &str, args: &[MirType]) -> String {
        let tokens = args.iter().map(token_of_type).collect::<Vec<_>>().join("$");
        let mangled = format!("{name}${tokens}");
        if self.struct_instances.borrow().contains_key(&mangled) {
            return mangled;
        }
        let Some(decl) = self
            .generic_structs
            .iter()
            .find(|decl| decl.name.name == name)
            .cloned()
        else {
            return mangled;
        };
        self.struct_instances
            .borrow_mut()
            .insert(mangled.clone(), (name.to_string(), args.to_vec()));
        let params = type_param_names(&decl.type_params);
        let bindings: HashMap<String, MirType> =
            params.into_iter().zip(args.iter().cloned()).collect();
        let fields = decl
            .fields
            .iter()
            .map(|field| Field {
                name: field.name.name.clone(),
                ty: self.resolve_type_bound(&field.ty, &bindings),
            })
            .collect();
        self.instantiated_structs.borrow_mut().push(StructDef {
            name: mangled.clone(),
            fields,
        });
        mangled
    }

    fn struct_def(&self, name: &str) -> Option<StructDef> {
        self.structs
            .iter()
            .find(|item| item.name == name)
            .cloned()
            .or_else(|| {
                self.instantiated_structs
                    .borrow()
                    .iter()
                    .find(|item| item.name == name)
                    .cloned()
            })
    }

    fn normalize_named_type(&self, ty: &mut MirType) {
        match ty {
            MirType::Struct(name) => {
                if self.enum_def(name).is_some() {
                    let name = name.clone();
                    *ty = MirType::Enum(name);
                } else if self.traits.contains_key(name) {
                    let name = name.clone();
                    *ty = MirType::Protocol(name);
                }
            }
            MirType::Ptr { inner, .. } | MirType::Optional(inner) | MirType::Range(inner) => {
                self.normalize_named_type(inner);
            }
            MirType::Array { element, .. } => self.normalize_named_type(element),
            MirType::Tuple(items) => {
                for item in items {
                    self.normalize_named_type(item);
                }
            }
            MirType::Function {
                params,
                return_type,
            } => {
                for param in params {
                    self.normalize_named_type(param);
                }
                self.normalize_named_type(return_type);
            }
            _ => {}
        }
    }

    fn normalize_named_types(&mut self) {
        let enum_names: Vec<String> = self.enums.iter().map(|item| item.name.clone()).collect();
        let protocols: Vec<String> = self.traits.keys().cloned().collect();
        for signature in self.functions.values_mut() {
            for ty in &mut signature.params {
                normalize_named_type_free(ty, &enum_names, &protocols);
            }
            normalize_named_type_free(&mut signature.ret, &enum_names, &protocols);
        }
        for method in &mut self.methods {
            for ty in &mut method.sig.params {
                normalize_named_type_free(ty, &enum_names, &protocols);
            }
            normalize_named_type_free(&mut method.sig.ret, &enum_names, &protocols);
        }
        for definition in &mut self.structs {
            for field in &mut definition.fields {
                normalize_named_type_free(&mut field.ty, &enum_names, &protocols);
            }
        }
        for definition in &mut self.enums {
            for variant in &mut definition.variants {
                match &mut variant.kind {
                    VariantKind::Unit => {}
                    VariantKind::Tuple(types) => {
                        for ty in types {
                            normalize_named_type_free(ty, &enum_names, &protocols);
                        }
                    }
                    VariantKind::Struct(fields) => {
                        for field in fields {
                            normalize_named_type_free(&mut field.ty, &enum_names, &protocols);
                        }
                    }
                }
            }
        }
    }

    fn function_return(&self, name: &str) -> Option<MirType> {
        let sig = self.functions.get(name)?;
        let bindings = HashMap::new();
        Some(
            sig.raw_ret
                .as_ref()
                .map_or(MirType::Unit, |ty| self.resolve_type_bound(ty, &bindings)),
        )
    }

    fn queue_pending(&self, instance: PendingInstance) {
        let mut queued = self.queued.borrow_mut();
        if queued.insert(instance.name.clone()) {
            drop(queued);
            self.pending.borrow_mut().push(instance);
        }
    }

    /// Queues a monomorphised copy of a generic function and returns its
    /// mangled MIR name. Returns `None` when a type parameter is still
    /// unconstrained or the declaration cannot be found.
    fn instantiate_generic(
        &self,
        name: &str,
        sig: &FnSig,
        bindings: &HashMap<String, MirType>,
    ) -> Option<String> {
        let mut resolved = HashMap::new();
        for param in &sig.type_params {
            let ty = bindings.get(param)?;
            if matches!(ty, MirType::Unknown) {
                return None;
            }
            resolved.insert(param.clone(), ty.clone());
        }
        let mangled = mangle_generic(name, sig, &resolved);
        let decl = self
            .generic_functions
            .iter()
            .find(|decl| decl.name.name == name)?
            .clone();
        self.queue_pending(PendingInstance {
            name: mangled.clone(),
            decl,
            bindings: resolved,
        });
        Some(mangled)
    }

    fn take_pending(&self) -> Option<PendingInstance> {
        let mut pending = self.pending.borrow_mut();
        if pending.is_empty() {
            None
        } else {
            Some(pending.remove(0))
        }
    }

    fn function_signature(&self, name: &str) -> Option<&FnSig> {
        self.functions.get(name)
    }

    fn resolve_method(&self, receiver: &MirType, name: &str) -> Option<ResolvedMethod> {
        let receiver_name = type_name_of_mir(receiver)?;
        let (base, args) = self
            .struct_instances
            .borrow()
            .get(receiver_name)
            .cloned()
            .unwrap_or_else(|| (receiver_name.to_string(), Vec::new()));

        if let Some(template) = self
            .generic_methods
            .iter()
            .find(|method| method.target == base && method.name == name)
        {
            let mut bindings = HashMap::new();
            for (param, arg) in template.impl_params.iter().zip(args.iter()) {
                bindings.insert(param.clone(), arg.clone());
            }
            if template
                .impl_params
                .iter()
                .any(|param| matches!(bindings.get(param), None | Some(MirType::Unknown)))
            {
                return None;
            }
            let params = template
                .sig
                .raw_params
                .iter()
                .map(|ty| self.resolve_type_bound(ty, &bindings))
                .collect();
            let ret = template
                .sig
                .raw_ret
                .as_ref()
                .map_or(MirType::Unit, |ty| self.resolve_type_bound(ty, &bindings));
            let instance = PendingInstance {
                name: format!("{receiver_name}.{name}"),
                decl: template.decl.clone(),
                bindings,
            };
            return Some(ResolvedMethod {
                params,
                ret,
                instance: Some(instance),
            });
        }

        let (sig, bindings) = if let Some(method) = self
            .methods
            .iter()
            .find(|method| method.target == receiver_name && method.name == name)
        {
            (&method.sig, method.bindings.clone())
        } else {
            let mut matches = self.methods.iter().filter(|method| method.name == name);
            let first = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            (&first.sig, first.bindings.clone())
        };
        let params = sig
            .raw_params
            .iter()
            .map(|ty| self.resolve_type_bound(ty, &bindings))
            .collect();
        let ret = sig
            .raw_ret
            .as_ref()
            .map_or(sig.ret.clone(), |ty| self.resolve_type_bound(ty, &bindings));
        Some(ResolvedMethod {
            params,
            ret,
            instance: None,
        })
    }

    fn protocol_signature(&self, protocol: &str, name: &str) -> Option<(Vec<MirType>, MirType)> {
        let trait_decl = self.traits.get(protocol)?;
        let method = trait_decl
            .methods
            .iter()
            .find(|method| method.name.name == name)?;
        let mut bindings = HashMap::new();
        bindings.insert("Self".to_string(), MirType::Protocol(protocol.to_string()));
        let params = method
            .params
            .iter()
            .map(|param| self.resolve_type_bound(&param.type_annotation, &bindings))
            .collect();
        let ret = method
            .return_type
            .as_ref()
            .map_or(MirType::Unit, |ty| self.resolve_type_bound(ty, &bindings));
        Some((params, ret))
    }

    fn protocol_tag(&self, protocol: &str, source: &MirType) -> Option<i64> {
        let source_name = type_name_of_mir(source)?;
        let base = source_name.split('$').next().unwrap_or(source_name);
        self.implementors
            .iter()
            .filter(|(trait_name, _)| trait_name == protocol)
            .position(|(_, target)| target == source_name || target == base)
            .and_then(|index| i64::try_from(index).ok())
    }

    fn protocol_implementors(&self, protocol: &str) -> Vec<MirType> {
        self.implementors
            .iter()
            .filter(|(trait_name, _)| trait_name == protocol)
            .map(|(_, target)| {
                if self.enums.iter().any(|item| &item.name == target) {
                    MirType::Enum(target.clone())
                } else {
                    MirType::Struct(target.clone())
                }
            })
            .collect()
    }
    fn method_return(&self, receiver: &MirType, name: &str) -> Option<MirType> {
        self.resolve_method(receiver, name).map(|method| method.ret)
    }

    fn field_ty(&self, struct_name: &str, field: &str) -> Option<MirType> {
        self.struct_def(struct_name)?
            .fields
            .into_iter()
            .find(|candidate| candidate.name == field)
            .map(|field| field.ty)
    }

    fn instantiate_enum(&self, name: &str, args: &[MirType]) -> String {
        let tokens = args.iter().map(token_of_type).collect::<Vec<_>>().join("$");
        let mangled = format!("{name}${tokens}");
        if self.enum_instances.borrow().contains_key(&mangled) {
            return mangled;
        }
        let Some(decl) = self
            .generic_enums
            .iter()
            .find(|decl| decl.name.name == name)
            .cloned()
        else {
            return mangled;
        };
        self.enum_instances
            .borrow_mut()
            .insert(mangled.clone(), (name.to_string(), args.to_vec()));
        let params = type_param_names(&decl.type_params);
        let bindings: HashMap<String, MirType> =
            params.into_iter().zip(args.iter().cloned()).collect();
        let variants = enum_variants_with(&decl, &|ty| self.resolve_type_bound(ty, &bindings));
        self.instantiated_enums.borrow_mut().push(EnumDef {
            name: mangled.clone(),
            variants,
        });
        mangled
    }

    fn enum_def(&self, name: &str) -> Option<EnumDef> {
        self.enums
            .iter()
            .find(|item| item.name == name)
            .cloned()
            .or_else(|| {
                self.instantiated_enums
                    .borrow()
                    .iter()
                    .find(|item| item.name == name)
                    .cloned()
            })
    }

    /// True when `actual` is the concrete (possibly mangled) enum name for
    /// the source-level enum `base`.
    fn enum_matches_base(&self, actual: &str, base: &str) -> bool {
        if actual == base {
            return !self.generic_enums.iter().any(|decl| decl.name.name == base);
        }
        self.enum_instances
            .borrow()
            .get(actual)
            .is_some_and(|(name, _)| name == base)
            || actual
                .strip_prefix(base)
                .is_some_and(|rest| rest.starts_with('$'))
    }

    /// Infers and instantiates a generic enum from variant field types.
    fn infer_enum_instance(
        &self,
        base: &str,
        variant: &str,
        actuals: &[(Option<&str>, MirType)],
    ) -> Option<String> {
        let decl = self
            .generic_enums
            .iter()
            .find(|decl| decl.name.name == base)?;
        let ast_variant = decl
            .variants
            .iter()
            .find(|candidate| candidate.name.name == variant)?;
        let params = type_param_names(&decl.type_params);
        let mut bindings = HashMap::new();
        match &ast_variant.kind {
            EnumVariantKind::Unit => {}
            EnumVariantKind::Tuple(types) => {
                let positional = actuals
                    .iter()
                    .filter(|(name, _)| name.is_none())
                    .collect::<Vec<_>>();
                for (field_ty, (_, actual)) in types.iter().zip(positional) {
                    bind_type_from_expr(field_ty, actual, &params, &mut bindings);
                }
            }
            EnumVariantKind::Struct(fields) => {
                for (index, field) in fields.iter().enumerate() {
                    let actual = actuals
                        .iter()
                        .find(|(name, _)| *name == Some(field.name.name.as_str()))
                        .or_else(|| actuals.iter().filter(|(name, _)| name.is_none()).nth(index));
                    if let Some((_, actual)) = actual {
                        bind_type_from_expr(&field.ty, actual, &params, &mut bindings);
                    }
                }
            }
        }
        let mut args = Vec::with_capacity(params.len());
        for param in &params {
            match bindings.get(param) {
                Some(ty) if !matches!(ty, MirType::Unknown) => args.push(ty.clone()),
                _ => return None,
            }
        }
        Some(self.instantiate_enum(base, &args))
    }

    fn enum_variant(&self, enum_name: &str, variant: &str) -> Option<VariantDef> {
        self.enum_def(enum_name)?.variant(variant).cloned()
    }

    fn enum_variant_index(&self, enum_name: &str, variant: &str) -> Option<usize> {
        self.enum_def(enum_name)?
            .variants
            .iter()
            .position(|item| item.name == variant)
    }

    fn variant_field_ty(&self, enum_name: &str, variant: &str, field: &str) -> Option<MirType> {
        match &self.enum_variant(enum_name, variant)?.kind {
            VariantKind::Struct(fields) => fields
                .iter()
                .find(|candidate| candidate.name == field)
                .map(|field| field.ty.clone()),
            _ => None,
        }
    }

    fn variant_index_ty(&self, enum_name: &str, variant: &str, index: usize) -> Option<MirType> {
        match &self.enum_variant(enum_name, variant)?.kind {
            VariantKind::Tuple(types) => types.get(index).cloned(),
            VariantKind::Struct(fields) => fields.get(index).map(|field| field.ty.clone()),
            VariantKind::Unit => None,
        }
    }

    /// Returns the result type of stdlib calls whose return type depends on
    /// their argument types (`math.abs`, `math.min`, `math.max`), even though
    /// the runtime represents integer and float values polymorphically.
    fn dynamic_builtin_return(name: &str, arg_types: &[MirType]) -> Option<MirType> {
        match name {
            "math.abs" | "math.min" | "math.max" | "abs" => {
                if arg_types.iter().any(MirType::is_float) {
                    Some(MirType::f64())
                } else if arg_types.contains(&MirType::Unknown) {
                    None
                } else {
                    Some(MirType::i64())
                }
            }
            _ => None,
        }
    }

    fn builtin_return(name: &str) -> Option<MirType> {
        match name {
            "println" | "print" | "assert" | "assert_eq" | "panic" | "exit" | "time.sleep_ms"
            | "ptr.write_i64" | "ptr.write_u64" | "ptr.write_f64" | "ptr.write_u8"
            | "ptr.write_cstr" | "write_i64" | "write_u64" | "write_f64" | "write_u8"
            | "write_cstr" | "array.sort" | "array.reverse" | "array.push" | "array.clear"
            | "push" | "mem.free" | "mem.copy" | "mem.fill" | "free" => Some(MirType::Unit),
            "clock" | "time.now" | "time.elapsed" | "math.sqrt" | "math.pow" | "math.pi"
            | "math.floor" | "math.ceil" | "math.round" | "math.sin" | "math.cos" | "math.tan"
            | "math.log" | "math.exp" | "math.rand" | "ptr.read_f64" | "read_f64"
            | "str.parse_float" => Some(MirType::f64()),
            "str.trim" | "str.upper" | "str.lower" | "str.replace" | "str.join"
            | "str.substring" | "str.repeat" | "str.from" | "str.lines" | "str.char_at"
            | "cpu.arch" | "cpu.os" | "bit.to_hex" | "ptr.read_cstr" | "read_cstr" => {
                Some(MirType::String)
            }
            "str.contains" | "str.starts_with" | "str.ends_with" | "str.is_empty"
            | "ptr.is_null" | "is_null" | "array.contains" => Some(MirType::Bool),
            "str.parse_int" | "cpu.cores" | "cpu.page_size" | "bit.count_ones"
            | "bit.leading_zeros" | "bit.trailing_zeros" | "bit.rotl" | "bit.rotr"
            | "bit.swap_bytes" | "bit.and" | "bit.or" | "bit.xor" | "bit.not" | "bit.shl"
            | "bit.shr" | "bit.from_hex" | "ptr.read_i64" | "ptr.read_u64" | "read_i64"
            | "read_u64" | "ptr.offset" | "array.len" | "array.index_of" | "str.len"
            | "str.index_of" | "len" | "math.rand_int" | "map.len" | "set.len" | "channel.len"
            | "array.sum" | "array.min" | "array.max" => Some(MirType::i64()),
            "ptr.read_u8" | "read_u8" => Some(MirType::Int {
                signed: false,
                bits: 8,
            }),
            "ptr.null" | "null" | "alloc" => Some(MirType::Ptr {
                inner: Box::new(MirType::Int {
                    signed: false,
                    bits: 8,
                }),
                mutable: true,
            }),
            _ => None,
        }
    }
}

fn type_param_names(params: &[aurora_ast::TypeParam]) -> Vec<String> {
    params.iter().map(|param| param.name.name.clone()).collect()
}

fn function_signature(decl: &FunctionDecl) -> FnSig {
    let params = type_param_names(&decl.type_params);
    FnSig {
        params: decl
            .params
            .iter()
            .map(|param| resolve_type_expr(&param.type_annotation, &params))
            .collect(),
        ret: decl
            .return_type
            .as_ref()
            .map_or(MirType::Unit, |ty| resolve_type_expr(ty, &params)),
        type_params: params,
        raw_params: decl
            .params
            .iter()
            .map(|param| param.type_annotation.clone())
            .collect(),
        raw_ret: decl.return_type.clone(),
    }
}

fn enum_variants_with(decl: &EnumDecl, resolve: &impl Fn(&TypeExpr) -> MirType) -> Vec<VariantDef> {
    decl.variants
        .iter()
        .map(|variant| {
            let kind = match &variant.kind {
                EnumVariantKind::Unit => VariantKind::Unit,
                EnumVariantKind::Tuple(types) => {
                    VariantKind::Tuple(types.iter().map(resolve).collect())
                }
                EnumVariantKind::Struct(fields) => VariantKind::Struct(
                    fields
                        .iter()
                        .map(|field| Field {
                            name: field.name.name.clone(),
                            ty: resolve(&field.ty),
                        })
                        .collect(),
                ),
            };
            VariantDef {
                name: variant.name.name.clone(),
                kind,
            }
        })
        .collect()
}

fn resolve_type_expr(ty: &TypeExpr, type_params: &[String]) -> MirType {
    match &ty.kind {
        TypeExprKind::Named(name) => {
            if type_params.iter().any(|param| param == &name.name) {
                MirType::Unknown
            } else {
                mir_type_from_name(&name.name)
            }
        }
        TypeExprKind::Generic { name, args } => {
            if type_params.iter().any(|param| param == &name.name) {
                return MirType::Unknown;
            }
            match name.name.as_str() {
                "Ptr" | "MutPtr" => {
                    let inner = args
                        .first()
                        .map_or(MirType::Unknown, |ty| resolve_type_expr(ty, type_params));
                    MirType::Ptr {
                        inner: Box::new(inner),
                        mutable: name.name == "MutPtr",
                    }
                }
                "Option" => MirType::Optional(Box::new(
                    args.first()
                        .map_or(MirType::Unknown, |ty| resolve_type_expr(ty, type_params)),
                )),
                other => MirType::Struct(other.to_string()),
            }
        }
        TypeExprKind::Pointer { inner, is_mutable }
        | TypeExprKind::Reference { inner, is_mutable } => MirType::Ptr {
            inner: Box::new(resolve_type_expr(inner, type_params)),
            mutable: *is_mutable,
        },
        TypeExprKind::Optional(inner) => {
            MirType::Optional(Box::new(resolve_type_expr(inner, type_params)))
        }
        TypeExprKind::Array { element, size } => MirType::Array {
            element: Box::new(resolve_type_expr(element, type_params)),
            size: *size,
        },
        TypeExprKind::Tuple(items) if items.is_empty() => MirType::Unit,
        TypeExprKind::Tuple(items) => MirType::Tuple(
            items
                .iter()
                .map(|item| resolve_type_expr(item, type_params))
                .collect(),
        ),
        TypeExprKind::Function {
            params,
            return_type,
        } => MirType::Function {
            params: params
                .iter()
                .map(|param| resolve_type_expr(param, type_params))
                .collect(),
            return_type: Box::new(resolve_type_expr(return_type, type_params)),
        },
        TypeExprKind::Unit => MirType::Unit,
    }
}

fn is_builtin_type_name(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "isize"
            | "usize"
            | "f32"
            | "f64"
            | "bool"
            | "string"
            | "str"
            | "char"
            | "unit"
            | "never"
            | "Ptr"
            | "MutPtr"
            | "Option"
            | "Self"
    )
}

fn token_of_type(ty: &MirType) -> String {
    match ty {
        MirType::Unit => "unit".to_string(),
        MirType::Never => "never".to_string(),
        MirType::Bool => "bool".to_string(),
        MirType::Int { signed, bits } => format!("{}{bits}", if *signed { 'i' } else { 'u' }),
        MirType::Float { bits } => format!("f{bits}"),
        MirType::Char => "char".to_string(),
        MirType::String => "string".to_string(),
        MirType::Ptr { inner, mutable } => format!(
            "{}_of_{}",
            if *mutable { "mutptr" } else { "ptr" },
            token_of_type(inner)
        ),
        MirType::Optional(inner) => format!("opt_{}", token_of_type(inner)),
        MirType::Array { element, size } => match size {
            Some(size) => format!("array{size}_{}", token_of_type(element)),
            None => format!("slice_{}", token_of_type(element)),
        },
        MirType::Tuple(items) => {
            let parts = items
                .iter()
                .map(token_of_type)
                .collect::<Vec<_>>()
                .join("_");
            format!("tuple_{parts}")
        }
        MirType::Range(inner) => format!("range_{}", token_of_type(inner)),
        MirType::Function {
            params,
            return_type,
        } => {
            let params = params
                .iter()
                .map(token_of_type)
                .collect::<Vec<_>>()
                .join("_");
            format!("def_{params}_to_{}", token_of_type(return_type))
        }
        MirType::Struct(name) | MirType::Enum(name) | MirType::Protocol(name) => name
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
            .collect(),
        MirType::Unknown => "unknown".to_string(),
    }
}

fn mangle_generic(name: &str, sig: &FnSig, bindings: &HashMap<String, MirType>) -> String {
    let mut result = name.to_string();
    for param in &sig.type_params {
        result.push('$');
        let ty = bindings.get(param).cloned().unwrap_or(MirType::Unknown);
        result.push_str(&token_of_type(&ty));
    }
    result
}

fn bind_type_from_expr(
    expr: &TypeExpr,
    actual: &MirType,
    params: &[String],
    bindings: &mut HashMap<String, MirType>,
) {
    match &expr.kind {
        TypeExprKind::Named(name) if params.iter().any(|param| param == &name.name) => {
            let slot = bindings
                .entry(name.name.clone())
                .or_insert_with(|| actual.clone());
            if *slot == MirType::Unknown {
                *slot = actual.clone();
            }
        }
        TypeExprKind::Generic { name, args } => {
            let inner = match (name.name.as_str(), actual) {
                ("Ptr" | "MutPtr", MirType::Ptr { inner, .. })
                | ("Option", MirType::Optional(inner)) => Some(inner),
                _ => None,
            };
            if let (Some(argument), Some(inner)) = (args.first(), inner) {
                bind_type_from_expr(argument, inner, params, bindings);
            }
        }
        TypeExprKind::Pointer { inner, .. } | TypeExprKind::Reference { inner, .. } => {
            if let MirType::Ptr { inner: actual, .. } = actual {
                bind_type_from_expr(inner, actual, params, bindings);
            }
        }
        TypeExprKind::Optional(inner) => {
            if let MirType::Optional(actual) = actual {
                bind_type_from_expr(inner, actual, params, bindings);
            }
        }
        TypeExprKind::Array { element, .. } => {
            if let MirType::Array {
                element: actual, ..
            } = actual
            {
                bind_type_from_expr(element, actual, params, bindings);
            }
        }
        TypeExprKind::Tuple(items) => {
            if let MirType::Tuple(actual) = actual {
                for (item, actual) in items.iter().zip(actual) {
                    bind_type_from_expr(item, actual, params, bindings);
                }
            }
        }
        TypeExprKind::Function {
            params: expected_params,
            return_type,
        } => {
            if let MirType::Function {
                params: actual_params,
                return_type: actual_return,
            } = actual
            {
                for (expected, actual) in expected_params.iter().zip(actual_params) {
                    bind_type_from_expr(expected, actual, params, bindings);
                }
                bind_type_from_expr(return_type, actual_return, params, bindings);
            }
        }
        _ => {}
    }
}

fn infer_type_bindings(
    sig: &FnSig,
    arg_types: &[MirType],
    explicit: Option<&[TypeExpr]>,
    signatures: &Signatures,
) -> HashMap<String, MirType> {
    let mut bindings = HashMap::new();
    if let Some(explicit) = explicit {
        for (param, ty) in sig.type_params.iter().zip(explicit) {
            bindings.insert(param.clone(), signatures.resolve_type_bound(ty, &bindings));
        }
    }
    for (param, actual) in sig.raw_params.iter().zip(arg_types) {
        bind_type_from_expr(param, actual, &sig.type_params, &mut bindings);
    }
    for param in &sig.type_params {
        bindings.entry(param.clone()).or_insert(MirType::Unknown);
    }
    bindings
}

fn normalize_named_type_free(ty: &mut MirType, enums: &[String], protocols: &[String]) {
    match ty {
        MirType::Struct(name) => {
            if enums.iter().any(|item| item == name) {
                let name = name.clone();
                *ty = MirType::Enum(name);
            } else if protocols.iter().any(|item| item == name) {
                let name = name.clone();
                *ty = MirType::Protocol(name);
            }
        }
        MirType::Ptr { inner, .. } | MirType::Optional(inner) | MirType::Range(inner) => {
            normalize_named_type_free(inner, enums, protocols);
        }
        MirType::Array { element, .. } => normalize_named_type_free(element, enums, protocols),
        MirType::Tuple(items) => {
            for item in items {
                normalize_named_type_free(item, enums, protocols);
            }
        }
        MirType::Function {
            params,
            return_type,
        } => {
            for param in params {
                normalize_named_type_free(param, enums, protocols);
            }
            normalize_named_type_free(return_type, enums, protocols);
        }
        _ => {}
    }
}

fn type_expr_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Named(name) | TypeExprKind::Generic { name, .. } => Some(name.name.clone()),
        _ => None,
    }
}

fn type_name_of_mir(ty: &MirType) -> Option<&str> {
    match ty {
        MirType::Struct(name) | MirType::Enum(name) => Some(name.as_str()),
        _ => None,
    }
}

/// Lowers a whole program into typed MIR.
///
/// # Errors
///
/// Returns every lowering error found in the program. Functions that lower
/// successfully are still included in the returned module only when the whole
/// program has no errors.
pub fn lower_program(program: &Program) -> Result<Module, Vec<LowerError>> {
    let signatures = Signatures::collect(program);
    let mut module = Module {
        functions: Vec::new(),
        structs: signatures.structs.clone(),
        enums: signatures.enums.clone(),
    };
    let mut errors = Vec::new();

    for item in &program.items {
        match &item.kind {
            ItemKind::Function(decl) => {
                if decl.has_body && decl.type_params.is_empty() {
                    module.functions.push(lower_function(
                        &decl.name.name,
                        decl,
                        &signatures,
                        false,
                        &mut errors,
                    ));
                }
            }
            ItemKind::Impl(decl) => {
                let Some(target) = type_expr_name(&decl.target_type) else {
                    errors.push(LowerError {
                        message: "cannot lower an impl block for this target type".to_string(),
                        span: item.span,
                    });
                    continue;
                };
                if signatures
                    .generic_structs
                    .iter()
                    .any(|decl| decl.name.name == target)
                {
                    continue;
                }
                for method in &decl.methods {
                    if method.has_body {
                        let name = format!("{target}.{}", method.name.name);
                        module.functions.push(lower_function(
                            &name,
                            method,
                            &signatures,
                            false,
                            &mut errors,
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    if !program.statements.is_empty() {
        if module
            .functions
            .iter()
            .any(|function| function.name == "main")
        {
            errors.push(LowerError {
                message: "top-level statements cannot be combined with an explicit `main`"
                    .to_string(),
                span: program.statements[0].span,
            });
        } else {
            let span = program
                .statements
                .last()
                .map_or(aurora_ast::Span::default(), |stmt| stmt.span);
            let decl = FunctionDecl {
                name: Ident::new("main", span),
                type_params: Vec::new(),
                params: Vec::new(),
                return_type: None,
                body: Block {
                    statements: program.statements.clone(),
                    span,
                },
                is_unsafe: false,
                is_pub: false,
                is_async: false,
                has_body: true,
            };
            module.functions.push(lower_function(
                "main",
                &decl,
                &signatures,
                true,
                &mut errors,
            ));
        }
    }

    for instance in &signatures.default_instances {
        let mut lowerer = FunctionLowerer::new_with_bindings(
            &instance.name,
            &instance.decl,
            &signatures,
            false,
            &mut errors,
            instance.bindings.clone(),
        );
        lowerer.lower();
        module.functions.push(lowerer.finish());
    }

    while let Some(instance) = signatures.take_pending() {
        if !instance.decl.has_body {
            continue;
        }
        let mut lowerer = FunctionLowerer::new_with_bindings(
            &instance.name,
            &instance.decl,
            &signatures,
            false,
            &mut errors,
            instance.bindings,
        );
        lowerer.lower();
        module.functions.push(lowerer.finish());
    }

    loop {
        let pending = std::mem::take(&mut *signatures.closure_functions.borrow_mut());
        if pending.is_empty() {
            break;
        }
        module.functions.extend(pending);
    }

    for definition in signatures.instantiated_structs.borrow().iter() {
        if !module
            .structs
            .iter()
            .any(|existing| existing.name == definition.name)
        {
            module.structs.push(definition.clone());
        }
    }

    for definition in signatures.instantiated_enums.borrow().iter() {
        if !module
            .enums
            .iter()
            .any(|existing| existing.name == definition.name)
        {
            module.enums.push(definition.clone());
        }
    }

    for definition in signatures.closure_structs.borrow().iter() {
        if !module
            .structs
            .iter()
            .any(|existing| existing.name == definition.name)
        {
            module.structs.push(definition.clone());
        }
    }

    if errors.is_empty() {
        Ok(module)
    } else {
        Err(errors)
    }
}

fn lower_function<'sig>(
    name: &str,
    decl: &FunctionDecl,
    signatures: &'sig Signatures,
    infer_return: bool,
    errors: &'sig mut Vec<LowerError>,
) -> Function {
    let mut lowerer = FunctionLowerer::new_with_bindings(
        name,
        decl,
        signatures,
        infer_return,
        errors,
        HashMap::new(),
    );
    lowerer.lower();
    lowerer.finish()
}

#[derive(Debug, Clone)]
struct LoopContext {
    continue_block: BlockId,
    break_block: BlockId,
    result: Option<Place>,
    result_ty: MirType,
}

#[derive(Clone, Copy)]
enum LowerBody<'ast> {
    Block(&'ast Block),
    Expr(&'ast Expr),
}

#[derive(Debug, Clone)]
struct CaptureBinding {
    place: Place,
    ty: MirType,
}

struct FunctionLowerer<'sig, 'ast> {
    name: String,
    is_public: bool,
    body: LowerBody<'ast>,
    return_ty: MirType,
    params: Vec<LocalId>,
    locals: Vec<LocalDecl>,
    blocks: Vec<BasicBlock>,
    current: BlockId,
    scopes: Vec<HashMap<String, LocalId>>,
    loops: Vec<LoopContext>,
    captures: HashMap<String, CaptureBinding>,
    signatures: &'sig Signatures,
    infer_return: bool,
    bindings: HashMap<String, MirType>,
    errors: &'sig mut Vec<LowerError>,
}

impl<'sig, 'ast> FunctionLowerer<'sig, 'ast> {
    fn new_with_bindings(
        name: &str,
        decl: &'ast FunctionDecl,
        signatures: &'sig Signatures,
        infer_return: bool,
        errors: &'sig mut Vec<LowerError>,
        bindings: HashMap<String, MirType>,
    ) -> Self {
        let mut this = Self {
            name: name.to_string(),
            is_public: decl.is_pub,
            body: LowerBody::Block(&decl.body),
            return_ty: decl.return_type.as_ref().map_or(MirType::Unit, |ty| {
                signatures.resolve_type_bound(ty, &bindings)
            }),
            params: Vec::new(),
            locals: Vec::new(),
            blocks: vec![BasicBlock {
                statements: Vec::new(),
                terminator: None,
            }],
            current: 0,
            scopes: vec![HashMap::new()],
            loops: Vec::new(),
            captures: HashMap::new(),
            signatures,
            infer_return,
            bindings,
            errors,
        };

        for param in &decl.params {
            let ty = this.resolve_bound_type(&param.type_annotation);
            let local = this.new_local(param.name.name.clone(), ty, false);
            this.locals[local].is_param = true;
            this.params.push(local);
            this.declare(&param.name.name, local);
        }

        this
    }

    #[allow(clippy::too_many_arguments)]
    fn new_lambda(
        name: &str,
        params: &'ast [Param],
        param_types: Vec<MirType>,
        body: &'ast Expr,
        return_ty: MirType,
        env_ty: MirType,
        capture_types: Vec<(String, MirType)>,
        signatures: &'sig Signatures,
        errors: &'sig mut Vec<LowerError>,
    ) -> Self {
        let mut this = Self {
            name: name.to_string(),
            is_public: false,
            body: LowerBody::Expr(body),
            return_ty,
            params: Vec::new(),
            locals: Vec::new(),
            blocks: vec![BasicBlock {
                statements: Vec::new(),
                terminator: None,
            }],
            current: 0,
            scopes: vec![HashMap::new()],
            loops: Vec::new(),
            captures: HashMap::new(),
            signatures,
            infer_return: false,
            bindings: HashMap::new(),
            errors,
        };

        let env_local = this.new_local("__env", env_ty, false);
        this.locals[env_local].is_param = true;
        this.params.push(env_local);
        for (param, ty) in params.iter().zip(param_types) {
            let local = this.new_local(param.name.name.clone(), ty, false);
            this.locals[local].is_param = true;
            this.params.push(local);
            this.declare(&param.name.name, local);
        }
        for (capture_name, ty) in capture_types {
            let place = Place::local(env_local).deref().field(capture_name.clone());
            this.captures
                .insert(capture_name, CaptureBinding { place, ty });
        }
        this
    }

    fn resolve_bound_type(&self, ty: &TypeExpr) -> MirType {
        self.signatures.resolve_type_bound(ty, &self.bindings)
    }

    fn lower(&mut self) {
        let return_place = if self.return_ty.is_unit() {
            None
        } else {
            let local = self.new_local("return", self.return_ty.clone(), true);
            Some(Place::local(local))
        };

        match self.body {
            LowerBody::Block(body) => self.lower_block_into(body, return_place.as_ref()),
            LowerBody::Expr(expr) => match &return_place {
                Some(place) => self.lower_expr(expr, place.clone()),
                None => self.lower_expr_discard(expr),
            },
        }

        if !self.is_terminated() {
            let terminator = match return_place {
                Some(place) => Terminator::Return(Some(Operand::Copy(place))),
                None => Terminator::Return(None),
            };
            self.terminate(terminator);
        }
    }

    fn finish(mut self) -> Function {
        for block in &mut self.blocks {
            if block.terminator.is_none() {
                block.terminator = Some(Terminator::Unreachable);
            }
        }

        Function {
            name: self.name,
            params: self.params,
            return_ty: self.return_ty,
            locals: self.locals,
            blocks: self.blocks,
            entry: 0,
            is_public: self.is_public,
        }
    }

    fn error(&mut self, span: aurora_ast::Span, message: impl Into<String>) {
        self.errors.push(LowerError {
            message: message.into(),
            span,
        });
    }

    fn new_local(&mut self, name: impl Into<String>, ty: MirType, mutable: bool) -> LocalId {
        let local = self.locals.len();
        self.locals.push(LocalDecl {
            name: name.into(),
            ty,
            mutable,
            is_param: false,
        });
        local
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn declare(&mut self, name: &str, local: LocalId) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), local);
        }
    }

    fn lookup_local(&self, name: &str) -> Option<LocalId> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    fn new_block(&mut self) -> BlockId {
        let id = self.blocks.len();
        self.blocks.push(BasicBlock {
            statements: Vec::new(),
            terminator: None,
        });
        id
    }

    fn is_terminated(&self) -> bool {
        self.blocks
            .get(self.current)
            .is_some_and(BasicBlock::is_terminated)
    }

    fn ensure_open_block(&mut self) {
        if self.is_terminated() {
            self.current = self.new_block();
        }
    }

    fn emit(&mut self, statement: Statement) {
        self.ensure_open_block();
        if let Some(block) = self.blocks.get_mut(self.current) {
            block.statements.push(statement);
        }
    }

    fn terminate(&mut self, terminator: Terminator) {
        if let Some(block) = self.blocks.get_mut(self.current) {
            if block.terminator.is_none() {
                block.terminator = Some(terminator);
            }
        }
    }

    fn goto(&mut self, target: BlockId) {
        if !self.is_terminated() {
            self.terminate(Terminator::Goto(target));
        }
    }

    fn assign(&mut self, span: aurora_ast::Span, place: Place, value: Rvalue) {
        self.emit(Statement::Assign { span, place, value });
    }

    fn assign_use(&mut self, span: aurora_ast::Span, place: Place, operand: Operand) {
        if !matches!(&operand, Operand::Copy(source) if *source == place) {
            self.assign(span, place, Rvalue::Use(operand));
        }
    }

    fn temp(&mut self, name: impl Into<String>, ty: MirType) -> Place {
        let local = self.new_local(name, ty, false);
        Place::local(local)
    }

    fn capture_source(&self, name: &str) -> Option<(Place, MirType)> {
        if let Some(local) = self.lookup_local(name) {
            return Some((Place::local(local), self.locals[local].ty.clone()));
        }
        self.captures
            .get(name)
            .map(|binding| (binding.place.clone(), binding.ty.clone()))
    }

    fn function_value_type(&self, name: &str) -> Option<MirType> {
        let sig = self.signatures.function_signature(name)?;
        if !sig.type_params.is_empty() {
            return None;
        }
        Some(MirType::Function {
            params: sig.params.clone(),
            return_type: Box::new(sig.ret.clone()),
        })
    }

    fn ensure_fn_wrapper(&mut self, name: &str) -> Option<String> {
        let sig = self.signatures.function_signature(name)?.clone();
        if !sig.type_params.is_empty() {
            return None;
        }
        let wrapper_name = format!("__fnref.{name}");
        let already_queued = self.signatures.fn_wrappers.borrow().contains(name);
        if !already_queued {
            self.signatures
                .fn_wrappers
                .borrow_mut()
                .insert(name.to_string());
            let env_ty = MirType::Ptr {
                inner: Box::new(MirType::Unit),
                mutable: false,
            };
            let mut locals = vec![LocalDecl {
                name: "__env".to_string(),
                ty: env_ty,
                mutable: false,
                is_param: true,
            }];
            let mut params = vec![0usize];
            for (index, ty) in sig.params.iter().enumerate() {
                let local = locals.len();
                locals.push(LocalDecl {
                    name: format!("arg{index}"),
                    ty: ty.clone(),
                    mutable: false,
                    is_param: true,
                });
                params.push(local);
            }
            let result = locals.len();
            locals.push(LocalDecl {
                name: "result".to_string(),
                ty: sig.ret.clone(),
                mutable: false,
                is_param: false,
            });
            let args = (1..=sig.params.len())
                .map(|index| Operand::Copy(Place::local(index)))
                .collect();
            let call = Statement::Assign {
                span: aurora_ast::Span::default(),
                place: Place::local(result),
                value: Rvalue::Call {
                    callee: Callee::Function(name.to_string()),
                    args,
                },
            };
            let terminator = if sig.ret.is_unit() {
                Terminator::Return(None)
            } else {
                Terminator::Return(Some(Operand::Copy(Place::local(result))))
            };
            self.signatures
                .closure_functions
                .borrow_mut()
                .push(Function {
                    name: wrapper_name.clone(),
                    params,
                    return_ty: sig.ret.clone(),
                    locals,
                    blocks: vec![BasicBlock {
                        statements: vec![call],
                        terminator: Some(terminator),
                    }],
                    entry: 0,
                    is_public: false,
                });
        }
        Some(wrapper_name)
    }

    fn lower_function_value(&mut self, span: aurora_ast::Span, name: &str, dest: Place) {
        let Some(wrapper) = self.ensure_fn_wrapper(name) else {
            self.error(
                span,
                format!("function `{name}` cannot be used as a value in MIR"),
            );
            return;
        };
        self.assign(
            span,
            dest,
            Rvalue::Closure {
                function: wrapper,
                env_struct: None,
                captures: Vec::new(),
            },
        );
    }

    fn resolve_lambda_params(&self, params: &[Param], expected: Option<&MirType>) -> Vec<MirType> {
        let expected_params = match expected {
            Some(MirType::Function {
                params: expected, ..
            }) if expected.len() == params.len() => Some(expected.as_slice()),
            _ => None,
        };
        params
            .iter()
            .enumerate()
            .map(|(index, param)| {
                let ty = self.resolve_bound_type(&param.type_annotation);
                if ty == MirType::Unknown {
                    expected_params
                        .and_then(|expected| expected.get(index))
                        .filter(|ty| **ty != MirType::Unknown)
                        .cloned()
                        .unwrap_or_else(MirType::i64)
                } else {
                    ty
                }
            })
            .collect()
    }

    fn infer_expr_type(&mut self, expr: &Expr) -> MirType {
        match &expr.kind {
            ExprKind::Block(block) | ExprKind::RawBlock(block) => self.infer_block_type(block),
            _ => self.type_of_expr(expr),
        }
    }

    fn infer_block_type(&mut self, block: &Block) -> MirType {
        self.push_scope();
        let count = block.statements.len();
        let mut last = MirType::Unit;
        for (index, stmt) in block.statements.iter().enumerate() {
            let is_last = index + 1 == count;
            match &stmt.kind {
                StmtKind::Let {
                    name,
                    type_annotation,
                    initializer,
                    is_mutable,
                } => {
                    let ty = if let Some(annotation) = type_annotation {
                        self.resolve_bound_type(annotation)
                    } else {
                        initializer
                            .as_ref()
                            .map_or(MirType::Unit, |expr| self.infer_expr_type(expr))
                    };
                    let local = self.new_local(name.name.clone(), ty, *is_mutable);
                    self.declare(&name.name, local);
                }
                StmtKind::Const {
                    name,
                    type_annotation,
                    initializer,
                } => {
                    let ty = if let Some(annotation) = type_annotation {
                        self.resolve_bound_type(annotation)
                    } else {
                        self.infer_expr_type(initializer)
                    };
                    let local = self.new_local(name.name.clone(), ty, false);
                    self.declare(&name.name, local);
                }
                StmtKind::Expr(expr) => {
                    let ty = self.infer_expr_type(expr);
                    if is_last {
                        last = ty;
                    }
                }
                StmtKind::Return(_) => {
                    if is_last {
                        last = MirType::Never;
                    }
                }
                StmtKind::Item(_) => {}
            }
        }
        self.pop_scope();
        last
    }

    fn lambda_capture_types(&self, params: &[Param], body: &Expr) -> Vec<(String, MirType)> {
        let mut captures = Vec::new();
        for name in lambda_free_vars(params, body) {
            if let Some((_, ty)) = self.capture_source(&name) {
                captures.push((name, ty));
            }
        }
        captures
    }

    fn lower_lambda(
        &mut self,
        span: aurora_ast::Span,
        params: &[Param],
        return_type: Option<&TypeExpr>,
        body: &Expr,
        dest: Place,
    ) {
        let dest_ty = self.type_of_place(&dest);
        let expected = matches!(dest_ty, MirType::Function { .. }).then_some(dest_ty);
        let param_types = self.resolve_lambda_params(params, expected.as_ref());
        let capture_types = self.lambda_capture_types(params, body);
        let id = self.signatures.next_lambda_id();
        let lambda_name = format!("__lambda.{id}");
        let env_struct = if capture_types.is_empty() {
            None
        } else {
            let env_name = format!("__env.{id}");
            let fields = capture_types
                .iter()
                .map(|(name, ty)| Field {
                    name: name.clone(),
                    ty: ty.clone(),
                })
                .collect();
            self.signatures
                .closure_structs
                .borrow_mut()
                .push(StructDef {
                    name: env_name.clone(),
                    fields,
                });
            Some(env_name)
        };
        let env_ty = match &env_struct {
            Some(name) => MirType::Ptr {
                inner: Box::new(MirType::Struct(name.clone())),
                mutable: false,
            },
            None => MirType::Ptr {
                inner: Box::new(MirType::Unit),
                mutable: false,
            },
        };
        let explicit_ret = return_type.map(|ty| self.resolve_bound_type(ty));
        let inferred_ret = if explicit_ret.is_none() {
            let mut infer = FunctionLowerer::new_lambda(
                &lambda_name,
                params,
                param_types.clone(),
                body,
                MirType::Unit,
                env_ty.clone(),
                capture_types.clone(),
                self.signatures,
                &mut *self.errors,
            );
            let inferred = infer.infer_expr_type(body);
            if inferred == MirType::Unknown || inferred == MirType::Never {
                MirType::Unit
            } else {
                inferred
            }
        } else {
            MirType::Unit
        };
        let return_ty = explicit_ret.unwrap_or(inferred_ret);
        let mut capture_operands = Vec::with_capacity(capture_types.len());
        for (name, _) in &capture_types {
            if let Some((place, _)) = self.capture_source(name) {
                capture_operands.push((name.clone(), Operand::Copy(place)));
            }
        }

        let function = {
            let mut lambda = FunctionLowerer::new_lambda(
                &lambda_name,
                params,
                param_types,
                body,
                return_ty,
                env_ty,
                capture_types,
                self.signatures,
                &mut *self.errors,
            );
            lambda.lower();
            lambda.finish()
        };
        self.signatures
            .closure_functions
            .borrow_mut()
            .push(function);
        self.assign(
            span,
            dest,
            Rvalue::Closure {
                function: lambda_name,
                env_struct,
                captures: capture_operands,
            },
        );
    }

    fn lower_indirect_call(
        &mut self,
        span: aurora_ast::Span,
        callee_expr: &Expr,
        args: &[CallArg],
        dest: Place,
    ) {
        let closure_ty = self.type_of_expr(callee_expr);
        let expected_params = match &closure_ty {
            MirType::Function { params, .. } => params.clone(),
            _ => Vec::new(),
        };
        let closure = self.lower_operand(callee_expr, closure_ty);
        let mut operands = Vec::with_capacity(args.len());
        for (index, arg) in args.iter().enumerate() {
            let expected = expected_params
                .get(index)
                .cloned()
                .unwrap_or_else(|| self.type_of_expr(&arg.value));
            operands.push(self.lower_operand(&arg.value, expected));
        }
        self.assign(
            span,
            dest,
            Rvalue::Call {
                callee: Callee::Indirect(closure),
                args: operands,
            },
        );
    }

    fn lower_stmt(&mut self, stmt: &Stmt) {
        self.ensure_open_block();
        match &stmt.kind {
            StmtKind::Let {
                name,
                type_annotation,
                initializer,
                is_mutable,
            } => {
                let ty = if let Some(annotation) = type_annotation {
                    self.resolve_bound_type(annotation)
                } else {
                    initializer
                        .as_ref()
                        .map_or(MirType::Unit, |expr| self.type_of_expr(expr))
                };
                let local = self.new_local(name.name.clone(), ty, *is_mutable);
                self.declare(&name.name, local);
                if let Some(initializer) = initializer {
                    self.lower_expr(initializer, Place::local(local));
                } else if *is_mutable {
                    // Uninitialized mutable locals are allowed by the grammar;
                    // MIR keeps the slot and later branches may assign it.
                }
            }
            StmtKind::Const {
                name,
                type_annotation,
                initializer,
            } => {
                let ty = type_annotation.as_ref().map_or_else(
                    || self.type_of_expr(initializer),
                    |annotation| self.resolve_bound_type(annotation),
                );
                let local = self.new_local(name.name.clone(), ty, false);
                self.declare(&name.name, local);
                self.lower_expr(initializer, Place::local(local));
            }
            StmtKind::Return(value) => {
                if self.infer_return && self.return_ty.is_unit() {
                    if let Some(expr) = value {
                        let ty = self.type_of_expr(expr);
                        if !ty.is_unit() && ty != MirType::Never && ty != MirType::Unknown {
                            self.return_ty = ty;
                        }
                    }
                }
                let operand = value
                    .as_ref()
                    .map(|expr| self.lower_operand(expr, self.return_ty.clone()));
                self.terminate(Terminator::Return(operand));
            }
            StmtKind::Expr(expr) => {
                let ty = self.type_of_expr(expr);
                if ty == MirType::Never {
                    self.lower_expr_discard(expr);
                } else {
                    let place = self.temp("stmt", ty);
                    self.lower_expr(expr, place);
                }
            }
            StmtKind::Item(_) => {}
        }
    }

    fn lower_expr_discard(&mut self, expr: &Expr) {
        let ty = self.type_of_expr(expr);
        let place = self.temp("discard", ty);
        self.lower_expr(expr, place);
    }

    fn lower_block_into(&mut self, block: &Block, dest: Option<&Place>) {
        self.push_scope();
        let count = block.statements.len();

        for (index, stmt) in block.statements.iter().enumerate() {
            let is_last = index + 1 == count;
            if is_last {
                if let StmtKind::Expr(expr) = &stmt.kind {
                    match dest {
                        Some(place) => self.lower_expr(expr, (*place).clone()),
                        None => self.lower_expr_discard(expr),
                    }
                    self.pop_scope();
                    return;
                }
            }

            self.lower_stmt(stmt);
        }

        self.pop_scope();
    }

    fn lower_expr(&mut self, expr: &Expr, dest: Place) {
        let dest_ty = self.type_of_place(&dest);
        if let MirType::Protocol(protocol) = dest_ty {
            let source_ty = self.type_of_expr(expr);
            if !matches!(
                source_ty,
                MirType::Protocol(_) | MirType::Unknown | MirType::Unit | MirType::Never
            ) {
                if let Some(tag) = self.signatures.protocol_tag(&protocol, &source_ty) {
                    let value = self.temp("protocol_value", source_ty);
                    self.lower_expr_raw(expr, value.clone());
                    self.assign(
                        expr.span,
                        dest,
                        Rvalue::WrapProtocol {
                            operand: Operand::Copy(value),
                            protocol,
                            tag,
                        },
                    );
                    return;
                }
                self.error(
                    expr.span,
                    format!("type `{source_ty}` does not implement protocol `{protocol}`"),
                );
                return;
            }
        }
        self.lower_expr_raw(expr, dest);
    }

    fn lower_expr_raw(&mut self, expr: &Expr, dest: Place) {
        match &expr.kind {
            ExprKind::Literal(literal) => {
                self.assign_use(
                    expr.span,
                    dest,
                    Operand::Const(constant_from_literal(literal)),
                );
            }
            ExprKind::Variable(name) => {
                if let Some(local) = self.lookup_local(&name.name) {
                    self.assign_use(expr.span, dest, Operand::Copy(Place::local(local)));
                } else if let Some(binding) = self.captures.get(&name.name).cloned() {
                    self.assign_use(expr.span, dest, Operand::Copy(binding.place));
                } else if self.function_value_type(&name.name).is_some() {
                    self.lower_function_value(expr.span, &name.name, dest);
                } else {
                    self.error(expr.span, format!("unknown local `{}`", name.name));
                }
            }
            ExprKind::Path(path) => {
                let dest_ty = self.type_of_place(&dest);
                if let Some((enum_name, variant)) =
                    self.resolve_enum_variant_path(path, Some(&dest_ty), None)
                {
                    let shape = self
                        .signatures
                        .enum_variant(&enum_name, &variant)
                        .map_or(VariantShape::Unit, |variant| variant.kind.shape());
                    self.assign(
                        expr.span,
                        dest,
                        Rvalue::Aggregate {
                            kind: AggregateKind::EnumVariant {
                                enum_name,
                                variant,
                                shape,
                            },
                            fields: Vec::new(),
                        },
                    );
                } else {
                    let joined = path
                        .iter()
                        .map(|part| part.name.as_str())
                        .collect::<Vec<_>>()
                        .join(".");
                    if self.function_value_type(&joined).is_some() {
                        self.lower_function_value(expr.span, &joined, dest);
                    } else {
                        self.error(
                            expr.span,
                            format!("`{joined}` is not a value in this context"),
                        );
                    }
                }
            }
            ExprKind::Binary { op, left, right } => {
                self.lower_binary(expr, *op, left, right, dest);
            }
            ExprKind::Unary { op, operand } => {
                self.lower_unary(expr, *op, operand, dest);
            }
            ExprKind::Assignment { target, op, value } => {
                self.lower_assignment(expr, target, *op, value, dest);
            }
            ExprKind::Call { callee, args } => {
                self.lower_call(expr, callee, args, dest);
            }
            ExprKind::TypeApply { callee, .. } => {
                self.lower_expr(callee, dest);
            }
            ExprKind::MemberAccess { .. } => {
                if let Some(place) = self.lower_place(expr) {
                    self.assign_use(expr.span, dest, Operand::Copy(place));
                } else {
                    self.error(expr.span, "expression is not a place");
                }
            }
            ExprKind::Index { target, index } => {
                if let MirType::Array { size: None, .. } = self.type_of_expr(target) {
                    self.lower_dynamic_index(expr.span, target, index, dest);
                } else if let Some(place) = self.lower_place(expr) {
                    self.assign_use(expr.span, dest, Operand::Copy(place));
                } else {
                    self.error(expr.span, "expression is not a place");
                }
            }
            ExprKind::Array(items) => {
                let element_ty = items
                    .first()
                    .map_or(MirType::Unknown, |item| self.type_of_expr(item));
                let mut fields = Vec::with_capacity(items.len());
                for item in items {
                    fields.push(self.lower_operand(item, element_ty.clone()));
                }
                self.assign(
                    expr.span,
                    dest,
                    Rvalue::Aggregate {
                        kind: AggregateKind::Array,
                        fields,
                    },
                );
            }
            ExprKind::Tuple(items) => {
                let types = items
                    .iter()
                    .map(|item| self.type_of_expr(item))
                    .collect::<Vec<_>>();
                let mut fields = Vec::with_capacity(items.len());
                for (item, ty) in items.iter().zip(types) {
                    fields.push(self.lower_operand(item, ty));
                }
                self.assign(
                    expr.span,
                    dest,
                    Rvalue::Aggregate {
                        kind: AggregateKind::Tuple,
                        fields,
                    },
                );
            }
            ExprKind::StructLiteral { path, fields } => {
                self.lower_struct_literal(expr, path, fields, dest);
            }
            ExprKind::Block(block) | ExprKind::RawBlock(block) => {
                self.lower_block_expr(block, &dest);
            }
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.lower_if(expr, condition, then_branch, else_branch.as_deref(), dest);
            }
            ExprKind::Match { value, arms, .. } => {
                self.lower_match(expr, value, arms, dest);
            }
            ExprKind::While { condition, body } => {
                self.lower_while(expr, condition, body);
            }
            ExprKind::For {
                pattern,
                iter,
                body,
            } => {
                self.lower_for(expr, pattern, iter, body);
            }
            ExprKind::Loop { body } => {
                self.lower_loop(expr, body, dest);
            }
            ExprKind::Break(value) => {
                self.lower_break(expr, value.as_deref());
            }
            ExprKind::Continue => {
                if let Some(context) = self.loops.last() {
                    let target = context.continue_block;
                    self.terminate(Terminator::Goto(target));
                } else {
                    self.error(expr.span, "`continue` outside of a loop");
                }
            }
            ExprKind::Return(value) => {
                let operand = value
                    .as_deref()
                    .map(|expr| self.lower_operand(expr, self.return_ty.clone()));
                self.terminate(Terminator::Return(operand));
            }
            ExprKind::Lambda {
                params,
                return_type,
                body,
            } => {
                self.lower_lambda(expr.span, params, return_type.as_ref(), body, dest);
            }
            ExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                let element_ty = start
                    .as_deref()
                    .map(|expr| self.type_of_expr(expr))
                    .or_else(|| end.as_deref().map(|expr| self.type_of_expr(expr)))
                    .unwrap_or_else(MirType::i64);
                let mut fields = Vec::new();
                fields.push(
                    start
                        .as_deref()
                        .map_or(Operand::Const(Constant::Nil), |expr| {
                            self.lower_operand(expr, element_ty.clone())
                        }),
                );
                fields.push(
                    end.as_deref()
                        .map_or(Operand::Const(Constant::Nil), |expr| {
                            self.lower_operand(expr, element_ty.clone())
                        }),
                );
                if *inclusive {
                    fields.push(Operand::Const(Constant::Bool(true)));
                }
                self.assign(
                    expr.span,
                    dest,
                    Rvalue::Aggregate {
                        kind: AggregateKind::Range,
                        fields,
                    },
                );
            }
            ExprKind::Cast {
                expr: value,
                target_type,
            } => {
                let operand = self.lower_operand(value, self.type_of_expr(value));
                let target = self.resolve_bound_type(target_type);
                self.assign(expr.span, dest, Rvalue::Cast { operand, target });
            }
            ExprKind::Sizeof(ty) => {
                let ty = self.resolve_bound_type(ty);
                self.assign(expr.span, dest, Rvalue::SizeOf(ty));
            }
            ExprKind::Alignof(ty) => {
                let ty = self.resolve_bound_type(ty);
                self.assign(expr.span, dest, Rvalue::AlignOf(ty));
            }
        }
    }

    fn lower_block_expr(&mut self, block: &Block, dest: &Place) {
        let ty = self.type_of_block(block);
        let dest_ty = self.type_of_place(dest);
        if dest_ty.is_unit() && !ty.is_unit() && ty != MirType::Never {
            let temp = self.temp("block", ty);
            self.lower_block_into(block, Some(&temp));
        } else {
            self.lower_block_into(block, Some(dest));
        }
    }

    fn lower_binary(&mut self, expr: &Expr, op: BinaryOp, left: &Expr, right: &Expr, dest: Place) {
        match op {
            BinaryOp::And | BinaryOp::Or => {
                self.lower_logical(expr.span, left, right, op == BinaryOp::And, dest);
            }
            BinaryOp::Pipe => {
                let call = match &right.kind {
                    ExprKind::Call { callee, args } => {
                        let mut piped = Vec::with_capacity(args.len() + 1);
                        piped.push(CallArg::positional((*left).clone()));
                        piped.extend(args.iter().cloned());
                        Expr::new(
                            ExprKind::Call {
                                callee: callee.clone(),
                                args: piped,
                            },
                            right.span,
                        )
                    }
                    _ => Expr::new(
                        ExprKind::Call {
                            callee: Box::new((*right).clone()),
                            args: vec![CallArg::positional((*left).clone())],
                        },
                        expr.span,
                    ),
                };
                self.lower_expr(&call, dest);
            }
            _ => {
                let left_ty = self.type_of_expr(left);
                let right_ty = self.type_of_expr(right);
                if op == BinaryOp::Add
                    && (left_ty == MirType::String || right_ty == MirType::String)
                {
                    let left_operand = self.lower_string_concat_operand(left, &left_ty);
                    let right_operand = self.lower_string_concat_operand(right, &right_ty);
                    if let Some(op) = binary_op(op) {
                        self.assign(
                            expr.span,
                            dest,
                            Rvalue::Binary {
                                op,
                                left: left_operand,
                                right: right_operand,
                            },
                        );
                    }
                    return;
                }
                let operand_ty = MirType::promote_numeric(&left_ty, &right_ty);
                let left_operand = self.lower_operand(left, operand_ty.clone());
                let right_operand = self.lower_operand(right, operand_ty);
                if let Some(op) = binary_op(op) {
                    self.assign(
                        expr.span,
                        dest,
                        Rvalue::Binary {
                            op,
                            left: left_operand,
                            right: right_operand,
                        },
                    );
                } else {
                    self.error(
                        expr.span,
                        format!("operator `{op}` is not supported in MIR"),
                    );
                }
            }
        }
    }

    fn lower_string_concat_operand(&mut self, expr: &Expr, ty: &MirType) -> Operand {
        if *ty == MirType::String || *ty == MirType::Unknown {
            return self.lower_operand(expr, MirType::String);
        }
        let source = self.temp("concat_part", ty.clone());
        self.lower_expr(expr, source.clone());
        let cast = self.temp("concat_str", MirType::String);
        self.assign(
            expr.span,
            cast.clone(),
            Rvalue::Cast {
                operand: Operand::Copy(source),
                target: MirType::String,
            },
        );
        Operand::Copy(cast)
    }

    fn lower_logical(
        &mut self,
        span: aurora_ast::Span,
        left: &Expr,
        right: &Expr,
        is_and: bool,
        dest: Place,
    ) {
        let left_operand = self.lower_operand(left, MirType::Bool);
        self.assign_use(span, dest.clone(), left_operand.clone());

        let rhs_block = self.new_block();
        let end_block = self.new_block();
        let (then_block, else_block) = if is_and {
            (rhs_block, end_block)
        } else {
            (end_block, rhs_block)
        };
        self.terminate(Terminator::If {
            cond: left_operand,
            then_block,
            else_block,
        });

        self.current = rhs_block;
        let right_operand = self.lower_operand(right, MirType::Bool);
        self.assign_use(span, dest, right_operand);
        self.goto(end_block);

        self.current = end_block;
    }

    fn lower_unary(&mut self, expr: &Expr, op: UnaryOp, operand: &Expr, dest: Place) {
        match op {
            UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot => {
                let operand_ty = self.type_of_expr(operand);
                let value = self.lower_operand(operand, operand_ty);
                let op = match op {
                    UnaryOp::Neg => UnOp::Neg,
                    UnaryOp::Not => UnOp::Not,
                    UnaryOp::BitNot => UnOp::BitNot,
                    _ => unreachable!(),
                };
                self.assign(expr.span, dest, Rvalue::Unary { op, operand: value });
            }
            UnaryOp::Deref => {
                if let Some(place) = self.lower_place(expr) {
                    self.assign_use(expr.span, dest, Operand::Copy(place));
                } else {
                    let value = self.lower_operand(operand, self.type_of_expr(operand));
                    self.assign(
                        expr.span,
                        dest,
                        Rvalue::Unary {
                            op: UnOp::Deref,
                            operand: value,
                        },
                    );
                }
            }
            UnaryOp::AddressOf | UnaryOp::AddressOfMut => {
                if let Some(place) = self.lower_place(operand) {
                    self.assign(
                        expr.span,
                        dest,
                        Rvalue::AddressOf {
                            place,
                            mutable: op == UnaryOp::AddressOfMut,
                        },
                    );
                } else {
                    self.error(expr.span, "`ref` expects a place expression");
                }
            }
        }
    }

    fn lower_dynamic_index(
        &mut self,
        span: aurora_ast::Span,
        target: &Expr,
        index: &Expr,
        dest: Place,
    ) {
        let target_ty = self.type_of_expr(target);
        let array = self.lower_operand(target, target_ty);
        let index = self.lower_operand(index, MirType::i64());
        self.assign(
            span,
            dest,
            Rvalue::Call {
                callee: Callee::Function("array.get".to_string()),
                args: vec![array, index],
            },
        );
    }

    fn lower_dynamic_index_assignment(
        &mut self,
        span: aurora_ast::Span,
        target: &Expr,
        index: &Expr,
        op: AssignOp,
        value: &Expr,
        element: MirType,
    ) {
        let target_ty = self.type_of_expr(target);
        let array = self.lower_operand(target, target_ty);
        let index_operand = self.lower_operand(index, MirType::i64());
        let stored = if op == AssignOp::Assign {
            self.lower_operand(value, element)
        } else if let Some(bin_op) = assign_op(op) {
            let current = self.temp("index", element.clone());
            self.assign(
                span,
                current.clone(),
                Rvalue::Call {
                    callee: Callee::Function("array.get".to_string()),
                    args: vec![array.clone(), index_operand.clone()],
                },
            );
            let rhs = self.lower_operand(value, element.clone());
            let updated = self.temp("index", element);
            self.assign(
                span,
                updated.clone(),
                Rvalue::Binary {
                    op: bin_op,
                    left: Operand::Copy(current),
                    right: rhs,
                },
            );
            Operand::Copy(updated)
        } else {
            self.error(span, "unsupported compound assignment operator");
            return;
        };
        let unit = self.temp("set", MirType::Unit);
        self.assign(
            span,
            unit,
            Rvalue::Call {
                callee: Callee::Function("array.set".to_string()),
                args: vec![array, index_operand, stored],
            },
        );
    }

    fn lower_assignment(
        &mut self,
        expr: &Expr,
        target: &Expr,
        op: AssignOp,
        value: &Expr,
        _dest: Place,
    ) {
        if let ExprKind::Index {
            target: array,
            index,
        } = &target.kind
        {
            if let MirType::Array {
                element,
                size: None,
            } = self.type_of_expr(array)
            {
                self.lower_dynamic_index_assignment(expr.span, array, index, op, value, *element);
                return;
            }
        }
        let Some(place) = self.lower_place(target) else {
            self.error(target.span, "assignment target is not a place");
            return;
        };
        let place_ty = self.type_of_place(&place);
        let value_operand = self.lower_operand(value, place_ty.clone());

        if op == AssignOp::Assign {
            self.assign(expr.span, place, Rvalue::Use(value_operand));
        } else if let Some(bin_op) = assign_op(op) {
            self.assign(
                expr.span,
                place.clone(),
                Rvalue::Binary {
                    op: bin_op,
                    left: Operand::Copy(place.clone()),
                    right: value_operand,
                },
            );
        } else {
            self.error(expr.span, "unsupported compound assignment operator");
        }
    }

    fn lower_if(
        &mut self,
        expr: &Expr,
        condition: &Expr,
        then_branch: &Block,
        else_branch: Option<&Expr>,
        dest: Place,
    ) {
        let cond = self.lower_operand(condition, MirType::Bool);
        let result_ty = self.type_of_expr(expr);
        let dest_is_unit = self.type_of_place(&dest).is_unit();
        let has_value = else_branch.is_some() && !result_ty.is_unit();
        let result_place = if has_value {
            Some(self.temp("if_result", result_ty))
        } else {
            None
        };

        let then_block = self.new_block();
        let else_block = self.new_block();
        let join_block = self.new_block();

        self.terminate(Terminator::If {
            cond,
            then_block,
            else_block,
        });

        self.current = then_block;
        self.lower_block_into(then_branch, result_place.as_ref());
        self.goto(join_block);

        self.current = else_block;
        if let Some(else_expr) = else_branch {
            match &result_place {
                Some(place) => self.lower_expr(else_expr, place.clone()),
                None => self.lower_expr_discard(else_expr),
            }
        }
        self.goto(join_block);

        self.current = join_block;
        if let Some(place) = result_place {
            if !dest_is_unit {
                self.assign_use(expr.span, dest, Operand::Copy(place));
            }
        }
    }

    fn lower_match(
        &mut self,
        expr: &Expr,
        scrutinee: &Expr,
        arms: &[aurora_ast::MatchArm],
        dest: Place,
    ) {
        let scrutinee_place = self.lower_place_or_temp(scrutinee);

        let result_ty = self.type_of_expr(expr);
        let dest_is_unit = self.type_of_place(&dest).is_unit();
        let result_place = if result_ty.is_unit() || result_ty == MirType::Never || dest_is_unit {
            None
        } else {
            Some(self.temp("match_result", result_ty))
        };

        let join_block = self.new_block();
        let failure_block = self.new_block();
        if arms.is_empty() {
            self.goto(failure_block);
        }
        let mut test_block = self.current;

        for (index, arm) in arms.iter().enumerate() {
            self.current = test_block;
            let bind_block = self.new_block();
            let body_block = self.new_block();
            let next_test = if index + 1 < arms.len() {
                self.new_block()
            } else {
                failure_block
            };

            let test = self.lower_pattern_test(expr.span, &scrutinee_place, &arm.pattern);
            let irrefutable = test.is_none() && arm.guard.is_none();
            match test {
                Some(condition) => {
                    self.terminate(Terminator::If {
                        cond: condition,
                        then_block: bind_block,
                        else_block: next_test,
                    });
                }
                None => {
                    self.goto(bind_block);
                }
            }

            self.current = bind_block;
            self.push_scope();
            self.bind_pattern(expr.span, &scrutinee_place, &arm.pattern);

            if let Some(guard) = &arm.guard {
                let guard = self.lower_operand(guard, MirType::Bool);
                self.terminate(Terminator::If {
                    cond: guard,
                    then_block: body_block,
                    else_block: next_test,
                });
            } else {
                self.goto(body_block);
            }

            self.lower_match_body(arm, body_block, result_place.as_ref(), join_block);
            self.pop_scope();

            if irrefutable {
                if next_test != failure_block {
                    // Later arms cannot match after an irrefutable pattern.
                    self.current = next_test;
                    self.terminate(Terminator::Unreachable);
                }
                break;
            }

            test_block = next_test;
        }

        self.current = failure_block;
        self.terminate(Terminator::Unreachable);

        self.current = join_block;
        if let Some(place) = result_place {
            self.assign_use(expr.span, dest, Operand::Copy(place));
        }
    }

    fn lower_match_body(
        &mut self,
        arm: &aurora_ast::MatchArm,
        body_block: BlockId,
        result_place: Option<&Place>,
        join_block: BlockId,
    ) {
        self.current = body_block;
        match result_place {
            Some(place) => self.lower_expr(&arm.body, place.clone()),
            None => self.lower_expr_discard(&arm.body),
        }
        self.goto(join_block);
    }

    fn lower_pattern_test(
        &mut self,
        span: aurora_ast::Span,
        place: &Place,
        pattern: &Pattern,
    ) -> Option<Operand> {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Variable(_) => None,
            PatternKind::Literal(Literal::String(_)) => {
                self.error(
                    pattern.span,
                    "string literal patterns are not supported by MIR lowering yet",
                );
                None
            }
            PatternKind::Literal(literal) => Some(self.lower_compare(
                span,
                Operand::Copy(place.clone()),
                Operand::Const(constant_from_literal(literal)),
            )),
            PatternKind::Path(path) => {
                let path_ty = self.type_of_place(place);
                let Some((enum_name, variant)) =
                    self.resolve_enum_variant_path(path, Some(&path_ty), None)
                else {
                    self.error(pattern.span, "unsupported match pattern");
                    return None;
                };
                self.lower_tag_test(span, place, &enum_name, &variant)
            }
            PatternKind::EnumTuple { path, patterns } => {
                let path_ty = self.type_of_place(place);
                let Some((enum_name, variant)) =
                    self.resolve_enum_variant_path(path, Some(&path_ty), None)
                else {
                    self.error(pattern.span, "unsupported enum pattern");
                    return None;
                };
                let mut test = self.lower_tag_test(span, place, &enum_name, &variant);
                for (index, subpattern) in patterns.iter().enumerate() {
                    let sub_place = place
                        .clone()
                        .downcast(variant.clone())
                        .index(Operand::Const(Constant::Int(
                            i64::try_from(index).unwrap_or(0),
                        )));
                    if let Some(sub_test) = self.lower_pattern_test(span, &sub_place, subpattern) {
                        test = Some(match test {
                            Some(current) => {
                                self.lower_bool_binary(span, BinOp::BitAnd, current, sub_test)
                            }
                            None => sub_test,
                        });
                    }
                }
                test
            }
            PatternKind::EnumStruct { path, fields } => {
                let path_ty = self.type_of_place(place);
                let Some((enum_name, variant)) =
                    self.resolve_enum_variant_path(path, Some(&path_ty), None)
                else {
                    self.error(pattern.span, "unsupported enum pattern");
                    return None;
                };
                let mut test = self.lower_tag_test(span, place, &enum_name, &variant);
                for (name, subpattern) in fields {
                    let sub_place = place
                        .clone()
                        .downcast(variant.clone())
                        .field(name.name.clone());
                    if let Some(sub_test) = self.lower_pattern_test(span, &sub_place, subpattern) {
                        test = Some(match test {
                            Some(current) => {
                                self.lower_bool_binary(span, BinOp::BitAnd, current, sub_test)
                            }
                            None => sub_test,
                        });
                    }
                }
                test
            }
            PatternKind::Tuple(patterns) => {
                let mut test: Option<Operand> = None;
                for (index, subpattern) in patterns.iter().enumerate() {
                    let sub_place = place.clone().index(Operand::Const(Constant::Int(
                        i64::try_from(index).unwrap_or(0),
                    )));
                    if let Some(sub_test) = self.lower_pattern_test(span, &sub_place, subpattern) {
                        test = Some(match test {
                            Some(current) => {
                                self.lower_bool_binary(span, BinOp::BitAnd, current, sub_test)
                            }
                            None => sub_test,
                        });
                    }
                }
                test
            }
            PatternKind::Or(patterns) => {
                let mut combined: Option<Operand> = None;
                for subpattern in patterns {
                    let Some(test) = self.lower_pattern_test(span, place, subpattern) else {
                        // An irrefutable branch makes the whole or-pattern
                        // irrefutable rather than aborting the loop.
                        return None;
                    };
                    combined = Some(match combined {
                        Some(current) => self.lower_bool_binary(span, BinOp::BitOr, current, test),
                        None => test,
                    });
                }
                combined
            }
        }
    }

    fn lower_tag_test(
        &mut self,
        span: aurora_ast::Span,
        place: &Place,
        enum_name: &str,
        variant: &str,
    ) -> Option<Operand> {
        let index = self.signatures.enum_variant_index(enum_name, variant)?;
        let tag_place = self.temp("tag", MirType::i64());
        self.assign(span, tag_place.clone(), Rvalue::Discriminant(place.clone()));
        Some(self.lower_compare(
            span,
            Operand::Copy(tag_place),
            Operand::Const(Constant::Int(i64::try_from(index).unwrap_or(0))),
        ))
    }

    fn lower_compare(&mut self, span: aurora_ast::Span, left: Operand, right: Operand) -> Operand {
        let place = self.temp("cmp", MirType::Bool);
        self.assign(
            span,
            place.clone(),
            Rvalue::Binary {
                op: BinOp::Eq,
                left,
                right,
            },
        );
        Operand::Copy(place)
    }

    fn lower_bool_binary(
        &mut self,
        span: aurora_ast::Span,
        op: BinOp,
        left: Operand,
        right: Operand,
    ) -> Operand {
        let place = self.temp("bool_op", MirType::Bool);
        self.assign(span, place.clone(), Rvalue::Binary { op, left, right });
        Operand::Copy(place)
    }

    fn bind_pattern(&mut self, span: aurora_ast::Span, place: &Place, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Literal(_) | PatternKind::Path(_) => {}
            PatternKind::Variable(name) => {
                let ty = self.type_of_place(place);
                let local = self.new_local(name.name.clone(), ty, true);
                self.declare(&name.name, local);
                self.assign_use(span, Place::local(local), Operand::Copy(place.clone()));
            }
            PatternKind::EnumTuple { path, patterns } => {
                let path_ty = self.type_of_place(place);
                let Some((_, variant)) = self.resolve_enum_variant_path(path, Some(&path_ty), None)
                else {
                    return;
                };
                for (index, subpattern) in patterns.iter().enumerate() {
                    let sub_place = place
                        .clone()
                        .downcast(variant.clone())
                        .index(Operand::Const(Constant::Int(
                            i64::try_from(index).unwrap_or(0),
                        )));
                    self.bind_pattern(span, &sub_place, subpattern);
                }
            }
            PatternKind::EnumStruct { path, fields } => {
                let path_ty = self.type_of_place(place);
                let Some((_, variant)) = self.resolve_enum_variant_path(path, Some(&path_ty), None)
                else {
                    return;
                };
                for (name, subpattern) in fields {
                    let sub_place = place
                        .clone()
                        .downcast(variant.clone())
                        .field(name.name.clone());
                    self.bind_pattern(span, &sub_place, subpattern);
                }
            }
            PatternKind::Tuple(patterns) => {
                for (index, subpattern) in patterns.iter().enumerate() {
                    let sub_place = place.clone().index(Operand::Const(Constant::Int(
                        i64::try_from(index).unwrap_or(0),
                    )));
                    self.bind_pattern(span, &sub_place, subpattern);
                }
            }
            PatternKind::Or(patterns) => {
                if let Some(first) = patterns.first() {
                    self.bind_pattern(span, place, first);
                }
            }
        }
    }

    fn lower_while(&mut self, _expr: &Expr, condition: &Expr, body: &Block) {
        let condition_block = self.new_block();
        let body_block = self.new_block();
        let exit_block = self.new_block();

        self.goto(condition_block);
        self.current = condition_block;
        let cond = self.lower_operand(condition, MirType::Bool);
        self.terminate(Terminator::If {
            cond,
            then_block: body_block,
            else_block: exit_block,
        });

        self.current = body_block;
        self.loops.push(LoopContext {
            continue_block: condition_block,
            break_block: exit_block,
            result: None,
            result_ty: MirType::Unit,
        });
        self.lower_block_into(body, None);
        self.loops.pop();
        self.goto(condition_block);

        self.current = exit_block;
    }

    fn lower_for(&mut self, expr: &Expr, pattern: &Pattern, iter: &Expr, body: &Block) {
        let iter_ty = self.type_of_expr(iter);
        if let MirType::Array { element, size } = iter_ty.clone() {
            self.lower_for_array(expr, pattern, iter, body, iter_ty, *element, size);
            return;
        }
        let ExprKind::Range {
            start,
            end,
            inclusive,
        } = &iter.kind
        else {
            self.error(
                iter.span,
                "only range and array iteration are supported by MIR lowering for now",
            );
            return;
        };

        let element_ty = start
            .as_deref()
            .map(|expr| self.type_of_expr(expr))
            .or_else(|| end.as_deref().map(|expr| self.type_of_expr(expr)))
            .unwrap_or_else(MirType::i64);

        let start_operand = start
            .as_deref()
            .map_or(Operand::Const(Constant::Int(0)), |expr| {
                self.lower_operand(expr, element_ty.clone())
            });
        let end_operand = if let Some(expr) = end.as_deref() {
            self.lower_operand(expr, element_ty.clone())
        } else {
            self.error(
                iter.span,
                "open-ended ranges are not supported by MIR lowering",
            );
            Operand::Const(Constant::Int(0))
        };

        let name = match &pattern.kind {
            PatternKind::Variable(name) => name.name.clone(),
            PatternKind::Wildcard => "_for".to_string(),
            _ => {
                self.error(
                    pattern.span,
                    "destructuring patterns are not supported by MIR lowering",
                );
                "_for".to_string()
            }
        };

        self.push_scope();
        let variable = self.new_local(name.clone(), element_ty, true);
        self.declare(&name, variable);
        self.assign(
            expr.span,
            Place::local(variable),
            Rvalue::Use(start_operand),
        );

        let condition_block = self.new_block();
        let body_block = self.new_block();
        let increment_block = self.new_block();
        let exit_block = self.new_block();

        self.goto(condition_block);
        self.current = condition_block;
        let condition_local = self.new_local("for_cond", MirType::Bool, false);
        let comparison = if *inclusive { BinOp::Le } else { BinOp::Lt };
        self.assign(
            expr.span,
            Place::local(condition_local),
            Rvalue::Binary {
                op: comparison,
                left: Operand::local(variable),
                right: end_operand,
            },
        );
        self.terminate(Terminator::If {
            cond: Operand::local(condition_local),
            then_block: body_block,
            else_block: exit_block,
        });

        self.current = body_block;
        self.loops.push(LoopContext {
            continue_block: increment_block,
            break_block: exit_block,
            result: None,
            result_ty: MirType::Unit,
        });
        self.lower_block_into(body, None);
        self.loops.pop();
        self.goto(increment_block);

        self.current = increment_block;
        self.assign(
            expr.span,
            Place::local(variable),
            Rvalue::Binary {
                op: BinOp::Add,
                left: Operand::local(variable),
                right: Operand::Const(Constant::Int(1)),
            },
        );
        self.goto(condition_block);

        self.current = exit_block;
        self.pop_scope();
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_for_array(
        &mut self,
        expr: &Expr,
        pattern: &Pattern,
        iter: &Expr,
        body: &Block,
        iter_ty: MirType,
        element_ty: MirType,
        size: Option<usize>,
    ) {
        let array_operand = self.lower_operand(iter, iter_ty.clone());
        self.push_scope();
        let array_local = self.new_local("for_iter", iter_ty, false);
        self.assign(
            iter.span,
            Place::local(array_local),
            Rvalue::Use(array_operand),
        );

        let length_local = if size.is_none() {
            let len = self.new_local("for_len", MirType::i64(), false);
            self.assign(
                iter.span,
                Place::local(len),
                Rvalue::Call {
                    callee: Callee::Function("len".to_string()),
                    args: vec![Operand::local(array_local)],
                },
            );
            Some(len)
        } else {
            None
        };

        let index_local = self.new_local("for_index", MirType::i64(), true);
        self.assign(
            expr.span,
            Place::local(index_local),
            Rvalue::Use(Operand::Const(Constant::Int(0))),
        );

        let condition_block = self.new_block();
        let body_block = self.new_block();
        let increment_block = self.new_block();
        let exit_block = self.new_block();

        self.goto(condition_block);
        self.current = condition_block;
        let condition_local = self.new_local("for_cond", MirType::Bool, false);
        let bound = match (size, length_local) {
            (Some(size), _) => {
                Operand::Const(Constant::Int(i64::try_from(size).unwrap_or(i64::MAX)))
            }
            (None, Some(length)) => Operand::local(length),
            (None, None) => Operand::Const(Constant::Int(0)),
        };
        self.assign(
            expr.span,
            Place::local(condition_local),
            Rvalue::Binary {
                op: BinOp::Lt,
                left: Operand::local(index_local),
                right: bound,
            },
        );
        self.terminate(Terminator::If {
            cond: Operand::local(condition_local),
            then_block: body_block,
            else_block: exit_block,
        });

        self.current = body_block;
        let element_place = if size.is_none() {
            let element_local = self.new_local("for_elem", element_ty, false);
            self.assign(
                iter.span,
                Place::local(element_local),
                Rvalue::Call {
                    callee: Callee::Function("array.get".to_string()),
                    args: vec![Operand::local(array_local), Operand::local(index_local)],
                },
            );
            Place::local(element_local)
        } else {
            Place::local(array_local).index(Operand::Copy(Place::local(index_local)))
        };
        let bind_block = self.new_block();
        match self.lower_pattern_test(iter.span, &element_place, pattern) {
            Some(condition) => {
                self.terminate(Terminator::If {
                    cond: condition,
                    then_block: bind_block,
                    else_block: increment_block,
                });
            }
            None => {
                self.goto(bind_block);
            }
        }
        self.current = bind_block;
        self.loops.push(LoopContext {
            continue_block: increment_block,
            break_block: exit_block,
            result: None,
            result_ty: MirType::Unit,
        });
        self.bind_pattern(iter.span, &element_place, pattern);
        self.lower_block_into(body, None);
        self.loops.pop();
        self.goto(increment_block);

        self.current = increment_block;
        self.assign(
            expr.span,
            Place::local(index_local),
            Rvalue::Binary {
                op: BinOp::Add,
                left: Operand::local(index_local),
                right: Operand::Const(Constant::Int(1)),
            },
        );
        self.goto(condition_block);

        self.current = exit_block;
        self.pop_scope();
    }

    fn lower_loop(&mut self, expr: &Expr, body: &Block, dest: Place) {
        let break_ty = self.break_value_type(body);
        let dest_is_unit = self.type_of_place(&dest).is_unit();
        let result_place = if break_ty.is_unit() {
            None
        } else {
            Some(self.temp("loop_value", break_ty.clone()))
        };

        let body_block = self.new_block();
        let exit_block = self.new_block();
        self.goto(body_block);
        self.current = body_block;

        self.loops.push(LoopContext {
            continue_block: body_block,
            break_block: exit_block,
            result: result_place.clone(),
            result_ty: break_ty,
        });
        self.lower_block_into(body, None);
        self.loops.pop();
        self.goto(body_block);

        self.current = exit_block;
        if let Some(place) = result_place {
            if !dest_is_unit {
                self.assign_use(expr.span, dest, Operand::Copy(place));
            }
        }
    }

    fn lower_break(&mut self, expr: &Expr, value: Option<&Expr>) {
        let Some(context) = self.loops.last().cloned() else {
            self.error(expr.span, "`break` outside of a loop");
            return;
        };

        if let Some(value) = value {
            if let Some(result) = &context.result {
                let operand = self.lower_operand(value, context.result_ty.clone());
                self.assign_use(expr.span, result.clone(), operand);
            } else {
                let ty = self.type_of_expr(value);
                let place = self.temp("break_value", ty.clone());
                self.lower_expr(value, place);
                if !ty.is_unit() && ty != MirType::Never {
                    self.error(expr.span, "`break` value used in a loop that yields unit");
                }
            }
        }

        self.terminate(Terminator::Goto(context.break_block));
    }

    fn resolve_call_signature(
        &mut self,
        span: aurora_ast::Span,
        name: &str,
        sig: Option<&FnSig>,
        explicit: Option<&[TypeExpr]>,
        arg_types: &[MirType],
    ) -> (String, Vec<MirType>) {
        let Some(sig) = sig else {
            return (name.to_string(), Vec::new());
        };
        if sig.type_params.is_empty() {
            let bindings = HashMap::new();
            let params = sig
                .raw_params
                .iter()
                .map(|ty| self.signatures.resolve_type_bound(ty, &bindings))
                .collect();
            return (name.to_string(), params);
        }
        let bindings = infer_type_bindings(sig, arg_types, explicit, self.signatures);
        let params = sig
            .raw_params
            .iter()
            .map(|ty| self.signatures.resolve_type_bound(ty, &bindings))
            .collect();
        if let Some(mangled) = self.signatures.instantiate_generic(name, sig, &bindings) {
            (mangled, params)
        } else {
            self.error(
                span,
                format!("cannot infer type arguments for generic function `{name}`"),
            );
            (name.to_string(), params)
        }
    }

    fn lower_call(&mut self, expr: &Expr, callee: &Expr, args: &[CallArg], dest: Place) {
        if let Some(path) = expr_path_parts(callee) {
            let dest_ty = self.type_of_place(&dest);
            let actuals = args
                .iter()
                .map(|arg| {
                    (
                        arg.name.as_ref().map(|name| name.name.as_str()),
                        self.type_of_expr(&arg.value),
                    )
                })
                .collect::<Vec<_>>();
            if let Some((enum_name, variant)) =
                self.resolve_enum_variant_path(&path, Some(&dest_ty), Some(&actuals))
            {
                let shape = self
                    .signatures
                    .enum_variant(&enum_name, &variant)
                    .map_or(VariantShape::Tuple, |variant| variant.kind.shape());
                let declared = self
                    .signatures
                    .enum_variant(&enum_name, &variant)
                    .map(|variant| variant.kind.clone());
                let fields = match &declared {
                    Some(VariantKind::Struct(declared))
                        if args.iter().all(|arg| arg.name.is_some()) =>
                    {
                        let mut fields = Vec::with_capacity(declared.len());
                        for expected in declared {
                            match args.iter().find(|arg| {
                                arg.name
                                    .as_ref()
                                    .is_some_and(|name| name.name == expected.name)
                            }) {
                                Some(arg) => {
                                    fields
                                        .push(self.lower_operand(&arg.value, expected.ty.clone()));
                                }
                                None => self.error(
                                    expr.span,
                                    format!(
                                        "missing field `{}` in enum variant construction",
                                        expected.name
                                    ),
                                ),
                            }
                        }
                        fields
                    }
                    _ => {
                        let params = match &declared {
                            Some(VariantKind::Tuple(types)) => types.clone(),
                            Some(VariantKind::Struct(fields)) => {
                                fields.iter().map(|field| field.ty.clone()).collect()
                            }
                            _ => Vec::new(),
                        };
                        let mut fields = Vec::with_capacity(args.len());
                        for (index, arg) in args.iter().enumerate() {
                            let expected = params.get(index).cloned().unwrap_or(MirType::Unknown);
                            fields.push(self.lower_operand(&arg.value, expected));
                        }
                        fields
                    }
                };
                self.assign(
                    expr.span,
                    dest,
                    Rvalue::Aggregate {
                        kind: AggregateKind::EnumVariant {
                            enum_name,
                            variant,
                            shape,
                        },
                        fields,
                    },
                );
                return;
            }
        }

        let (target, explicit) = match &callee.kind {
            ExprKind::TypeApply { callee, type_args } => (&**callee, Some(type_args.as_slice())),
            _ => (callee, None),
        };
        let arg_types: Vec<MirType> = args
            .iter()
            .map(|arg| self.type_of_expr(&arg.value))
            .collect();

        if let ExprKind::Variable(name) = &target.kind {
            if self.lookup_local(&name.name).is_some() || self.captures.contains_key(&name.name) {
                self.lower_indirect_call(expr.span, target, args, dest);
                return;
            }
        } else if expr_path_parts(target).is_none()
            && matches!(self.type_of_expr(target), MirType::Function { .. })
        {
            self.lower_indirect_call(expr.span, target, args, dest);
            return;
        }

        let (callee, expected_params) = if let ExprKind::MemberAccess { object, member } =
            &target.kind
        {
            if let Some(module_path) = self.module_path(object) {
                let name = format!("{module_path}.{}", member.name);
                let signature = self.signatures.function_signature(&name).cloned();
                let (name, params) = self.resolve_call_signature(
                    expr.span,
                    &name,
                    signature.as_ref(),
                    explicit,
                    &arg_types,
                );
                (Callee::Function(name), params)
            } else {
                let receiver_ty = self.type_of_expr(object);
                let receiver = self.lower_operand(object, receiver_ty.clone());
                if let MirType::Protocol(protocol) = &receiver_ty {
                    let Some((params, ret)) =
                        self.signatures.protocol_signature(protocol, &member.name)
                    else {
                        self.error(
                            expr.span,
                            format!("protocol `{protocol}` has no method `{}`", member.name),
                        );
                        return;
                    };
                    let param_list: Vec<MirType> = params.into_iter().skip(1).collect();
                    let mut operands = Vec::with_capacity(args.len());
                    for (index, arg) in args.iter().enumerate() {
                        let expected = param_list
                            .get(index)
                            .cloned()
                            .unwrap_or_else(|| self.type_of_expr(&arg.value));
                        operands.push(self.lower_operand(&arg.value, expected));
                    }
                    self.lower_protocol_dispatch(
                        expr.span,
                        protocol,
                        &member.name,
                        &receiver,
                        &operands,
                        &ret,
                        dest,
                    );
                    return;
                }
                let resolved = self.signatures.resolve_method(&receiver_ty, &member.name);
                if let Some(instance) = resolved.as_ref().and_then(|method| method.instance.clone())
                {
                    self.signatures.queue_pending(instance);
                }
                let params = resolved.map_or_else(Vec::new, |method| {
                    method.params.into_iter().skip(1).collect()
                });
                (
                    Callee::Method {
                        receiver,
                        name: member.name.clone(),
                    },
                    params,
                )
            }
        } else {
            let name = expr_path_parts(target).map_or_else(
                || "<unknown>".to_string(),
                |parts| {
                    parts
                        .iter()
                        .map(|part| part.name.as_str())
                        .collect::<Vec<_>>()
                        .join(".")
                },
            );
            let signature = self.signatures.function_signature(&name).cloned();
            let (name, params) = self.resolve_call_signature(
                expr.span,
                &name,
                signature.as_ref(),
                explicit,
                &arg_types,
            );
            (Callee::Function(name), params)
        };

        let callee = match callee {
            Callee::Function(name) if matches!(name.as_str(), "mem.copy" | "mem.fill") => {
                Callee::Intrinsic(name)
            }
            other => other,
        };

        let mut operands = Vec::with_capacity(args.len());
        for (index, arg) in args.iter().enumerate() {
            let expected = expected_params
                .get(index)
                .cloned()
                .unwrap_or_else(|| self.type_of_expr(&arg.value));
            operands.push(self.lower_operand(&arg.value, expected));
        }

        self.assign(
            expr.span,
            dest,
            Rvalue::Call {
                callee,
                args: operands,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_protocol_dispatch(
        &mut self,
        span: aurora_ast::Span,
        protocol: &str,
        method: &str,
        receiver: &Operand,
        args: &[Operand],
        ret: &MirType,
        dest: Place,
    ) {
        let implementors = self.signatures.protocol_implementors(protocol);
        if implementors.is_empty() {
            self.error(
                span,
                format!("protocol `{protocol}` has no concrete implementations"),
            );
            return;
        }

        let call_temp = self.temp("protocol_call", ret.clone());
        let tag_place = self.temp("protocol_tag", MirType::i64());
        self.assign(
            span,
            tag_place.clone(),
            Rvalue::ProtocolTag(receiver.clone()),
        );

        let join_block = self.new_block();
        let failure_block = self.new_block();
        let branch_blocks = implementors
            .iter()
            .map(|_| self.new_block())
            .collect::<Vec<_>>();
        let targets = branch_blocks
            .iter()
            .enumerate()
            .map(|(index, block)| (i64::try_from(index).unwrap_or(0), *block))
            .collect();
        self.terminate(Terminator::SwitchInt {
            discr: Operand::Copy(tag_place),
            targets,
            otherwise: failure_block,
        });

        for (implementation, block) in implementors.into_iter().zip(branch_blocks) {
            self.current = block;
            let unwrapped = self.temp("protocol_unwrap", implementation.clone());
            self.assign(
                span,
                unwrapped.clone(),
                Rvalue::UnwrapProtocol {
                    operand: receiver.clone(),
                    target: implementation,
                },
            );
            self.assign(
                span,
                call_temp.clone(),
                Rvalue::Call {
                    callee: Callee::Method {
                        receiver: Operand::Copy(unwrapped),
                        name: method.to_string(),
                    },
                    args: args.to_vec(),
                },
            );
            self.goto(join_block);
        }

        self.current = failure_block;
        self.terminate(Terminator::Unreachable);
        self.current = join_block;
        if !ret.is_unit() && !self.type_of_place(&dest).is_unit() {
            self.assign_use(span, dest, Operand::Copy(call_temp));
        }
    }

    fn lower_struct_literal(
        &mut self,
        expr: &Expr,
        path: &[Ident],
        fields: &[(Ident, Expr)],
        dest: Place,
    ) {
        let path_name = path
            .iter()
            .map(|part| part.name.as_str())
            .collect::<Vec<_>>()
            .join(".");

        let dest_ty = self.type_of_place(&dest);
        if path.len() >= 2 {
            let actuals = fields
                .iter()
                .map(|(name, value)| (Some(name.name.as_str()), self.type_of_expr(value)))
                .collect::<Vec<_>>();
            if let Some((enum_name, variant)) =
                self.resolve_enum_variant_path(path, Some(&dest_ty), Some(&actuals))
            {
                let Some(definition) = self.signatures.enum_variant(&enum_name, &variant) else {
                    self.error(expr.span, "unsupported enum variant construction");
                    return;
                };
                let expected_fields = match &definition.kind {
                    VariantKind::Struct(fields) => fields.clone(),
                    _ => Vec::new(),
                };
                let mut operands = Vec::with_capacity(expected_fields.len().max(fields.len()));
                for expected in &expected_fields {
                    if let Some((_, value)) =
                        fields.iter().find(|(name, _)| name.name == expected.name)
                    {
                        operands.push(self.lower_operand(value, expected.ty.clone()));
                    } else {
                        self.error(
                            expr.span,
                            format!(
                                "missing field `{}` in enum variant construction",
                                expected.name
                            ),
                        );
                        operands.push(Operand::Const(Constant::Unit));
                    }
                }
                for (name, value) in fields {
                    if !expected_fields
                        .iter()
                        .any(|expected| expected.name == name.name)
                    {
                        let ty = self.type_of_expr(value);
                        operands.push(self.lower_operand(value, ty));
                    }
                }
                self.assign(
                    expr.span,
                    dest,
                    Rvalue::Aggregate {
                        kind: AggregateKind::EnumVariant {
                            enum_name,
                            variant,
                            shape: VariantShape::Struct,
                        },
                        fields: operands,
                    },
                );
                return;
            }
        }

        let struct_name = path
            .first()
            .map_or_else(|| path_name.clone(), |part| part.name.clone());
        let actual_name = match &dest_ty {
            MirType::Struct(name)
                if *name == struct_name || name.starts_with(&format!("{struct_name}$")) =>
            {
                name.clone()
            }
            _ => match self.struct_literal_type(path, fields) {
                MirType::Struct(name) => name,
                _ => struct_name,
            },
        };
        let expected_fields = self
            .signatures
            .struct_def(&actual_name)
            .map(|item| item.fields)
            .unwrap_or_default();

        let mut operands = Vec::new();
        if expected_fields.is_empty() {
            for (_, value) in fields {
                let ty = self.type_of_expr(value);
                operands.push(self.lower_operand(value, ty));
            }
        } else {
            for expected in &expected_fields {
                if let Some((_, value)) = fields.iter().find(|(name, _)| name.name == expected.name)
                {
                    operands.push(self.lower_operand(value, expected.ty.clone()));
                } else {
                    self.error(
                        expr.span,
                        format!("missing field `{}` in struct construction", expected.name),
                    );
                    operands.push(Operand::Const(Constant::Unit));
                }
            }
        }

        self.assign(
            expr.span,
            dest,
            Rvalue::Aggregate {
                kind: AggregateKind::Struct(actual_name),
                fields: operands,
            },
        );
    }

    fn struct_literal_type(&self, path: &[Ident], fields: &[(Ident, Expr)]) -> MirType {
        let Some(source) = path.first().map(|part| part.name.clone()) else {
            return MirType::Unknown;
        };
        let Some(decl) = self
            .signatures
            .generic_structs
            .iter()
            .find(|decl| decl.name.name == source)
        else {
            return MirType::Struct(source);
        };
        let params = type_param_names(&decl.type_params);
        let mut bindings = HashMap::new();
        for field in &decl.fields {
            if let Some((_, value)) = fields.iter().find(|(name, _)| name.name == field.name.name) {
                let actual = self.type_of_expr(value);
                bind_type_from_expr(&field.ty, &actual, &params, &mut bindings);
            }
        }
        let mut args = Vec::with_capacity(params.len());
        for param in &params {
            match bindings.get(param) {
                Some(ty) if !matches!(ty, MirType::Unknown) => args.push(ty.clone()),
                _ => return MirType::Struct(source),
            }
        }
        MirType::Struct(self.signatures.instantiate_struct(&source, &args))
    }

    fn lower_operand(&mut self, expr: &Expr, expected: MirType) -> Operand {
        if let MirType::Protocol(protocol) = &expected {
            let source_ty = self.type_of_expr(expr);
            if !matches!(
                source_ty,
                MirType::Protocol(_) | MirType::Unknown | MirType::Unit | MirType::Never
            ) {
                if let Some(tag) = self.signatures.protocol_tag(protocol, &source_ty) {
                    let value = self.temp("protocol_value", source_ty);
                    self.lower_expr(expr, value.clone());
                    let wrapped = self.temp("protocol", expected.clone());
                    self.assign(
                        expr.span,
                        wrapped.clone(),
                        Rvalue::WrapProtocol {
                            operand: Operand::Copy(value),
                            protocol: protocol.clone(),
                            tag,
                        },
                    );
                    return Operand::Copy(wrapped);
                }
                self.error(
                    expr.span,
                    format!("type `{source_ty}` does not implement protocol `{protocol}`"),
                );
                return Operand::Const(Constant::Unit);
            }
        }
        match &expr.kind {
            ExprKind::Literal(literal) => Operand::Const(constant_from_literal(literal)),
            ExprKind::Variable(_) | ExprKind::MemberAccess { .. } | ExprKind::Index { .. } => {
                let dynamic_index = matches!(
                    &expr.kind,
                    ExprKind::Index { target, .. }
                        if matches!(
                            self.type_of_expr(target),
                            MirType::Array { size: None, .. }
                        )
                );
                if !dynamic_index {
                    if let Some(place) = self.lower_place(expr) {
                        return Operand::Copy(place);
                    }
                }
                let expected = if expected == MirType::Unknown {
                    self.type_of_expr(expr)
                } else {
                    expected
                };
                let place = self.temp("operand", expected);
                self.lower_expr(expr, place.clone());
                Operand::Copy(place)
            }
            _ => {
                let expected = if expected == MirType::Unknown {
                    self.type_of_expr(expr)
                } else {
                    expected
                };
                let place = self.temp("operand", expected);
                self.lower_expr(expr, place.clone());
                Operand::Copy(place)
            }
        }
    }

    fn lower_place(&mut self, expr: &Expr) -> Option<Place> {
        match &expr.kind {
            ExprKind::Variable(name) => {
                self.lookup_local(&name.name).map(Place::local).or_else(|| {
                    self.captures
                        .get(&name.name)
                        .map(|binding| binding.place.clone())
                })
            }
            ExprKind::MemberAccess { object, member } => {
                let base = self.lower_place_or_temp(object);
                Some(base.field(member.name.clone()))
            }
            ExprKind::Index { target, index } => {
                let base = self.lower_place_or_temp(target);
                let index_ty = self.type_of_expr(index);
                let expected = if index_ty.is_integer() {
                    index_ty
                } else {
                    MirType::i64()
                };
                let index = self.lower_operand(index, expected);
                Some(base.index(index))
            }
            ExprKind::Unary {
                op: UnaryOp::Deref,
                operand,
            } => {
                let base = self.lower_place_or_temp(operand);
                Some(base.deref())
            }
            _ => None,
        }
    }

    fn lower_place_or_temp(&mut self, expr: &Expr) -> Place {
        if let Some(place) = self.lower_place(expr) {
            return place;
        }
        let ty = self.type_of_expr(expr);
        let place = self.temp("base", ty);
        self.lower_expr(expr, place.clone());
        place
    }

    fn type_of_place(&self, place: &Place) -> MirType {
        let mut ty = self
            .locals
            .get(place.local)
            .map_or(MirType::Unknown, |decl| decl.ty.clone());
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
                    MirType::Struct(struct_name) => self
                        .signatures
                        .field_ty(struct_name, name)
                        .unwrap_or(MirType::Unknown),
                    MirType::Enum(_) => match &variant {
                        Some((enum_name, variant_name)) => self
                            .signatures
                            .variant_field_ty(enum_name, variant_name, name)
                            .unwrap_or(MirType::Unknown),
                        None => MirType::Unknown,
                    },
                    _ => MirType::Unknown,
                },
                Projection::Index(index) => match &ty {
                    MirType::Array { element, .. } => (**element).clone(),
                    MirType::Ptr { inner, .. } => (**inner).clone(),
                    MirType::String => MirType::Char,
                    MirType::Tuple(items) => match index {
                        Operand::Const(Constant::Int(i)) => usize::try_from(*i)
                            .ok()
                            .and_then(|index| items.get(index))
                            .cloned()
                            .unwrap_or(MirType::Unknown),
                        _ => MirType::Unknown,
                    },
                    MirType::Enum(_) => match (&variant, index) {
                        (Some((enum_name, variant_name)), Operand::Const(Constant::Int(i))) => {
                            usize::try_from(*i)
                                .ok()
                                .and_then(|index| {
                                    self.signatures
                                        .variant_index_ty(enum_name, variant_name, index)
                                })
                                .unwrap_or(MirType::Unknown)
                        }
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

    fn type_of_expr(&self, expr: &Expr) -> MirType {
        match &expr.kind {
            ExprKind::Literal(literal) => constant_from_literal(literal).ty(),
            ExprKind::Variable(name) => self
                .lookup_local(&name.name)
                .map(|local| self.locals[local].ty.clone())
                .or_else(|| {
                    self.captures
                        .get(&name.name)
                        .map(|binding| binding.ty.clone())
                })
                .or_else(|| self.function_value_type(&name.name))
                .unwrap_or(MirType::Unknown),
            ExprKind::Path(path) => {
                if let Some((enum_name, _)) = self.resolve_enum_variant_path(path, None, None) {
                    MirType::Enum(enum_name)
                } else {
                    let joined = path
                        .iter()
                        .map(|part| part.name.as_str())
                        .collect::<Vec<_>>()
                        .join(".");
                    self.function_value_type(&joined)
                        .unwrap_or(MirType::Unknown)
                }
            }
            ExprKind::Binary { op, left, right } => match op {
                BinaryOp::And
                | BinaryOp::Or
                | BinaryOp::Eq
                | BinaryOp::NotEq
                | BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::Gt
                | BinaryOp::GtEq => MirType::Bool,
                BinaryOp::Pipe => MirType::Unknown,
                BinaryOp::NullCoalesce => {
                    let left_ty = self.type_of_expr(left);
                    if matches!(left_ty, MirType::Optional(_)) {
                        match left_ty {
                            MirType::Optional(inner) => *inner,
                            _ => unreachable!(),
                        }
                    } else {
                        left_ty
                    }
                }
                _ => {
                    let left_ty = self.type_of_expr(left);
                    let right_ty = self.type_of_expr(right);
                    if matches!(op, BinaryOp::Add)
                        && (left_ty == MirType::String || right_ty == MirType::String)
                    {
                        MirType::String
                    } else {
                        MirType::promote_numeric(&left_ty, &right_ty)
                    }
                }
            },
            ExprKind::Unary { op, operand } => match op {
                UnaryOp::Neg | UnaryOp::BitNot => self.type_of_expr(operand),
                UnaryOp::Not => MirType::Bool,
                UnaryOp::Deref => match self.type_of_expr(operand) {
                    MirType::Ptr { inner, .. } => *inner,
                    _ => MirType::Unknown,
                },
                UnaryOp::AddressOf | UnaryOp::AddressOfMut => MirType::Ptr {
                    inner: Box::new(self.type_of_expr(operand)),
                    mutable: *op == UnaryOp::AddressOfMut,
                },
            },
            ExprKind::Assignment { .. } | ExprKind::While { .. } | ExprKind::For { .. } => {
                MirType::Unit
            }
            ExprKind::Call { callee, args } => self.type_of_call(callee, args),
            ExprKind::TypeApply { callee, .. } => self.type_of_expr(callee),
            ExprKind::Lambda {
                params,
                return_type,
                body,
            } => {
                let param_types = self.resolve_lambda_params(params, None);
                let return_type = if let Some(ty) = return_type {
                    self.resolve_bound_type(ty)
                } else {
                    let capture_types = self.lambda_capture_types(params, body);
                    let env_ty = MirType::Ptr {
                        inner: Box::new(MirType::Unit),
                        mutable: false,
                    };
                    let mut errors = Vec::new();
                    let mut infer = FunctionLowerer::new_lambda(
                        "__lambda_infer",
                        params,
                        param_types.clone(),
                        body,
                        MirType::Unit,
                        env_ty,
                        capture_types,
                        self.signatures,
                        &mut errors,
                    );
                    let inferred = infer.infer_expr_type(body);
                    if inferred == MirType::Unknown || inferred == MirType::Never {
                        MirType::Unit
                    } else {
                        inferred
                    }
                };
                MirType::Function {
                    params: param_types,
                    return_type: Box::new(return_type),
                }
            }
            ExprKind::MemberAccess { object, member } => {
                self.field_type_of(&self.type_of_expr(object), &member.name)
            }
            ExprKind::Index { target, .. } => match self.type_of_expr(target) {
                MirType::Array { element, .. } => *element,
                MirType::Ptr { inner, .. } => *inner,
                MirType::String => MirType::Char,
                _ => MirType::Unknown,
            },
            ExprKind::Array(items) => MirType::Array {
                element: Box::new(
                    items
                        .first()
                        .map_or(MirType::Unknown, |item| self.type_of_expr(item)),
                ),
                size: Some(items.len()),
            },
            ExprKind::Tuple(items) if items.is_empty() => MirType::Unit,
            ExprKind::Tuple(items) => {
                MirType::Tuple(items.iter().map(|item| self.type_of_expr(item)).collect())
            }
            ExprKind::StructLiteral { path, fields } => {
                if path.len() >= 2 {
                    let actuals = fields
                        .iter()
                        .map(|(name, value)| (Some(name.name.as_str()), self.type_of_expr(value)))
                        .collect::<Vec<_>>();
                    self.resolve_enum_variant_path(path, None, Some(&actuals))
                        .map_or(MirType::Unknown, |(enum_name, _)| MirType::Enum(enum_name))
                } else {
                    self.struct_literal_type(path, fields)
                }
            }
            ExprKind::Block(block) | ExprKind::RawBlock(block) => self.type_of_block(block),
            ExprKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                if else_branch.is_some() {
                    self.type_of_block(then_branch)
                } else {
                    MirType::Unit
                }
            }
            ExprKind::Match { arms, .. } => arms
                .first()
                .map_or(MirType::Unit, |arm| self.type_of_expr(&arm.body)),
            ExprKind::Loop { body } => self.break_value_type(body),
            ExprKind::Break(_) | ExprKind::Continue | ExprKind::Return(_) => MirType::Never,
            ExprKind::Range { start, end, .. } => MirType::Range(Box::new(
                start
                    .as_deref()
                    .map(|expr| self.type_of_expr(expr))
                    .or_else(|| end.as_deref().map(|expr| self.type_of_expr(expr)))
                    .unwrap_or_else(MirType::i64),
            )),
            ExprKind::Cast { target_type, .. } => self.resolve_bound_type(target_type),
            ExprKind::Sizeof(_) | ExprKind::Alignof(_) => MirType::Int {
                signed: false,
                bits: 64,
            },
        }
    }

    fn type_of_block(&self, block: &Block) -> MirType {
        match block.statements.last() {
            Some(Stmt {
                kind: StmtKind::Expr(expr),
                ..
            }) => self.type_of_expr(expr),
            Some(Stmt {
                kind: StmtKind::Return(_),
                ..
            }) => MirType::Never,
            _ => MirType::Unit,
        }
    }

    fn type_of_call(&self, callee: &Expr, args: &[CallArg]) -> MirType {
        let (callee, explicit) = match &callee.kind {
            ExprKind::TypeApply { callee, type_args } => (&**callee, Some(type_args.as_slice())),
            _ => (callee, None),
        };
        if let Some(path) = expr_path_parts(callee) {
            let actuals = args
                .iter()
                .map(|arg| {
                    (
                        arg.name.as_ref().map(|name| name.name.as_str()),
                        self.type_of_expr(&arg.value),
                    )
                })
                .collect::<Vec<_>>();
            if let Some((enum_name, _)) =
                self.resolve_enum_variant_path(&path, None, Some(&actuals))
            {
                return MirType::Enum(enum_name);
            }
        }

        if let Some(type_args) = explicit {
            if let Some(path) = expr_path_parts(callee) {
                let name = path
                    .iter()
                    .map(|part| part.name.as_str())
                    .collect::<Vec<_>>()
                    .join(".");
                if name == "mem.alloc" || name == "ptr.null" {
                    if let Some(ty) = type_args.first() {
                        return MirType::Ptr {
                            inner: Box::new(self.resolve_bound_type(ty)),
                            mutable: name == "mem.alloc",
                        };
                    }
                }
            }
        }

        let arg_types: Vec<MirType> = args
            .iter()
            .map(|arg| self.type_of_expr(&arg.value))
            .collect();

        // Calling a closure/function value stored in a local, capture or
        // returned by another expression.
        if !matches!(callee.kind, ExprKind::MemberAccess { .. }) {
            if let MirType::Function { return_type, .. } = self.type_of_expr(callee) {
                return *return_type;
            }
        }

        let generic_return = |name: &str| -> Option<MirType> {
            let sig = self.signatures.function_signature(name)?;
            if sig.type_params.is_empty() {
                return None;
            }
            let bindings = infer_type_bindings(sig, &arg_types, explicit, self.signatures);
            Some(sig.raw_ret.as_ref().map_or(MirType::Unit, |ty| {
                self.signatures.resolve_type_bound(ty, &bindings)
            }))
        };

        if let ExprKind::MemberAccess { object, member } = &callee.kind {
            if let Some(module_path) = self.module_path(object) {
                let name = format!("{module_path}.{}", member.name);
                return generic_return(&name)
                    .or_else(|| self.signatures.function_return(&name))
                    .or_else(|| Signatures::dynamic_builtin_return(&name, &arg_types))
                    .or_else(|| Signatures::builtin_return(&name))
                    .unwrap_or(MirType::Unknown);
            }
            let receiver = self.type_of_expr(object);
            if let MirType::Protocol(protocol) = &receiver {
                return self
                    .signatures
                    .protocol_signature(protocol, &member.name)
                    .map(|(_, ret)| ret)
                    .or_else(|| Signatures::builtin_return(&member.name))
                    .unwrap_or(MirType::Unknown);
            }
            return self
                .signatures
                .method_return(&receiver, &member.name)
                .or_else(|| Signatures::builtin_return(&member.name))
                .unwrap_or(MirType::Unknown);
        }

        let name = expr_path_parts(callee)
            .map(|parts| {
                parts
                    .iter()
                    .map(|part| part.name.as_str())
                    .collect::<Vec<_>>()
                    .join(".")
            })
            .unwrap_or_default();
        generic_return(&name)
            .or_else(|| self.signatures.function_return(&name))
            .or_else(|| Signatures::dynamic_builtin_return(&name, &arg_types))
            .or_else(|| Signatures::builtin_return(&name))
            .unwrap_or(MirType::Unknown)
    }

    fn field_type_of(&self, ty: &MirType, field: &str) -> MirType {
        match ty {
            MirType::Struct(name) => self
                .signatures
                .field_ty(name, field)
                .unwrap_or(MirType::Unknown),
            _ => MirType::Unknown,
        }
    }

    fn resolve_enum_variant_path(
        &self,
        path: &[Ident],
        expected: Option<&MirType>,
        actuals: Option<&[(Option<&str>, MirType)]>,
    ) -> Option<(String, String)> {
        if path.len() < 2 {
            return None;
        }
        let base = path[0].name.as_str();
        let variant = path[1].name.as_str();
        if let Some(MirType::Enum(actual)) = expected {
            if self.signatures.enum_matches_base(actual, base)
                && self.signatures.enum_variant(actual, variant).is_some()
            {
                return Some((actual.clone(), variant.to_string()));
            }
        }
        let is_generic = self
            .signatures
            .generic_enums
            .iter()
            .any(|decl| decl.name.name == base);
        if !is_generic && self.signatures.enum_variant(base, variant).is_some() {
            return Some((base.to_string(), variant.to_string()));
        }
        if is_generic {
            let actuals = actuals?;
            let instance = self
                .signatures
                .infer_enum_instance(base, variant, actuals)?;
            if self.signatures.enum_variant(&instance, variant).is_some() {
                return Some((instance, variant.to_string()));
            }
        }
        None
    }

    fn module_path(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Variable(name) => {
                if self.lookup_local(&name.name).is_none()
                    && !self.captures.contains_key(&name.name)
                {
                    Some(name.name.clone())
                } else {
                    None
                }
            }
            ExprKind::Path(path) => Some(
                path.iter()
                    .map(|part| part.name.as_str())
                    .collect::<Vec<_>>()
                    .join("."),
            ),
            ExprKind::MemberAccess { object, member } => self
                .module_path(object)
                .map(|path| format!("{path}.{}", member.name)),
            _ => None,
        }
    }

    fn break_value_type(&self, body: &Block) -> MirType {
        for stmt in &body.statements {
            if let Some(found) = break_value_type_in_stmt(stmt, self) {
                return found;
            }
        }
        MirType::Unit
    }
}

fn break_value_type_in_stmt(stmt: &Stmt, lowerer: &FunctionLowerer<'_, '_>) -> Option<MirType> {
    match &stmt.kind {
        StmtKind::Expr(expr) => break_value_type_in_expr(expr, lowerer),
        StmtKind::Let { initializer, .. } => initializer
            .as_ref()
            .and_then(|expr| break_value_type_in_expr(expr, lowerer)),
        StmtKind::Const { initializer, .. } => break_value_type_in_expr(initializer, lowerer),
        StmtKind::Return(value) => value
            .as_ref()
            .and_then(|expr| break_value_type_in_expr(expr, lowerer)),
        StmtKind::Item(_) => None,
    }
}

fn break_value_type_in_expr(expr: &Expr, lowerer: &FunctionLowerer<'_, '_>) -> Option<MirType> {
    match &expr.kind {
        ExprKind::Break(Some(value)) => Some(lowerer.type_of_expr(value)),
        ExprKind::Block(block) | ExprKind::RawBlock(block) => block
            .statements
            .iter()
            .find_map(|stmt| break_value_type_in_stmt(stmt, lowerer)),
        ExprKind::If {
            then_branch,
            else_branch,
            ..
        } => then_branch
            .statements
            .iter()
            .find_map(|stmt| break_value_type_in_stmt(stmt, lowerer))
            .or_else(|| {
                else_branch
                    .as_ref()
                    .and_then(|else_expr| break_value_type_in_expr(else_expr, lowerer))
            }),
        ExprKind::Match { arms, .. } => arms
            .iter()
            .find_map(|arm| break_value_type_in_expr(&arm.body, lowerer)),
        // Nested loops own their breaks; all other expressions contain none.
        _ => None,
    }
}

struct FreeVarCollector {
    scopes: Vec<HashSet<String>>,
    seen: HashSet<String>,
    free: Vec<String>,
}

impl FreeVarCollector {
    fn bind(&mut self, name: &str) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string());
        }
    }

    fn is_bound(&self, name: &str) -> bool {
        self.scopes.iter().any(|scope| scope.contains(name))
    }

    fn record(&mut self, name: &str) {
        if !self.is_bound(name) && self.seen.insert(name.to_string()) {
            self.free.push(name.to_string());
        }
    }

    fn visit_block(&mut self, block: &Block) {
        self.scopes.push(HashSet::new());
        for stmt in &block.statements {
            self.visit_stmt(stmt);
        }
        self.scopes.pop();
    }

    fn visit_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let {
                name, initializer, ..
            } => {
                if let Some(initializer) = initializer {
                    self.visit_expr(initializer);
                }
                self.bind(&name.name);
            }
            StmtKind::Const {
                name, initializer, ..
            } => {
                self.visit_expr(initializer);
                self.bind(&name.name);
            }
            StmtKind::Expr(expr) => self.visit_expr(expr),
            StmtKind::Return(value) => {
                if let Some(value) = value {
                    self.visit_expr(value);
                }
            }
            StmtKind::Item(_) => {}
        }
    }

    fn visit_pattern(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Literal(_) | PatternKind::Path(_) => {}
            PatternKind::Variable(name) => self.bind(&name.name),
            PatternKind::Tuple(patterns)
            | PatternKind::Or(patterns)
            | PatternKind::EnumTuple { patterns, .. } => {
                for pattern in patterns {
                    self.visit_pattern(pattern);
                }
            }
            PatternKind::EnumStruct { fields, .. } => {
                for (_, pattern) in fields {
                    self.visit_pattern(pattern);
                }
            }
        }
    }

    fn visit_expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Literal(_)
            | ExprKind::Path(_)
            | ExprKind::Continue
            | ExprKind::Sizeof(_)
            | ExprKind::Alignof(_) => {}
            ExprKind::Variable(name) => self.record(&name.name),
            ExprKind::Binary { left, right, .. } => {
                self.visit_expr(left);
                self.visit_expr(right);
            }
            ExprKind::Unary { operand, .. } => self.visit_expr(operand),
            ExprKind::Assignment { target, value, .. } => {
                self.visit_expr(target);
                self.visit_expr(value);
            }
            ExprKind::Call { callee, args } => {
                self.visit_expr(callee);
                for arg in args {
                    self.visit_expr(&arg.value);
                }
            }
            ExprKind::TypeApply { callee, .. } => self.visit_expr(callee),
            ExprKind::MemberAccess { object, .. } => self.visit_expr(object),
            ExprKind::Index { target, index } => {
                self.visit_expr(target);
                self.visit_expr(index);
            }
            ExprKind::Array(items) | ExprKind::Tuple(items) => {
                for item in items {
                    self.visit_expr(item);
                }
            }
            ExprKind::StructLiteral { fields, .. } => {
                for (_, value) in fields {
                    self.visit_expr(value);
                }
            }
            ExprKind::Block(block) | ExprKind::RawBlock(block) => self.visit_block(block),
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.visit_expr(condition);
                self.visit_block(then_branch);
                if let Some(else_branch) = else_branch {
                    self.visit_expr(else_branch);
                }
            }
            ExprKind::Match { value, arms } => {
                self.visit_expr(value);
                for arm in arms {
                    self.scopes.push(HashSet::new());
                    self.visit_pattern(&arm.pattern);
                    if let Some(guard) = &arm.guard {
                        self.visit_expr(guard);
                    }
                    self.visit_expr(&arm.body);
                    self.scopes.pop();
                }
            }
            ExprKind::While { condition, body } => {
                self.visit_expr(condition);
                self.visit_block(body);
            }
            ExprKind::For {
                pattern,
                iter,
                body,
            } => {
                self.visit_expr(iter);
                self.scopes.push(HashSet::new());
                self.visit_pattern(pattern);
                self.visit_block(body);
                self.scopes.pop();
            }
            ExprKind::Loop { body } => self.visit_block(body),
            ExprKind::Break(value) | ExprKind::Return(value) => {
                if let Some(value) = value {
                    self.visit_expr(value);
                }
            }
            ExprKind::Lambda { params, body, .. } => {
                self.scopes.push(HashSet::new());
                for param in params {
                    self.bind(&param.name.name);
                }
                self.visit_expr(body);
                self.scopes.pop();
            }
            ExprKind::Range { start, end, .. } => {
                if let Some(start) = start {
                    self.visit_expr(start);
                }
                if let Some(end) = end {
                    self.visit_expr(end);
                }
            }
            ExprKind::Cast { expr, .. } => self.visit_expr(expr),
        }
    }
}

fn lambda_free_vars(params: &[Param], body: &Expr) -> Vec<String> {
    let mut collector = FreeVarCollector {
        scopes: vec![HashSet::new()],
        seen: HashSet::new(),
        free: Vec::new(),
    };
    for param in params {
        collector.bind(&param.name.name);
    }
    collector.visit_expr(body);
    collector.free
}

fn binary_op(op: BinaryOp) -> Option<BinOp> {
    Some(match op {
        BinaryOp::Add => BinOp::Add,
        BinaryOp::Sub => BinOp::Sub,
        BinaryOp::Mul => BinOp::Mul,
        BinaryOp::Div => BinOp::Div,
        BinaryOp::Mod => BinOp::Rem,
        BinaryOp::Power => BinOp::Pow,
        BinaryOp::Eq => BinOp::Eq,
        BinaryOp::NotEq => BinOp::Ne,
        BinaryOp::Lt => BinOp::Lt,
        BinaryOp::LtEq => BinOp::Le,
        BinaryOp::Gt => BinOp::Gt,
        BinaryOp::GtEq => BinOp::Ge,
        BinaryOp::BitAnd => BinOp::BitAnd,
        BinaryOp::BitOr => BinOp::BitOr,
        BinaryOp::BitXor => BinOp::BitXor,
        BinaryOp::Shl => BinOp::Shl,
        BinaryOp::Shr => BinOp::Shr,
        BinaryOp::NullCoalesce => BinOp::NullCoalesce,
        BinaryOp::And | BinaryOp::Or | BinaryOp::Pipe => return None,
    })
}

fn assign_op(op: AssignOp) -> Option<BinOp> {
    Some(match op {
        AssignOp::Assign => return None,
        AssignOp::AddAssign => BinOp::Add,
        AssignOp::SubAssign => BinOp::Sub,
        AssignOp::MulAssign => BinOp::Mul,
        AssignOp::DivAssign => BinOp::Div,
        AssignOp::ModAssign => BinOp::Rem,
        AssignOp::BitAndAssign => BinOp::BitAnd,
        AssignOp::BitOrAssign => BinOp::BitOr,
        AssignOp::BitXorAssign => BinOp::BitXor,
        AssignOp::ShlAssign => BinOp::Shl,
        AssignOp::ShrAssign => BinOp::Shr,
    })
}

fn constant_from_literal(literal: &Literal) -> Constant {
    match literal {
        Literal::Int(value) => Constant::Int(*value),
        Literal::Float(value) => Constant::Float(*value),
        Literal::String(value) | Literal::RawString(value) => Constant::Str(value.clone()),
        Literal::Char(value) => Constant::Char(*value),
        Literal::Bool(value) => Constant::Bool(*value),
        Literal::Nil => Constant::Nil,
    }
}

fn expr_path_parts(expr: &Expr) -> Option<Vec<Ident>> {
    match &expr.kind {
        ExprKind::Variable(name) => Some(vec![name.clone()]),
        ExprKind::Path(path) => Some(path.clone()),
        ExprKind::TypeApply { callee, .. } => expr_path_parts(callee),
        ExprKind::MemberAccess { object, member } => {
            let mut path = expr_path_parts(object)?;
            path.push(member.clone());
            Some(path)
        }
        _ => None,
    }
}
