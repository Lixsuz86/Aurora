//! Lowering from typed MIR to LLVM IR text.
//!
//! This is the P1 native path: typed MIR is emitted directly instead of going
//! through the stack-based bytecode representation. Scalar values use native
//! LLVM types (`i64`, `double`, `ptr`, ...); the tagged `Av` runtime is used
//! only at the boundary with the standard library and the print helpers.
//!
//! The first slice covers functions, scalar locals, arithmetic, comparisons,
//! casts, control flow, direct calls, `println` and native runtime calls.
//! Aggregates (structs, enums, tuples, arrays), `match` and pointer
//! construction are reported as [`CodegenError::Unsupported`] until the next
//! P1 slice adds their layout.

use crate::CodegenError;
use aurora_mir::{
    AggregateKind, BinOp, BlockId, Callee, Constant, Function, MirType, Module, Operand, Place,
    Projection, Rvalue, Statement, Terminator, UnOp,
};
use aurora_runtime::natives;
use std::collections::BTreeMap;
use std::fmt::Write;

/// Generates LLVM IR for a typed MIR module, optionally targeting a triple.
pub fn generate_ir(module: &Module, target: Option<&str>) -> Result<String, CodegenError> {
    Generator::new(module, target).build()
}

struct Generator<'a> {
    module: &'a Module,
    target: Option<String>,
    function_ids: BTreeMap<String, usize>,
    strings: Vec<String>,
    string_ids: BTreeMap<String, usize>,
    bodies: String,
}

impl<'a> Generator<'a> {
    fn new(module: &'a Module, target: Option<&str>) -> Self {
        Self {
            module,
            target: target.map(ToString::to_string),
            function_ids: BTreeMap::new(),
            strings: Vec::new(),
            string_ids: BTreeMap::new(),
            bodies: String::new(),
        }
    }

    fn build(mut self) -> Result<String, CodegenError> {
        self.assign_ids();
        self.collect_strings();

        let mut module = String::new();
        module.push_str("; ModuleID = 'aurora-mir'\n");
        module.push_str("source_filename = \"aurora\"\n");
        if let Some(target) = &self.target {
            let _ = writeln!(module, "target triple = \"{target}\"");
        }
        module.push('\n');

        self.write_string_globals(&mut module);
        Self::write_runtime_declarations(&mut module);

        let mut index = 0;
        while index < self.module.functions.len() {
            let function = &self.module.functions[index];
            let body = FunctionGen {
                module: self.module,
                function,
                id: index + 1,
                function_ids: &self.function_ids,
                string_ids: &self.string_ids,
                local_slots: Vec::new(),
                allocas: String::new(),
                body: String::new(),
                temp_id: 0,
                current_block: 0,
            }
            .emit()?;
            self.bodies.push_str(&body);
            index += 1;
        }

        module.push_str(&self.bodies);
        module.push_str(&self.write_entry_point()?);
        Ok(module)
    }

    fn assign_ids(&mut self) {
        for (index, function) in self.module.functions.iter().enumerate() {
            self.function_ids.insert(function.name.clone(), index + 1);
        }
    }

    fn collect_strings(&mut self) {
        let mut found = Vec::new();
        for function in &self.module.functions {
            for block in &function.blocks {
                for statement in &block.statements {
                    if let Statement::Assign { place, value, .. } = statement {
                        collect_place(place, &mut found);
                        collect_rvalue(value, &mut found);
                    }
                }
                if let Some(terminator) = &block.terminator {
                    collect_terminator(terminator, &mut found);
                }
            }
        }

        for text in found {
            if !self.string_ids.contains_key(&text) {
                let id = self.strings.len();
                self.string_ids.insert(text.clone(), id);
                self.strings.push(text);
            }
        }
    }

    fn write_string_globals(&self, module: &mut String) {
        for (id, text) in self.strings.iter().enumerate() {
            let bytes = escaped_c_string(text);
            let _ = writeln!(
                module,
                "@str.{id} = private unnamed_addr constant [{} x i8] c\"{bytes}\"",
                text.len() + 1
            );
        }
        if !self.strings.is_empty() {
            module.push('\n');
        }
    }

    fn write_runtime_declarations(module: &mut String) {
        module.push_str("%av = type { i32, i32, i64, double, ptr }\n\n");
        for declaration in [
            "declare void @av_nil(ptr)",
            "declare void @av_int(ptr, i64)",
            "declare void @av_float(ptr, double)",
            "declare void @av_bool(ptr, i32)",
            "declare void @av_string(ptr, ptr)",
            "declare void @av_ptr(ptr, ptr)",
            "declare void @av_copy(ptr, ptr)",
            "declare void @av_print(ptr)",
            "declare void @av_print_space()",
            "declare void @av_print_newline()",
            "declare i32 @av_truthy(ptr)",
            "declare i64 @av_value_int(ptr)",
            "declare double @av_value_float(ptr)",
            "declare ptr @av_value_cstr(ptr)",
            "declare ptr @av_as_ptr(ptr)",
            "declare void @av_add(ptr, ptr, ptr)",
            "declare void @av_equal(ptr, ptr, ptr)",
            "declare ptr @av_array_boxed_new(i64)",
            "declare ptr @av_array_boxed_slot(ptr, i64)",
            "declare void @av_array_box(ptr, ptr)",
            "declare ptr @av_array_unbox(ptr)",
            "declare ptr @malloc(i64)",
            "declare void @av_cast_int(ptr, ptr)",
            "declare void @av_cast_float(ptr, ptr)",
            "declare void @av_cast_bool(ptr, ptr)",
            "declare void @av_cast_string(ptr, ptr)",
            "declare void @av_cast_ptr(ptr, ptr)",
            "declare double @llvm.pow.f64(double, double)",
            "declare float @llvm.pow.f32(float, float)",
        ] {
            module.push_str(declaration);
            module.push('\n');
        }

        let mut seen = std::collections::BTreeSet::new();
        for (_, symbol) in natives::NATIVE_FUNCTIONS {
            if seen.insert(*symbol) {
                let _ = writeln!(module, "declare void @{symbol}(ptr, ptr, i64)");
            }
        }
        module.push('\n');
    }

    fn write_entry_point(&self) -> Result<String, CodegenError> {
        let main_id = self.function_ids.get("main").copied().ok_or_else(|| {
            CodegenError::Unsupported(
                "program has no `main` function for the native backend".to_string(),
            )
        })?;
        let main = self.module.function("main").ok_or_else(|| {
            CodegenError::Unsupported("program has no `main` function".to_string())
        })?;
        if !main.params.is_empty() {
            return Err(CodegenError::Unsupported(
                "`main` must not take parameters in the native backend".to_string(),
            ));
        }

        let return_ty = llvm_value_type(self.module, &main.return_ty)?;
        let call = if return_ty == "void" {
            format!("  call void @fn.{main_id}()")
        } else {
            format!("  %ignored = call {return_ty} @fn.{main_id}()")
        };

        Ok(format!(
            "define i32 @main() {{\nentry:\n{call}\n  ret i32 0\n}}\n"
        ))
    }
}

struct FunctionGen<'a> {
    module: &'a Module,
    function: &'a Function,
    id: usize,
    function_ids: &'a BTreeMap<String, usize>,
    string_ids: &'a BTreeMap<String, usize>,
    local_slots: Vec<Option<String>>,
    allocas: String,
    body: String,
    temp_id: usize,
    current_block: BlockId,
}

