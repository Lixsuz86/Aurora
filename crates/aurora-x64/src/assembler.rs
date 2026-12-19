//! Lowering from typed MIR to Intel-syntax x86-64 assembly.

use crate::abi;
use crate::layout;
use crate::optimize::{self, SlotAllocation};
use crate::X64Error;
use aurora_mir::{
    AggregateKind, BinOp, BlockId, Callee, Constant, Function, MirType, Module, Operand, Place,
    Projection, Rvalue, Statement, Terminator, UnOp,
};
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Debug, Clone)]
struct ValueSlot {
    offset: usize,
    ty: MirType,
}

/// Address of a MIR place during code generation.
///
/// `Frame` refers directly to a frame slot (`[rbp - offset]`); `Pointer`
/// refers to an 8-byte frame slot that holds the runtime address.
#[derive(Debug, Clone, Copy)]
enum PlaceAddr {
    Frame(usize),
    Pointer(usize),
}

fn is_aggregate_value(ty: &MirType) -> bool {
    matches!(
        ty,
        MirType::Struct(_)
            | MirType::Enum(_)
            | MirType::Tuple(_)
            | MirType::Protocol(_)
            | MirType::Function { .. }
            | MirType::Array { size: Some(_), .. }
    )
}

fn is_supported_scalar(ty: &MirType) -> bool {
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

fn is_word_representable(ty: &MirType) -> bool {
    match ty {
        MirType::Bool | MirType::Char | MirType::String | MirType::Ptr { .. } => true,
        MirType::Int { bits, .. } => *bits <= 64,
        MirType::Float { bits } => *bits == 32 || *bits == 64,
        _ => false,
    }
}

/// Generates x86-64 assembly for the whole module.
pub fn generate_assembly(module: &Module) -> Result<String, X64Error> {
    let mut strings = Vec::new();
    let mut string_ids = BTreeMap::new();
    collect_strings(module, &mut strings, &mut string_ids);

    let function_ids: BTreeMap<String, usize> = module
        .functions
        .iter()
        .enumerate()
        .map(|(index, function)| (function.name.clone(), index + 1))
        .collect();

    let mut assembly = String::from(".intel_syntax noprefix\n.text\n");
    for (index, function) in module.functions.iter().enumerate() {
        let emitter = FunctionEmitter {
            module,
            function,
            id: index + 1,
            function_ids: &function_ids,
            string_ids: &string_ids,
            local_slots: Vec::new(),
            slots: Vec::new(),
            next_offset: 0,
            body: String::new(),
            current_block: 0,
            max_stack_args: 0,
            label_counter: 0,
            sret_slot: None,
        };
        assembly.push_str(&emitter.emit()?);
        assembly.push('\n');
    }

    assembly.push_str(&emit_entry(module, &function_ids)?);
    emit_string_data(&mut assembly, &strings);
    Ok(assembly)
}

fn emit_entry(module: &Module, function_ids: &BTreeMap<String, usize>) -> Result<String, X64Error> {
    let main_id = function_ids.get("main").copied().ok_or_else(|| {
        X64Error::Unsupported("program has no `main` function for the x86-64 backend".to_string())
    })?;
    let main = module
        .function("main")
        .ok_or_else(|| X64Error::Unsupported("program has no `main` function".to_string()))?;
    if !main.params.is_empty() {
        return Err(X64Error::Unsupported(
            "`main` must not take parameters in the native backend".to_string(),
        ));
    }

    let mut out = String::new();
    out.push_str(".globl main\n");
    out.push_str("main:\n");
    out.push_str("    push rbp\n");
    out.push_str("    mov rbp, rsp\n");
    out.push_str("    sub rsp, 32\n");
    let _ = writeln!(out, "    call aurora_fn_{main_id}");
    out.push_str("    xor eax, eax\n");
    out.push_str("    add rsp, 32\n");
    out.push_str("    pop rbp\n");
    out.push_str("    ret\n");
    Ok(out)
}

fn emit_string_data(assembly: &mut String, strings: &[String]) {
    if strings.is_empty() {
        return;
    }
    if cfg!(windows) {
        assembly.push_str(".section .rdata,\"dr\"\n");
    } else {
        assembly.push_str(".section .rodata\n");
    }
    for (id, text) in strings.iter().enumerate() {
        let _ = writeln!(assembly, ".Lstr.{id}:");
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        for chunk in bytes.chunks(16) {
            assembly.push_str("    .byte ");
            for (index, byte) in chunk.iter().enumerate() {
                if index > 0 {
                    assembly.push_str(", ");
                }
                let _ = write!(assembly, "{byte}");
            }
            assembly.push('\n');
        }
    }
}

struct FunctionEmitter<'a> {
    module: &'a Module,
    function: &'a Function,
    id: usize,
    function_ids: &'a BTreeMap<String, usize>,
    string_ids: &'a BTreeMap<String, usize>,
    local_slots: Vec<Option<usize>>,
    slots: Vec<SlotAllocation>,
    next_offset: usize,
    body: String,
    current_block: BlockId,
    max_stack_args: usize,
    label_counter: usize,
    /// Frame slot holding the hidden aggregate return pointer (passed in r10).
    sret_slot: Option<usize>,
}

