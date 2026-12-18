//! Lowering from typed MIR to Intel-syntax x86-64 assembly.

use crate::abi;
use crate::layout;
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
            next_offset: 0,
            body: String::new(),
            current_block: 0,
            max_stack_args: 0,
            label_counter: 0,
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
    next_offset: usize,
    body: String,
    current_block: BlockId,
    max_stack_args: usize,
    label_counter: usize,
}

impl FunctionEmitter<'_> {
    fn emit(mut self) -> Result<String, X64Error> {
        self.declare_locals()?;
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
        self.line("mov rsp, rbp");
        self.line("pop rbp");
        self.line("ret");

        let frame_size = abi::align_up(
            self.next_offset + abi::SHADOW_SPACE + self.max_stack_args * 8,
            16,
        );
        let mut out = String::new();
        let _ = writeln!(out, "aurora_fn_{}:", self.id);
        out.push_str("    push rbp\n");
        out.push_str("    mov rbp, rsp\n");
        if frame_size > 0 {
            let _ = writeln!(out, "    sub rsp, {frame_size}");
        }
        out.push_str(&self.body);
        Ok(out)
    }

    fn declare_locals(&mut self) -> Result<(), X64Error> {
        for (index, local) in self.function.locals.iter().enumerate() {
            if matches!(local.ty, MirType::Unit | MirType::Never) {
                self.local_slots.push(None);
                continue;
            }
            if !layout::is_scalar_value_type(&local.ty) {
                return Err(X64Error::Unsupported(format!(
                    "local `{}` (_{index}) of type `{}` is not supported by the x86-64 backend yet",
                    local.name, local.ty
                )));
            }
            let slot = self.alloc_slot(8, 8);
            self.local_slots.push(Some(slot));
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
        let dest = self.place_slot(place)?;
        self.copy_slot(result.offset, dest, &dest_ty)
    }

    fn eval_rvalue_to_slot(
        &mut self,
        value: &Rvalue,
        dest_ty: &MirType,
    ) -> Result<ValueSlot, X64Error> {
        if !layout::is_scalar_value_type(dest_ty) {
            return Err(X64Error::Unsupported(format!(
                "values of type `{dest_ty}` are not supported by the x86-64 backend yet"
            )));
        }
        let slot = self.alloc_slot(8, 8);
        self.emit_rvalue_result(value, dest_ty)?;
        self.store_to(&slot_addr(slot), dest_ty)?;
        Ok(ValueSlot {
            offset: slot,
            ty: dest_ty.clone(),
        })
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
                let size = layout::size_of(ty).ok_or_else(|| {
                    X64Error::Unsupported(format!("size_of(`{ty}`) is not supported yet"))
                })?;
                self.mov_imm64(size);
                self.coerce_result(&MirType::i64(), dest_ty)
            }
            Rvalue::AlignOf(ty) => {
                let align = layout::align_of(ty).ok_or_else(|| {
                    X64Error::Unsupported(format!("align_of(`{ty}`) is not supported yet"))
                })?;
                self.mov_imm64(align);
                self.coerce_result(&MirType::i64(), dest_ty)
            }
            Rvalue::Phi(_) => Ok(()),
            Rvalue::AddressOf { .. } => Err(X64Error::Unsupported(
                "`ref` / address-of is not supported by the x86-64 backend yet".to_string(),
            )),
            Rvalue::Aggregate { kind, .. } => Err(X64Error::Unsupported(format!(
                "aggregate construction ({}) is not supported by the x86-64 backend yet",
                describe_aggregate(kind)
            ))),
            Rvalue::Discriminant(_) => Err(X64Error::Unsupported(
                "enum discriminant reads are not supported by the x86-64 backend yet".to_string(),
            )),
            Rvalue::WrapProtocol { .. } => Err(X64Error::Unsupported(
                "protocol boxing is not supported by the x86-64 backend yet".to_string(),
            )),
            Rvalue::ProtocolTag(_) => Err(X64Error::Unsupported(
                "protocol tags are not supported by the x86-64 backend yet".to_string(),
            )),
            Rvalue::UnwrapProtocol { .. } => Err(X64Error::Unsupported(
                "protocol unwrapping is not supported by the x86-64 backend yet".to_string(),
            )),
            Rvalue::Closure { .. } => Err(X64Error::Unsupported(
                "closures are not supported by the x86-64 backend yet".to_string(),
            )),
        }
    }

    fn eval_operand(&mut self, operand: &Operand) -> Result<ValueSlot, X64Error> {
        match operand {
            Operand::Const(value) => self.eval_constant(value),
            Operand::Copy(place) => {
                let ty = self.place_type(place)?;
                if !layout::is_scalar_value_type(&ty) {
                    return Err(X64Error::Unsupported(format!(
                        "operands of type `{ty}` are not supported by the x86-64 backend yet"
                    )));
                }
                let source = self.place_slot(place)?;
                let slot = self.alloc_slot(8, 8);
                self.copy_slot(source, slot, &ty)?;
                Ok(ValueSlot { offset: slot, ty })
            }
        }
    }

    fn eval_constant(&mut self, value: &Constant) -> Result<ValueSlot, X64Error> {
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
            UnOp::Deref => Err(X64Error::Unsupported(
                "explicit dereference is not supported by the x86-64 backend yet".to_string(),
            )),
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
                if let Some(id) = self.function_ids.get(name).copied() {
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
                        let value = self.coerce_value(value, param_ty)?;
                        values.push(value);
                    }
                    let symbol = format!("aurora_fn_{id}");
                    self.emit_call_with_args(&symbol, &values, &return_ty)?;
                    return self.coerce_result(&return_ty, dest_ty);
                }
                if name == "mem.alloc" || name == "mem.free" {
                    return Err(X64Error::Unsupported(format!(
                        "`{name}` is not supported by the x86-64 backend yet"
                    )));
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
                let symbol = format!("aurora_fn_{id}");
                self.emit_call_with_args(&symbol, &values, &return_ty)?;
                self.coerce_result(&return_ty, dest_ty)
            }
            Callee::Indirect(_) => Err(X64Error::Unsupported(
                "indirect calls are not supported by the x86-64 backend yet".to_string(),
            )),
            Callee::Intrinsic(name) => Err(X64Error::Unsupported(format!(
                "intrinsic `{name}` is not supported by the x86-64 backend yet"
            ))),
        }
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

    fn emit_call_with_args(
        &mut self,
        symbol: &str,
        args: &[ValueSlot],
        return_ty: &MirType,
    ) -> Result<(), X64Error> {
        self.max_stack_args = self.max_stack_args.max(args.len().saturating_sub(4));

        for (index, arg) in args.iter().enumerate().skip(4) {
            let offset = abi::outgoing_stack_arg_offset(index);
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
            self.line(&format!("mov qword ptr [rsp + {offset}], rax"));
        }

        for (index, arg) in args.iter().enumerate().take(4) {
            if layout::is_float(&arg.ty) {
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

        self.line(&format!("call {symbol}"));
        self.normalize_type(return_ty)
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

        let out = self.alloc_slot(32, 8);
        self.line(&format!("lea rcx, [rbp - {out}]"));
        if boxed.is_empty() {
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
        if !layout::is_scalar_value_type(to) {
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
                    let operand = self.eval_operand(value)?;
                    let operand = self.coerce_value(operand, &return_ty)?;
                    self.load_from(&slot_addr(operand.offset), &operand.ty)?;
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
            let value = self.eval_operand(&operand)?;
            let value = self.coerce_value(value, &dest_ty)?;
            let dest = self.place_slot(&place)?;
            prepared.push((value.offset, dest, dest_ty));
        }
        for (source, dest, ty) in prepared {
            self.copy_slot(source, dest, &ty)?;
        }
        let target_label = self.block_label(target);
        self.line(&format!("jmp {target_label}"));
        Ok(())
    }

    fn place_type(&self, place: &Place) -> Result<MirType, X64Error> {
        if let Some(projection) = place.projections.first() {
            return Err(X64Error::Unsupported(format!(
                "place projection `{}` is not supported by the x86-64 backend yet",
                describe_projection(projection)
            )));
        }
        Ok(self.function.local_ty(place.local))
    }

    fn place_slot(&self, place: &Place) -> Result<usize, X64Error> {
        if let Some(projection) = place.projections.first() {
            return Err(X64Error::Unsupported(format!(
                "place projection `{}` is not supported by the x86-64 backend yet",
                describe_projection(projection)
            )));
        }
        self.local_slot(place.local)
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
            MirType::Bool
            | MirType::Char
            | MirType::String
            | MirType::Ptr { .. }
            | MirType::Array { size: None, .. } => {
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
            MirType::Bool
            | MirType::Char
            | MirType::String
            | MirType::Ptr { .. }
            | MirType::Array { size: None, .. } => {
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

    fn copy_slot(&mut self, source: usize, dest: usize, ty: &MirType) -> Result<(), X64Error> {
        self.load_from(&slot_addr(source), ty)?;
        self.store_to(&slot_addr(dest), ty)
    }

    fn mov_imm64(&mut self, value: u64) {
        self.line(&format!("movabs rax, 0x{value:016x}"));
    }

    fn alloc_slot(&mut self, size: usize, align: usize) -> usize {
        self.next_offset = abi::align_up(self.next_offset, align);
        self.next_offset += size;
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

fn describe_projection(projection: &Projection) -> &'static str {
    match projection {
        Projection::Field(_) => "field",
        Projection::Index(_) => "index",
        Projection::Deref => "deref",
        Projection::Downcast(_) => "downcast",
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