impl FunctionGen<'_> {
    fn emit(mut self) -> Result<String, CodegenError> {
        self.declare_locals()?;
        self.store_parameters()?;

        for (index, block) in self.function.blocks.iter().enumerate() {
            self.current_block = index;
            let _ = writeln!(self.body, "bb{index}:");
            for statement in &block.statements {
                self.emit_statement(statement)?;
            }
            match &block.terminator {
                Some(terminator) => self.emit_terminator(terminator)?,
                None => {
                    return Err(CodegenError::Unsupported(format!(
                        "MIR block {index} in `{}` has no terminator",
                        self.function.name
                    )));
                }
            }
        }

        let return_ty = llvm_value_type(self.module, &self.function.return_ty)?;
        let mut params = Vec::with_capacity(self.function.params.len());
        for (index, param) in self.function.params.iter().enumerate() {
            let ty = llvm_value_type(self.module, &self.function.local_ty(*param))?;
            params.push(format!("{ty} %arg{index}"));
        }

        Ok(format!(
            "define {return_ty} @fn.{}({}) {{\nentry:\n{}  br label %bb{}\n{}}}\n\n",
            self.id,
            params.join(", "),
            self.allocas,
            self.function.entry,
            self.body
        ))
    }

    fn declare_locals(&mut self) -> Result<(), CodegenError> {
        for (index, local) in self.function.locals.iter().enumerate() {
            match &local.ty {
                MirType::Unit | MirType::Never => self.local_slots.push(None),
                ty => {
                    let llvm = llvm_value_type(self.module, ty)?;
                    let slot = format!("%_{index}");
                    let _ = writeln!(self.allocas, "  {slot} = alloca {llvm}");
                    self.local_slots.push(Some(slot));
                }
            }
        }
        Ok(())
    }

    fn store_parameters(&mut self) -> Result<(), CodegenError> {
        for (index, param) in self.function.params.iter().enumerate() {
            let ty = self.function.local_ty(*param);
            let Some(slot) = self.local_slots.get(*param).and_then(Clone::clone) else {
                return Err(CodegenError::Unsupported(format!(
                    "parameter `{}` of `{}` has an unsupported type `{ty}`",
                    self.function.locals[*param].name, self.function.name
                )));
            };
            let llvm = llvm_value_type(self.module, &ty)?;
            let _ = writeln!(self.allocas, "  store {llvm} %arg{index}, ptr {slot}");
        }
        Ok(())
    }

    fn emit_statement(&mut self, statement: &Statement) -> Result<(), CodegenError> {
        match statement {
            Statement::Nop { .. } => Ok(()),
            Statement::Assign { place, value, .. } => self.emit_assign(place, value),
        }
    }

    fn emit_assign(&mut self, place: &Place, value: &Rvalue) -> Result<(), CodegenError> {
        let dest_ty = self.place_type(place);
        if matches!(dest_ty, MirType::Unit | MirType::Never) {
            if matches!(value, Rvalue::Call { .. }) {
                self.emit_rvalue(value, &dest_ty)?;
            }
            return Ok(());
        }

        if matches!(value, Rvalue::Phi(_)) {
            // Phi destinations are written by `materialize_phi_edges` at the
            // end of each predecessor block, so the target block only reads
            // the slot. This keeps loops and back edges independent of block
            // emission order.
            return Ok(());
        }

        let (value, value_ty) = self.emit_rvalue(value, &dest_ty)?;
        let (ptr, place_ty) = self.place_pointer(place)?;
        let value = self.coerce(value, &value_ty, &place_ty)?;
        let _ = writeln!(
            self.body,
            "  store {} {value}, ptr {ptr}",
            llvm_value_type(self.module, &place_ty)?
        );
        Ok(())
    }

    fn materialize_phi_edges(&mut self, terminator: &Terminator) -> Result<(), CodegenError> {
        let mut targets = match terminator {
            Terminator::Goto(target) => vec![*target],
            Terminator::If {
                then_block,
                else_block,
                ..
            } => vec![*then_block, *else_block],
            Terminator::SwitchInt {
                targets, otherwise, ..
            } => {
                let mut list: Vec<BlockId> = targets.iter().map(|(_, target)| *target).collect();
                list.push(*otherwise);
                list
            }
            Terminator::Return(_) | Terminator::Unreachable => Vec::new(),
        };
        targets.dedup();

        let mut work = Vec::new();
        for target in targets {
            let Some(block) = self.function.blocks.get(target) else {
                continue;
            };
            for statement in &block.statements {
                let Statement::Assign {
                    place,
                    value: Rvalue::Phi(edges),
                    ..
                } = statement
                else {
                    break;
                };
                work.push((place.clone(), edges.clone()));
            }
        }

        for (place, edges) in work {
            let pred = self.current_block;
            let Some((_, operand)) = edges.iter().find(|(edge_pred, _)| *edge_pred == pred) else {
                continue;
            };
            let dest_ty = self.place_type(&place);
            let (value, value_ty) = self.emit_operand(operand)?;
            let value = self.coerce(value, &value_ty, &dest_ty)?;
            let (ptr, place_ty) = self.place_pointer(&place)?;
            let value = self.coerce(value, &dest_ty, &place_ty)?;
            let _ = writeln!(
                self.body,
                "  store {} {value}, ptr {ptr}",
                llvm_value_type(self.module, &place_ty)?
            );
        }
        Ok(())
    }

    fn emit_terminator(&mut self, terminator: &Terminator) -> Result<(), CodegenError> {
        self.materialize_phi_edges(terminator)?;
        match terminator {
            Terminator::Goto(target) => {
                let _ = writeln!(self.body, "  br label %bb{target}");
            }
            Terminator::If {
                cond,
                then_block,
                else_block,
            } => {
                let (value, ty) = self.emit_operand(cond)?;
                let value = self.coerce(value, &ty, &MirType::Bool)?;
                let _ = writeln!(
                    self.body,
                    "  br i1 {value}, label %bb{then_block}, label %bb{else_block}"
                );
            }
            Terminator::SwitchInt {
                discr,
                targets,
                otherwise,
            } => {
                let (value, ty) = self.emit_operand(discr)?;
                let llvm = llvm_value_type(self.module, &ty)?;
                let mut cases = String::new();
                for (case, target) in targets {
                    let _ = writeln!(cases, "    {llvm} {case}, label %bb{target}");
                }
                let _ = writeln!(
                    self.body,
                    "  switch {llvm} {value}, label %bb{otherwise} [\n{cases}  ]"
                );
            }
            Terminator::Return(value) => {
                if self.function.return_ty.is_unit() {
                    let _ = writeln!(self.body, "  ret void");
                } else if let Some(value) = value {
                    let (operand, ty) = self.emit_operand(value)?;
                    let operand = self.coerce(operand, &ty, &self.function.return_ty)?;
                    let _ = writeln!(
                        self.body,
                        "  ret {} {operand}",
                        llvm_value_type(self.module, &self.function.return_ty)?
                    );
                } else {
                    return Err(CodegenError::Unsupported(format!(
                        "function `{}` returns `{}` without a value",
                        self.function.name, self.function.return_ty
                    )));
                }
            }
            Terminator::Unreachable => {
                let _ = writeln!(self.body, "  unreachable");
            }
        }
        Ok(())
    }

    fn emit_rvalue(
        &mut self,
        value: &Rvalue,
        dest_ty: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        match value {
            Rvalue::Use(operand) => self.emit_operand(operand),
            Rvalue::Binary { op, left, right } => self.emit_binary(*op, left, right, dest_ty),
            Rvalue::Unary { op, operand } => self.emit_unary(*op, operand),
            Rvalue::Call { callee, args } => self.emit_call(callee, args, dest_ty),
            Rvalue::Cast { operand, target } => {
                let (value, from) = self.emit_operand(operand)?;
                let value = self.coerce(value, &from, target)?;
                Ok((value, target.clone()))
            }
            Rvalue::Discriminant(place) => self.emit_discriminant(place),
            Rvalue::WrapProtocol {
                operand,
                protocol,
                tag,
            } => {
                let (value, value_ty) = self.emit_operand(operand)?;
                let size = mir_type_size(self.module, &value_ty)?;
                let boxed = self.temp();
                let _ = writeln!(self.body, "  {boxed} = call ptr @malloc(i64 {size})");
                let llvm_ty = llvm_value_type(self.module, &value_ty)?;
                let _ = writeln!(self.body, "  store {llvm_ty} {value}, ptr {boxed}");
                let tagged = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {tagged} = insertvalue {{ i64, ptr }} poison, i64 {tag}, 0"
                );
                let result = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {result} = insertvalue {{ i64, ptr }} {tagged}, ptr {boxed}, 1"
                );
                Ok((result, MirType::Protocol(protocol.clone())))
            }
            Rvalue::ProtocolTag(operand) => {
                let (value, _) = self.emit_operand(operand)?;
                let temp = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {temp} = extractvalue {{ i64, ptr }} {value}, 0"
                );
                Ok((temp, MirType::i64()))
            }
            Rvalue::UnwrapProtocol { operand, target } => {
                let (value, _) = self.emit_operand(operand)?;
                let pointer = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {pointer} = extractvalue {{ i64, ptr }} {value}, 1"
                );
                let temp = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {temp} = load {}, ptr {pointer}",
                    llvm_value_type(self.module, target)?
                );
                Ok((temp, target.clone()))
            }
            Rvalue::Closure {
                function,
                env_struct,
                captures,
            } => {
                let result = self.emit_closure(function, env_struct.as_deref(), captures)?;
                Ok((result, dest_ty.clone()))
            }
            Rvalue::Phi(_) => Err(CodegenError::Unsupported(
                "phi can only be emitted as a direct assignment".to_string(),
            )),
            Rvalue::SizeOf(ty) => Ok((mir_type_size(self.module, ty)?.to_string(), MirType::i64())),
            Rvalue::AlignOf(ty) => {
                Ok((mir_type_align(self.module, ty)?.to_string(), MirType::i64()))
            }
            Rvalue::AddressOf { place, mutable } => {
                let (pointer, ty) = self.place_pointer(place)?;
                Ok((
                    pointer,
                    MirType::Ptr {
                        inner: Box::new(ty),
                        mutable: *mutable,
                    },
                ))
            }
            Rvalue::Aggregate { kind, fields } => self.emit_aggregate(kind, fields, dest_ty),
        }
    }

    fn emit_aggregate(
        &mut self,
        kind: &AggregateKind,
        fields: &[Operand],
        dest_ty: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        let aggregate_ty = llvm_value_type(self.module, dest_ty)?;

        match (kind, dest_ty) {
            (AggregateKind::Struct(name), MirType::Struct(_)) => {
                let definition = self.module.struct_def(name).ok_or_else(|| {
                    CodegenError::Unsupported(format!("unknown struct `{name}` in MIR"))
                })?;
                if fields.len() != definition.fields.len() {
                    return Err(CodegenError::Unsupported(format!(
                        "struct `{name}` expects {} fields but got {}",
                        definition.fields.len(),
                        fields.len()
                    )));
                }
                self.insert_fields(&aggregate_ty, dest_ty, fields)
            }
            (AggregateKind::Tuple, MirType::Tuple(items)) => {
                if fields.len() != items.len() {
                    return Err(CodegenError::Unsupported(format!(
                        "tuple expects {} elements but got {}",
                        items.len(),
                        fields.len()
                    )));
                }
                self.insert_fields(&aggregate_ty, dest_ty, fields)
            }
            (
                AggregateKind::Array,
                MirType::Array {
                    size: Some(size), ..
                },
            ) => {
                if fields.len() != *size {
                    return Err(CodegenError::Unsupported(format!(
                        "array expects {size} elements but got {}",
                        fields.len()
                    )));
                }
                self.insert_fields(&aggregate_ty, dest_ty, fields)
            }
            (
                AggregateKind::Array,
                MirType::Array {
                    size: None,
                    element,
                },
            ) => {
                let array = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {array} = call ptr @av_array_boxed_new(i64 {})",
                    fields.len()
                );
                for (index, field) in fields.iter().enumerate() {
                    let (value, ty) = self.emit_operand(field)?;
                    let value = self.coerce(value, &ty, element)?;
                    let boxed = self.box_value(value, element)?;
                    let slot = self.temp();
                    let _ = writeln!(
                        self.body,
                        "  {slot} = call ptr @av_array_boxed_slot(ptr {array}, i64 {index})"
                    );
                    let _ = writeln!(self.body, "  call void @av_copy(ptr {slot}, ptr {boxed})");
                }
                Ok((array, dest_ty.clone()))
            }
            (
                AggregateKind::EnumVariant {
                    enum_name, variant, ..
                },
                MirType::Enum(name),
            ) if enum_name == name => {
                self.emit_enum_variant(enum_name, variant, fields, &aggregate_ty)
            }
            (AggregateKind::EnumVariant { .. } | AggregateKind::Range, _) => {
                Err(CodegenError::Unsupported(format!(
                    "constructing {} is not supported by the MIR native backend yet",
                    describe_aggregate(kind)
                )))
            }
            _ => Err(CodegenError::Unsupported(format!(
                "cannot construct {} as MIR type `{dest_ty}`",
                describe_aggregate(kind)
            ))),
        }
    }

    fn insert_fields(
        &mut self,
        aggregate_ty: &str,
        dest_ty: &MirType,
        fields: &[Operand],
    ) -> Result<(String, MirType), CodegenError> {
        let mut value = "poison".to_string();
        for (index, field) in fields.iter().enumerate() {
            let field_ty = aggregate_element_type(self.module, dest_ty, index)?;
            let (operand, operand_ty) = self.emit_operand(field)?;
            let operand = self.coerce(operand, &operand_ty, &field_ty)?;
            let field_llvm = llvm_value_type(self.module, &field_ty)?;
            let temp = self.temp();
            let _ = writeln!(
                self.body,
                "  {temp} = insertvalue {aggregate_ty} {value}, {field_llvm} {operand}, {index}"
            );
            value = temp;
        }
        Ok((value, dest_ty.clone()))
    }

    fn emit_enum_variant(
        &mut self,
        enum_name: &str,
        variant: &str,
        fields: &[Operand],
        aggregate_ty: &str,
    ) -> Result<(String, MirType), CodegenError> {
        let definition = self.module.enum_def(enum_name).ok_or_else(|| {
            CodegenError::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
        })?;
        let index = enum_variant_index(definition, variant).ok_or_else(|| {
            CodegenError::Unsupported(format!("enum `{enum_name}` has no variant `{variant}`"))
        })?;
        let payload_types = enum_payload_types(definition, variant).ok_or_else(|| {
            CodegenError::Unsupported(format!("enum `{enum_name}` has no variant `{variant}`"))
        })?;
        if fields.len() != payload_types.len() {
            return Err(CodegenError::Unsupported(format!(
                "variant `{enum_name}.{variant}` expects {} fields but got {}",
                payload_types.len(),
                fields.len()
            )));
        }

        let words = enum_payload_words(definition);
        let payload_ty = format!("[{words} x i64]");
        let mut payload = "poison".to_string();
        for (field_index, (field, field_ty)) in fields.iter().zip(payload_types).enumerate() {
            if !is_word_representable(&field_ty) {
                return Err(CodegenError::Unsupported(format!(
                    "enum payload field of type `{field_ty}` is not supported by the MIR native backend yet"
                )));
            }
            let (value, value_ty) = self.emit_operand(field)?;
            let value = self.coerce(value, &value_ty, &field_ty)?;
            let word = self.word_value(value, &field_ty)?;
            let temp = self.temp();
            let _ = writeln!(
                self.body,
                "  {temp} = insertvalue {payload_ty} {payload}, i64 {word}, {field_index}"
            );
            payload = temp;
        }

        let tagged = self.temp();
        let _ = writeln!(
            self.body,
            "  {tagged} = insertvalue {aggregate_ty} poison, i32 {index}, 0"
        );
        let result = self.temp();
        let _ = writeln!(
            self.body,
            "  {result} = insertvalue {aggregate_ty} {tagged}, {payload_ty} {payload}, 1"
        );
        Ok((result, MirType::Enum(enum_name.to_string())))
    }

    fn emit_discriminant(&mut self, place: &Place) -> Result<(String, MirType), CodegenError> {
        let (pointer, ty) = self.place_pointer(place)?;
        let MirType::Enum(_) = ty else {
            return Err(CodegenError::Unsupported(format!(
                "cannot read the discriminant of MIR type `{ty}`"
            )));
        };
        let enum_ty = llvm_value_type(self.module, &ty)?;
        let value = self.temp();
        let _ = writeln!(self.body, "  {value} = load {enum_ty}, ptr {pointer}");
        let tag = self.temp();
        let _ = writeln!(self.body, "  {tag} = extractvalue {enum_ty} {value}, 0");
        let result = self.temp();
        let _ = writeln!(self.body, "  {result} = sext i32 {tag} to i64");
        Ok((result, MirType::i64()))
    }

    fn word_value(&mut self, value: String, ty: &MirType) -> Result<String, CodegenError> {
        match ty {
            MirType::Bool => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = zext i1 {value} to i64");
                Ok(temp)
            }
            MirType::Int { bits, signed } if *bits <= 64 => {
                if *bits == 64 {
                    Ok(value)
                } else {
                    let temp = self.temp();
                    let instruction = if *signed { "sext" } else { "zext" };
                    let _ = writeln!(self.body, "  {temp} = {instruction} i{bits} {value} to i64");
                    Ok(temp)
                }
            }
            MirType::Char => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = zext i32 {value} to i64");
                Ok(temp)
            }
            MirType::Float { bits: 32 } => {
                let bits_value = self.temp();
                let _ = writeln!(self.body, "  {bits_value} = bitcast float {value} to i32");
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = zext i32 {bits_value} to i64");
                Ok(temp)
            }
            MirType::Float { bits: 64 } => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = bitcast double {value} to i64");
                Ok(temp)
            }
            MirType::String | MirType::Ptr { .. } => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = ptrtoint ptr {value} to i64");
                Ok(temp)
            }
            other => Err(CodegenError::Unsupported(format!(
                "values of type `{other}` cannot be stored in an enum payload yet"
            ))),
        }
    }

    fn emit_operand(&mut self, operand: &Operand) -> Result<(String, MirType), CodegenError> {
        match operand {
            Operand::Const(value) => self.emit_constant(value),
            Operand::Copy(place) => {
                let (ptr, ty) = self.place_pointer(place)?;
                let temp = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {temp} = load {}, ptr {ptr}",
                    llvm_value_type(self.module, &ty)?
                );
                Ok((temp, ty))
            }
        }
    }

    fn emit_constant(&self, value: &Constant) -> Result<(String, MirType), CodegenError> {
        match value {
            Constant::Bool(value) => Ok((value.to_string(), MirType::Bool)),
            Constant::Int(value) => Ok((value.to_string(), MirType::i64())),
            Constant::UInt(value) => Ok((
                value.to_string(),
                MirType::Int {
                    signed: false,
                    bits: 64,
                },
            )),
            Constant::Float(value) => Ok((format!("{value:.17e}"), MirType::f64())),
            Constant::Char(value) => Ok(((u32::from(*value)).to_string(), MirType::Char)),
            Constant::Str(value) => {
                let id = self.string_ids.get(value).ok_or_else(|| {
                    CodegenError::Unsupported(format!("string literal `{value}` escaped interning"))
                })?;
                Ok((format!("@str.{id}"), MirType::String))
            }
            Constant::Unit => Ok((String::new(), MirType::Unit)),
            Constant::Nil => Err(CodegenError::Unsupported(
                "`nil` literals are not supported by the MIR native backend yet".to_string(),
            )),
        }
    }

    fn emit_binary(
        &mut self,
        op: BinOp,
        left: &Operand,
        right: &Operand,
        dest_ty: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        let (left_value, left_ty) = self.emit_operand(left)?;
        let (right_value, right_ty) = self.emit_operand(right)?;

        if matches!(left_ty, MirType::String) || matches!(right_ty, MirType::String) {
            return self.emit_string_binary(op, left_value, &left_ty, right_value, &right_ty);
        }

        let target = if dest_ty.is_numeric() {
            dest_ty.clone()
        } else {
            let promoted = MirType::promote_numeric(&left_ty, &right_ty);
            if promoted == MirType::Unknown && left_ty == right_ty {
                left_ty.clone()
            } else {
                promoted
            }
        };

        match target {
            MirType::Int { signed, bits } => self.emit_integer_binary(
                op,
                left_value,
                &left_ty,
                right_value,
                &right_ty,
                &MirType::Int { signed, bits },
            ),
            MirType::Float { bits } => self.emit_float_binary(
                op,
                left_value,
                &left_ty,
                right_value,
                &right_ty,
                &MirType::Float { bits },
            ),
            MirType::Bool => match op {
                BinOp::Eq | BinOp::Ne => {
                    let left = self.coerce(left_value, &left_ty, &MirType::Bool)?;
                    let right = self.coerce(right_value, &right_ty, &MirType::Bool)?;
                    let temp = self.temp();
                    let instruction = if op == BinOp::Eq { "eq" } else { "ne" };
                    let _ = writeln!(
                        self.body,
                        "  {temp} = icmp {instruction} i1 {left}, {right}"
                    );
                    Ok((temp, MirType::Bool))
                }
                _ => Err(CodegenError::Unsupported(format!(
                    "operator `{}` is not defined for `bool`",
                    op.as_str()
                ))),
            },
            MirType::Char => match op {
                BinOp::Eq | BinOp::Ne => {
                    let left = self.coerce(left_value, &left_ty, &MirType::Char)?;
                    let right = self.coerce(right_value, &right_ty, &MirType::Char)?;
                    let temp = self.temp();
                    let instruction = if op == BinOp::Eq { "eq" } else { "ne" };
                    let _ = writeln!(
                        self.body,
                        "  {temp} = icmp {instruction} i32 {left}, {right}"
                    );
                    Ok((temp, MirType::Bool))
                }
                _ => Err(CodegenError::Unsupported(format!(
                    "operator `{}` is not defined for `char`",
                    op.as_str()
                ))),
            },
            other => Err(CodegenError::Unsupported(format!(
                "operator `{}` is not supported for MIR type `{other}`",
                op.as_str()
            ))),
        }
    }

    fn emit_string_binary(
        &mut self,
        op: BinOp,
        left_value: String,
        left_ty: &MirType,
        right_value: String,
        right_ty: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        match op {
            BinOp::Add => {
                let left = self.box_value(left_value, left_ty)?;
                let right = self.box_value(right_value, right_ty)?;
                let out = self.av_slot();
                let _ = writeln!(
                    self.body,
                    "  call void @av_add(ptr {out}, ptr {left}, ptr {right})"
                );
                let value = self.unbox(&out, &MirType::String)?;
                Ok((value, MirType::String))
            }
            BinOp::Eq | BinOp::Ne => {
                let left = self.box_value(left_value, left_ty)?;
                let right = self.box_value(right_value, right_ty)?;
                let out = self.av_slot();
                let _ = writeln!(
                    self.body,
                    "  call void @av_equal(ptr {out}, ptr {left}, ptr {right})"
                );
                let value = self.unbox(&out, &MirType::Bool)?;
                if op == BinOp::Eq {
                    Ok((value, MirType::Bool))
                } else {
                    let temp = self.temp();
                    let _ = writeln!(self.body, "  {temp} = xor i1 {value}, true");
                    Ok((temp, MirType::Bool))
                }
            }
            _ => Err(CodegenError::Unsupported(format!(
                "operator `{}` is not supported for `string`",
                op.as_str()
            ))),
        }
    }

    fn emit_integer_binary(
        &mut self,
        op: BinOp,
        left_value: String,
        left_ty: &MirType,
        right_value: String,
        right_ty: &MirType,
        target: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        let MirType::Int { signed, bits } = target.clone() else {
            return Err(CodegenError::Unsupported(format!(
                "expected an integer target, found `{target}`"
            )));
        };
        let ty = target.clone();
        let left = self.coerce(left_value, left_ty, &ty)?;
        let right = self.coerce(right_value, right_ty, &ty)?;

        let comparison = match op {
            BinOp::Eq => Some("eq"),
            BinOp::Ne => Some("ne"),
            BinOp::Lt if signed => Some("slt"),
            BinOp::Lt => Some("ult"),
            BinOp::Le if signed => Some("sle"),
            BinOp::Le => Some("ule"),
            BinOp::Gt if signed => Some("sgt"),
            BinOp::Gt => Some("ugt"),
            BinOp::Ge if signed => Some("sge"),
            BinOp::Ge => Some("uge"),
            _ => None,
        };
        if let Some(predicate) = comparison {
            let temp = self.temp();
            let _ = writeln!(
                self.body,
                "  {temp} = icmp {predicate} i{bits} {left}, {right}"
            );
            return Ok((temp, MirType::Bool));
        }

        let instruction = match op {
            BinOp::Add => "add",
            BinOp::Sub => "sub",
            BinOp::Mul => "mul",
            BinOp::Div if signed => "sdiv",
            BinOp::Div => "udiv",
            BinOp::Rem if signed => "srem",
            BinOp::Rem => "urem",
            BinOp::BitAnd => "and",
            BinOp::BitOr => "or",
            BinOp::BitXor => "xor",
            BinOp::Shl => "shl",
            BinOp::Shr if signed => "ashr",
            BinOp::Shr => "lshr",
            _ => {
                return Err(CodegenError::Unsupported(format!(
                    "operator `{}` is not supported for `i{bits}`",
                    op.as_str()
                )));
            }
        };

        let temp = self.temp();
        let _ = writeln!(
            self.body,
            "  {temp} = {instruction} i{bits} {left}, {right}"
        );
        Ok((temp, ty))
    }

    fn emit_float_binary(
        &mut self,
        op: BinOp,
        left_value: String,
        left_ty: &MirType,
        right_value: String,
        right_ty: &MirType,
        target: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        let ty = target.clone();
        let MirType::Float { bits } = target else {
            return Err(CodegenError::Unsupported(format!(
                "expected a float target, found `{target}`"
            )));
        };
        let bits = *bits;
        let left = self.coerce(left_value, left_ty, &ty)?;
        let right = self.coerce(right_value, right_ty, &ty)?;
        let llvm = llvm_value_type(self.module, &ty)?;

        let comparison = match op {
            BinOp::Eq => Some("oeq"),
            BinOp::Ne => Some("one"),
            BinOp::Lt => Some("olt"),
            BinOp::Le => Some("ole"),
            BinOp::Gt => Some("ogt"),
            BinOp::Ge => Some("oge"),
            _ => None,
        };
        if let Some(predicate) = comparison {
            let temp = self.temp();
            let _ = writeln!(
                self.body,
                "  {temp} = fcmp {predicate} {llvm} {left}, {right}"
            );
            return Ok((temp, MirType::Bool));
        }

        if op == BinOp::Pow {
            let temp = self.temp();
            let _ = writeln!(
                self.body,
                "  {temp} = call {llvm} @llvm.pow.f{bits}({llvm} {left}, {llvm} {right})"
            );
            return Ok((temp, ty));
        }

        let instruction = match op {
            BinOp::Add => "fadd",
            BinOp::Sub => "fsub",
            BinOp::Mul => "fmul",
            BinOp::Div => "fdiv",
            BinOp::Rem => "frem",
            _ => {
                return Err(CodegenError::Unsupported(format!(
                    "operator `{}` is not supported for `f{bits}`",
                    op.as_str()
                )));
            }
        };

        let temp = self.temp();
        let _ = writeln!(self.body, "  {temp} = {instruction} {llvm} {left}, {right}");
        Ok((temp, ty))
    }

    fn emit_unary(
        &mut self,
        op: UnOp,
        operand: &Operand,
    ) -> Result<(String, MirType), CodegenError> {
        let (value, ty) = self.emit_operand(operand)?;
        match op {
            UnOp::Neg => match &ty {
                MirType::Int { signed, bits } => {
                    let target = MirType::Int {
                        signed: *signed,
                        bits: *bits,
                    };
                    let value = self.coerce(value, &ty, &target)?;
                    let temp = self.temp();
                    let _ = writeln!(self.body, "  {temp} = sub i{bits} 0, {value}");
                    Ok((temp, target))
                }
                MirType::Float { bits } => {
                    let target = MirType::Float { bits: *bits };
                    let value = self.coerce(value, &ty, &target)?;
                    let temp = self.temp();
                    let _ = writeln!(
                        self.body,
                        "  {temp} = fneg {} {value}",
                        llvm_value_type(self.module, &target)?
                    );
                    Ok((temp, target))
                }
                other => Err(CodegenError::Unsupported(format!(
                    "unary `-` is not supported for `{other}`"
                ))),
            },
            UnOp::Not => {
                let value = self.coerce(value, &ty, &MirType::Bool)?;
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = xor i1 {value}, true");
                Ok((temp, MirType::Bool))
            }
            UnOp::BitNot => match &ty {
                MirType::Int { signed, bits } => {
                    let target = MirType::Int {
                        signed: *signed,
                        bits: *bits,
                    };
                    let value = self.coerce(value, &ty, &target)?;
                    let temp = self.temp();
                    let _ = writeln!(self.body, "  {temp} = xor i{bits} {value}, -1");
                    Ok((temp, target))
                }
                other => Err(CodegenError::Unsupported(format!(
                    "unary `~` is not supported for `{other}`"
                ))),
            },
            UnOp::Deref => Err(CodegenError::Unsupported(
                "explicit dereference is not supported by the MIR native backend yet".to_string(),
            )),
        }
    }

    fn emit_call(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest_ty: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        match callee {
            Callee::Function(name) => self.emit_function_call(name, args, dest_ty),
            Callee::Method { receiver, name } => self.emit_method_call(receiver, name, args),
            Callee::Indirect(callee) => self.emit_indirect_call(callee, args),
            Callee::Intrinsic(name) => Err(CodegenError::Unsupported(format!(
                "intrinsic `{name}` is not supported by the MIR native backend yet"
            ))),
        }
    }

    fn emit_indirect_call(
        &mut self,
        callee: &Operand,
        args: &[Operand],
    ) -> Result<(String, MirType), CodegenError> {
        let (closure, closure_ty) = self.emit_operand(callee)?;
        let MirType::Function {
            params,
            return_type,
        } = closure_ty
        else {
            return Err(CodegenError::Unsupported(format!(
                "indirect call target has non-function MIR type `{closure_ty}`"
            )));
        };
        if args.len() != params.len() {
            return Err(CodegenError::Unsupported(format!(
                "indirect call passes {} arguments but the function type expects {}",
                args.len(),
                params.len()
            )));
        }

        let function = self.temp();
        let _ = writeln!(
            self.body,
            "  {function} = extractvalue {{ ptr, ptr }} {closure}, 0"
        );
        let environment = self.temp();
        let _ = writeln!(
            self.body,
            "  {environment} = extractvalue {{ ptr, ptr }} {closure}, 1"
        );

        let mut arguments = vec![format!("ptr {environment}")];
        for (arg, param_ty) in args.iter().zip(&params) {
            let (value, ty) = self.emit_operand(arg)?;
            let value = self.coerce(value, &ty, param_ty)?;
            arguments.push(format!(
                "{} {value}",
                llvm_value_type(self.module, param_ty)?
            ));
        }

        let return_ty = llvm_value_type(self.module, &return_type)?;
        if return_ty == "void" {
            let _ = writeln!(
                self.body,
                "  call void {function}({})",
                arguments.join(", ")
            );
            Ok((String::new(), MirType::Unit))
        } else {
            let temp = self.temp();
            let _ = writeln!(
                self.body,
                "  {temp} = call {return_ty} {function}({})",
                arguments.join(", ")
            );
            Ok((temp, *return_type))
        }
    }

    fn emit_closure(
        &mut self,
        function: &str,
        env_struct: Option<&str>,
        captures: &[(String, Operand)],
    ) -> Result<String, CodegenError> {
        let Some(id) = self.function_ids.get(function).copied() else {
            return Err(CodegenError::Unsupported(format!(
                "closure function `{function}` is not defined in the MIR module"
            )));
        };

        let mut env_ptr = "null".to_string();
        if let Some(env_name) = env_struct {
            if !captures.is_empty() {
                let env_ty = MirType::Struct(env_name.to_string());
                let llvm_env = llvm_value_type(self.module, &env_ty)?;
                let size = mir_type_size(self.module, &env_ty)?;
                let allocated = self.temp();
                let _ = writeln!(self.body, "  {allocated} = call ptr @malloc(i64 {size})");
                let definition = self.module.struct_def(env_name).ok_or_else(|| {
                    CodegenError::Unsupported(format!(
                        "closure environment `{env_name}` is not defined in the MIR module"
                    ))
                })?;
                for (name, operand) in captures {
                    let field_index = definition
                        .fields
                        .iter()
                        .position(|field| &field.name == name)
                        .ok_or_else(|| {
                            CodegenError::Unsupported(format!(
                                "closure environment `{env_name}` has no field `{name}`"
                            ))
                        })?;
                    let field_ty = definition.fields[field_index].ty.clone();
                    let (value, ty) = self.emit_operand(operand)?;
                    let value = self.coerce(value, &ty, &field_ty)?;
                    let slot = self.temp();
                    let _ = writeln!(
                        self.body,
                        "  {slot} = getelementptr {llvm_env}, ptr {allocated}, i32 0, i32 {field_index}"
                    );
                    let _ = writeln!(
                        self.body,
                        "  store {} {value}, ptr {slot}",
                        llvm_value_type(self.module, &field_ty)?
                    );
                }
                env_ptr = allocated;
            }
        }

        let tagged = self.temp();
        let _ = writeln!(
            self.body,
            "  {tagged} = insertvalue {{ ptr, ptr }} poison, ptr @fn.{id}, 0"
        );
        let result = self.temp();
        let _ = writeln!(
            self.body,
            "  {result} = insertvalue {{ ptr, ptr }} {tagged}, ptr {env_ptr}, 1"
        );
        Ok(result)
    }

    fn emit_method_call(
        &mut self,
        receiver: &Operand,
        name: &str,
        args: &[Operand],
    ) -> Result<(String, MirType), CodegenError> {
        let (receiver_value, receiver_ty) = self.emit_operand(receiver)?;
        let target = match &receiver_ty {
            MirType::Struct(target) | MirType::Enum(target) => target.clone(),
            other => {
                return Err(CodegenError::Unsupported(format!(
                    "method call `{name}` on MIR type `{other}` is not supported by the MIR native backend"
                )));
            }
        };
        let function_name = format!("{target}.{name}");
        let Some(id) = self.function_ids.get(&function_name).copied() else {
            return Err(CodegenError::Unsupported(format!(
                "method `{function_name}` is not defined in the MIR module"
            )));
        };
        let function = self
            .module
            .function(&function_name)
            .expect("id map only holds known functions");
        if args.len() + 1 != function.params.len() {
            return Err(CodegenError::Unsupported(format!(
                "method `{function_name}` expects {} arguments but got {}",
                function.params.len() - 1,
                args.len()
            )));
        }

        let receiver_param = function.local_ty(function.params[0]);
        let receiver_value = self.coerce(receiver_value, &receiver_ty, &receiver_param)?;
        let mut arguments = Vec::with_capacity(function.params.len());
        arguments.push(format!(
            "{} {receiver_value}",
            llvm_value_type(self.module, &receiver_param)?
        ));
        for (arg, param) in args.iter().zip(function.params.iter().skip(1)) {
            let param_ty = function.local_ty(*param);
            let (value, ty) = self.emit_operand(arg)?;
            let value = self.coerce(value, &ty, &param_ty)?;
            arguments.push(format!(
                "{} {value}",
                llvm_value_type(self.module, &param_ty)?
            ));
        }

        let return_ty = llvm_value_type(self.module, &function.return_ty)?;
        if return_ty == "void" {
            let _ = writeln!(self.body, "  call void @fn.{id}({})", arguments.join(", "));
            Ok((String::new(), MirType::Unit))
        } else {
            let temp = self.temp();
            let _ = writeln!(
                self.body,
                "  {temp} = call {return_ty} @fn.{id}({})",
                arguments.join(", ")
            );
            Ok((temp, function.return_ty.clone()))
        }
    }

    fn emit_function_call(
        &mut self,
        name: &str,
        args: &[Operand],
        dest_ty: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        if name == "println" || name == "print" {
            self.emit_print(args, name == "println")?;
            return Ok((String::new(), MirType::Unit));
        }

        if name == "mem.alloc" {
            return self.emit_mem_alloc(args, dest_ty);
        }
        if name == "mem.free" {
            return self.emit_native_call("av_native_free", args, dest_ty);
        }

        if let Some(id) = self.function_ids.get(name).copied() {
            let function = self
                .module
                .function(name)
                .expect("id map only holds known functions");
            if args.len() != function.params.len() {
                return Err(CodegenError::Unsupported(format!(
                    "call to `{name}` passes {} arguments but the function takes {}",
                    args.len(),
                    function.params.len()
                )));
            }

            let mut arguments = Vec::with_capacity(args.len());
            for (arg, param) in args.iter().zip(&function.params) {
                let param_ty = function.local_ty(*param);
                let (value, ty) = self.emit_operand(arg)?;
                let value = self.coerce(value, &ty, &param_ty)?;
                arguments.push(format!(
                    "{} {value}",
                    llvm_value_type(self.module, &param_ty)?
                ));
            }

            let return_ty = llvm_value_type(self.module, &function.return_ty)?;
            if return_ty == "void" {
                let _ = writeln!(self.body, "  call void @fn.{id}({})", arguments.join(", "));
                Ok((String::new(), MirType::Unit))
            } else {
                let temp = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {temp} = call {return_ty} @fn.{id}({})",
                    arguments.join(", ")
                );
                Ok((temp, function.return_ty.clone()))
            }
        } else {
            let native_name = name.replace('.', "::");
            let Some(symbol) = natives::symbol(&native_name) else {
                return Err(CodegenError::Unsupported(format!(
                    "call to `{name}` is not supported by the MIR native backend"
                )));
            };
            self.emit_native_call(symbol, args, dest_ty)
        }
    }

    fn emit_native_call(
        &mut self,
        symbol: &str,
        args: &[Operand],
        dest_ty: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            values.push(self.emit_operand(arg)?);
        }
        self.emit_native_call_values(symbol, &values, dest_ty)
    }

    fn emit_native_call_values(
        &mut self,
        symbol: &str,
        values: &[(String, MirType)],
        dest_ty: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        let out = self.av_slot();
        if values.is_empty() {
            let _ = writeln!(
                self.body,
                "  call void @{symbol}(ptr {out}, ptr null, i64 0)"
            );
        } else {
            let array = self.temp();
            let _ = writeln!(self.body, "  {array} = alloca [{} x %av]", values.len());
            for (index, (value, ty)) in values.iter().enumerate() {
                let value = value.clone();
                let boxed = self.box_value(value, ty)?;
                let element = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {element} = getelementptr [{} x %av], ptr {array}, i64 0, i64 {index}",
                    values.len()
                );
                let _ = writeln!(
                    self.body,
                    "  call void @av_copy(ptr {element}, ptr {boxed})"
                );
            }
            let _ = writeln!(
                self.body,
                "  call void @{symbol}(ptr {out}, ptr {array}, i64 {})",
                values.len()
            );
        }

        let value = self.unbox(&out, dest_ty)?;
        Ok((value, dest_ty.clone()))
    }

    fn emit_mem_alloc(
        &mut self,
        args: &[Operand],
        dest_ty: &MirType,
    ) -> Result<(String, MirType), CodegenError> {
        let Some(count) = args.first() else {
            return Err(CodegenError::Unsupported(
                "mem.alloc expects an element count".to_string(),
            ));
        };
        let (count, count_ty) = self.emit_operand(count)?;
        let count = self.coerce(count, &count_ty, &MirType::i64())?;
        let element_size = match dest_ty {
            MirType::Ptr { inner, .. } => mir_type_size(self.module, inner)?,
            _ => 1,
        };
        let bytes = if element_size == 1 {
            count
        } else {
            let temp = self.temp();
            let _ = writeln!(self.body, "  {temp} = mul i64 {count}, {element_size}");
            temp
        };
        self.emit_native_call_values("av_native_alloc", &[(bytes, MirType::i64())], dest_ty)
    }

    fn emit_print(&mut self, args: &[Operand], newline: bool) -> Result<(), CodegenError> {
        for (index, arg) in args.iter().enumerate() {
            if index > 0 {
                let _ = writeln!(self.body, "  call void @av_print_space()");
            }
            let (value, ty) = self.emit_operand(arg)?;
            let boxed = self.box_value(value, &ty)?;
            let _ = writeln!(self.body, "  call void @av_print(ptr {boxed})");
        }
        if newline {
            let _ = writeln!(self.body, "  call void @av_print_newline()");
        }
        Ok(())
    }

    fn box_value(&mut self, value: String, ty: &MirType) -> Result<String, CodegenError> {
        let slot = self.av_slot();
        match ty {
            MirType::Bool => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = zext i1 {value} to i32");
                let _ = writeln!(self.body, "  call void @av_bool(ptr {slot}, i32 {temp})");
            }
            MirType::Int { .. } | MirType::Char => {
                let value = self.coerce(value, ty, &MirType::i64())?;
                let _ = writeln!(self.body, "  call void @av_int(ptr {slot}, i64 {value})");
            }
            MirType::Float { .. } => {
                let value = self.coerce(value, ty, &MirType::f64())?;
                let _ = writeln!(
                    self.body,
                    "  call void @av_float(ptr {slot}, double {value})"
                );
            }
            MirType::String => {
                let _ = writeln!(self.body, "  call void @av_string(ptr {slot}, ptr {value})");
            }
            MirType::Ptr { .. } => {
                let _ = writeln!(self.body, "  call void @av_ptr(ptr {slot}, ptr {value})");
            }
            MirType::Array { size: None, .. } => {
                let _ = writeln!(
                    self.body,
                    "  call void @av_array_box(ptr {slot}, ptr {value})"
                );
            }
            MirType::Unit | MirType::Never => {
                let _ = writeln!(self.body, "  call void @av_nil(ptr {slot})");
            }
            other => {
                return Err(CodegenError::Unsupported(format!(
                    "values of type `{other}` cannot be passed to the runtime yet"
                )));
            }
        }
        Ok(slot)
    }

    fn unbox(&mut self, slot: &str, ty: &MirType) -> Result<String, CodegenError> {
        match ty {
            MirType::Unit | MirType::Never => Ok(String::new()),
            MirType::Bool => {
                let value = self.temp();
                let _ = writeln!(self.body, "  {value} = call i32 @av_truthy(ptr {slot})");
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = icmp ne i32 {value}, 0");
                Ok(temp)
            }
            MirType::Int { bits, .. } => {
                let value = self.temp();
                let _ = writeln!(self.body, "  {value} = call i64 @av_value_int(ptr {slot})");
                if *bits == 64 {
                    Ok(value)
                } else {
                    let temp = self.temp();
                    let _ = writeln!(self.body, "  {temp} = trunc i64 {value} to i{bits}");
                    Ok(temp)
                }
            }
            MirType::Char => {
                let value = self.temp();
                let _ = writeln!(self.body, "  {value} = call i64 @av_value_int(ptr {slot})");
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = trunc i64 {value} to i32");
                Ok(temp)
            }
            MirType::Float { bits } => {
                let value = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {value} = call double @av_value_float(ptr {slot})"
                );
                if *bits == 64 {
                    Ok(value)
                } else {
                    let temp = self.temp();
                    let _ = writeln!(self.body, "  {temp} = fptrunc double {value} to float");
                    Ok(temp)
                }
            }
            MirType::String => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = call ptr @av_value_cstr(ptr {slot})");
                Ok(temp)
            }
            MirType::Ptr { .. } => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = call ptr @av_as_ptr(ptr {slot})");
                Ok(temp)
            }
            MirType::Array { size: None, .. } => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = call ptr @av_array_unbox(ptr {slot})");
                Ok(temp)
            }
            other => Err(CodegenError::Unsupported(format!(
                "values of type `{other}` cannot be returned from the runtime yet"
            ))),
        }
    }

    fn coerce(
        &mut self,
        value: String,
        from: &MirType,
        to: &MirType,
    ) -> Result<String, CodegenError> {
        if from == to {
            return Ok(value);
        }

        match (from, to) {
            (MirType::Bool, MirType::Int { bits, .. }) => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = zext i1 {value} to i{bits}");
                Ok(temp)
            }
            (MirType::Bool, MirType::Char) => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = zext i1 {value} to i32");
                Ok(temp)
            }
            (MirType::Bool, MirType::Float { .. }) => {
                let float_ty = llvm_value_type(self.module, to)?;
                let wide = self.temp();
                let _ = writeln!(self.body, "  {wide} = zext i1 {value} to i32");
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = uitofp i32 {wide} to {float_ty}");
                Ok(temp)
            }
            (
                MirType::Int {
                    signed,
                    bits: from_bits,
                },
                MirType::Int { bits, .. },
            ) => {
                let temp = self.temp();
                if from_bits == bits {
                    return Ok(value);
                } else if from_bits > bits {
                    let _ = writeln!(
                        self.body,
                        "  {temp} = trunc i{from_bits} {value} to i{bits}"
                    );
                } else if *signed {
                    let _ = writeln!(self.body, "  {temp} = sext i{from_bits} {value} to i{bits}");
                } else {
                    let _ = writeln!(self.body, "  {temp} = zext i{from_bits} {value} to i{bits}");
                }
                Ok(temp)
            }
            (
                MirType::Int {
                    bits: from_bits,
                    signed,
                },
                MirType::Float { .. },
            ) => {
                let float_ty = llvm_value_type(self.module, to)?;
                let temp = self.temp();
                let instruction = if *signed { "sitofp" } else { "uitofp" };
                let _ = writeln!(
                    self.body,
                    "  {temp} = {instruction} i{from_bits} {value} to {float_ty}"
                );
                Ok(temp)
            }
            (MirType::Float { bits: from_bits }, MirType::Float { bits: to_bits }) => {
                let from_llvm = llvm_value_type(self.module, from)?;
                let to_llvm = llvm_value_type(self.module, to)?;
                let temp = self.temp();
                if from_bits > to_bits {
                    let _ = writeln!(
                        self.body,
                        "  {temp} = fptrunc {from_llvm} {value} to {to_llvm}"
                    );
                } else {
                    let _ = writeln!(
                        self.body,
                        "  {temp} = fpext {from_llvm} {value} to {to_llvm}"
                    );
                }
                Ok(temp)
            }
            (MirType::Float { .. }, MirType::Int { bits, signed }) => {
                let from_llvm = llvm_value_type(self.module, from)?;
                let temp = self.temp();
                let instruction = if *signed { "fptosi" } else { "fptoui" };
                let _ = writeln!(
                    self.body,
                    "  {temp} = {instruction} {from_llvm} {value} to i{bits}"
                );
                Ok(temp)
            }
            (MirType::Float { .. }, MirType::Char) => {
                let from_llvm = llvm_value_type(self.module, from)?;
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = fptoui {from_llvm} {value} to i32");
                Ok(temp)
            }
            (
                MirType::Int {
                    bits: from_bits, ..
                },
                MirType::Char,
            ) => {
                let temp = self.temp();
                match *from_bits {
                    32 => Ok(value),
                    bits if bits > 32 => {
                        let _ = writeln!(self.body, "  {temp} = trunc i{bits} {value} to i32");
                        Ok(temp)
                    }
                    bits => {
                        let _ = writeln!(self.body, "  {temp} = zext i{bits} {value} to i32");
                        Ok(temp)
                    }
                }
            }
            (MirType::Char, MirType::Int { bits, .. }) => {
                let temp = self.temp();
                match *bits {
                    32 => Ok(value),
                    bits if bits < 32 => {
                        let _ = writeln!(self.body, "  {temp} = trunc i32 {value} to i{bits}");
                        Ok(temp)
                    }
                    bits => {
                        let _ = writeln!(self.body, "  {temp} = zext i32 {value} to i{bits}");
                        Ok(temp)
                    }
                }
            }
            (MirType::Char, MirType::Float { .. }) => {
                let float_ty = llvm_value_type(self.module, to)?;
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = uitofp i32 {value} to {float_ty}");
                Ok(temp)
            }
            (MirType::Int { bits, .. }, MirType::Bool) => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = icmp ne i{bits} {value}, 0");
                Ok(temp)
            }
            (MirType::Char, MirType::Bool) => {
                let temp = self.temp();
                let _ = writeln!(self.body, "  {temp} = icmp ne i32 {value}, 0");
                Ok(temp)
            }
            (MirType::Float { .. }, MirType::Bool) => {
                let temp = self.temp();
                let _ = writeln!(
                    self.body,
                    "  {temp} = fcmp une {} {value}, 0.000000e+00",
                    llvm_value_type(self.module, from)?
                );
                Ok(temp)
            }
            (MirType::String, MirType::String) | (MirType::Ptr { .. }, MirType::Ptr { .. }) => {
                Ok(value)
            }
            (
                MirType::Bool | MirType::Int { .. } | MirType::Float { .. } | MirType::Char,
                MirType::String,
            ) => self.runtime_cast(value, from, to, "av_cast_string"),
            (MirType::String, MirType::Bool) => self.runtime_cast(value, from, to, "av_cast_bool"),
            (MirType::String, MirType::Int { .. }) => {
                self.runtime_cast(value, from, to, "av_cast_int")
            }
            (MirType::String, MirType::Float { .. }) => {
                self.runtime_cast(value, from, to, "av_cast_float")
            }
            (MirType::String, MirType::Char) => self.runtime_cast(value, from, to, "av_cast_int"),
            _ => Err(CodegenError::Unsupported(format!(
                "cannot convert `{from}` to `{to}` in the MIR native backend"
            ))),
        }
    }

    fn runtime_cast(
        &mut self,
        value: String,
        from: &MirType,
        to: &MirType,
        symbol: &str,
    ) -> Result<String, CodegenError> {
        let boxed = self.box_value(value, from)?;
        let out = self.av_slot();
        let _ = writeln!(self.body, "  call void @{symbol}(ptr {out}, ptr {boxed})");
        self.unbox(&out, to)
    }

    fn place_type(&self, place: &Place) -> MirType {
        let mut ty = self.function.local_ty(place.local);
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
                Projection::Deref => match ty {
                    MirType::Ptr { inner, .. } => *inner,
                    _ => MirType::Unknown,
                },
                Projection::Index(index) => match &ty {
                    MirType::Array { element, .. } => (**element).clone(),
                    MirType::Ptr { inner, .. } => (**inner).clone(),
                    MirType::Enum(_) => match (&variant, index) {
                        (Some((enum_name, variant_name)), Operand::Const(Constant::Int(i))) => {
                            usize::try_from(*i)
                                .ok()
                                .and_then(|index| {
                                    self.module.enum_def(enum_name).and_then(|definition| {
                                        enum_payload_index_type(definition, variant_name, index)
                                    })
                                })
                                .unwrap_or(MirType::Unknown)
                        }
                        _ => MirType::Unknown,
                    },
                    _ => MirType::Unknown,
                },
                Projection::Field(name) => match &ty {
                    MirType::Struct(struct_name) => self
                        .module
                        .struct_def(struct_name)
                        .and_then(|definition| {
                            definition
                                .fields
                                .iter()
                                .find(|field| &field.name == name)
                                .map(|field| field.ty.clone())
                        })
                        .unwrap_or(MirType::Unknown),
                    MirType::Enum(_) => match &variant {
                        Some((enum_name, variant_name)) => self
                            .module
                            .enum_def(enum_name)
                            .and_then(|definition| {
                                enum_payload_field_type(definition, variant_name, name)
                            })
                            .unwrap_or(MirType::Unknown),
                        None => MirType::Unknown,
                    },
                    _ => MirType::Unknown,
                },
            };
        }
        ty
    }

    fn place_pointer(&mut self, place: &Place) -> Result<(String, MirType), CodegenError> {
        let mut ty = self.function.local_ty(place.local);
        let mut pointer = self
            .local_slots
            .get(place.local)
            .and_then(Clone::clone)
            .ok_or_else(|| {
                CodegenError::Unsupported(format!(
                    "local `_{}` in `{}` has no runtime storage",
                    place.local, self.function.name
                ))
            })?;
        let mut variant: Option<(String, String)> = None;

        for projection in &place.projections {
            match projection {
                Projection::Downcast(name) => {
                    let MirType::Enum(enum_name) = &ty else {
                        return Err(CodegenError::Unsupported(format!(
                            "cannot downcast MIR type `{ty}` to variant `{name}`"
                        )));
                    };
                    let definition = self.module.enum_def(enum_name).ok_or_else(|| {
                        CodegenError::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                    })?;
                    if definition.variant(name).is_none() {
                        return Err(CodegenError::Unsupported(format!(
                            "enum `{enum_name}` has no variant `{name}`"
                        )));
                    }
                    let llvm_ty = llvm_value_type(self.module, &ty)?;
                    let temp = self.temp();
                    let _ = writeln!(
                        self.body,
                        "  {temp} = getelementptr {llvm_ty}, ptr {pointer}, i32 0, i32 1"
                    );
                    pointer = temp;
                    variant = Some((enum_name.clone(), name.clone()));
                }
                Projection::Deref => {
                    let MirType::Ptr { inner, .. } = ty else {
                        return Err(CodegenError::Unsupported(format!(
                            "cannot dereference MIR type `{ty}`"
                        )));
                    };
                    let temp = self.temp();
                    let _ = writeln!(self.body, "  {temp} = load ptr, ptr {pointer}");
                    pointer = temp;
                    ty = *inner;
                }
                Projection::Field(name) => {
                    if let Some((enum_name, variant_name)) = &variant {
                        let definition = self.module.enum_def(enum_name).ok_or_else(|| {
                            CodegenError::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                        })?;
                        let fields = match &definition
                            .variant(variant_name)
                            .ok_or_else(|| {
                                CodegenError::Unsupported(format!(
                                    "enum `{enum_name}` has no variant `{variant_name}`"
                                ))
                            })?
                            .kind
                        {
                            aurora_mir::VariantKind::Struct(fields) => fields.clone(),
                            _ => {
                                return Err(CodegenError::Unsupported(format!(
                                    "variant `{enum_name}.{variant_name}` has no fields"
                                )));
                            }
                        };
                        let index = fields
                            .iter()
                            .position(|field| &field.name == name)
                            .ok_or_else(|| {
                                CodegenError::Unsupported(format!(
                                    "variant `{enum_name}.{variant_name}` has no field `{name}`"
                                ))
                            })?;
                        self.project_payload_word(&mut pointer, index, &fields[index].ty)?;
                        ty = fields[index].ty.clone();
                        variant = None;
                        continue;
                    }

                    let struct_name = match &ty {
                        MirType::Struct(name) => name.clone(),
                        other => {
                            return Err(CodegenError::Unsupported(format!(
                                "cannot project field `.{name}` from MIR type `{other}`"
                            )));
                        }
                    };
                    let (index, field_ty) = {
                        let definition = self.module.struct_def(&struct_name).ok_or_else(|| {
                            CodegenError::Unsupported(format!(
                                "unknown struct `{struct_name}` in MIR"
                            ))
                        })?;
                        let index = definition
                            .fields
                            .iter()
                            .position(|field| &field.name == name)
                            .ok_or_else(|| {
                                CodegenError::Unsupported(format!(
                                    "struct `{struct_name}` has no field `{name}`"
                                ))
                            })?;
                        (index, definition.fields[index].ty.clone())
                    };
                    let llvm_ty = llvm_value_type(self.module, &ty)?;
                    let temp = self.temp();
                    let _ = writeln!(
                        self.body,
                        "  {temp} = getelementptr {llvm_ty}, ptr {pointer}, i32 0, i32 {index}"
                    );
                    pointer = temp;
                    ty = field_ty;
                }
                Projection::Index(operand) => {
                    if let Some((enum_name, variant_name)) = &variant {
                        let index = match operand {
                            Operand::Const(Constant::Int(index)) => usize::try_from(*index)
                                .map_err(|_| {
                                    CodegenError::Unsupported(
                                        "negative enum payload index".to_string(),
                                    )
                                })?,
                            _ => {
                                return Err(CodegenError::Unsupported(
                                    "dynamic enum payload indexes are not supported".to_string(),
                                ));
                            }
                        };
                        let definition = self.module.enum_def(enum_name).ok_or_else(|| {
                            CodegenError::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                        })?;
                        let element_ty = enum_payload_index_type(definition, variant_name, index)
                            .ok_or_else(|| {
                            CodegenError::Unsupported(format!(
                                "variant `{enum_name}.{variant_name}` has no field {index}"
                            ))
                        })?;
                        self.project_payload_word(&mut pointer, index, &element_ty)?;
                        ty = element_ty;
                        variant = None;
                        continue;
                    }

                    match ty.clone() {
                        MirType::Array { element, .. } => {
                            let (value, value_ty) = self.emit_operand(operand)?;
                            let value = self.coerce(value, &value_ty, &MirType::i64())?;
                            let llvm_ty = llvm_value_type(self.module, &ty)?;
                            let temp = self.temp();
                            let _ = writeln!(
                                self.body,
                                "  {temp} = getelementptr {llvm_ty}, ptr {pointer}, i64 0, i64 {value}"
                            );
                            pointer = temp;
                            ty = *element;
                        }
                        MirType::Ptr { inner, .. } => {
                            let base = self.temp();
                            let _ = writeln!(self.body, "  {base} = load ptr, ptr {pointer}");
                            let (value, value_ty) = self.emit_operand(operand)?;
                            let value = self.coerce(value, &value_ty, &MirType::i64())?;
                            let llvm_inner = llvm_value_type(self.module, &inner)?;
                            let temp = self.temp();
                            let _ = writeln!(
                                self.body,
                                "  {temp} = getelementptr {llvm_inner}, ptr {base}, i64 {value}"
                            );
                            pointer = temp;
                            ty = *inner;
                        }
                        MirType::Tuple(items) => {
                            let index = match operand {
                                Operand::Const(Constant::Int(index)) => usize::try_from(*index)
                                    .map_err(|_| {
                                        CodegenError::Unsupported(
                                            "negative tuple index".to_string(),
                                        )
                                    })?,
                                _ => {
                                    return Err(CodegenError::Unsupported(
                                        "dynamic tuple indexes are not supported".to_string(),
                                    ));
                                }
                            };
                            let element_ty = items.get(index).cloned().ok_or_else(|| {
                                CodegenError::Unsupported(format!(
                                    "tuple has no element at index {index}"
                                ))
                            })?;
                            let llvm_ty = llvm_value_type(self.module, &ty)?;
                            let temp = self.temp();
                            let _ = writeln!(
                                self.body,
                                "  {temp} = getelementptr {llvm_ty}, ptr {pointer}, i32 0, i32 {index}"
                            );
                            pointer = temp;
                            ty = element_ty;
                        }
                        other => {
                            return Err(CodegenError::Unsupported(format!(
                                "cannot index MIR type `{other}`"
                            )));
                        }
                    }
                }
            }
        }

        Ok((pointer, ty))
    }

    fn project_payload_word(
        &mut self,
        pointer: &mut String,
        index: usize,
        ty: &MirType,
    ) -> Result<(), CodegenError> {
        if !is_word_representable(ty) {
            return Err(CodegenError::Unsupported(format!(
                "enum payload field of type `{ty}` is not supported by the MIR native backend yet"
            )));
        }
        let temp = self.temp();
        let _ = writeln!(
            self.body,
            "  {temp} = getelementptr [0 x i64], ptr {pointer}, i64 0, i64 {index}"
        );
        *pointer = temp;
        Ok(())
    }

    fn temp(&mut self) -> String {
        let name = format!("%t{}", self.temp_id);
        self.temp_id += 1;
        name
    }

    fn av_slot(&mut self) -> String {
        let temp = self.temp();
        let _ = writeln!(self.body, "  {temp} = alloca %av");
        temp
    }
}