impl FunctionEmitter<'_> {
    fn emit(mut self) -> Result<String, X64Error> {
        self.declare_locals()?;
        if let Some(sret_slot) = self.sret_slot {
            self.line(&format!("mov qword ptr [rbp - {sret_slot}], r10"));
        }
        self.store_parameters()?;

        let entry_label = self.block_label(self.function.entry);
        self.line(&format!("jmp {entry_label}"));

        for (index, block) in self.function.blocks.iter().enumerate() {
            self.current_block = index;
            let label = self.block_label(index);
            self.label(&label);
            for statement in &block.statements {
                self.emit_statement(statement)?;
            }
            let Some(terminator) = &block.terminator else {
                return Err(X64Error::Unsupported(format!(
                    "MIR block {index} in `{}` has no terminator",
                    self.function.name
                )));
            };
            self.emit_terminator(terminator)?;
        }

        let epilogue = self.epilogue_label();
        self.label(&epilogue);

        let optimized = optimize::optimize_body(&self.body, &self.slots);
        let save_base = abi::align_up(self.next_offset, 8);
        let saved_count = optimized.saved_registers.len();
        let saved_bytes = saved_count * 8;
        let save_slots: Vec<usize> = (1..=saved_count)
            .map(|index| save_base + index * 8)
            .collect();
        let frame_size = abi::align_up(
            save_base + saved_bytes + abi::SHADOW_SPACE + self.max_stack_args * 8,
            16,
        );

        let mut out = String::new();
        let _ = writeln!(out, "aurora_fn_{}:", self.id);
        out.push_str("    push rbp\n");
        out.push_str("    mov rbp, rsp\n");
        if frame_size > 0 {
            let _ = writeln!(out, "    sub rsp, {frame_size}");
        }
        for (register, slot) in optimized.saved_registers.iter().zip(&save_slots) {
            let _ = writeln!(out, "    mov qword ptr [rbp - {slot}], {register}");
        }
        out.push_str(&optimized.body);
        for (register, slot) in optimized.saved_registers.iter().zip(&save_slots).rev() {
            let _ = writeln!(out, "    mov {register}, qword ptr [rbp - {slot}]");
        }
        out.push_str("    mov rsp, rbp\n");
        out.push_str("    pop rbp\n");
        out.push_str("    ret\n");
        Ok(out)
    }

    fn declare_locals(&mut self) -> Result<(), X64Error> {
        for (index, local) in self.function.locals.iter().enumerate() {
            if matches!(local.ty, MirType::Unit | MirType::Never) {
                self.local_slots.push(None);
                continue;
            }
            let Some(layout) = layout::layout_of(self.module, &local.ty) else {
                return Err(X64Error::Unsupported(format!(
                    "local `{}` (_{index}) of type `{}` has no finite native layout",
                    local.name, local.ty
                )));
            };
            if !is_aggregate_value(&local.ty) && !is_supported_scalar(&local.ty) {
                return Err(X64Error::Unsupported(format!(
                    "local `{}` (_{index}) of type `{}` is not supported by the x86-64 backend yet",
                    local.name, local.ty
                )));
            }
            let (size, align) = if is_aggregate_value(&local.ty) {
                (
                    usize::try_from(layout.size).unwrap_or(usize::MAX).max(1),
                    usize::try_from(layout.align.max(1)).unwrap_or(1),
                )
            } else {
                // Scalar locals keep an 8-byte canonical slot even when their
                // storage width is smaller; aggregate fields use exact layout.
                (8, 8)
            };
            let slot = self.alloc_slot(size, align);
            self.local_slots.push(Some(slot));
        }
        if is_aggregate_value(&self.function.return_ty) {
            let slot = self.alloc_slot(8, 8);
            self.sret_slot = Some(slot);
        }
        Ok(())
    }

    fn store_parameters(&mut self) -> Result<(), X64Error> {
        for (index, param) in self.function.params.iter().enumerate() {
            let ty = self.function.local_ty(*param);
            if matches!(ty, MirType::Unit | MirType::Never) {
                continue;
            }
            let slot = self.local_slot(*param)?;
            if is_aggregate_value(&ty) {
                if index < 4 {
                    let reg = abi::INT_ARG_REGS[index];
                    self.line(&format!("mov r10, {reg}"));
                } else {
                    let offset = abi::incoming_stack_arg_offset(index);
                    self.line(&format!("mov r10, qword ptr [rbp + {offset}]"));
                }
                self.line(&format!("lea r11, [rbp - {slot}]"));
                let size = layout::size_of(self.module, &ty).ok_or_else(|| {
                    X64Error::Unsupported(format!(
                        "parameter of type `{ty}` has no finite native layout"
                    ))
                })?;
                self.emit_memcpy_regs(size);
                continue;
            }
            let addr = slot_addr(slot);
            if layout::is_float(&ty) {
                if index < 4 {
                    let xmm = abi::FLOAT_ARG_REGS[index];
                    let instruction = match &ty {
                        MirType::Float { bits: 64 } => "movsd xmm0,",
                        MirType::Float { bits: 32 } => "movss xmm0,",
                        other => {
                            return Err(X64Error::Unsupported(format!(
                                "float parameter of type `{other}` is not supported"
                            )));
                        }
                    };
                    self.line(&format!("{instruction} {xmm}"));
                } else {
                    let offset = abi::incoming_stack_arg_offset(index);
                    self.load_from(&format!("[rbp + {offset}]"), &ty)?;
                }
                self.store_to(&addr, &ty)?;
            } else {
                if index < 4 {
                    let reg = abi::INT_ARG_REGS[index];
                    self.line(&format!("mov rax, {reg}"));
                    self.normalize_type(&ty)?;
                } else {
                    let offset = abi::incoming_stack_arg_offset(index);
                    self.load_from(&format!("[rbp + {offset}]"), &ty)?;
                }
                self.store_to(&addr, &ty)?;
            }
        }
        Ok(())
    }

    fn emit_statement(&mut self, statement: &Statement) -> Result<(), X64Error> {
        match statement {
            Statement::Nop { .. } => Ok(()),
            Statement::Assign { place, value, .. } => self.emit_assign(place, value),
        }
    }

    fn emit_assign(&mut self, place: &Place, value: &Rvalue) -> Result<(), X64Error> {
        let dest_ty = self.place_type(place)?;
        if matches!(dest_ty, MirType::Unit | MirType::Never) {
            if matches!(value, Rvalue::Call { .. }) {
                self.emit_rvalue_result(value, &dest_ty)?;
            }
            return Ok(());
        }
        if matches!(value, Rvalue::Phi(_)) {
            return Ok(());
        }

        let result = self.eval_rvalue_to_slot(value, &dest_ty)?;
        self.store_value_to_place(&result, &dest_ty, place)
    }

    fn eval_rvalue_to_slot(
        &mut self,
        value: &Rvalue,
        dest_ty: &MirType,
    ) -> Result<ValueSlot, X64Error> {
        if matches!(dest_ty, MirType::Unit | MirType::Never) {
            return Ok(ValueSlot {
                offset: 0,
                ty: MirType::Unit,
            });
        }
        let Some(layout) = layout::layout_of(self.module, dest_ty) else {
            return Err(X64Error::Unsupported(format!(
                "values of type `{dest_ty}` have no finite native layout"
            )));
        };
        if is_aggregate_value(dest_ty) {
            let size = usize::try_from(layout.size).unwrap_or(usize::MAX).max(1);
            let align = usize::try_from(layout.align.max(1)).unwrap_or(1);
            let slot = self.alloc_slot(size, align);
            self.emit_aggregate_value_into_slot(value, dest_ty, slot)?;
            return Ok(ValueSlot {
                offset: slot,
                ty: dest_ty.clone(),
            });
        }
        let slot = self.alloc_slot(8, 8);
        self.emit_rvalue_result(value, dest_ty)?;
        self.store_to(&slot_addr(slot), dest_ty)?;
        Ok(ValueSlot {
            offset: slot,
            ty: dest_ty.clone(),
        })
    }

    fn emit_aggregate_value_into_slot(
        &mut self,
        value: &Rvalue,
        dest_ty: &MirType,
        dest_slot: usize,
    ) -> Result<(), X64Error> {
        match value {
            Rvalue::Use(operand) => {
                let value = self.eval_operand(operand)?;
                let value = self.coerce_value(value, dest_ty)?;
                let size = layout::size_of(self.module, dest_ty).ok_or_else(|| {
                    X64Error::Unsupported(format!(
                        "values of type `{dest_ty}` have no finite native layout"
                    ))
                })?;
                self.copy_slot_memory_to_frame(&value, dest_slot, size);
                Ok(())
            }
            Rvalue::Call { callee, args } => {
                self.emit_call_aggregate(callee, args, dest_ty, dest_slot)
            }
            Rvalue::Aggregate { kind, fields } => {
                self.emit_aggregate_into_slot(kind, fields, dest_ty, dest_slot)
            }
            Rvalue::Closure {
                function,
                env_struct,
                captures,
            } => self.emit_closure_into_slot(function, env_struct.as_deref(), captures, dest_slot),
            Rvalue::WrapProtocol { operand, tag, .. } => {
                self.emit_wrap_protocol_into_slot(operand, *tag, dest_slot)
            }
            Rvalue::UnwrapProtocol { operand, target } => {
                if target != dest_ty {
                    return Err(X64Error::Unsupported(format!(
                        "protocol unwrap produces `{target}` but destination has type `{dest_ty}`"
                    )));
                }
                self.emit_unwrap_protocol_into_slot(operand, target, dest_slot)
            }
            Rvalue::Unary {
                op: UnOp::Deref,
                operand,
            } => {
                let pointer = self.eval_operand(operand)?;
                let MirType::Ptr { inner, .. } = &pointer.ty else {
                    return Err(X64Error::Unsupported(format!(
                        "cannot dereference MIR type `{}`",
                        pointer.ty
                    )));
                };
                if **inner != *dest_ty {
                    return Err(X64Error::Unsupported(format!(
                        "dereferencing `{}` produces `{inner}`, expected `{dest_ty}`",
                        pointer.ty
                    )));
                }
                let size = layout::size_of(self.module, dest_ty).ok_or_else(|| {
                    X64Error::Unsupported(format!(
                        "values of type `{dest_ty}` have no finite native layout"
                    ))
                })?;
                self.load_from(&slot_addr(pointer.offset), &pointer.ty)?;
                self.line("mov r10, rax");
                self.line(&format!("lea r11, [rbp - {dest_slot}]"));
                self.emit_memcpy_regs(size);
                Ok(())
            }
            other => Err(X64Error::Unsupported(format!(
                "cannot assign {} to a value of type `{dest_ty}` in the x86-64 backend yet",
                describe_rvalue(other)
            ))),
        }
    }

    fn emit_closure_into_slot(
        &mut self,
        function: &str,
        env_struct: Option<&str>,
        captures: &[(String, Operand)],
        dest_slot: usize,
    ) -> Result<(), X64Error> {
        let id = self.function_ids.get(function).copied().ok_or_else(|| {
            X64Error::Unsupported(format!(
                "closure function `{function}` is not defined in the MIR module"
            ))
        })?;

        let mut env_slot = None;
        if let Some(env_name) = env_struct {
            if !captures.is_empty() {
                let env_ty = MirType::Struct(env_name.to_string());
                let size = layout::size_of(self.module, &env_ty).ok_or_else(|| {
                    X64Error::Unsupported(format!(
                        "closure environment `{env_name}` has no finite native layout"
                    ))
                })?;
                let allocated = self.alloc_slot(8, 8);
                self.line(&format!("mov rcx, {}", size.max(1)));
                self.line("call malloc");
                self.line(&format!("mov qword ptr {}, rax", slot_addr(allocated)));

                let definition = self.module.struct_def(env_name).ok_or_else(|| {
                    X64Error::Unsupported(format!(
                        "closure environment `{env_name}` is not defined in the MIR module"
                    ))
                })?;
                for (name, operand) in captures {
                    let field_index = definition
                        .fields
                        .iter()
                        .position(|field| &field.name == name)
                        .ok_or_else(|| {
                            X64Error::Unsupported(format!(
                                "closure environment `{env_name}` has no field `{name}`"
                            ))
                        })?;
                    let (offset, field_ty) =
                        layout::struct_field_offset(self.module, env_name, field_index)
                            .ok_or_else(|| {
                                X64Error::Unsupported(format!(
                                    "closure environment `{env_name}` has no finite layout for field `{name}`"
                                ))
                            })?;
                    let value = self.eval_operand(operand)?;
                    let value = self.coerce_value(value, &field_ty)?;
                    self.line(&format!("mov r11, qword ptr {}", slot_addr(allocated)));
                    if offset > 0 {
                        self.line(&format!("add r11, {offset}"));
                    }
                    if is_aggregate_value(&field_ty) {
                        let size = layout::size_of(self.module, &field_ty).ok_or_else(|| {
                            X64Error::Unsupported(format!(
                                "captured value of type `{field_ty}` has no finite native layout"
                            ))
                        })?;
                        if size > 0 {
                            self.line(&format!("lea r10, [rbp - {}]", value.offset));
                            self.emit_memcpy_regs(size);
                        }
                    } else {
                        self.load_from(&slot_addr(value.offset), &field_ty)?;
                        self.store_to("[r11]", &field_ty)?;
                    }
                }
                env_slot = Some(allocated);
            }
        }

        self.line(&format!("lea rax, [rip + aurora_fn_{id}]"));
        self.line(&format!("mov qword ptr {}, rax", slot_addr(dest_slot)));
        match env_slot {
            Some(slot) => self.line(&format!("mov rax, qword ptr {}", slot_addr(slot))),
            None => self.line("xor eax, eax"),
        }
        let env_dest = Self::frame_address_at_offset(dest_slot, 8)?;
        self.line(&format!("mov qword ptr {env_dest}, rax"));
        Ok(())
    }

    fn emit_wrap_protocol_into_slot(
        &mut self,
        operand: &Operand,
        tag: i64,
        dest_slot: usize,
    ) -> Result<(), X64Error> {
        let value = self.eval_operand(operand)?;
        let value_ty = value.ty.clone();
        let size = layout::size_of(self.module, &value_ty).ok_or_else(|| {
            X64Error::Unsupported(format!(
                "protocol operand of type `{value_ty}` has no finite native layout"
            ))
        })?;
        let allocated = self.alloc_slot(8, 8);
        self.line(&format!("mov rcx, {}", size.max(1)));
        self.line("call malloc");
        self.line(&format!("mov qword ptr {}, rax", slot_addr(allocated)));
        if size > 0 {
            if is_aggregate_value(&value_ty) {
                self.line(&format!("lea r10, [rbp - {}]", value.offset));
                self.line(&format!("mov r11, qword ptr {}", slot_addr(allocated)));
                self.emit_memcpy_regs(size);
            } else {
                self.load_from(&slot_addr(value.offset), &value_ty)?;
                self.line(&format!("mov r11, qword ptr {}", slot_addr(allocated)));
                self.store_to("[r11]", &value_ty)?;
            }
        }
        self.mov_imm64(tag as u64);
        self.line(&format!("mov qword ptr {}, rax", slot_addr(dest_slot)));
        let pointer_dest = Self::frame_address_at_offset(dest_slot, 8)?;
        self.line(&format!("mov rax, qword ptr {}", slot_addr(allocated)));
        self.line(&format!("mov qword ptr {pointer_dest}, rax"));
        Ok(())
    }

    fn emit_unwrap_protocol_into_slot(
        &mut self,
        operand: &Operand,
        target: &MirType,
        dest_slot: usize,
    ) -> Result<(), X64Error> {
        let protocol = self.eval_operand(operand)?;
        let size = layout::size_of(self.module, target).ok_or_else(|| {
            X64Error::Unsupported(format!(
                "protocol target type `{target}` has no finite native layout"
            ))
        })?;
        let pointer_slot = Self::frame_address_at_offset(protocol.offset, 8)?;
        self.line(&format!("mov r10, qword ptr {pointer_slot}"));
        self.line(&format!("lea r11, [rbp - {dest_slot}]"));
        self.emit_memcpy_regs(size);
        Ok(())
    }

    fn emit_aggregate_into_slot(
        &mut self,
        kind: &AggregateKind,
        fields: &[Operand],
        dest_ty: &MirType,
        dest_slot: usize,
    ) -> Result<(), X64Error> {
        match (kind, dest_ty) {
            (AggregateKind::Struct(name), MirType::Struct(_)) => {
                let definition = self.module.struct_def(name).ok_or_else(|| {
                    X64Error::Unsupported(format!("unknown struct `{name}` in MIR"))
                })?;
                let field_count = definition.fields.len();
                if fields.len() != field_count {
                    return Err(X64Error::Unsupported(format!(
                        "struct `{name}` expects {field_count} fields but got {}",
                        fields.len()
                    )));
                }
                for (index, field) in fields.iter().enumerate() {
                    let (offset, field_ty) = layout::struct_field_offset(self.module, name, index)
                        .ok_or_else(|| {
                            X64Error::Unsupported(format!(
                                "struct `{name}` has no finite layout for field {index}"
                            ))
                        })?;
                    let value = self.eval_operand(field)?;
                    let value = self.coerce_value(value, &field_ty)?;
                    self.store_value_at_frame_offset(&value, dest_slot, offset, &field_ty)?;
                }
                Ok(())
            }
            (AggregateKind::Tuple, MirType::Tuple(items)) => {
                let items = items.clone();
                if fields.len() != items.len() {
                    return Err(X64Error::Unsupported(format!(
                        "tuple expects {} elements but got {}",
                        items.len(),
                        fields.len()
                    )));
                }
                for (index, field) in fields.iter().enumerate() {
                    let (offset, field_ty) = layout::tuple_field_offset(self.module, &items, index)
                        .ok_or_else(|| {
                            X64Error::Unsupported(format!(
                                "tuple has no finite layout for element {index}"
                            ))
                        })?;
                    let value = self.eval_operand(field)?;
                    let value = self.coerce_value(value, &field_ty)?;
                    self.store_value_at_frame_offset(&value, dest_slot, offset, &field_ty)?;
                }
                Ok(())
            }
            (
                AggregateKind::Array,
                MirType::Array {
                    element,
                    size: Some(size),
                },
            ) => {
                if fields.len() != *size {
                    return Err(X64Error::Unsupported(format!(
                        "array expects {size} elements but got {}",
                        fields.len()
                    )));
                }
                let element_ty = (**element).clone();
                let element_size = layout::size_of(self.module, &element_ty).ok_or_else(|| {
                    X64Error::Unsupported(format!(
                        "array element type `{element_ty}` has no finite native layout"
                    ))
                })?;
                for (index, field) in fields.iter().enumerate() {
                    let offset = element_size
                        .checked_mul(u64::try_from(index).map_err(|_| {
                            X64Error::Unsupported("array index overflow".to_string())
                        })?)
                        .ok_or_else(|| {
                            X64Error::Unsupported("array element offset overflow".to_string())
                        })?;
                    let value = self.eval_operand(field)?;
                    let value = self.coerce_value(value, &element_ty)?;
                    self.store_value_at_frame_offset(&value, dest_slot, offset, &element_ty)?;
                }
                Ok(())
            }
            (
                AggregateKind::EnumVariant {
                    enum_name, variant, ..
                },
                MirType::Enum(name),
            ) if enum_name == name => {
                let definition = self.module.enum_def(enum_name).ok_or_else(|| {
                    X64Error::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                })?;
                let tag = layout::enum_variant_index(definition, variant).ok_or_else(|| {
                    X64Error::Unsupported(format!("enum `{enum_name}` has no variant `{variant}`"))
                })?;
                let payload_types =
                    layout::enum_payload_types(definition, variant).ok_or_else(|| {
                        X64Error::Unsupported(format!(
                            "enum `{enum_name}` has no variant `{variant}`"
                        ))
                    })?;
                if fields.len() != payload_types.len() {
                    return Err(X64Error::Unsupported(format!(
                        "variant `{enum_name}.{variant}` expects {} fields but got {}",
                        payload_types.len(),
                        fields.len()
                    )));
                }
                for (index, (field, field_ty)) in fields.iter().zip(payload_types).enumerate() {
                    if !is_word_representable(&field_ty) {
                        return Err(X64Error::Unsupported(format!(
                            "enum payload field of type `{field_ty}` is not supported by the x86-64 backend yet"
                        )));
                    }
                    let value = self.eval_operand(field)?;
                    let value = self.coerce_value(value, &field_ty)?;
                    self.load_from(&slot_addr(value.offset), &field_ty)?;
                    match &field_ty {
                        MirType::Float { bits: 64 } => self.line("movq rax, xmm0"),
                        MirType::Float { bits: 32 } => self.line("movd eax, xmm0"),
                        _ => {}
                    }
                    let byte_offset = 8u64
                        .checked_add(8u64.checked_mul(index as u64).ok_or_else(|| {
                            X64Error::Unsupported("enum payload offset overflow".to_string())
                        })?)
                        .ok_or_else(|| {
                            X64Error::Unsupported("enum payload offset overflow".to_string())
                        })?;
                    let addr = Self::frame_address_at_offset(dest_slot, byte_offset)?;
                    self.line(&format!("mov qword ptr {addr}, rax"));
                }
                let tag_addr = Self::frame_address_at_offset(dest_slot, 0)?;
                self.line(&format!("mov dword ptr {tag_addr}, {tag}"));
                Ok(())
            }
            (AggregateKind::Range | AggregateKind::EnumVariant { .. }, _) => {
                Err(X64Error::Unsupported(format!(
                    "constructing {} is not supported by the x86-64 backend yet",
                    describe_aggregate(kind)
                )))
            }
            _ => Err(X64Error::Unsupported(format!(
                "cannot construct {} as MIR type `{dest_ty}`",
                describe_aggregate(kind)
            ))),
        }
    }

    fn emit_dynamic_array_aggregate(
        &mut self,
        fields: &[Operand],
        element: &MirType,
    ) -> Result<(), X64Error> {
        let array_slot = self.alloc_slot(8, 8);
        self.line(&format!("mov rcx, {}", fields.len()));
        self.line("call av_array_boxed_new");
        self.line(&format!("mov qword ptr {}, rax", slot_addr(array_slot)));
        for (index, field) in fields.iter().enumerate() {
            let value = self.eval_operand(field)?;
            let value = self.coerce_value(value, element)?;
            let boxed = self.box_slot(&value)?;
            self.line(&format!("mov rcx, qword ptr {}", slot_addr(array_slot)));
            self.line(&format!("mov rdx, {index}"));
            self.line("call av_array_boxed_slot");
            self.line("mov rcx, rax");
            self.line(&format!("lea rdx, [rbp - {boxed}]"));
            self.line("call av_copy");
        }
        self.line(&format!("mov rax, qword ptr {}", slot_addr(array_slot)));
        Ok(())
    }

    fn emit_rvalue_result(&mut self, value: &Rvalue, dest_ty: &MirType) -> Result<(), X64Error> {
        if matches!(dest_ty, MirType::Unit | MirType::Never) {
            if let Rvalue::Call { callee, args } = value {
                self.emit_call(callee, args, dest_ty)?;
            }
            return Ok(());
        }

        match value {
            Rvalue::Use(operand) => {
                let value = self.eval_operand(operand)?;
                self.load_from(&slot_addr(value.offset), &value.ty)?;
                self.coerce_result(&value.ty, dest_ty)
            }
            Rvalue::Binary { op, left, right } => self.emit_binary(*op, left, right, dest_ty),
            Rvalue::Unary { op, operand } => self.emit_unary(*op, operand, dest_ty),
            Rvalue::Call { callee, args } => self.emit_call(callee, args, dest_ty),
            Rvalue::Cast { operand, target } => {
                let value = self.eval_operand(operand)?;
                self.load_from(&slot_addr(value.offset), &value.ty)?;
                self.coerce_result(&value.ty, target)?;
                self.coerce_result(target, dest_ty)
            }
            Rvalue::SizeOf(ty) => {
                let size = layout::size_of(self.module, ty).ok_or_else(|| {
                    X64Error::Unsupported(format!("size_of(`{ty}`) is not supported yet"))
                })?;
                self.mov_imm64(size);
                self.coerce_result(&MirType::i64(), dest_ty)
            }
            Rvalue::AlignOf(ty) => {
                let align = layout::align_of(self.module, ty).ok_or_else(|| {
                    X64Error::Unsupported(format!("align_of(`{ty}`) is not supported yet"))
                })?;
                self.mov_imm64(align);
                self.coerce_result(&MirType::i64(), dest_ty)
            }
            Rvalue::Phi(_) => Ok(()),
            Rvalue::AddressOf { place, mutable } => {
                let (addr, place_ty) = self.resolve_place(place)?;
                self.materialize_address(addr, "rax");
                let pointer_ty = MirType::Ptr {
                    inner: Box::new(place_ty),
                    mutable: *mutable,
                };
                self.coerce_result(&pointer_ty, dest_ty)
            }
            Rvalue::Discriminant(place) => {
                let (addr, place_ty) = self.resolve_place(place)?;
                if !matches!(place_ty, MirType::Enum(_)) {
                    return Err(X64Error::Unsupported(format!(
                        "cannot read the discriminant of MIR type `{place_ty}`"
                    )));
                }
                match addr {
                    PlaceAddr::Frame(offset) => {
                        self.line(&format!("movsxd rax, dword ptr {}", slot_addr(offset)));
                    }
                    PlaceAddr::Pointer(slot) => {
                        self.line(&format!("mov r11, qword ptr {}", slot_addr(slot)));
                        self.line("movsxd rax, dword ptr [r11]");
                    }
                }
                self.coerce_result(&MirType::i64(), dest_ty)
            }
            Rvalue::Aggregate { kind, fields } => {
                if matches!(kind, AggregateKind::Array) {
                    if let MirType::Array {
                        element,
                        size: None,
                    } = dest_ty
                    {
                        return self.emit_dynamic_array_aggregate(fields, element);
                    }
                }
                Err(X64Error::Unsupported(format!(
                    "aggregate construction ({}) is not supported in this context by the x86-64 backend yet",
                    describe_aggregate(kind)
                )))
            }
            Rvalue::WrapProtocol { .. } => Err(X64Error::Unsupported(
                "protocol boxing must target a protocol value in the x86-64 backend".to_string(),
            )),
            Rvalue::ProtocolTag(operand) => {
                let protocol = self.eval_operand(operand)?;
                if !matches!(protocol.ty, MirType::Protocol(_)) {
                    return Err(X64Error::Unsupported(format!(
                        "cannot read a protocol tag from MIR type `{}`",
                        protocol.ty
                    )));
                }
                self.line(&format!(
                    "mov rax, qword ptr {}",
                    slot_addr(protocol.offset)
                ));
                self.coerce_result(&MirType::i64(), dest_ty)
            }
            Rvalue::UnwrapProtocol { operand, target } => {
                let protocol = self.eval_operand(operand)?;
                if !matches!(protocol.ty, MirType::Protocol(_)) {
                    return Err(X64Error::Unsupported(format!(
                        "cannot unwrap MIR type `{}`",
                        protocol.ty
                    )));
                }
                let pointer_slot = Self::frame_address_at_offset(protocol.offset, 8)?;
                self.line(&format!("mov r11, qword ptr {pointer_slot}"));
                self.load_from("[r11]", target)?;
                self.coerce_result(target, dest_ty)
            }
            Rvalue::Closure { .. } => Err(X64Error::Unsupported(
                "closures must target a function value in the x86-64 backend".to_string(),
            )),
        }
    }

    fn eval_operand(&mut self, operand: &Operand) -> Result<ValueSlot, X64Error> {
        match operand {
            Operand::Const(value) => self.eval_constant(value),
            Operand::Copy(place) => {
                let ty = self.place_type(place)?;
                if matches!(ty, MirType::Unit | MirType::Never) {
                    return Ok(ValueSlot { offset: 0, ty });
                }
                let (addr, _) = self.resolve_place(place)?;
                if is_aggregate_value(&ty) {
                    let Some(layout) = layout::layout_of(self.module, &ty) else {
                        return Err(X64Error::Unsupported(format!(
                            "values of type `{ty}` have no finite native layout"
                        )));
                    };
                    let size = usize::try_from(layout.size).unwrap_or(usize::MAX).max(1);
                    let align = usize::try_from(layout.align.max(1)).unwrap_or(1);
                    let slot = self.alloc_slot(size, align);
                    self.copy_place_to_frame(addr, slot, &ty)?;
                    return Ok(ValueSlot { offset: slot, ty });
                }
                if !is_supported_scalar(&ty) {
                    return Err(X64Error::Unsupported(format!(
                        "operands of type `{ty}` are not supported by the x86-64 backend yet"
                    )));
                }
                let slot = self.alloc_slot(8, 8);
                self.load_from_place(addr, &ty)?;
                self.store_to(&slot_addr(slot), &ty)?;
                Ok(ValueSlot { offset: slot, ty })
            }
        }
    }

    fn eval_constant(&mut self, value: &Constant) -> Result<ValueSlot, X64Error> {
        if matches!(value, Constant::Unit) {
            return Ok(ValueSlot {
                offset: 0,
                ty: MirType::Unit,
            });
        }
        let slot = self.alloc_slot(8, 8);
        let addr = slot_addr(slot);
        let ty = match value {
            Constant::Bool(value) => {
                let immediate = u8::from(*value);
                self.line(&format!("mov eax, {immediate}"));
                self.store_to(&addr, &MirType::Bool)?;
                MirType::Bool
            }
            Constant::Int(value) => {
                self.mov_imm64(*value as u64);
                self.store_to(&addr, &MirType::i64())?;
                MirType::i64()
            }
            Constant::UInt(value) => {
                self.mov_imm64(*value);
                let ty = MirType::Int {
                    signed: false,
                    bits: 64,
                };
                self.store_to(&addr, &ty)?;
                ty
            }
            Constant::Float(value) => {
                self.line(&format!("movabs rax, 0x{:016x}", value.to_bits()));
                self.line("movq xmm0, rax");
                let ty = MirType::f64();
                self.store_to(&addr, &ty)?;
                ty
            }
            Constant::Char(value) => {
                let code = u32::from(*value);
                self.line(&format!("mov eax, {code}"));
                self.store_to(&addr, &MirType::Char)?;
                MirType::Char
            }
            Constant::Str(text) => {
                let id = self.string_ids.get(text).ok_or_else(|| {
                    X64Error::Unsupported(format!(
                        "string literal `{text}` escaped interning in the x86-64 backend"
                    ))
                })?;
                self.line(&format!("lea rax, [rip + .Lstr.{id}]"));
                self.store_to(&addr, &MirType::String)?;
                MirType::String
            }
            Constant::Unit => {
                return Err(X64Error::Unsupported(
                    "unit constants are not supported as operands by the x86-64 backend"
                        .to_string(),
                ));
            }
            Constant::Nil => {
                return Err(X64Error::Unsupported(
                    "`nil` literals are not supported by the x86-64 backend yet".to_string(),
                ));
            }
        };
        Ok(ValueSlot { offset: slot, ty })
    }

    fn emit_binary(
        &mut self,
        op: BinOp,
        left: &Operand,
        right: &Operand,
        dest_ty: &MirType,
    ) -> Result<(), X64Error> {
        let left = self.eval_operand(left)?;
        let right = self.eval_operand(right)?;

        if matches!(left.ty, MirType::String) || matches!(right.ty, MirType::String) {
            return self.emit_string_binary(op, &left, &right, dest_ty);
        }

        let target = if dest_ty.is_numeric() {
            dest_ty.clone()
        } else {
            let promoted = MirType::promote_numeric(&left.ty, &right.ty);
            if promoted == MirType::Unknown && left.ty == right.ty {
                left.ty.clone()
            } else {
                promoted
            }
        };

        match target.clone() {
            MirType::Int { signed, bits } => {
                let left = self.coerce_value(left, &target)?;
                let right = self.coerce_value(right, &target)?;
                self.load_from(&slot_addr(right.offset), &right.ty)?;
                self.line("mov rcx, rax");
                self.load_from(&slot_addr(left.offset), &left.ty)?;

                if op.is_comparison() {
                    let condition = match op {
                        BinOp::Eq => "sete",
                        BinOp::Ne => "setne",
                        BinOp::Lt if signed => "setl",
                        BinOp::Lt => "setb",
                        BinOp::Le if signed => "setle",
                        BinOp::Le => "setbe",
                        BinOp::Gt if signed => "setg",
                        BinOp::Gt => "seta",
                        BinOp::Ge if signed => "setge",
                        BinOp::Ge => "setae",
                        _ => unreachable!("is_comparison only covers comparison operators"),
                    };
                    self.line("cmp rax, rcx");
                    self.line(&format!("{condition} al"));
                    self.line("movzx eax, al");
                    return self.coerce_result(&MirType::Bool, dest_ty);
                }

                match op {
                    BinOp::Add => self.line("add rax, rcx"),
                    BinOp::Sub => self.line("sub rax, rcx"),
                    BinOp::Mul => self.line("imul rax, rcx"),
                    BinOp::Div | BinOp::Rem => {
                        if signed {
                            self.line("cqo");
                            self.line("idiv rcx");
                        } else {
                            self.line("xor edx, edx");
                            self.line("div rcx");
                        }
                        if op == BinOp::Rem {
                            self.line("mov rax, rdx");
                        }
                    }
                    BinOp::BitAnd => self.line("and rax, rcx"),
                    BinOp::BitOr => self.line("or rax, rcx"),
                    BinOp::BitXor => self.line("xor rax, rcx"),
                    BinOp::Shl => self.line("shl rax, cl"),
                    BinOp::Shr if signed => self.line("sar rax, cl"),
                    BinOp::Shr => self.line("shr rax, cl"),
                    BinOp::Pow => {
                        return Err(X64Error::Unsupported(
                            "integer exponentiation is not supported by the x86-64 backend yet"
                                .to_string(),
                        ));
                    }
                    BinOp::NullCoalesce => {
                        return Err(X64Error::Unsupported(
                            "`??` is not supported by the x86-64 backend yet".to_string(),
                        ));
                    }
                    _ => unreachable!("comparisons are handled above"),
                }

                self.normalize_int(bits, signed)?;
                self.coerce_result(&target, dest_ty)
            }
            MirType::Float { bits } => {
                let left = self.coerce_value(left, &target)?;
                let right = self.coerce_value(right, &target)?;
                self.load_from(&slot_addr(right.offset), &right.ty)?;
                let move_op = if bits == 64 { "movsd" } else { "movss" };
                self.line(&format!("{move_op} xmm1, xmm0"));
                self.load_from(&slot_addr(left.offset), &left.ty)?;

                if op.is_comparison() {
                    let compare = if bits == 64 { "ucomisd" } else { "ucomiss" };
                    match op {
                        BinOp::Eq | BinOp::Ne => {
                            self.line(&format!("{compare} xmm0, xmm1"));
                            self.line("setnp cl");
                            self.line(if op == BinOp::Eq {
                                "sete al"
                            } else {
                                "setne al"
                            });
                            self.line("and al, cl");
                            self.line("movzx eax, al");
                        }
                        BinOp::Lt | BinOp::Le => {
                            self.line(&format!("{compare} xmm1, xmm0"));
                            self.line(if op == BinOp::Lt {
                                "seta al"
                            } else {
                                "setae al"
                            });
                            self.line("movzx eax, al");
                        }
                        BinOp::Gt | BinOp::Ge => {
                            self.line(&format!("{compare} xmm0, xmm1"));
                            self.line(if op == BinOp::Gt {
                                "seta al"
                            } else {
                                "setae al"
                            });
                            self.line("movzx eax, al");
                        }
                        _ => unreachable!("is_comparison only covers comparison operators"),
                    }
                    return self.coerce_result(&MirType::Bool, dest_ty);
                }

                match op {
                    BinOp::Add => self.float_binary(bits, "addsd", "addss"),
                    BinOp::Sub => self.float_binary(bits, "subsd", "subss"),
                    BinOp::Mul => self.float_binary(bits, "mulsd", "mulss"),
                    BinOp::Div => self.float_binary(bits, "divsd", "divss"),
                    BinOp::Pow => {
                        let symbol = if bits == 64 { "pow" } else { "powf" };
                        self.emit_call_with_args(symbol, &[left.clone(), right.clone()], &target)?;
                        return self.coerce_result(&target, dest_ty);
                    }
                    BinOp::Rem => {
                        let symbol = if bits == 64 { "fmod" } else { "fmodf" };
                        self.emit_call_with_args(symbol, &[left.clone(), right.clone()], &target)?;
                        return self.coerce_result(&target, dest_ty);
                    }
                    _ => {
                        return Err(X64Error::Unsupported(format!(
                            "operator `{}` is not supported for `f{bits}`",
                            op.as_str()
                        )));
                    }
                }
                self.coerce_result(&target, dest_ty)
            }
            MirType::Bool => {
                if !matches!(op, BinOp::Eq | BinOp::Ne) {
                    return Err(X64Error::Unsupported(format!(
                        "operator `{}` is not defined for `bool`",
                        op.as_str()
                    )));
                }
                let left = self.coerce_value(left, &MirType::Bool)?;
                let right = self.coerce_value(right, &MirType::Bool)?;
                self.load_from(&slot_addr(right.offset), &right.ty)?;
                self.line("mov rcx, rax");
                self.load_from(&slot_addr(left.offset), &left.ty)?;
                self.line("cmp rax, rcx");
                self.line(if op == BinOp::Eq {
                    "sete al"
                } else {
                    "setne al"
                });
                self.line("movzx eax, al");
                self.coerce_result(&MirType::Bool, dest_ty)
            }
            MirType::Char => {
                if !matches!(op, BinOp::Eq | BinOp::Ne) {
                    return Err(X64Error::Unsupported(format!(
                        "operator `{}` is not defined for `char`",
                        op.as_str()
                    )));
                }
                let left = self.coerce_value(left, &MirType::Char)?;
                let right = self.coerce_value(right, &MirType::Char)?;
                self.load_from(&slot_addr(right.offset), &right.ty)?;
                self.line("mov rcx, rax");
                self.load_from(&slot_addr(left.offset), &left.ty)?;
                self.line("cmp rax, rcx");
                self.line(if op == BinOp::Eq {
                    "sete al"
                } else {
                    "setne al"
                });
                self.line("movzx eax, al");
                self.coerce_result(&MirType::Bool, dest_ty)
            }
            other => Err(X64Error::Unsupported(format!(
                "operator `{}` is not supported for MIR type `{other}`",
                op.as_str()
            ))),
        }
    }

    fn float_binary(&mut self, bits: u16, double_op: &str, single_op: &str) {
        let instruction = if bits == 64 { double_op } else { single_op };
        self.line(&format!("{instruction} xmm0, xmm1"));
    }

    fn emit_string_binary(
        &mut self,
        op: BinOp,
        left: &ValueSlot,
        right: &ValueSlot,
        dest_ty: &MirType,
    ) -> Result<(), X64Error> {
        match op {
            BinOp::Add => {
                let left_av = self.box_slot(left)?;
                let right_av = self.box_slot(right)?;
                let out = self.alloc_slot(32, 8);
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line(&format!("lea rdx, [rbp - {left_av}]"));
                self.line(&format!("lea r8, [rbp - {right_av}]"));
                self.line("call av_add");
                self.unbox_to_result(out, &MirType::String)?;
                self.coerce_result(&MirType::String, dest_ty)
            }
            BinOp::Eq | BinOp::Ne => {
                let left_av = self.box_slot(left)?;
                let right_av = self.box_slot(right)?;
                let out = self.alloc_slot(32, 8);
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line(&format!("lea rdx, [rbp - {left_av}]"));
                self.line(&format!("lea r8, [rbp - {right_av}]"));
                self.line("call av_equal");
                self.unbox_to_result(out, &MirType::Bool)?;
                if op == BinOp::Ne {
                    self.line("xor eax, 1");
                }
                self.coerce_result(&MirType::Bool, dest_ty)
            }
            _ => Err(X64Error::Unsupported(format!(
                "operator `{}` is not supported for `string`",
                op.as_str()
            ))),
        }
    }

    fn emit_unary(
        &mut self,
        op: UnOp,
        operand: &Operand,
        dest_ty: &MirType,
    ) -> Result<(), X64Error> {
        let value = self.eval_operand(operand)?;
        match op {
            UnOp::Neg => match value.ty.clone() {
                MirType::Int { bits, signed } => {
                    self.load_from(&slot_addr(value.offset), &value.ty)?;
                    self.line("neg rax");
                    self.normalize_int(bits, signed)?;
                    self.coerce_result(&value.ty, dest_ty)
                }
                MirType::Float { bits } => {
                    self.load_from(&slot_addr(value.offset), &value.ty)?;
                    match bits {
                        64 => {
                            self.line("movq rax, xmm0");
                            self.line("movabs rcx, 0x8000000000000000");
                            self.line("xor rax, rcx");
                            self.line("movq xmm0, rax");
                        }
                        32 => {
                            self.line("movd eax, xmm0");
                            self.line("xor eax, 0x80000000");
                            self.line("movd xmm0, eax");
                        }
                        other => {
                            return Err(X64Error::Unsupported(format!(
                                "unary `-` is not supported for `f{other}`"
                            )));
                        }
                    }
                    self.coerce_result(&value.ty, dest_ty)
                }
                other => Err(X64Error::Unsupported(format!(
                    "unary `-` is not supported for `{other}`"
                ))),
            },
            UnOp::Not => {
                self.load_from(&slot_addr(value.offset), &value.ty)?;
                self.coerce_result(&value.ty, &MirType::Bool)?;
                self.line("xor eax, 1");
                self.coerce_result(&MirType::Bool, dest_ty)
            }
            UnOp::BitNot => match value.ty.clone() {
                MirType::Int { bits, signed } => {
                    self.load_from(&slot_addr(value.offset), &value.ty)?;
                    self.line("not rax");
                    self.normalize_int(bits, signed)?;
                    self.coerce_result(&value.ty, dest_ty)
                }
                other => Err(X64Error::Unsupported(format!(
                    "unary `~` is not supported for `{other}`"
                ))),
            },
            UnOp::Deref => {
                let MirType::Ptr { inner, .. } = value.ty.clone() else {
                    return Err(X64Error::Unsupported(format!(
                        "cannot dereference MIR type `{}`",
                        value.ty
                    )));
                };
                if is_aggregate_value(&inner) {
                    return Err(X64Error::Unsupported(format!(
                        "dereferencing `{}` to an aggregate must target an aggregate destination",
                        value.ty
                    )));
                }
                self.load_from(&slot_addr(value.offset), &value.ty)?;
                self.line("mov r11, rax");
                self.load_from("[r11]", &inner)?;
                self.coerce_result(&inner, dest_ty)
            }
        }
    }

    fn emit_call(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest_ty: &MirType,
    ) -> Result<(), X64Error> {
        match callee {
            Callee::Function(name) => {
                if name == "println" || name == "print" {
                    self.emit_print(args, name == "println")?;
                    return Ok(());
                }
                if self.function_ids.contains_key(name) {
                    let (symbol, values, return_ty) = self.prepare_function_call(name, args)?;
                    return self.emit_user_call_result(&symbol, &values, &return_ty, dest_ty, None);
                }
                if name == "mem.alloc" {
                    return self.emit_mem_alloc(args, dest_ty);
                }
                if name == "mem.free" {
                    return self.emit_native_call("av_native_free", args, dest_ty);
                }
                if matches!(
                    name.as_str(),
                    "mem.copy" | "mem::copy" | "mem.fill" | "mem::fill"
                ) {
                    return self.emit_mem_intrinsic(name, args, dest_ty);
                }
                let native_name = name.replace('.', "::");
                let Some(symbol) = aurora_runtime::natives::symbol(&native_name) else {
                    return Err(X64Error::Unsupported(format!(
                        "call to `{name}` is not supported by the x86-64 backend"
                    )));
                };
                self.emit_native_call(symbol, args, dest_ty)
            }
            Callee::Method { receiver, name } => {
                let (symbol, values, return_ty) = self.prepare_method_call(receiver, name, args)?;
                self.emit_user_call_result(&symbol, &values, &return_ty, dest_ty, None)
            }
            Callee::Indirect(callee) => {
                let (fn_slot, values, return_ty) = self.prepare_indirect_call(callee, args)?;
                self.emit_indirect_call_result(fn_slot, &values, &return_ty, dest_ty, None)
            }
            Callee::Intrinsic(name) => self.emit_mem_intrinsic(name, args, dest_ty),
        }
    }

    fn emit_call_aggregate(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest_ty: &MirType,
        dest_slot: usize,
    ) -> Result<(), X64Error> {
        match callee {
            Callee::Function(name) if self.function_ids.contains_key(name) => {
                let (symbol, values, return_ty) = self.prepare_function_call(name, args)?;
                self.emit_user_call_result(
                    &symbol,
                    &values,
                    &return_ty,
                    dest_ty,
                    Some(dest_slot),
                )
            }
            Callee::Method { receiver, name } => {
                let (symbol, values, return_ty) =
                    self.prepare_method_call(receiver, name, args)?;
                self.emit_user_call_result(
                    &symbol,
                    &values,
                    &return_ty,
                    dest_ty,
                    Some(dest_slot),
                )
            }
            Callee::Function(name) => Err(X64Error::Unsupported(format!(
                "call to `{name}` cannot produce aggregate value `{dest_ty}` in the x86-64 backend yet"
            ))),
            Callee::Indirect(callee) => {
                let (fn_slot, values, return_ty) = self.prepare_indirect_call(callee, args)?;
                self.emit_indirect_call_result(
                    fn_slot,
                    &values,
                    &return_ty,
                    dest_ty,
                    Some(dest_slot),
                )
            }
            Callee::Intrinsic(name) => Err(X64Error::Unsupported(format!(
                "intrinsic `{name}` cannot produce aggregate value `{dest_ty}` in the x86-64 backend yet"
            ))),
        }
    }

    fn prepare_indirect_call(
        &mut self,
        callee: &Operand,
        args: &[Operand],
    ) -> Result<(usize, Vec<ValueSlot>, MirType), X64Error> {
        let closure = self.eval_operand(callee)?;
        let MirType::Function {
            params,
            return_type,
        } = closure.ty.clone()
        else {
            return Err(X64Error::Unsupported(format!(
                "indirect call target has non-function MIR type `{}`",
                closure.ty
            )));
        };
        if args.len() != params.len() {
            return Err(X64Error::Unsupported(format!(
                "indirect call passes {} arguments but the function type expects {}",
                args.len(),
                params.len()
            )));
        }

        let fn_slot = self.alloc_slot(8, 8);
        self.line(&format!("mov rax, qword ptr {}", slot_addr(closure.offset)));
        self.line(&format!("mov qword ptr {}, rax", slot_addr(fn_slot)));
        let env_slot = self.alloc_slot(8, 8);
        let env_source = Self::frame_address_at_offset(closure.offset, 8)?;
        self.line(&format!("mov rax, qword ptr {env_source}"));
        self.line(&format!("mov qword ptr {}, rax", slot_addr(env_slot)));

        let mut values = Vec::with_capacity(args.len() + 1);
        values.push(ValueSlot {
            offset: env_slot,
            ty: MirType::Ptr {
                inner: Box::new(MirType::Unit),
                mutable: false,
            },
        });
        for (arg, param_ty) in args.iter().zip(&params) {
            let value = self.eval_operand(arg)?;
            values.push(self.coerce_value(value, param_ty)?);
        }
        Ok((fn_slot, values, *return_type))
    }

    fn emit_indirect_call_result(
        &mut self,
        fn_slot: usize,
        values: &[ValueSlot],
        return_ty: &MirType,
        dest_ty: &MirType,
        aggregate_dest: Option<usize>,
    ) -> Result<(), X64Error> {
        if is_aggregate_value(return_ty) {
            let dest_slot = if let Some(slot) = aggregate_dest {
                if !matches!(dest_ty, MirType::Unit | MirType::Never) && dest_ty != return_ty {
                    return Err(X64Error::Unsupported(format!(
                        "indirect call returns `{return_ty}` but destination has type `{dest_ty}`"
                    )));
                }
                slot
            } else if matches!(dest_ty, MirType::Unit | MirType::Never) {
                let layout = layout::layout_of(self.module, return_ty).ok_or_else(|| {
                    X64Error::Unsupported(format!(
                        "return type `{return_ty}` has no finite native layout"
                    ))
                })?;
                let size = usize::try_from(layout.size).unwrap_or(usize::MAX).max(1);
                let align = usize::try_from(layout.align.max(1)).unwrap_or(1);
                self.alloc_slot(size, align)
            } else {
                return Err(X64Error::Unsupported(format!(
                    "indirect call returns aggregate `{return_ty}` but destination has type `{dest_ty}`"
                )));
            };
            self.prepare_call_arguments(values)?;
            self.line(&format!("lea r10, [rbp - {dest_slot}]"));
            self.line(&format!("mov r11, qword ptr {}", slot_addr(fn_slot)));
            self.line("call r11");
            return Ok(());
        }

        self.prepare_call_arguments(values)?;
        self.line(&format!("mov r11, qword ptr {}", slot_addr(fn_slot)));
        self.line("call r11");
        self.normalize_type(return_ty)?;
        if matches!(dest_ty, MirType::Unit | MirType::Never) {
            return Ok(());
        }
        self.coerce_result(return_ty, dest_ty)
    }

    fn emit_mem_intrinsic(
        &mut self,
        name: &str,
        args: &[Operand],
        dest_ty: &MirType,
    ) -> Result<(), X64Error> {
        let normalized = name.replace("::", ".");
        let operation = match normalized.as_str() {
            "mem.copy" => "copy",
            "mem.fill" => "fill",
            _ => {
                return Err(X64Error::Unsupported(format!(
                    "intrinsic `{name}` is not supported by the x86-64 backend yet"
                )));
            }
        };
        if args.len() != 3 {
            return Err(X64Error::Unsupported(format!(
                "intrinsic `{name}` expects 3 arguments but got {}",
                args.len()
            )));
        }
        let dest = self.eval_operand(&args[0])?;
        let value = self.eval_operand(&args[1])?;
        let len = self.eval_operand(&args[2])?;

        self.load_from(&slot_addr(dest.offset), &dest.ty)?;
        self.line("mov rcx, rax");
        self.load_from(&slot_addr(value.offset), &value.ty)?;
        if operation == "copy" {
            self.line("mov rdx, rax");
        } else {
            self.line("mov edx, eax");
        }
        self.load_from(&slot_addr(len.offset), &len.ty)?;
        self.line("mov r8, rax");
        self.line(if operation == "copy" {
            "call memcpy"
        } else {
            "call memset"
        });
        if matches!(dest_ty, MirType::Unit | MirType::Never) {
            Ok(())
        } else {
            Err(X64Error::Unsupported(format!(
                "intrinsic `{name}` produces `unit`, not `{dest_ty}`"
            )))
        }
    }

    fn prepare_function_call(
        &mut self,
        name: &str,
        args: &[Operand],
    ) -> Result<(String, Vec<ValueSlot>, MirType), X64Error> {
        let id = self.function_ids.get(name).copied().ok_or_else(|| {
            X64Error::Unsupported(format!("callee `{name}` is not defined in the MIR module"))
        })?;
        let (param_types, return_ty) = self.callee_signature(name)?;
        if args.len() != param_types.len() {
            return Err(X64Error::Unsupported(format!(
                "call to `{name}` passes {} arguments but the function takes {}",
                args.len(),
                param_types.len()
            )));
        }
        let mut values = Vec::with_capacity(args.len());
        for (arg, param_ty) in args.iter().zip(&param_types) {
            let value = self.eval_operand(arg)?;
            values.push(self.coerce_value(value, param_ty)?);
        }
        Ok((format!("aurora_fn_{id}"), values, return_ty))
    }

    fn prepare_method_call(
        &mut self,
        receiver: &Operand,
        name: &str,
        args: &[Operand],
    ) -> Result<(String, Vec<ValueSlot>, MirType), X64Error> {
        let receiver_value = self.eval_operand(receiver)?;
        let target = match &receiver_value.ty {
            MirType::Struct(target) | MirType::Enum(target) => target.clone(),
            other => {
                return Err(X64Error::Unsupported(format!(
                    "method call `{name}` on MIR type `{other}` is not supported by the x86-64 backend yet"
                )));
            }
        };
        let function_name = format!("{target}.{name}");
        let Some(id) = self.function_ids.get(&function_name).copied() else {
            return Err(X64Error::Unsupported(format!(
                "method `{function_name}` is not defined in the MIR module"
            )));
        };
        let (param_types, return_ty) = self.callee_signature(&function_name)?;
        if args.len() + 1 != param_types.len() {
            return Err(X64Error::Unsupported(format!(
                "method `{function_name}` expects {} arguments but got {}",
                param_types.len() - 1,
                args.len()
            )));
        }
        let mut values = Vec::with_capacity(param_types.len());
        values.push(self.coerce_value(receiver_value, &param_types[0])?);
        for (arg, param_ty) in args.iter().zip(param_types.iter().skip(1)) {
            let value = self.eval_operand(arg)?;
            values.push(self.coerce_value(value, param_ty)?);
        }
        Ok((format!("aurora_fn_{id}"), values, return_ty))
    }

    fn emit_user_call_result(
        &mut self,
        symbol: &str,
        values: &[ValueSlot],
        return_ty: &MirType,
        dest_ty: &MirType,
        aggregate_dest: Option<usize>,
    ) -> Result<(), X64Error> {
        if is_aggregate_value(return_ty) {
            let dest_slot = if let Some(slot) = aggregate_dest {
                if !matches!(dest_ty, MirType::Unit | MirType::Never) && dest_ty != return_ty {
                    return Err(X64Error::Unsupported(format!(
                        "call returns `{return_ty}` but destination has type `{dest_ty}`"
                    )));
                }
                slot
            } else if matches!(dest_ty, MirType::Unit | MirType::Never) {
                let layout = layout::layout_of(self.module, return_ty).ok_or_else(|| {
                    X64Error::Unsupported(format!(
                        "return type `{return_ty}` has no finite native layout"
                    ))
                })?;
                let size = usize::try_from(layout.size).unwrap_or(usize::MAX).max(1);
                let align = usize::try_from(layout.align.max(1)).unwrap_or(1);
                self.alloc_slot(size, align)
            } else {
                return Err(X64Error::Unsupported(format!(
                    "call returns aggregate `{return_ty}` but destination has type `{dest_ty}`"
                )));
            };
            return self.emit_call_with_aggregate_result(symbol, values, dest_slot);
        }
        self.emit_call_with_args(symbol, values, return_ty)?;
        if matches!(dest_ty, MirType::Unit | MirType::Never) {
            return Ok(());
        }
        self.coerce_result(return_ty, dest_ty)
    }

    fn callee_signature(&self, name: &str) -> Result<(Vec<MirType>, MirType), X64Error> {
        let function = self.module.function(name).ok_or_else(|| {
            X64Error::Unsupported(format!("callee `{name}` is not defined in the MIR module"))
        })?;
        let params = function
            .params
            .iter()
            .map(|param| function.local_ty(*param))
            .collect::<Vec<_>>();
        Ok((params, function.return_ty.clone()))
    }

    fn emit_call_with_aggregate_result(
        &mut self,
        symbol: &str,
        args: &[ValueSlot],
        dest_slot: usize,
    ) -> Result<(), X64Error> {
        self.prepare_call_arguments(args)?;
        self.line(&format!("lea r10, [rbp - {dest_slot}]"));
        self.line(&format!("call {symbol}"));
        Ok(())
    }

    fn emit_call_with_args(
        &mut self,
        symbol: &str,
        args: &[ValueSlot],
        return_ty: &MirType,
    ) -> Result<(), X64Error> {
        self.prepare_call_arguments(args)?;
        self.line(&format!("call {symbol}"));
        self.normalize_type(return_ty)
    }

    fn prepare_call_arguments(&mut self, args: &[ValueSlot]) -> Result<(), X64Error> {
        self.max_stack_args = self.max_stack_args.max(args.len().saturating_sub(4));

        for (index, arg) in args.iter().enumerate().skip(4) {
            let offset = abi::outgoing_stack_arg_offset(index);
            if is_aggregate_value(&arg.ty) {
                self.line(&format!("lea rax, [rbp - {}]", arg.offset));
            } else {
                match &arg.ty {
                    MirType::Float { bits: 64 } => {
                        self.line(&format!("mov rax, qword ptr {}", slot_addr(arg.offset)));
                    }
                    MirType::Float { bits: 32 } => {
                        self.line(&format!("mov eax, dword ptr {}", slot_addr(arg.offset)));
                    }
                    _ => {
                        self.load_from(&slot_addr(arg.offset), &arg.ty)?;
                    }
                }
            }
            self.line(&format!("mov qword ptr [rsp + {offset}], rax"));
        }

        for (index, arg) in args.iter().enumerate().take(4) {
            if is_aggregate_value(&arg.ty) {
                let reg = abi::INT_ARG_REGS[index];
                self.line(&format!("lea {reg}, [rbp - {}]", arg.offset));
            } else if layout::is_float(&arg.ty) {
                let xmm = abi::FLOAT_ARG_REGS[index];
                match &arg.ty {
                    MirType::Float { bits: 64 } => {
                        self.line(&format!("movsd {xmm}, qword ptr {}", slot_addr(arg.offset)));
                    }
                    MirType::Float { bits: 32 } => {
                        self.line(&format!("movss {xmm}, dword ptr {}", slot_addr(arg.offset)));
                    }
                    other => {
                        return Err(X64Error::Unsupported(format!(
                            "float argument of type `{other}` is not supported"
                        )));
                    }
                }
            } else {
                self.load_from(&slot_addr(arg.offset), &arg.ty)?;
                let reg = abi::INT_ARG_REGS[index];
                self.line(&format!("mov {reg}, rax"));
            }
        }
        Ok(())
    }

    fn emit_native_call(
        &mut self,
        symbol: &str,
        args: &[Operand],
        dest_ty: &MirType,
    ) -> Result<(), X64Error> {
        let mut boxed = Vec::with_capacity(args.len());
        for arg in args {
            let value = self.eval_operand(arg)?;
            boxed.push(self.box_slot(&value)?);
        }
        self.emit_runtime_native_values(symbol, &boxed, dest_ty)
    }

    fn emit_runtime_native_values(
        &mut self,
        symbol: &str,
        boxed: &[usize],
        dest_ty: &MirType,
    ) -> Result<(), X64Error> {
        let out = self.alloc_slot(32, 8);
        if boxed.is_empty() {
            self.line(&format!("lea rcx, [rbp - {out}]"));
            self.line("xor edx, edx");
            self.line("xor r8d, r8d");
            self.line(&format!("call {symbol}"));
        } else {
            let array = self.alloc_slot(boxed.len() * 32, 8);
            for (index, arg) in boxed.iter().enumerate() {
                let element = array - index * 32;
                self.line(&format!("lea rcx, [rbp - {element}]"));
                self.line(&format!("lea rdx, [rbp - {arg}]"));
                self.line("call av_copy");
            }
            self.line(&format!("lea rcx, [rbp - {out}]"));
            self.line(&format!("lea rdx, [rbp - {array}]"));
            self.line(&format!("mov r8, {}", boxed.len()));
            self.line(&format!("call {symbol}"));
        }

        if matches!(dest_ty, MirType::Unit | MirType::Never) {
            return Ok(());
        }
        self.unbox_to_result(out, dest_ty)
    }

    fn emit_mem_alloc(&mut self, args: &[Operand], dest_ty: &MirType) -> Result<(), X64Error> {
        let Some(count) = args.first() else {
            return Err(X64Error::Unsupported(
                "mem.alloc expects an element count".to_string(),
            ));
        };
        let count_value = self.eval_operand(count)?;
        let count_value = self.coerce_value(count_value, &MirType::i64())?;
        let element_size = match dest_ty {
            MirType::Ptr { inner, .. } => layout::size_of(self.module, inner).ok_or_else(|| {
                X64Error::Unsupported(format!(
                    "`mem.alloc` element type `{inner}` has no finite native layout"
                ))
            })?,
            _ => 1,
        };
        self.load_from(&slot_addr(count_value.offset), &count_value.ty)?;
        if element_size != 1 {
            self.line(&format!("mov rcx, {element_size}"));
            self.line("imul rax, rcx");
        }
        let bytes_slot = self.alloc_slot(8, 8);
        self.line(&format!("mov qword ptr {}, rax", slot_addr(bytes_slot)));
        let bytes_value = ValueSlot {
            offset: bytes_slot,
            ty: MirType::i64(),
        };
        let boxed = self.box_slot(&bytes_value)?;
        let boxed_values = [boxed];
        self.emit_runtime_native_values("av_native_alloc", &boxed_values, dest_ty)
    }

    fn emit_print(&mut self, args: &[Operand], newline: bool) -> Result<(), X64Error> {
        for (index, arg) in args.iter().enumerate() {
            if index > 0 {
                self.line("call av_print_space");
            }
            let value = self.eval_operand(arg)?;
            let boxed = self.box_slot(&value)?;
            self.line(&format!("lea rcx, [rbp - {boxed}]"));
            self.line("call av_print");
        }
        if newline {
            self.line("call av_print_newline");
        }
        Ok(())
    }

    fn box_slot(&mut self, value: &ValueSlot) -> Result<usize, X64Error> {
        self.load_from(&slot_addr(value.offset), &value.ty)?;
        self.box_result(&value.ty)
    }

    fn box_result(&mut self, ty: &MirType) -> Result<usize, X64Error> {
        let out = self.alloc_slot(32, 8);
        match ty {
            MirType::Bool => {
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line("mov edx, eax");
                self.line("call av_bool");
            }
            MirType::Int { .. } | MirType::Char => {
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line("mov rdx, rax");
                self.line("call av_int");
            }
            MirType::Float { bits: 64 } => {
                self.line("movsd xmm1, xmm0");
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line("call av_float");
            }
            MirType::Float { bits: 32 } => {
                self.line("cvtss2sd xmm1, xmm0");
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line("call av_float");
            }
            MirType::String => {
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line("mov rdx, rax");
                self.line("call av_string");
            }
            MirType::Ptr { .. } => {
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line("mov rdx, rax");
                self.line("call av_ptr");
            }
            MirType::Array { size: None, .. } => {
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line("mov rdx, rax");
                self.line("call av_array_box");
            }
            MirType::Unit | MirType::Never => {
                self.line(&format!("lea rcx, [rbp - {out}]"));
                self.line("call av_nil");
            }
            other => {
                return Err(X64Error::Unsupported(format!(
                    "values of type `{other}` cannot be passed to the runtime yet"
                )));
            }
        }
        Ok(out)
    }

    fn unbox_to_result(&mut self, av_slot: usize, ty: &MirType) -> Result<(), X64Error> {
        if matches!(ty, MirType::Unit | MirType::Never) {
            return Ok(());
        }
        self.line(&format!("lea rcx, [rbp - {av_slot}]"));
        match ty {
            MirType::Bool => {
                self.line("call av_truthy");
                self.line("test eax, eax");
                self.line("setne al");
                self.line("movzx eax, al");
            }
            MirType::Int { bits, signed } => {
                self.line("call av_value_int");
                self.normalize_int(*bits, *signed)?;
            }
            MirType::Char => {
                self.line("call av_value_int");
                self.line("mov eax, eax");
            }
            MirType::Float { bits: 64 } => {
                self.line("call av_value_float");
            }
            MirType::Float { bits: 32 } => {
                self.line("call av_value_float");
                self.line("cvtsd2ss xmm0, xmm0");
            }
            MirType::String => {
                self.line("call av_value_cstr");
            }
            MirType::Ptr { .. } => {
                self.line("call av_as_ptr");
            }
            MirType::Array { size: None, .. } => {
                self.line("call av_array_unbox");
            }
            other => {
                return Err(X64Error::Unsupported(format!(
                    "values of type `{other}` cannot be returned from the runtime yet"
                )));
            }
        }
        Ok(())
    }

    fn coerce_value(&mut self, value: ValueSlot, to: &MirType) -> Result<ValueSlot, X64Error> {
        if value.ty == *to {
            return Ok(value);
        }
        if matches!(to, MirType::Unit | MirType::Never) {
            return Ok(ValueSlot {
                offset: value.offset,
                ty: to.clone(),
            });
        }
        if is_aggregate_value(&value.ty) || is_aggregate_value(to) {
            return Err(X64Error::Unsupported(format!(
                "cannot convert `{}` to `{to}` in the x86-64 backend",
                value.ty
            )));
        }
        if !is_supported_scalar(to) {
            return Err(X64Error::Unsupported(format!(
                "cannot convert `{}` to `{to}` in the x86-64 backend",
                value.ty
            )));
        }
        self.load_from(&slot_addr(value.offset), &value.ty)?;
        self.coerce_result(&value.ty, to)?;
        let slot = self.alloc_slot(8, 8);
        self.store_to(&slot_addr(slot), to)?;
        Ok(ValueSlot {
            offset: slot,
            ty: to.clone(),
        })
    }

    fn coerce_result(&mut self, from: &MirType, to: &MirType) -> Result<(), X64Error> {
        if from == to || matches!(to, MirType::Unit | MirType::Never) {
            return Ok(());
        }

        match (from, to) {
            (MirType::Bool, MirType::Int { bits, signed }) => self.normalize_int(*bits, *signed),
            (MirType::Bool, MirType::Char) => {
                self.line("movzx eax, al");
                Ok(())
            }
            (MirType::Bool | MirType::Char, MirType::Float { bits }) => {
                let instruction = if *bits == 64 { "cvtsi2sd" } else { "cvtsi2ss" };
                self.line(&format!("{instruction} xmm0, rax"));
                Ok(())
            }
            (MirType::Int { .. }, MirType::Int { .. }) => {
                let MirType::Int {
                    bits: from_bits,
                    signed: from_signed,
                } = from
                else {
                    unreachable!();
                };
                let MirType::Int {
                    bits: to_bits,
                    signed: to_signed,
                } = to
                else {
                    unreachable!();
                };
                self.normalize_int(*from_bits, *from_signed)?;
                if from_bits != to_bits || from_signed != to_signed {
                    self.normalize_int(*to_bits, *to_signed)?;
                }
                Ok(())
            }
            (MirType::Int { bits, .. }, MirType::Float { bits: float_bits }) => {
                let signed = matches!(from, MirType::Int { signed: true, .. });
                self.int_to_float(*bits, signed, *float_bits);
                Ok(())
            }
            (MirType::Float { bits }, MirType::Float { bits: to_bits }) => {
                if bits > to_bits {
                    self.line("cvtsd2ss xmm0, xmm0");
                } else {
                    self.line("cvtss2sd xmm0, xmm0");
                }
                Ok(())
            }
            (
                MirType::Float { bits },
                MirType::Int {
                    bits: to_bits,
                    signed,
                },
            ) => {
                if !signed && *to_bits == 64 {
                    self.float_to_uint64(*bits)?;
                    return Ok(());
                }
                let instruction = if *bits == 64 {
                    "cvttsd2si rax, xmm0"
                } else {
                    "cvttss2si rax, xmm0"
                };
                self.line(instruction);
                self.normalize_int(*to_bits, *signed)
            }
            (MirType::Float { bits }, MirType::Char) => {
                let instruction = if *bits == 64 {
                    "cvttsd2si rax, xmm0"
                } else {
                    "cvttss2si rax, xmm0"
                };
                self.line(instruction);
                self.line("mov eax, eax");
                Ok(())
            }
            (MirType::Int { bits, .. }, MirType::Char) => {
                match *bits {
                    8 => self.line("movzx eax, al"),
                    16 => self.line("movzx eax, ax"),
                    32 | 64 => self.line("mov eax, eax"),
                    _ => {
                        return Err(X64Error::Unsupported(format!(
                            "cannot convert `{from}` to `{to}` in the x86-64 backend"
                        )));
                    }
                }
                Ok(())
            }
            (MirType::Char, MirType::Int { bits, signed }) => {
                self.line("mov eax, eax");
                self.normalize_int(*bits, *signed)
            }
            (MirType::Int { .. } | MirType::Char, MirType::Bool) => {
                if matches!(from, MirType::Char) {
                    self.line("mov eax, eax");
                }
                self.line("test rax, rax");
                self.line("setne al");
                self.line("movzx eax, al");
                Ok(())
            }
            (MirType::Float { bits }, MirType::Bool) => {
                let compare = if *bits == 64 { "ucomisd" } else { "ucomiss" };
                let zero_op = if *bits == 64 { "xorpd" } else { "xorps" };
                self.line(&format!("{zero_op} xmm1, xmm1"));
                self.line(&format!("{compare} xmm0, xmm1"));
                self.line("setne al");
                self.line("setp cl");
                self.line("or al, cl");
                self.line("movzx eax, al");
                Ok(())
            }
            (MirType::Char, MirType::Char)
            | (MirType::Bool, MirType::Bool)
            | (MirType::String, MirType::String)
            | (MirType::Ptr { .. }, MirType::Ptr { .. })
            | (MirType::Array { size: None, .. }, MirType::Array { size: None, .. }) => Ok(()),
            (
                MirType::Bool | MirType::Int { .. } | MirType::Float { .. } | MirType::Char,
                MirType::String,
            ) => self.runtime_cast_result(from, to, "av_cast_string"),
            (MirType::String, MirType::Bool) => self.runtime_cast_result(from, to, "av_cast_bool"),
            (MirType::String, MirType::Int { .. }) => {
                self.runtime_cast_result(from, to, "av_cast_int")
            }
            (MirType::String, MirType::Float { .. }) => {
                self.runtime_cast_result(from, to, "av_cast_float")
            }
            (MirType::String, MirType::Char) => self.runtime_cast_result(from, to, "av_cast_int"),
            _ => Err(X64Error::Unsupported(format!(
                "cannot convert `{from}` to `{to}` in the x86-64 backend"
            ))),
        }
    }

    fn float_to_uint64(&mut self, bits: u16) -> Result<(), X64Error> {
        let high = self.fresh_label();
        let done = self.fresh_label();
        let (load_threshold, compare, convert, subtract) = match bits {
            64 => (
                "movabs rax, 0x43e0000000000000\n    movq xmm1, rax",
                "ucomisd xmm0, xmm1",
                "cvttsd2si rax, xmm0",
                "subsd xmm0, xmm1",
            ),
            32 => (
                "mov eax, 0x5f000000\n    movd xmm1, eax",
                "ucomiss xmm0, xmm1",
                "cvttss2si rax, xmm0",
                "subss xmm0, xmm1",
            ),
            other => {
                return Err(X64Error::Unsupported(format!(
                    "cannot convert `f{other}` to `u64` in the x86-64 backend"
                )));
            }
        };
        self.line(load_threshold);
        self.line(compare);
        self.line(&format!("jae {high}"));
        self.line(convert);
        self.line(&format!("jmp {done}"));
        self.label(&high);
        self.line(subtract);
        self.line(convert);
        self.line("movabs rcx, 0x8000000000000000");
        self.line("xor rax, rcx");
        self.label(&done);
        Ok(())
    }

    fn int_to_float(&mut self, bits: u16, signed: bool, float_bits: u16) {
        let instruction = if float_bits == 64 {
            "cvtsi2sd"
        } else {
            "cvtsi2ss"
        };
        if signed || bits < 64 {
            self.line(&format!("{instruction} xmm0, rax"));
            return;
        }

        let small = self.fresh_label();
        let done = self.fresh_label();
        self.line("test rax, rax");
        self.line(&format!("jns {small}"));
        self.line("mov rcx, rax");
        self.line("shr rcx, 1");
        self.line("and eax, 1");
        self.line("or rcx, rax");
        self.line(&format!("{instruction} xmm0, rcx"));
        let double = if float_bits == 64 { "addsd" } else { "addss" };
        self.line(&format!("{double} xmm0, xmm0"));
        self.line(&format!("jmp {done}"));
        self.label(&small);
        self.line(&format!("{instruction} xmm0, rax"));
        self.label(&done);
    }

    fn runtime_cast_result(
        &mut self,
        from: &MirType,
        to: &MirType,
        symbol: &str,
    ) -> Result<(), X64Error> {
        let boxed = self.box_result(from)?;
        let out = self.alloc_slot(32, 8);
        self.line(&format!("lea rcx, [rbp - {out}]"));
        self.line(&format!("lea rdx, [rbp - {boxed}]"));
        self.line(&format!("call {symbol}"));
        self.unbox_to_result(out, to)
    }

    fn emit_terminator(&mut self, terminator: &Terminator) -> Result<(), X64Error> {
        match terminator {
            Terminator::Goto(target) => {
                let mut pending = Vec::new();
                let mut labels = BTreeMap::new();
                let label = self.target_edge_label(*target, &mut pending, &mut labels);
                self.line(&format!("jmp {label}"));
                self.emit_pending_edges(&pending)?;
            }
            Terminator::If {
                cond,
                then_block,
                else_block,
            } => {
                let value = self.eval_operand(cond)?;
                let value = self.coerce_value(value, &MirType::Bool)?;
                self.load_from(&slot_addr(value.offset), &value.ty)?;
                self.line("test rax, rax");
                let mut pending = Vec::new();
                let mut labels = BTreeMap::new();
                let then_label = self.target_edge_label(*then_block, &mut pending, &mut labels);
                let else_label = self.target_edge_label(*else_block, &mut pending, &mut labels);
                self.line(&format!("jne {then_label}"));
                self.line(&format!("jmp {else_label}"));
                self.emit_pending_edges(&pending)?;
            }
            Terminator::SwitchInt {
                discr,
                targets,
                otherwise,
            } => {
                let value = self.eval_operand(discr)?;
                let discr_ty = value.ty.clone();
                self.load_from(&slot_addr(value.offset), &value.ty)?;
                let mut pending = Vec::new();
                let mut labels = BTreeMap::new();
                for (case, target) in targets {
                    let case = switch_case_value(*case, &discr_ty)?;
                    self.line(&format!("movabs rcx, 0x{case:016x}"));
                    self.line("cmp rax, rcx");
                    let label = self.target_edge_label(*target, &mut pending, &mut labels);
                    self.line(&format!("je {label}"));
                }
                let label = self.target_edge_label(*otherwise, &mut pending, &mut labels);
                self.line(&format!("jmp {label}"));
                self.emit_pending_edges(&pending)?;
            }
            Terminator::Return(value) => {
                if matches!(self.function.return_ty, MirType::Unit | MirType::Never) {
                    let epilogue = self.epilogue_label();
                    self.line(&format!("jmp {epilogue}"));
                } else if let Some(value) = value {
                    let return_ty = self.function.return_ty.clone();
                    if is_aggregate_value(&return_ty) {
                        let Some(sret_slot) = self.sret_slot else {
                            return Err(X64Error::Unsupported(format!(
                                "function `{}` returns aggregate `{return_ty}` without a hidden return slot",
                                self.function.name
                            )));
                        };
                        let operand = self.eval_operand(value)?;
                        let operand = self.coerce_value(operand, &return_ty)?;
                        let size = layout::size_of(self.module, &return_ty).ok_or_else(|| {
                            X64Error::Unsupported(format!(
                                "return type `{return_ty}` has no finite native layout"
                            ))
                        })?;
                        self.line(&format!("lea r10, [rbp - {}]", operand.offset));
                        self.line(&format!("mov r11, qword ptr {}", slot_addr(sret_slot)));
                        self.emit_memcpy_regs(size);
                    } else {
                        let operand = self.eval_operand(value)?;
                        let operand = self.coerce_value(operand, &return_ty)?;
                        self.load_from(&slot_addr(operand.offset), &operand.ty)?;
                    }
                    let epilogue = self.epilogue_label();
                    self.line(&format!("jmp {epilogue}"));
                } else {
                    return Err(X64Error::Unsupported(format!(
                        "function `{}` returns `{}` without a value",
                        self.function.name, self.function.return_ty
                    )));
                }
            }
            Terminator::Unreachable => self.line("ud2"),
        }
        Ok(())
    }

    fn target_edge_label(
        &mut self,
        target: BlockId,
        pending: &mut Vec<(String, BlockId)>,
        labels: &mut BTreeMap<BlockId, String>,
    ) -> String {
        if let Some(label) = labels.get(&target) {
            return label.clone();
        }
        if self.phi_edges_for(target).is_empty() {
            return self.block_label(target);
        }
        let label = self.fresh_label();
        labels.insert(target, label.clone());
        pending.push((label.clone(), target));
        label
    }

    fn emit_pending_edges(&mut self, pending: &[(String, BlockId)]) -> Result<(), X64Error> {
        for (label, target) in pending {
            self.emit_phi_edge_trampoline(label, *target)?;
        }
        Ok(())
    }

    fn phi_edges_for(&self, target: BlockId) -> Vec<(Place, Operand)> {
        let Some(block) = self.function.blocks.get(target) else {
            return Vec::new();
        };
        let mut edges = Vec::new();
        for statement in &block.statements {
            let Statement::Assign {
                place,
                value: Rvalue::Phi(incoming),
                ..
            } = statement
            else {
                break;
            };
            if let Some((_, operand)) = incoming
                .iter()
                .find(|(edge_pred, _)| *edge_pred == self.current_block)
            {
                edges.push((place.clone(), operand.clone()));
            }
        }
        edges
    }

    fn emit_phi_edge_trampoline(&mut self, label: &str, target: BlockId) -> Result<(), X64Error> {
        self.label(label);
        let edges = self.phi_edges_for(target);
        let mut prepared = Vec::with_capacity(edges.len());
        for (place, operand) in edges {
            let dest_ty = self.place_type(&place)?;
            if matches!(dest_ty, MirType::Unit | MirType::Never) {
                continue;
            }
            let value = self.eval_operand(&operand)?;
            let value = self.coerce_value(value, &dest_ty)?;
            let (dest, _) = self.resolve_place(&place)?;
            prepared.push((value, dest, dest_ty));
        }
        for (value, dest, ty) in prepared {
            self.store_value_slot_to_place(&value, dest, &ty)?;
        }
        let target_label = self.block_label(target);
        self.line(&format!("jmp {target_label}"));
        Ok(())
    }

    fn place_type(&self, place: &Place) -> Result<MirType, X64Error> {
        let mut ty = self.function.local_ty(place.local);
        let mut variant: Option<(String, String)> = None;
        for projection in &place.projections {
            ty = match projection {
                Projection::Downcast(name) => {
                    let MirType::Enum(enum_name) = &ty else {
                        return Err(X64Error::Unsupported(format!(
                            "cannot downcast MIR type `{ty}` to variant `{name}`"
                        )));
                    };
                    let definition = self.module.enum_def(enum_name).ok_or_else(|| {
                        X64Error::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                    })?;
                    if definition.variant(name).is_none() {
                        return Err(X64Error::Unsupported(format!(
                            "enum `{enum_name}` has no variant `{name}`"
                        )));
                    }
                    variant = Some((enum_name.clone(), name.clone()));
                    MirType::Enum(enum_name.clone())
                }
                Projection::Deref => match &ty {
                    MirType::Ptr { inner, .. } => (**inner).clone(),
                    other => {
                        return Err(X64Error::Unsupported(format!(
                            "cannot dereference MIR type `{other}`"
                        )));
                    }
                },
                Projection::Index(operand) => {
                    if let Some((enum_name, variant_name)) = variant.clone() {
                        let index = match operand {
                            Operand::Const(Constant::Int(index)) => usize::try_from(*index)
                                .map_err(|_| {
                                    X64Error::Unsupported("negative enum payload index".to_string())
                                })?,
                            _ => {
                                return Err(X64Error::Unsupported(
                                    "dynamic enum payload indexes are not supported".to_string(),
                                ));
                            }
                        };
                        let definition = self.module.enum_def(&enum_name).ok_or_else(|| {
                            X64Error::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                        })?;
                        let element_ty =
                            layout::enum_payload_index_type(definition, &variant_name, index)
                                .ok_or_else(|| {
                                    X64Error::Unsupported(format!(
                                        "variant `{enum_name}.{variant_name}` has no field {index}"
                                    ))
                                })?;
                        variant = None;
                        element_ty
                    } else {
                        match &ty {
                            MirType::Array { element, .. } => (**element).clone(),
                            MirType::Ptr { inner, .. } => (**inner).clone(),
                            MirType::Tuple(items) => {
                                let index = match operand {
                                    Operand::Const(Constant::Int(index)) => usize::try_from(*index)
                                        .map_err(|_| {
                                            X64Error::Unsupported(
                                                "negative tuple index".to_string(),
                                            )
                                        })?,
                                    _ => {
                                        return Err(X64Error::Unsupported(
                                            "dynamic tuple indexes are not supported".to_string(),
                                        ));
                                    }
                                };
                                items.get(index).cloned().ok_or_else(|| {
                                    X64Error::Unsupported(format!(
                                        "tuple has no element at index {index}"
                                    ))
                                })?
                            }
                            other => {
                                return Err(X64Error::Unsupported(format!(
                                    "cannot index MIR type `{other}`"
                                )));
                            }
                        }
                    }
                }
                Projection::Field(name) => {
                    if let Some((enum_name, variant_name)) = variant.clone() {
                        let definition = self.module.enum_def(&enum_name).ok_or_else(|| {
                            X64Error::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                        })?;
                        let field_ty =
                            layout::enum_payload_field_type(definition, &variant_name, name)
                                .ok_or_else(|| {
                                    X64Error::Unsupported(format!(
                                        "variant `{enum_name}.{variant_name}` has no field `{name}`"
                                    ))
                                })?;
                        variant = None;
                        field_ty
                    } else {
                        match &ty {
                            MirType::Struct(struct_name) => {
                                let definition =
                                    self.module.struct_def(struct_name).ok_or_else(|| {
                                        X64Error::Unsupported(format!(
                                            "unknown struct `{struct_name}` in MIR"
                                        ))
                                    })?;
                                let field = definition
                                    .fields
                                    .iter()
                                    .find(|field| &field.name == name)
                                    .ok_or_else(|| {
                                        X64Error::Unsupported(format!(
                                            "struct `{struct_name}` has no field `{name}`"
                                        ))
                                    })?;
                                field.ty.clone()
                            }
                            other => {
                                return Err(X64Error::Unsupported(format!(
                                    "cannot project field `.{name}` from MIR type `{other}`"
                                )));
                            }
                        }
                    }
                }
            };
        }
        Ok(ty)
    }

    fn resolve_place(&mut self, place: &Place) -> Result<(PlaceAddr, MirType), X64Error> {
        let mut ty = self.function.local_ty(place.local);
        let base_slot = self.local_slot(place.local)?;
        if place.projections.is_empty() {
            return Ok((PlaceAddr::Frame(base_slot), ty));
        }
        let mut addr = PlaceAddr::Frame(base_slot);
        let mut pointer_slot: Option<usize> = None;
        let mut variant: Option<(String, String)> = None;
        for projection in &place.projections {
            match projection {
                Projection::Downcast(name) => {
                    let MirType::Enum(enum_name) = &ty else {
                        return Err(X64Error::Unsupported(format!(
                            "cannot downcast MIR type `{ty}` to variant `{name}`"
                        )));
                    };
                    let definition = self.module.enum_def(enum_name).ok_or_else(|| {
                        X64Error::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                    })?;
                    if definition.variant(name).is_none() {
                        return Err(X64Error::Unsupported(format!(
                            "enum `{enum_name}` has no variant `{name}`"
                        )));
                    }
                    let slot = self.ensure_pointer_slot(&mut addr, &mut pointer_slot);
                    self.add_to_pointer_slot(slot, 8);
                    variant = Some((enum_name.clone(), name.clone()));
                }
                Projection::Deref => {
                    let MirType::Ptr { inner, .. } = &ty else {
                        return Err(X64Error::Unsupported(format!(
                            "cannot dereference MIR type `{ty}`"
                        )));
                    };
                    let inner = (**inner).clone();
                    let slot = self.ensure_pointer_slot(&mut addr, &mut pointer_slot);
                    self.line(&format!("mov rax, qword ptr {}", slot_addr(slot)));
                    self.line("mov rax, qword ptr [rax]");
                    self.line(&format!("mov qword ptr {}, rax", slot_addr(slot)));
                    ty = inner;
                }
                Projection::Field(name) => {
                    if let Some((enum_name, variant_name)) = variant.clone() {
                        let definition = self.module.enum_def(&enum_name).ok_or_else(|| {
                            X64Error::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                        })?;
                        let index =
                            layout::enum_payload_field_index(definition, &variant_name, name)
                                .ok_or_else(|| {
                                    X64Error::Unsupported(format!(
                                        "variant `{enum_name}.{variant_name}` has no field `{name}`"
                                    ))
                                })?;
                        let field_ty =
                            layout::enum_payload_field_type(definition, &variant_name, name)
                                .ok_or_else(|| {
                                    X64Error::Unsupported(format!(
                                        "variant `{enum_name}.{variant_name}` has no field `{name}`"
                                    ))
                                })?;
                        if !is_word_representable(&field_ty) {
                            return Err(X64Error::Unsupported(format!(
                                "enum payload field of type `{field_ty}` is not supported by the x86-64 backend yet"
                            )));
                        }
                        let slot = self.ensure_pointer_slot(&mut addr, &mut pointer_slot);
                        if index > 0 {
                            self.add_to_pointer_slot(slot, (index * 8) as u64);
                        }
                        ty = field_ty;
                        variant = None;
                    } else {
                        let struct_name = match &ty {
                            MirType::Struct(name) => name.clone(),
                            other => {
                                return Err(X64Error::Unsupported(format!(
                                    "cannot project field `.{name}` from MIR type `{other}`"
                                )));
                            }
                        };
                        let index = layout::struct_field_index(self.module, &struct_name, name)
                            .ok_or_else(|| {
                                X64Error::Unsupported(format!(
                                    "struct `{struct_name}` has no field `{name}`"
                                ))
                            })?;
                        let (offset, field_ty) =
                            layout::struct_field_offset(self.module, &struct_name, index)
                                .ok_or_else(|| {
                                    X64Error::Unsupported(format!(
                                "struct `{struct_name}` has no finite layout for field `{name}`"
                            ))
                                })?;
                        let slot = self.ensure_pointer_slot(&mut addr, &mut pointer_slot);
                        if offset > 0 {
                            self.add_to_pointer_slot(slot, offset);
                        }
                        ty = field_ty;
                    }
                }
                Projection::Index(operand) => {
                    if let Some((enum_name, variant_name)) = variant.clone() {
                        let index = match operand {
                            Operand::Const(Constant::Int(index)) => usize::try_from(*index)
                                .map_err(|_| {
                                    X64Error::Unsupported("negative enum payload index".to_string())
                                })?,
                            _ => {
                                return Err(X64Error::Unsupported(
                                    "dynamic enum payload indexes are not supported".to_string(),
                                ));
                            }
                        };
                        let definition = self.module.enum_def(&enum_name).ok_or_else(|| {
                            X64Error::Unsupported(format!("unknown enum `{enum_name}` in MIR"))
                        })?;
                        let element_ty =
                            layout::enum_payload_index_type(definition, &variant_name, index)
                                .ok_or_else(|| {
                                    X64Error::Unsupported(format!(
                                        "variant `{enum_name}.{variant_name}` has no field {index}"
                                    ))
                                })?;
                        if !is_word_representable(&element_ty) {
                            return Err(X64Error::Unsupported(format!(
                                "enum payload field of type `{element_ty}` is not supported by the x86-64 backend yet"
                            )));
                        }
                        let slot = self.ensure_pointer_slot(&mut addr, &mut pointer_slot);
                        if index > 0 {
                            self.add_to_pointer_slot(slot, (index * 8) as u64);
                        }
                        ty = element_ty;
                        variant = None;
                    } else {
                        match ty.clone() {
                            MirType::Array { element, .. } => {
                                let slot = self.ensure_pointer_slot(&mut addr, &mut pointer_slot);
                                let element_size =
                                    layout::size_of(self.module, &element).ok_or_else(|| {
                                        X64Error::Unsupported(format!(
                                            "array element type `{element}` has no finite native layout"
                                        ))
                                    })?;
                                self.apply_array_index(slot, operand, element_size)?;
                                ty = (*element).clone();
                            }
                            MirType::Ptr { inner, .. } => {
                                let slot = self.ensure_pointer_slot(&mut addr, &mut pointer_slot);
                                let element_size =
                                    layout::size_of(self.module, &inner).ok_or_else(|| {
                                        X64Error::Unsupported(format!(
                                            "pointer element type `{inner}` has no finite native layout"
                                        ))
                                    })?;
                                self.apply_pointer_index(slot, operand, element_size)?;
                                ty = (*inner).clone();
                            }
                            MirType::Tuple(items) => {
                                let index = match operand {
                                    Operand::Const(Constant::Int(index)) => usize::try_from(*index)
                                        .map_err(|_| {
                                            X64Error::Unsupported(
                                                "negative tuple index".to_string(),
                                            )
                                        })?,
                                    _ => {
                                        return Err(X64Error::Unsupported(
                                            "dynamic tuple indexes are not supported".to_string(),
                                        ));
                                    }
                                };
                                let (offset, element_ty) =
                                    layout::tuple_field_offset(self.module, &items, index)
                                        .ok_or_else(|| {
                                            X64Error::Unsupported(format!(
                                                "tuple has no element at index {index}"
                                            ))
                                        })?;
                                let slot = self.ensure_pointer_slot(&mut addr, &mut pointer_slot);
                                if offset > 0 {
                                    self.add_to_pointer_slot(slot, offset);
                                }
                                ty = element_ty;
                            }
                            other => {
                                return Err(X64Error::Unsupported(format!(
                                    "cannot index MIR type `{other}`"
                                )));
                            }
                        }
                    }
                }
            }
        }
        let slot = pointer_slot.expect("non-empty projections always materialize a pointer slot");
        Ok((PlaceAddr::Pointer(slot), ty))
    }

    fn ensure_pointer_slot(
        &mut self,
        addr: &mut PlaceAddr,
        pointer_slot: &mut Option<usize>,
    ) -> usize {
        if let Some(slot) = *pointer_slot {
            return slot;
        }
        let slot = self.alloc_slot(8, 8);
        match *addr {
            PlaceAddr::Frame(offset) => {
                self.line(&format!("lea rax, [rbp - {offset}]"));
            }
            PlaceAddr::Pointer(existing) => {
                self.line(&format!("mov rax, qword ptr [rbp - {existing}]"));
            }
        }
        self.line(&format!("mov qword ptr [rbp - {slot}], rax"));
        *pointer_slot = Some(slot);
        slot
    }

    fn add_to_pointer_slot(&mut self, slot: usize, offset: u64) {
        if offset == 0 {
            return;
        }
        self.line(&format!("mov rax, qword ptr {}", slot_addr(slot)));
        self.line(&format!("add rax, {offset}"));
        self.line(&format!("mov qword ptr {}, rax", slot_addr(slot)));
    }

    fn apply_array_index(
        &mut self,
        slot: usize,
        operand: &Operand,
        element_size: u64,
    ) -> Result<(), X64Error> {
        let index = self.eval_operand(operand)?;
        let index = self.coerce_value(index, &MirType::i64())?;
        self.load_from(&slot_addr(index.offset), &index.ty)?;
        if element_size != 1 {
            self.line(&format!("mov rcx, {element_size}"));
            self.line("imul rax, rcx");
        }
        self.line(&format!("mov rcx, qword ptr {}", slot_addr(slot)));
        self.line("add rax, rcx");
        self.line(&format!("mov qword ptr {}, rax", slot_addr(slot)));
        Ok(())
    }

    fn apply_pointer_index(
        &mut self,
        slot: usize,
        operand: &Operand,
        element_size: u64,
    ) -> Result<(), X64Error> {
        let index = self.eval_operand(operand)?;
        let index = self.coerce_value(index, &MirType::i64())?;
        self.load_from(&slot_addr(index.offset), &index.ty)?;
        if element_size != 1 {
            self.line(&format!("mov rcx, {element_size}"));
            self.line("imul rax, rcx");
        }
        self.line(&format!("mov rcx, qword ptr {}", slot_addr(slot)));
        self.line("mov rcx, qword ptr [rcx]");
        self.line("add rax, rcx");
        self.line(&format!("mov qword ptr {}, rax", slot_addr(slot)));
        Ok(())
    }

    fn materialize_address(&mut self, addr: PlaceAddr, reg: &str) {
        match addr {
            PlaceAddr::Frame(offset) => {
                self.line(&format!("lea {reg}, [rbp - {offset}]"));
            }
            PlaceAddr::Pointer(slot) => {
                self.line(&format!("mov {reg}, qword ptr {}", slot_addr(slot)));
            }
        }
    }

    fn store_value_to_place(
        &mut self,
        value: &ValueSlot,
        ty: &MirType,
        place: &Place,
    ) -> Result<(), X64Error> {
        if matches!(ty, MirType::Unit | MirType::Never) {
            return Ok(());
        }
        let (dest, _) = self.resolve_place(place)?;
        self.store_value_slot_to_place(value, dest, ty)
    }

    fn store_value_slot_to_place(
        &mut self,
        value: &ValueSlot,
        dest: PlaceAddr,
        ty: &MirType,
    ) -> Result<(), X64Error> {
        if matches!(ty, MirType::Unit | MirType::Never) {
            return Ok(());
        }
        if is_aggregate_value(ty) {
            let size = layout::size_of(self.module, ty).ok_or_else(|| {
                X64Error::Unsupported(format!(
                    "values of type `{ty}` have no finite native layout"
                ))
            })?;
            if size == 0 {
                return Ok(());
            }
            self.line(&format!("lea r10, [rbp - {}]", value.offset));
            match dest {
                PlaceAddr::Frame(offset) => {
                    self.line(&format!("lea r11, [rbp - {offset}]"));
                }
                PlaceAddr::Pointer(slot) => {
                    self.line(&format!("mov r11, qword ptr {}", slot_addr(slot)));
                }
            }
            self.emit_memcpy_regs(size);
            return Ok(());
        }
        self.load_from(&slot_addr(value.offset), ty)?;
        self.store_loaded_to_place(dest, ty)
    }

    fn store_loaded_to_place(&mut self, dest: PlaceAddr, ty: &MirType) -> Result<(), X64Error> {
        match dest {
            PlaceAddr::Frame(offset) => self.store_to(&slot_addr(offset), ty),
            PlaceAddr::Pointer(slot) => {
                self.line(&format!("mov r11, qword ptr {}", slot_addr(slot)));
                self.store_to("[r11]", ty)
            }
        }
    }

    fn load_from_place(&mut self, addr: PlaceAddr, ty: &MirType) -> Result<(), X64Error> {
        match addr {
            PlaceAddr::Frame(offset) => self.load_from(&slot_addr(offset), ty),
            PlaceAddr::Pointer(slot) => {
                self.line(&format!("mov r11, qword ptr {}", slot_addr(slot)));
                self.load_from("[r11]", ty)
            }
        }
    }

    fn copy_place_to_frame(
        &mut self,
        source: PlaceAddr,
        dest_slot: usize,
        ty: &MirType,
    ) -> Result<(), X64Error> {
        let size = layout::size_of(self.module, ty).ok_or_else(|| {
            X64Error::Unsupported(format!(
                "values of type `{ty}` have no finite native layout"
            ))
        })?;
        if size == 0 {
            return Ok(());
        }
        match source {
            PlaceAddr::Frame(offset) => {
                self.line(&format!("lea r10, [rbp - {offset}]"));
            }
            PlaceAddr::Pointer(slot) => {
                self.line(&format!("mov r10, qword ptr {}", slot_addr(slot)));
            }
        }
        self.line(&format!("lea r11, [rbp - {dest_slot}]"));
        self.emit_memcpy_regs(size);
        Ok(())
    }

    fn copy_slot_memory_to_frame(&mut self, value: &ValueSlot, dest_slot: usize, size: u64) {
        if size == 0 {
            return;
        }
        self.line(&format!("lea r10, [rbp - {}]", value.offset));
        self.line(&format!("lea r11, [rbp - {dest_slot}]"));
        self.emit_memcpy_regs(size);
    }

    fn frame_address_at_offset(frame_slot: usize, byte_offset: u64) -> Result<String, X64Error> {
        let offset = usize::try_from(byte_offset).map_err(|_| {
            X64Error::Unsupported("aggregate field offset exceeds addressable size".to_string())
        })?;
        if offset >= frame_slot {
            return Err(X64Error::Unsupported(
                "aggregate field offset exceeds its frame slot".to_string(),
            ));
        }
        Ok(slot_addr(frame_slot - offset))
    }

    fn store_value_at_frame_offset(
        &mut self,
        value: &ValueSlot,
        frame_slot: usize,
        byte_offset: u64,
        ty: &MirType,
    ) -> Result<(), X64Error> {
        let dest = Self::frame_address_at_offset(frame_slot, byte_offset)?;
        if is_aggregate_value(ty) {
            let size = layout::size_of(self.module, ty).ok_or_else(|| {
                X64Error::Unsupported(format!(
                    "values of type `{ty}` have no finite native layout"
                ))
            })?;
            if size > 0 {
                self.line(&format!("lea r10, [rbp - {}]", value.offset));
                self.line(&format!("lea r11, {dest}"));
                self.emit_memcpy_regs(size);
            }
        } else {
            self.load_from(&slot_addr(value.offset), ty)?;
            self.store_to(&dest, ty)?;
        }
        Ok(())
    }

    fn emit_memcpy_regs(&mut self, size: u64) {
        if size == 0 {
            return;
        }
        let words = size / 8;
        let tail = size % 8;
        if words > 0 {
            if words <= 16 {
                for index in 0..words {
                    let src = if index == 0 {
                        "[r10]".to_string()
                    } else {
                        format!("[r10 + {}]", index * 8)
                    };
                    let dst = if index == 0 {
                        "[r11]".to_string()
                    } else {
                        format!("[r11 + {}]", index * 8)
                    };
                    self.line(&format!("mov rax, qword ptr {src}"));
                    self.line(&format!("mov qword ptr {dst}, rax"));
                }
            } else {
                let loop_label = self.fresh_label();
                self.line(&format!("mov rcx, {words}"));
                self.label(&loop_label);
                self.line("mov rax, qword ptr [r10]");
                self.line("mov qword ptr [r11], rax");
                self.line("add r10, 8");
                self.line("add r11, 8");
                self.line("dec rcx");
                self.line(&format!("jnz {loop_label}"));
            }
        }
        let base = if words > 16 { 0 } else { words * 8 };
        for index in 0..tail {
            let offset = base + index;
            let src = if offset == 0 {
                "[r10]".to_string()
            } else {
                format!("[r10 + {offset}]")
            };
            let dst = if offset == 0 {
                "[r11]".to_string()
            } else {
                format!("[r11 + {offset}]")
            };
            self.line(&format!("mov al, byte ptr {src}"));
            self.line(&format!("mov byte ptr {dst}, al"));
        }
    }

    fn local_slot(&self, local: usize) -> Result<usize, X64Error> {
        self.local_slots
            .get(local)
            .copied()
            .flatten()
            .ok_or_else(|| {
                let name = self
                    .function
                    .local(local)
                    .map_or("<invalid>", |decl| decl.name.as_str());
                X64Error::Unsupported(format!(
                    "local `{name}` in `{}` has no x86-64 stack storage",
                    self.function.name
                ))
            })
    }

    fn load_from(&mut self, addr: &str, ty: &MirType) -> Result<(), X64Error> {
        match ty {
            MirType::Unit | MirType::Never => {}
            MirType::Bool => {
                self.line(&format!("movzx eax, byte ptr {addr}"));
            }
            MirType::Char => {
                self.line(&format!("mov eax, dword ptr {addr}"));
            }
            MirType::String | MirType::Ptr { .. } | MirType::Array { size: None, .. } => {
                self.line(&format!("mov rax, qword ptr {addr}"));
            }
            MirType::Int { bits, signed } => match (*bits, *signed) {
                (64, _) => self.line(&format!("mov rax, qword ptr {addr}")),
                (32, true) => self.line(&format!("movsxd rax, dword ptr {addr}")),
                (32, false) => self.line(&format!("mov eax, dword ptr {addr}")),
                (16, true) => self.line(&format!("movsx rax, word ptr {addr}")),
                (16, false) => self.line(&format!("movzx eax, word ptr {addr}")),
                (8, true) => self.line(&format!("movsx rax, byte ptr {addr}")),
                (8, false) => self.line(&format!("movzx eax, byte ptr {addr}")),
                (other, _) => {
                    return Err(X64Error::Unsupported(format!(
                        "integer width i{other} is not supported by the x86-64 backend yet"
                    )));
                }
            },
            MirType::Float { bits } => match bits {
                64 => self.line(&format!("movsd xmm0, qword ptr {addr}")),
                32 => self.line(&format!("movss xmm0, dword ptr {addr}")),
                other => {
                    return Err(X64Error::Unsupported(format!(
                        "float width f{other} is not supported by the x86-64 backend yet"
                    )));
                }
            },
            other => {
                return Err(X64Error::Unsupported(format!(
                    "values of type `{other}` are not supported by the x86-64 backend yet"
                )));
            }
        }
        Ok(())
    }

    fn store_to(&mut self, addr: &str, ty: &MirType) -> Result<(), X64Error> {
        match ty {
            MirType::Unit | MirType::Never => {}
            MirType::Bool => {
                self.line(&format!("mov byte ptr {addr}, al"));
            }
            MirType::Char => {
                self.line(&format!("mov dword ptr {addr}, eax"));
            }
            MirType::String | MirType::Ptr { .. } | MirType::Array { size: None, .. } => {
                self.line(&format!("mov qword ptr {addr}, rax"));
            }
            MirType::Int { bits, .. } => match bits {
                64 => self.line(&format!("mov qword ptr {addr}, rax")),
                32 => self.line(&format!("mov dword ptr {addr}, eax")),
                16 => self.line(&format!("mov word ptr {addr}, ax")),
                8 => self.line(&format!("mov byte ptr {addr}, al")),
                other => {
                    return Err(X64Error::Unsupported(format!(
                        "integer width i{other} is not supported by the x86-64 backend yet"
                    )));
                }
            },
            MirType::Float { bits } => match bits {
                64 => self.line(&format!("movsd qword ptr {addr}, xmm0")),
                32 => self.line(&format!("movss dword ptr {addr}, xmm0")),
                other => {
                    return Err(X64Error::Unsupported(format!(
                        "float width f{other} is not supported by the x86-64 backend yet"
                    )));
                }
            },
            other => {
                return Err(X64Error::Unsupported(format!(
                    "values of type `{other}` are not supported by the x86-64 backend yet"
                )));
            }
        }
        Ok(())
    }

    fn normalize_type(&mut self, ty: &MirType) -> Result<(), X64Error> {
        match ty {
            MirType::Int { bits, signed } => self.normalize_int(*bits, *signed),
            MirType::Bool => {
                self.line("movzx eax, al");
                Ok(())
            }
            MirType::Char => {
                self.line("mov eax, eax");
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn normalize_int(&mut self, bits: u16, signed: bool) -> Result<(), X64Error> {
        match (bits, signed) {
            (64, _) => {}
            (32, true) => self.line("movsxd rax, eax"),
            (32, false) => self.line("mov eax, eax"),
            (16, true) => self.line("movsx rax, ax"),
            (16, false) => self.line("movzx eax, ax"),
            (8, true) => self.line("movsx rax, al"),
            (8, false) => self.line("movzx eax, al"),
            (other, _) => {
                return Err(X64Error::Unsupported(format!(
                    "integer width i{other} is not supported by the x86-64 backend yet"
                )));
            }
        }
        Ok(())
    }

    fn mov_imm64(&mut self, value: u64) {
        self.line(&format!("movabs rax, 0x{value:016x}"));
    }

    fn alloc_slot(&mut self, size: usize, align: usize) -> usize {
        let align = align.max(1);
        let size = size.max(1);
        self.next_offset = abi::align_up(self.next_offset.saturating_add(size), align);
        self.slots.push(SlotAllocation {
            offset: self.next_offset,
            size,
        });
        self.next_offset
    }

    fn block_label(&self, block: BlockId) -> String {
        format!(".Lfn_{}_bb{block}", self.id)
    }

    fn epilogue_label(&self) -> String {
        format!(".Lfn_{}_epilogue", self.id)
    }

    fn fresh_label(&mut self) -> String {
        self.label_counter += 1;
        format!(".Lfn_{}_tmp{}", self.id, self.label_counter)
    }

    fn label(&mut self, label: &str) {
        let _ = writeln!(self.body, "{label}:");
    }

    fn line(&mut self, instruction: &str) {
        let _ = writeln!(self.body, "    {instruction}");
    }
}

fn slot_addr(offset: usize) -> String {
    format!("[rbp - {offset}]")
}

fn switch_case_value(case: i64, ty: &MirType) -> Result<u64, X64Error> {
    match ty {
        MirType::Bool => Ok(u64::from(case != 0)),
        MirType::Char => Ok(u64::from(case as u32)),
        MirType::Int { signed, bits } => {
            let bits = *bits;
            if !matches!(bits, 8 | 16 | 32 | 64) {
                return Err(X64Error::Unsupported(format!(
                    "switch on `{ty}` is not supported by the x86-64 backend yet"
                )));
            }
            let raw = case as u64;
            if bits == 64 {
                return Ok(raw);
            }
            let mask = (1u64 << bits) - 1;
            let mut value = raw & mask;
            if *signed && (value & (1u64 << (bits - 1))) != 0 {
                value |= !mask;
            }
            Ok(value)
        }
        other => Err(X64Error::Unsupported(format!(
            "switch on `{other}` is not supported by the x86-64 backend yet"
        ))),
    }
}

fn describe_aggregate(kind: &AggregateKind) -> &'static str {
    match kind {
        AggregateKind::Struct(_) => "struct",
        AggregateKind::EnumVariant { .. } => "enum variant",
        AggregateKind::Tuple => "tuple",
        AggregateKind::Array => "array",
        AggregateKind::Range => "range",
    }
}

fn describe_rvalue(value: &Rvalue) -> &'static str {
    match value {
        Rvalue::Use(_) => "a value",
        Rvalue::Binary { .. } => "a binary expression",
        Rvalue::Unary { .. } => "a unary expression",
        Rvalue::Call { .. } => "a call",
        Rvalue::Cast { .. } => "a cast",
        Rvalue::AddressOf { .. } => "an address-of expression",
        Rvalue::Aggregate { .. } => "an aggregate",
        Rvalue::Discriminant(_) => "a discriminant read",
        Rvalue::SizeOf(_) => "`sizeof`",
        Rvalue::AlignOf(_) => "`alignof`",
        Rvalue::Phi(_) => "a phi edge",
        Rvalue::WrapProtocol { .. } => "protocol boxing",
        Rvalue::ProtocolTag(_) => "a protocol tag",
        Rvalue::UnwrapProtocol { .. } => "protocol unwrapping",
        Rvalue::Closure { .. } => "a closure",
    }
}