fn llvm_value_type(module: &Module, ty: &MirType) -> Result<String, CodegenError> {
    llvm_value_type_inner(module, ty, &mut Vec::new())
}

fn llvm_value_type_inner(
    module: &Module,
    ty: &MirType,
    visiting: &mut Vec<String>,
) -> Result<String, CodegenError> {
    match ty {
        MirType::Unit | MirType::Never => Ok("void".to_string()),
        MirType::Bool => Ok("i1".to_string()),
        MirType::Int { bits, .. } if *bits > 0 && *bits <= 128 => Ok(format!("i{bits}")),
        MirType::Float { bits: 32 } => Ok("float".to_string()),
        MirType::Float { bits: 64 } => Ok("double".to_string()),
        MirType::Char => Ok("i32".to_string()),
        MirType::String | MirType::Ptr { .. } | MirType::Array { size: None, .. } => {
            Ok("ptr".to_string())
        }
        MirType::Protocol(_) => Ok("{ i64, ptr }".to_string()),
        MirType::Function { .. } => Ok("{ ptr, ptr }".to_string()),
        MirType::Tuple(items) => {
            let mut fields = Vec::with_capacity(items.len());
            for item in items {
                fields.push(llvm_value_type_inner(module, item, visiting)?);
            }
            Ok(format!("{{ {} }}", fields.join(", ")))
        }
        MirType::Array {
            element,
            size: Some(size),
        } => {
            let element = llvm_value_type_inner(module, element, visiting)?;
            Ok(format!("[{size} x {element}]"))
        }
        MirType::Struct(name) => {
            if visiting.contains(name) {
                return Err(CodegenError::Unsupported(format!(
                    "recursive struct `{name}` has no finite native layout"
                )));
            }
            let definition = module.struct_def(name).ok_or_else(|| {
                CodegenError::Unsupported(format!("unknown struct `{name}` in MIR"))
            })?;
            visiting.push(name.clone());
            let mut fields = Vec::with_capacity(definition.fields.len());
            for field in &definition.fields {
                fields.push(llvm_value_type_inner(module, &field.ty, visiting)?);
            }
            visiting.pop();
            Ok(format!("{{ {} }}", fields.join(", ")))
        }
        MirType::Enum(name) => {
            let definition = module.enum_def(name).ok_or_else(|| {
                CodegenError::Unsupported(format!("unknown enum `{name}` in MIR"))
            })?;
            let words = enum_payload_words(definition);
            Ok(format!("{{ i32, [{words} x i64] }}"))
        }
        MirType::Unknown => Err(CodegenError::Unsupported(
            "cannot emit LLVM for an unresolved MIR type".to_string(),
        )),
        other => Err(CodegenError::Unsupported(format!(
            "MIR type `{other}` is not supported by the native backend yet"
        ))),
    }
}

fn mir_type_size(module: &Module, ty: &MirType) -> Result<u64, CodegenError> {
    match ty {
        MirType::Bool => Ok(1),
        MirType::Int { bits, .. } | MirType::Float { bits } => Ok(u64::from(*bits) / 8),
        MirType::Char => Ok(4),
        MirType::String | MirType::Ptr { .. } | MirType::Array { size: None, .. } => Ok(8),
        MirType::Protocol(_) | MirType::Function { .. } => Ok(16),
        MirType::Array {
            element,
            size: Some(size),
        } => Ok(mir_type_size(module, element)? * u64::try_from(*size).unwrap_or(0)),
        MirType::Tuple(items) => {
            let mut fields = Vec::with_capacity(items.len());
            for item in items {
                fields.push((mir_type_size(module, item)?, mir_type_align(module, item)?));
            }
            Ok(aggregate_size(fields))
        }
        MirType::Struct(name) => {
            let definition = module.struct_def(name).ok_or_else(|| {
                CodegenError::Unsupported(format!("unknown struct `{name}` in MIR"))
            })?;
            let mut fields = Vec::with_capacity(definition.fields.len());
            for field in &definition.fields {
                fields.push((
                    mir_type_size(module, &field.ty)?,
                    mir_type_align(module, &field.ty)?,
                ));
            }
            Ok(aggregate_size(fields))
        }
        MirType::Enum(name) => {
            let definition = module.enum_def(name).ok_or_else(|| {
                CodegenError::Unsupported(format!("unknown enum `{name}` in MIR"))
            })?;
            Ok(8 + 8 * u64::try_from(enum_payload_words(definition)).unwrap_or(0))
        }
        other => Err(CodegenError::Unsupported(format!(
            "`sizeof` is not supported for MIR type `{other}` yet"
        ))),
    }
}