fn collect_strings(
    module: &Module,
    strings: &mut Vec<String>,
    string_ids: &mut BTreeMap<String, usize>,
) {
    let mut found = Vec::new();
    for function in &module.functions {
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
        if !string_ids.contains_key(&text) {
            let id = strings.len();
            string_ids.insert(text.clone(), id);
            strings.push(text);
        }
    }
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
        Operand::Copy(place) => collect_place(place, out),
        Operand::Const(Constant::Str(text)) => out.push(text.clone()),
        Operand::Const(_) => {}
    }
}

fn collect_rvalue(value: &Rvalue, out: &mut Vec<String>) {
    match value {
        Rvalue::Use(operand)
        | Rvalue::Unary { operand, .. }
        | Rvalue::Cast { operand, .. }
        | Rvalue::WrapProtocol { operand, .. }
        | Rvalue::ProtocolTag(operand)
        | Rvalue::UnwrapProtocol { operand, .. } => collect_operand(operand, out),
        Rvalue::Binary { left, right, .. } => {
            collect_operand(left, out);
            collect_operand(right, out);
        }
        Rvalue::Call { callee, args } => {
            match callee {
                Callee::Function(_) | Callee::Intrinsic(_) => {}
                Callee::Method { receiver, .. } => collect_operand(receiver, out),
                Callee::Indirect(operand) => collect_operand(operand, out),
            }
            for arg in args {
                collect_operand(arg, out);
            }
        }
        Rvalue::AddressOf { place, .. } | Rvalue::Discriminant(place) => {
            collect_place(place, out);
        }
        Rvalue::Aggregate { fields, .. } => {
            for field in fields {
                collect_operand(field, out);
            }
        }
        Rvalue::Closure { captures, .. } => {
            for (_, capture) in captures {
                collect_operand(capture, out);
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
        Terminator::If { cond, .. } => collect_operand(cond, out),
        Terminator::SwitchInt { discr, .. } => collect_operand(discr, out),
        Terminator::Return(Some(value)) => collect_operand(value, out),
        Terminator::Goto(_) | Terminator::Unreachable | Terminator::Return(None) => {}
    }
}