fn mir_type_align(module: &Module, ty: &MirType) -> Result<u64, CodegenError> {
    match ty {
        MirType::Bool => Ok(1),
        MirType::Int { bits, .. } | MirType::Float { bits } => Ok(u64::from(*bits) / 8),
        MirType::Char => Ok(4),
        MirType::String
        | MirType::Ptr { .. }
        | MirType::Enum(_)
        | MirType::Protocol(_)
        | MirType::Function { .. }
        | MirType::Array { size: None, .. } => Ok(8),
        MirType::Array { element, .. } => mir_type_align(module, element),
        MirType::Tuple(items) => items.iter().try_fold(1u64, |align, item| {
            Ok::<u64, CodegenError>(align.max(mir_type_align(module, item)?))
        }),
        MirType::Struct(name) => {
            let definition = module.struct_def(name).ok_or_else(|| {
                CodegenError::Unsupported(format!("unknown struct `{name}` in MIR"))
            })?;
            definition.fields.iter().try_fold(1u64, |align, field| {
                Ok::<u64, CodegenError>(align.max(mir_type_align(module, &field.ty)?))
            })
        }
        _ => mir_type_size(module, ty),
    }
}

fn aggregate_size(fields: Vec<(u64, u64)>) -> u64 {
    let mut offset = 0u64;
    let mut align = 1u64;
    for (size, field_align) in fields {
        align = align.max(field_align);
        offset = align_up(offset, field_align) + size;
    }
    align_up(offset, align)
}

fn align_up(value: u64, align: u64) -> u64 {
    if align == 0 {
        value
    } else {
        value.div_ceil(align) * align
    }
}

fn aggregate_element_type(
    module: &Module,
    ty: &MirType,
    index: usize,
) -> Result<MirType, CodegenError> {
    match ty {
        MirType::Struct(name) => module
            .struct_def(name)
            .and_then(|definition| definition.fields.get(index))
            .map(|field| field.ty.clone())
            .ok_or_else(|| {
                CodegenError::Unsupported(format!("struct `{name}` has no field at index {index}"))
            }),
        MirType::Tuple(items) => items.get(index).cloned().ok_or_else(|| {
            CodegenError::Unsupported(format!("tuple has no element at index {index}"))
        }),
        MirType::Array { element, .. } => Ok((**element).clone()),
        other => Err(CodegenError::Unsupported(format!(
            "MIR type `{other}` has no element at index {index}"
        ))),
    }
}

fn is_word_representable(ty: &MirType) -> bool {
    match ty {
        MirType::Bool | MirType::Char | MirType::String | MirType::Ptr { .. } => true,
        MirType::Int { bits, .. } => *bits <= 64,
        MirType::Float { bits } => *bits == 32 || *bits == 64,
        _ => false,
    }
}

fn enum_payload_words(definition: &aurora_mir::EnumDef) -> usize {
    definition
        .variants
        .iter()
        .map(|variant| match &variant.kind {
            aurora_mir::VariantKind::Unit => 0,
            aurora_mir::VariantKind::Tuple(types) => types.len(),
            aurora_mir::VariantKind::Struct(fields) => fields.len(),
        })
        .max()
        .unwrap_or(0)
}

fn enum_variant_index(definition: &aurora_mir::EnumDef, variant: &str) -> Option<usize> {
    definition
        .variants
        .iter()
        .position(|candidate| candidate.name == variant)
}

fn enum_payload_types(definition: &aurora_mir::EnumDef, variant: &str) -> Option<Vec<MirType>> {
    let definition = definition.variant(variant)?;
    Some(match &definition.kind {
        aurora_mir::VariantKind::Unit => Vec::new(),
        aurora_mir::VariantKind::Tuple(types) => types.clone(),
        aurora_mir::VariantKind::Struct(fields) => {
            fields.iter().map(|field| field.ty.clone()).collect()
        }
    })
}

fn enum_payload_field_type(
    definition: &aurora_mir::EnumDef,
    variant: &str,
    name: &str,
) -> Option<MirType> {
    match &definition.variant(variant)?.kind {
        aurora_mir::VariantKind::Struct(fields) => fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.ty.clone()),
        _ => None,
    }
}

fn enum_payload_index_type(
    definition: &aurora_mir::EnumDef,
    variant: &str,
    index: usize,
) -> Option<MirType> {
    match &definition.variant(variant)?.kind {
        aurora_mir::VariantKind::Tuple(types) => types.get(index).cloned(),
        aurora_mir::VariantKind::Struct(fields) => fields.get(index).map(|field| field.ty.clone()),
        aurora_mir::VariantKind::Unit => None,
    }
}

fn describe_aggregate(kind: &AggregateKind) -> String {
    match kind {
        AggregateKind::Struct(name) => format!("struct `{name}`"),
        AggregateKind::EnumVariant {
            enum_name, variant, ..
        } => format!("enum variant `{enum_name}.{variant}`"),
        AggregateKind::Tuple => "a tuple".to_string(),
        AggregateKind::Array => "an array".to_string(),
        AggregateKind::Range => "a range".to_string(),
    }
}

fn escaped_c_string(text: &str) -> String {
    let mut output = String::with_capacity(text.len() + 1);
    for byte in text.bytes().chain(std::iter::once(0)) {
        if byte == b'"' || byte == b'\\' || !byte.is_ascii_graphic() && byte != b' ' {
            let _ = write!(output, "\\{byte:02X}");
        } else {
            output.push(char::from(byte));
        }
    }
    output
}

fn collect_place(place: &Place, out: &mut Vec<String>) {
    for projection in &place.projections {
        if let Projection::Index(operand) = projection {
            collect_operand(operand, out);
        }
    }
}

fn collect_operand(operand: &Operand, out: &mut Vec<String>) {
    match operand {
        Operand::Const(Constant::Str(text)) => out.push(text.clone()),
        Operand::Const(_) => {}
        Operand::Copy(place) => collect_place(place, out),
    }
}

fn collect_rvalue(value: &Rvalue, out: &mut Vec<String>) {
    match value {
        Rvalue::Use(operand) | Rvalue::Unary { operand, .. } | Rvalue::Cast { operand, .. } => {
            collect_operand(operand, out);
        }
        Rvalue::Binary { left, right, .. } => {
            collect_operand(left, out);
            collect_operand(right, out);
        }
        Rvalue::Call { callee, args } => {
            match callee {
                Callee::Method { receiver, .. } | Callee::Indirect(receiver) => {
                    collect_operand(receiver, out);
                }
                Callee::Function(_) | Callee::Intrinsic(_) => {}
            }
            for arg in args {
                collect_operand(arg, out);
            }
        }
        Rvalue::Closure { captures, .. } => {
            for (_, operand) in captures {
                collect_operand(operand, out);
            }
        }
        Rvalue::AddressOf { place, .. } | Rvalue::Discriminant(place) => collect_place(place, out),
        Rvalue::WrapProtocol { operand, .. }
        | Rvalue::ProtocolTag(operand)
        | Rvalue::UnwrapProtocol { operand, .. } => collect_operand(operand, out),
        Rvalue::Aggregate { fields, .. } => {
            for field in fields {
                collect_operand(field, out);
            }
        }
        Rvalue::Phi(edges) => {
            for (_, operand) in edges {
                collect_operand(operand, out);
            }
        }
        Rvalue::SizeOf(_) | Rvalue::AlignOf(_) => {}
    }
}

fn collect_terminator(terminator: &Terminator, out: &mut Vec<String>) {
    match terminator {
        Terminator::Goto(_) | Terminator::Unreachable => {}
        Terminator::If { cond, .. } | Terminator::SwitchInt { discr: cond, .. } => {
            collect_operand(cond, out);
        }
        Terminator::Return(value) => {
            if let Some(value) = value {
                collect_operand(value, out);
            }
        }
    }
}
