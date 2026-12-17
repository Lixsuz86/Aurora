//! Lowering from Aurora bytecode (the language IR) to LLVM IR text.

use crate::CodegenError;
use aurora_ast::ast::Program;
use aurora_runtime::natives;
use aurora_vm::opcode::{CastKind, OpCode};
use aurora_vm::value::{CompiledFunction, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write;
use std::rc::Rc;

/// Generates LLVM IR for `program`, optionally targeting a specific triple.
pub fn generate_ir(program: &Program, target: Option<&str>) -> Result<String, CodegenError> {
    crate::compile_to_ir(program, target)
}

/// Generates a complete LLVM module for an already-compiled script function.
pub(crate) fn generate_module(
    script: &Rc<CompiledFunction>,
    target: Option<&str>,
) -> Result<String, CodegenError> {
    ModuleGen::new(target).build(script)
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Known {
    Function(String),
    Native(String),
}

type Meta = Option<Known>;

#[derive(Clone, PartialEq, Eq, Debug)]
struct State {
    meta: Vec<Meta>,
}

impl State {
    fn depth(&self) -> usize {
        self.meta.len()
    }

    fn push(&mut self, value: Meta) {
        self.meta.push(value);
    }

    fn pop(&mut self, ip: usize) -> Result<Meta, CodegenError> {
        self.meta.pop().ok_or(CodegenError::StackUnderflow(ip))
    }
}

struct ModuleGen {
    target: Option<String>,
    functions: BTreeMap<String, Rc<CompiledFunction>>,
    function_ids: BTreeMap<String, usize>,
    data_globals: BTreeMap<String, usize>,
    strings: HashMap<String, usize>,
    string_values: Vec<String>,
    bodies: String,
}

impl ModuleGen {
    fn new(target: Option<&str>) -> Self {
        Self {
            target: target.map(ToString::to_string),
            functions: BTreeMap::new(),
            function_ids: BTreeMap::new(),
            data_globals: BTreeMap::new(),
            strings: HashMap::new(),
            string_values: Vec::new(),
            bodies: String::new(),
        }
    }

    fn build(mut self, script: &Rc<CompiledFunction>) -> Result<String, CodegenError> {
        self.collect_functions(script);
        self.assign_ids();
        self.collect_globals(script);

        let script_body = self.emit_function(script.clone(), 0)?;
        self.bodies.push_str(&script_body);

        let functions: Vec<(usize, Rc<CompiledFunction>)> = self
            .function_ids
            .iter()
            .filter_map(|(name, id)| {
                let function = self.functions.get(name)?;
                Some((*id, function.clone()))
            })
            .collect();

        for (id, function) in functions {
            let body = self.emit_function(function, id)?;
            self.bodies.push_str(&body);
        }

        Ok(self.assemble())
    }

    fn collect_functions(&mut self, script: &Rc<CompiledFunction>) {
        let mut pending = vec![script.clone()];
        while let Some(function) = pending.pop() {
            for constant in &function.chunk.constants {
                if let Value::Function(nested) = constant {
                    if !self.functions.contains_key(&nested.name) {
                        self.functions.insert(nested.name.clone(), nested.clone());
                        pending.push(nested.clone());
                    }
                }
            }
        }
    }

    fn assign_ids(&mut self) {
        // `0` is reserved for the top-level script function.
        for (index, name) in self.functions.keys().enumerate() {
            self.function_ids.insert(name.clone(), index + 1);
        }
    }

    fn collect_globals(&mut self, script: &Rc<CompiledFunction>) {
        let mut names = BTreeSet::new();
        let mut stack = vec![script.clone()];
        while let Some(function) = stack.pop() {
            for op in &function.chunk.code {
                if let OpCode::DefineGlobal(index) = op {
                    if let Some(Value::String(name)) = function.chunk.constants.get(*index) {
                        names.insert((**name).clone());
                    }
                }
            }
            for constant in &function.chunk.constants {
                if let Value::Function(nested) = constant {
                    stack.push(nested.clone());
                }
            }
        }

        for name in &names {
            if !self.functions.contains_key(name) {
                let next = self.data_globals.len();
                self.data_globals.insert(name.clone(), next);
            }
        }
    }

    fn function_symbol(&self, name: &str) -> Option<String> {
        if name == "<script>" {
            return Some("@fn.0".to_string());
        }
        self.function_ids.get(name).map(|id| format!("@fn.{id}"))
    }

    fn global_symbol(&self, name: &str) -> Option<String> {
        self.data_globals.get(name).map(|id| format!("@glob.{id}"))
    }

    fn string_symbol(&mut self, text: &str) -> String {
        if let Some(id) = self.strings.get(text) {
            return format!("@str.{id}");
        }
        let id = self.string_values.len();
        self.string_values.push(text.to_string());
        self.strings.insert(text.to_string(), id);
        format!("@str.{id}")
    }

    fn native_declarations() -> String {
        let mut declarations = String::new();
        let mut seen = std::collections::BTreeSet::new();
        for (_, symbol) in natives::NATIVE_FUNCTIONS {
            if seen.insert(*symbol) {
                let _ = writeln!(declarations, "declare void @{symbol}(ptr, ptr, i64)");
            }
        }
        declarations
    }

    fn assemble(&self) -> String {
        let mut module = String::new();
        module.push_str("; ModuleID = 'aurora'\n");
        module.push_str("source_filename = \"aurora\"\n");
        if let Some(target) = &self.target {
            let _ = writeln!(module, "target triple = \"{target}\"");
        }
        module.push('\n');
        module.push_str("%av = type { i32, i32, i64, double, ptr }\n\n");

        for (id, text) in self.string_values.iter().enumerate() {
            let mut bytes = String::new();
            for byte in text.as_bytes() {
                let _ = write!(bytes, "\\{byte:02X}");
            }
            bytes.push_str("\\00");
            let _ = writeln!(
                module,
                "@str.{id} = private unnamed_addr constant [{} x i8] c\"{bytes}\"",
                text.len() + 1
            );
        }
        if !self.string_values.is_empty() {
            module.push('\n');
        }

        for (name, id) in &self.data_globals {
            let _ = writeln!(
                module,
                "; global {name}\n@glob.{id} = global %av zeroinitializer"
            );
        }
        if !self.data_globals.is_empty() {
            module.push('\n');
        }

        module.push_str(CORE_DECLARATIONS);
        module.push('\n');
        module.push_str(&Self::native_declarations());
        module.push('\n');
        module.push_str(&self.bodies);

        module.push_str(
            "define i32 @main() {\nentry:\n  %ret = alloca %av\n  call void @av_nil(ptr %ret)\n  call void @fn.0(ptr %ret, ptr null)\n  ret i32 0\n}\n",
        );
        module
    }

    fn emit_function(
        &mut self,
        function: Rc<CompiledFunction>,
        id: usize,
    ) -> Result<String, CodegenError> {
        let emitter = Emitter::new(self, function, id);
        emitter.run()
    }
}

const CORE_DECLARATIONS: &str = "\
declare void @av_nil(ptr)
declare void @av_int(ptr, i64)
declare void @av_float(ptr, double)
declare void @av_bool(ptr, i32)
declare void @av_string(ptr, ptr)
declare void @av_ptr(ptr, ptr)
declare void @av_copy(ptr, ptr)
declare void @av_swap(ptr, ptr)
declare i32 @av_truthy(ptr)
declare void @av_print(ptr)
declare void @av_print_space()
declare void @av_print_newline()
declare void @av_add(ptr, ptr, ptr)
declare void @av_sub(ptr, ptr, ptr)
declare void @av_mul(ptr, ptr, ptr)
declare void @av_div(ptr, ptr, ptr)
declare void @av_mod(ptr, ptr, ptr)
declare void @av_pow(ptr, ptr, ptr)
declare void @av_neg(ptr, ptr)
declare void @av_bit_and(ptr, ptr, ptr)
declare void @av_bit_or(ptr, ptr, ptr)
declare void @av_bit_xor(ptr, ptr, ptr)
declare void @av_bit_not(ptr, ptr)
declare void @av_shl(ptr, ptr, ptr)
declare void @av_shr(ptr, ptr, ptr)
declare void @av_not(ptr, ptr)
declare void @av_equal(ptr, ptr, ptr)
declare void @av_not_equal(ptr, ptr, ptr)
declare void @av_greater(ptr, ptr, ptr)
declare void @av_greater_equal(ptr, ptr, ptr)
declare void @av_less(ptr, ptr, ptr)
declare void @av_less_equal(ptr, ptr, ptr)
declare ptr @av_alloc(i64)
declare void @av_free(ptr)
declare i64 @av_as_int(ptr)
declare ptr @av_as_ptr(ptr)
declare void @av_load_deref(ptr, ptr)
declare void @av_store_deref(ptr, ptr, ptr)
declare void @av_load8(ptr, ptr)
declare void @av_store8(ptr, ptr, ptr)
declare ptr @av_address_of(ptr)
declare i32 @av_is_nil(ptr)
declare void @av_cast_int(ptr, ptr)
declare void @av_cast_float(ptr, ptr)
declare void @av_cast_bool(ptr, ptr)
declare void @av_cast_string(ptr, ptr)
declare void @av_cast_ptr(ptr, ptr)
declare void @av_array_new(ptr, i64, ptr)
declare void @av_get_index(ptr, ptr, ptr)
declare void @av_set_index(ptr, ptr, ptr, ptr)
";

struct Emitter<'a> {
    module: &'a mut ModuleGen,
    function: Rc<CompiledFunction>,
    id: usize,
    out: String,
    allocas: String,
    temp: usize,
    depth: usize,
    terminated: bool,
}

impl<'a> Emitter<'a> {
    fn new(module: &'a mut ModuleGen, function: Rc<CompiledFunction>, id: usize) -> Self {
        Self {
            module,
            function,
            id,
            out: String::new(),
            allocas: String::new(),
            temp: 0,
            depth: 0,
            terminated: false,
        }
    }

    fn run(mut self) -> Result<String, CodegenError> {
        let (states, max_depth) = self.analyze()?;
        let slots = max_depth.max(self.function.arity + 1).max(1);

        for slot in 0..slots {
            let _ = writeln!(self.allocas, "  %st{slot} = alloca %av");
        }
        for slot in 0..slots {
            let _ = writeln!(self.allocas, "  call void @av_nil(ptr %st{slot})");
        }
        for param in 0..self.function.arity {
            let _ = writeln!(
                self.allocas,
                "  %arg{param} = getelementptr %av, ptr %args, i64 {param}"
            );
            let _ = writeln!(
                self.allocas,
                "  call void @av_copy(ptr %st{}, ptr %arg{param})",
                param + 1
            );
        }

        for (ip, state) in states.iter().enumerate() {
            if state.is_none() {
                continue;
            }
            match self.function.chunk.code.get(ip) {
                Some(OpCode::Call(arity)) if *arity > 0 => {
                    let _ = writeln!(self.allocas, "  %cargs{ip} = alloca [{arity} x %av]");
                }
                Some(OpCode::MakeArray(count)) if *count > 0 => {
                    let _ = writeln!(self.allocas, "  %arr{ip} = alloca [{count} x %av]");
                }
                _ => {}
            }
        }

        self.out.push_str(&self.allocas);
        self.out.push_str("  br label %L0\n");

        for (ip, state) in states.iter().enumerate() {
            let Some(state) = state else {
                continue;
            };
            let _ = writeln!(self.out, "L{ip}:");
            self.depth = state.depth();
            self.terminated = false;
            self.emit_instruction(ip, state)?;
            if !self.terminated {
                let _ = writeln!(self.out, "  br label %L{}", ip + 1);
            }
        }

        let end = self.function.chunk.code.len();
        let _ = writeln!(
            self.out,
            "L{end}:\n  call void @av_nil(ptr %ret)\n  ret void"
        );

        let symbol = if self.id == 0 {
            "@fn.0".to_string()
        } else {
            format!("@fn.{}", self.id)
        };
        let mut function = String::new();
        let _ = writeln!(
            function,
            "define void {symbol}(ptr %ret, ptr %args) {{\nentry:"
        );
        function.push_str(&self.out);
        function.push_str("}\n\n");
        Ok(function)
    }

    fn analyze(&self) -> Result<(Vec<Option<State>>, usize), CodegenError> {
        let count = self.function.chunk.code.len();
        let mut states: Vec<Option<State>> = vec![None; count];
        let mut meta = vec![None; self.function.arity + 1];
        if self.id != 0 {
            // Slot 0 holds the currently executing function, which is how the
            // bytecode compiler encodes direct recursion.
            meta[0] = Some(Known::Function(self.function.name.clone()));
        }
        let start = State { meta };
        let mut max_depth = start.depth();
        let mut queue = VecDeque::new();
        queue.push_back((0usize, start));

        while let Some((ip, state)) = queue.pop_front() {
            if ip >= count {
                continue;
            }
            let state = if let Some(existing) = &states[ip] {
                let joined = join_states(existing, &state, ip)?;
                if joined == *existing {
                    continue;
                }
                joined
            } else {
                state
            };
            states[ip] = Some(state.clone());

            let (after, successors) = self.apply_effect(ip, &state)?;
            max_depth = max_depth.max(after.depth());
            for successor in successors {
                queue.push_back((successor, after.clone()));
            }
        }

        Ok((states, max_depth))
    }

    fn apply_effect(&self, ip: usize, state: &State) -> Result<(State, Vec<usize>), CodegenError> {
        let mut next = state.clone();
        let mut successors = vec![ip + 1];
        let op = self
            .function
            .chunk
            .code
            .get(ip)
            .ok_or(CodegenError::StackUnderflow(ip))?;

        match op {
            OpCode::Constant(index) => {
                let known = match self.function.chunk.constants.get(*index) {
                    Some(Value::Function(function)) => Some(Known::Function(function.name.clone())),
                    _ => None,
                };
                next.push(known);
            }
            OpCode::Nil | OpCode::True | OpCode::False => next.push(None),
            OpCode::GetLocal(slot) => {
                let known = next.meta.get(*slot).cloned().flatten();
                next.push(known);
            }
            OpCode::Pop | OpCode::DefineGlobal(_) => {
                next.pop(ip)?;
            }
            OpCode::Dup => {
                let top = next
                    .meta
                    .last()
                    .cloned()
                    .ok_or(CodegenError::StackUnderflow(ip))?;
                next.push(top);
            }
            OpCode::Swap => {
                let depth = next.depth();
                if depth < 2 {
                    return Err(CodegenError::StackUnderflow(ip));
                }
                next.meta.swap(depth - 1, depth - 2);
            }
            OpCode::SetLocal(slot) => {
                if next.depth() == 0 {
                    return Err(CodegenError::StackUnderflow(ip));
                }
                let known = next.meta.last().cloned().flatten();
                if let Some(target) = next.meta.get_mut(*slot) {
                    *target = known;
                }
            }
            OpCode::GetGlobal(index) => {
                let name = self.constant_string(*index, ip)?;
                let known = if self.module.functions.contains_key(&name) {
                    Some(Known::Function(name))
                } else if self.module.data_globals.contains_key(&name) {
                    None
                } else if natives::is_supported(&name) {
                    Some(Known::Native(name))
                } else {
                    return Err(CodegenError::UnknownSymbol(name));
                };
                next.push(known);
            }
            OpCode::SetGlobal(index) => {
                let name = self.constant_string(*index, ip)?;
                if !self.module.functions.contains_key(&name)
                    && !self.module.data_globals.contains_key(&name)
                {
                    return Err(CodegenError::UnknownSymbol(name));
                }
            }
            OpCode::Add
            | OpCode::Sub
            | OpCode::Mul
            | OpCode::Div
            | OpCode::Mod
            | OpCode::Pow
            | OpCode::BitAnd
            | OpCode::BitOr
            | OpCode::BitXor
            | OpCode::Shl
            | OpCode::Shr
            | OpCode::Equal
            | OpCode::NotEqual
            | OpCode::Greater
            | OpCode::GreaterEqual
            | OpCode::Less
            | OpCode::LessEqual
            | OpCode::GetIndex
            | OpCode::StoreDeref
            | OpCode::Store8 => {
                pop_n(&mut next, 2, ip)?;
                next.push(None);
            }
            OpCode::Neg
            | OpCode::Not
            | OpCode::BitNot
            | OpCode::Alloc
            | OpCode::LoadDeref
            | OpCode::Load8
            | OpCode::AddressOf
            | OpCode::Cast(_) => {
                pop_n(&mut next, 1, ip)?;
                next.push(None);
            }
            OpCode::Jump(target) | OpCode::Loop(target) => {
                successors = vec![*target];
            }
            OpCode::JumpIfFalse(target)
            | OpCode::JumpIfTrue(target)
            | OpCode::JumpIfNotNil(target) => {
                next.pop(ip)?;
                successors = vec![ip + 1, *target];
            }
            OpCode::Call(arity) | OpCode::InvokeMethod { arity, .. } => {
                if next.depth() < arity + 1 {
                    return Err(CodegenError::StackUnderflow(ip));
                }
                let base = next.depth() - arity - 1;
                next.meta.truncate(base);
                next.push(None);
            }
            OpCode::Return => {
                let _ = next.meta.pop();
                successors.clear();
            }
            OpCode::MakeArray(count) => {
                pop_n(&mut next, *count, ip)?;
                next.push(None);
            }
            OpCode::SetIndex => {
                pop_n(&mut next, 3, ip)?;
                next.push(None);
            }
            OpCode::MakeStruct { .. } | OpCode::GetField(_) | OpCode::SetField(_) => {
                return Err(CodegenError::Unsupported(
                    "struct values are not yet supported by the native backend".to_string(),
                ));
            }
            OpCode::Free => {
                pop_n(&mut next, 1, ip)?;
            }
            OpCode::Print(arity) | OpCode::Println(arity) => {
                pop_n(&mut next, *arity, ip)?;
                next.push(None);
            }
        }

        Ok((next, successors))
    }

    fn constant_string(&self, index: usize, ip: usize) -> Result<String, CodegenError> {
        match self.function.chunk.constants.get(index) {
            Some(Value::String(name)) => Ok((**name).clone()),
            _ => Err(CodegenError::Unsupported(format!(
                "expected a name constant at instruction {ip}"
            ))),
        }
    }

    fn emit_instruction(&mut self, ip: usize, state: &State) -> Result<(), CodegenError> {
        let op = self
            .function
            .chunk
            .code
            .get(ip)
            .cloned()
            .ok_or(CodegenError::StackUnderflow(ip))?;
        let is_true = matches!(op, OpCode::True);
        let is_println = matches!(op, OpCode::Println(_));

        match op {
            OpCode::Constant(index) => self.emit_constant(ip, index)?,
            OpCode::Nil => {
                let slot = Self::st(self.depth);
                self.emit(&format!("  call void @av_nil(ptr {slot})"));
                self.depth += 1;
            }
            OpCode::True | OpCode::False => {
                let flag = i32::from(is_true);
                let slot = Self::st(self.depth);
                self.emit(&format!("  call void @av_bool(ptr {slot}, i32 {flag})"));
                self.depth += 1;
            }
            OpCode::Pop => {
                self.depth = self.depth.saturating_sub(1);
            }
            OpCode::Dup => {
                let src = Self::st(self.depth - 1);
                let dst = Self::st(self.depth);
                self.emit(&format!("  call void @av_copy(ptr {dst}, ptr {src})"));
                self.depth += 1;
            }
            OpCode::Swap => {
                let left = Self::st(self.depth - 1);
                let right = Self::st(self.depth - 2);
                self.emit(&format!("  call void @av_swap(ptr {left}, ptr {right})"));
            }
            OpCode::GetLocal(slot) => {
                let src = Self::st(slot);
                let dst = Self::st(self.depth);
                self.emit(&format!("  call void @av_copy(ptr {dst}, ptr {src})"));
                self.depth += 1;
            }
            OpCode::SetLocal(slot) => {
                let src = Self::st(self.depth - 1);
                let dst = Self::st(slot);
                self.emit(&format!("  call void @av_copy(ptr {dst}, ptr {src})"));
            }
            OpCode::DefineGlobal(index) => self.emit_define_global(ip, index)?,
            OpCode::GetGlobal(index) => self.emit_get_global(ip, index)?,
            OpCode::SetGlobal(index) => self.emit_set_global(ip, index)?,
            OpCode::Add => self.emit_binary("av_add"),
            OpCode::Sub => self.emit_binary("av_sub"),
            OpCode::Mul => self.emit_binary("av_mul"),
            OpCode::Div => self.emit_binary("av_div"),
            OpCode::Mod => self.emit_binary("av_mod"),
            OpCode::Pow => self.emit_binary("av_pow"),
            OpCode::BitAnd => self.emit_binary("av_bit_and"),
            OpCode::BitOr => self.emit_binary("av_bit_or"),
            OpCode::BitXor => self.emit_binary("av_bit_xor"),
            OpCode::Shl => self.emit_binary("av_shl"),
            OpCode::Shr => self.emit_binary("av_shr"),
            OpCode::Equal => self.emit_binary("av_equal"),
            OpCode::NotEqual => self.emit_binary("av_not_equal"),
            OpCode::Greater => self.emit_binary("av_greater"),
            OpCode::GreaterEqual => self.emit_binary("av_greater_equal"),
            OpCode::Less => self.emit_binary("av_less"),
            OpCode::LessEqual => self.emit_binary("av_less_equal"),
            OpCode::Neg => self.emit_unary("av_neg"),
            OpCode::Not => self.emit_unary("av_not"),
            OpCode::BitNot => self.emit_unary("av_bit_not"),
            OpCode::Jump(target) | OpCode::Loop(target) => {
                self.emit(&format!("  br label %L{target}"));
                self.terminated = true;
            }
            OpCode::JumpIfFalse(target) => self.emit_conditional(ip, target, false),
            OpCode::JumpIfTrue(target) => self.emit_conditional(ip, target, true),
            OpCode::JumpIfNotNil(target) => self.emit_jump_if_not_nil(ip, target),
            OpCode::Call(arity) => self.emit_call(ip, arity, state)?,
            OpCode::InvokeMethod { .. } => {
                return Err(CodegenError::Unsupported(
                    "method calls are not yet supported by the native backend".to_string(),
                ))
            }
            OpCode::Return => {
                if self.depth > 0 {
                    let value = Self::st(self.depth - 1);
                    self.emit(&format!("  call void @av_copy(ptr %ret, ptr {value})"));
                } else {
                    self.emit("  call void @av_nil(ptr %ret)");
                }
                self.emit("  ret void");
                self.terminated = true;
            }
            OpCode::MakeArray(count) => self.emit_make_array(ip, count),
            OpCode::GetIndex => {
                let base = self.depth - 2;
                let target = Self::st(base);
                let index = Self::st(base + 1);
                self.emit(&format!(
                    "  call void @av_get_index(ptr {target}, ptr {target}, ptr {index})"
                ));
                self.depth -= 1;
            }
            OpCode::SetIndex => {
                let base = self.depth - 3;
                let target = Self::st(base);
                let index = Self::st(base + 1);
                let value = Self::st(base + 2);
                self.emit(&format!(
                    "  call void @av_set_index(ptr {target}, ptr {target}, ptr {index}, ptr {value})"
                ));
                self.depth -= 2;
            }
            OpCode::MakeStruct { .. } | OpCode::GetField(_) | OpCode::SetField(_) => {
                return Err(CodegenError::Unsupported(
                    "struct values are not yet supported by the native backend".to_string(),
                ))
            }
            OpCode::Alloc => {
                let slot = Self::st(self.depth - 1);
                let size = self.new_temp();
                self.emit(&format!("  {size} = call i64 @av_as_int(ptr {slot})"));
                let pointer = self.new_temp();
                self.emit(&format!("  {pointer} = call ptr @av_alloc(i64 {size})"));
                self.emit(&format!("  call void @av_ptr(ptr {slot}, ptr {pointer})"));
            }
            OpCode::Free => {
                let slot = Self::st(self.depth - 1);
                let pointer = self.new_temp();
                self.emit(&format!("  {pointer} = call ptr @av_as_ptr(ptr {slot})"));
                self.emit(&format!("  call void @av_free(ptr {pointer})"));
                self.depth -= 1;
            }
            OpCode::LoadDeref => {
                let slot = Self::st(self.depth - 1);
                let pointer = self.new_temp();
                self.emit(&format!("  {pointer} = call ptr @av_as_ptr(ptr {slot})"));
                self.emit(&format!(
                    "  call void @av_load_deref(ptr {slot}, ptr {pointer})"
                ));
            }
            OpCode::StoreDeref => {
                let base = self.depth - 2;
                let pointer = self.new_temp();
                let target = Self::st(base);
                self.emit(&format!("  {pointer} = call ptr @av_as_ptr(ptr {target})"));
                let value = Self::st(base + 1);
                self.emit(&format!(
                    "  call void @av_store_deref(ptr {target}, ptr {pointer}, ptr {value})"
                ));
                self.depth -= 1;
            }
            OpCode::Load8 => {
                let slot = Self::st(self.depth - 1);
                let pointer = self.new_temp();
                self.emit(&format!("  {pointer} = call ptr @av_as_ptr(ptr {slot})"));
                self.emit(&format!("  call void @av_load8(ptr {slot}, ptr {pointer})"));
            }
            OpCode::Store8 => {
                let base = self.depth - 2;
                let pointer = self.new_temp();
                let target = Self::st(base);
                self.emit(&format!("  {pointer} = call ptr @av_as_ptr(ptr {target})"));
                let value = Self::st(base + 1);
                self.emit(&format!(
                    "  call void @av_store8(ptr {target}, ptr {pointer}, ptr {value})"
                ));
                self.depth -= 1;
            }
            OpCode::AddressOf => {
                let slot = Self::st(self.depth - 1);
                let pointer = self.new_temp();
                self.emit(&format!(
                    "  {pointer} = call ptr @av_address_of(ptr {slot})"
                ));
                self.emit(&format!("  call void @av_ptr(ptr {slot}, ptr {pointer})"));
            }
            OpCode::Cast(kind) => self.emit_cast(kind),
            OpCode::Print(arity) | OpCode::Println(arity) => {
                self.emit_print(arity, is_println);
            }
        }

        Ok(())
    }

    fn emit_constant(&mut self, ip: usize, index: usize) -> Result<(), CodegenError> {
        let slot = Self::st(self.depth);
        let constant = self
            .function
            .chunk
            .constants
            .get(index)
            .cloned()
            .ok_or_else(|| CodegenError::Unsupported(format!("missing constant #{index}")))?;

        match constant {
            Value::Nil | Value::Function(_) => {
                self.emit(&format!("  call void @av_nil(ptr {slot})"));
            }
            Value::Bool(value) => self.emit(&format!(
                "  call void @av_bool(ptr {slot}, i32 {})",
                i32::from(value)
            )),
            Value::Int(value) => {
                self.emit(&format!("  call void @av_int(ptr {slot}, i64 {value})"));
            }
            Value::Float(value) => self.emit(&format!(
                "  call void @av_float(ptr {slot}, double {})",
                format_float(value)
            )),
            Value::String(text) => {
                let symbol = self.module.string_symbol(&text);
                self.emit(&format!("  call void @av_string(ptr {slot}, ptr {symbol})"));
            }
            other => {
                return Err(CodegenError::Unsupported(format!(
                    "constant of type {} at instruction {ip}",
                    other.type_name()
                )))
            }
        }

        self.depth += 1;
        Ok(())
    }

    fn emit_define_global(&mut self, ip: usize, index: usize) -> Result<(), CodegenError> {
        let name = self.constant_string(index, ip)?;
        if !self.module.functions.contains_key(&name) {
            let global = self
                .module
                .global_symbol(&name)
                .ok_or(CodegenError::UnknownSymbol(name))?;
            let value = Self::st(self.depth - 1);
            self.emit(&format!("  call void @av_copy(ptr {global}, ptr {value})"));
        }
        self.depth -= 1;
        Ok(())
    }

    fn emit_get_global(&mut self, ip: usize, index: usize) -> Result<(), CodegenError> {
        let name = self.constant_string(index, ip)?;
        let slot = Self::st(self.depth);
        if self.module.functions.contains_key(&name) || natives::is_supported(&name) {
            self.emit(&format!("  call void @av_nil(ptr {slot})"));
        } else if let Some(global) = self.module.global_symbol(&name) {
            self.emit(&format!("  call void @av_copy(ptr {slot}, ptr {global})"));
        } else {
            return Err(CodegenError::UnknownSymbol(name));
        }
        self.depth += 1;
        Ok(())
    }

    fn emit_set_global(&mut self, ip: usize, index: usize) -> Result<(), CodegenError> {
        let name = self.constant_string(index, ip)?;
        if let Some(global) = self.module.global_symbol(&name) {
            let value = Self::st(self.depth - 1);
            self.emit(&format!("  call void @av_copy(ptr {global}, ptr {value})"));
        } else if !self.module.functions.contains_key(&name) {
            return Err(CodegenError::UnknownSymbol(name));
        }
        Ok(())
    }

    fn emit_binary(&mut self, helper: &str) {
        let base = self.depth - 2;
        let out = Self::st(base);
        let left = Self::st(base);
        let right = Self::st(base + 1);
        self.emit(&format!(
            "  call void @{helper}(ptr {out}, ptr {left}, ptr {right})"
        ));
        self.depth -= 1;
    }

    fn emit_unary(&mut self, helper: &str) {
        let slot = Self::st(self.depth - 1);
        self.emit(&format!("  call void @{helper}(ptr {slot}, ptr {slot})"));
    }

    fn emit_conditional(&mut self, ip: usize, target: usize, jump_on_true: bool) {
        let slot = Self::st(self.depth - 1);
        let flag = self.new_temp();
        let condition = self.new_temp();
        self.emit(&format!("  {flag} = call i32 @av_truthy(ptr {slot})"));
        self.emit(&format!("  {condition} = icmp ne i32 {flag}, 0"));
        if jump_on_true {
            self.emit(&format!(
                "  br i1 {condition}, label %L{target}, label %L{}",
                ip + 1
            ));
        } else {
            self.emit(&format!(
                "  br i1 {condition}, label %L{}, label %L{target}",
                ip + 1
            ));
        }
        self.terminated = true;
        self.depth -= 1;
    }

    fn emit_jump_if_not_nil(&mut self, ip: usize, target: usize) {
        let slot = Self::st(self.depth - 1);
        let flag = self.new_temp();
        let condition = self.new_temp();
        self.emit(&format!("  {flag} = call i32 @av_is_nil(ptr {slot})"));
        self.emit(&format!("  {condition} = icmp eq i32 {flag}, 0"));
        self.emit(&format!(
            "  br i1 {condition}, label %L{target}, label %L{}",
            ip + 1
        ));
        self.terminated = true;
        self.depth -= 1;
    }

    fn emit_cast(&mut self, kind: CastKind) {
        let helper = match kind {
            CastKind::Int => "av_cast_int",
            CastKind::Float => "av_cast_float",
            CastKind::Bool => "av_cast_bool",
            CastKind::String => "av_cast_string",
            CastKind::Pointer => "av_cast_ptr",
        };
        let slot = Self::st(self.depth - 1);
        self.emit(&format!("  call void @{helper}(ptr {slot}, ptr {slot})"));
    }

    fn emit_call(&mut self, ip: usize, arity: usize, state: &State) -> Result<(), CodegenError> {
        let base = self
            .depth
            .checked_sub(arity + 1)
            .ok_or(CodegenError::StackUnderflow(ip))?;
        let callee = state
            .meta
            .get(base)
            .cloned()
            .flatten()
            .ok_or(CodegenError::IndirectCall)?;

        if arity > 0 {
            let cargs = format!("%cargs{ip}");
            for offset in 0..arity {
                let source = Self::st(base + 1 + offset);
                let destination = self.new_temp();
                self.emit(&format!(
                    "  {destination} = getelementptr %av, ptr {cargs}, i64 {offset}"
                ));
                self.emit(&format!(
                    "  call void @av_copy(ptr {destination}, ptr {source})"
                ));
            }
        }
        let args = if arity > 0 {
            format!("%cargs{ip}")
        } else {
            "null".to_string()
        };
        let result = Self::st(base);

        match callee {
            Known::Function(name) => {
                let symbol = self
                    .module
                    .function_symbol(&name)
                    .ok_or(CodegenError::UnknownSymbol(name.clone()))?;
                self.emit(&format!("  call void {symbol}(ptr {result}, ptr {args})"));
            }
            Known::Native(name) => {
                let symbol =
                    natives::symbol(&name).ok_or(CodegenError::UnknownSymbol(name.clone()))?;
                self.emit(&format!(
                    "  call void @{symbol}(ptr {result}, ptr {args}, i64 {arity})"
                ));
            }
        }

        self.depth = base + 1;
        Ok(())
    }

    fn emit_make_array(&mut self, ip: usize, count: usize) {
        let base = self.depth - count;
        if count > 0 {
            let array = format!("%arr{ip}");
            for offset in 0..count {
                let source = Self::st(base + offset);
                let destination = self.new_temp();
                self.emit(&format!(
                    "  {destination} = getelementptr %av, ptr {array}, i64 {offset}"
                ));
                self.emit(&format!(
                    "  call void @av_copy(ptr {destination}, ptr {source})"
                ));
            }
            let out = Self::st(base);
            self.emit(&format!(
                "  call void @av_array_new(ptr {out}, i64 {count}, ptr {array})"
            ));
        } else {
            let out = Self::st(base);
            self.emit(&format!(
                "  call void @av_array_new(ptr {out}, i64 0, ptr null)"
            ));
        }
        self.depth = base + 1;
    }

    fn emit_print(&mut self, arity: usize, newline: bool) {
        let base = self.depth - arity;
        for offset in 0..arity {
            if offset > 0 {
                self.emit("  call void @av_print_space()");
            }
            let value = Self::st(base + offset);
            self.emit(&format!("  call void @av_print(ptr {value})"));
        }
        if newline {
            self.emit("  call void @av_print_newline()");
        }
        let out = Self::st(base);
        self.emit(&format!("  call void @av_nil(ptr {out})"));
        self.depth = base + 1;
    }

    fn st(slot: usize) -> String {
        format!("%st{slot}")
    }

    fn new_temp(&mut self) -> String {
        let temp = format!("%t{}", self.temp);
        self.temp += 1;
        temp
    }

    fn emit(&mut self, line: &str) {
        self.out.push_str(line);
        self.out.push('\n');
    }
}

fn pop_n(state: &mut State, count: usize, ip: usize) -> Result<(), CodegenError> {
    for _ in 0..count {
        state.pop(ip)?;
    }
    Ok(())
}

fn join_states(left: &State, right: &State, ip: usize) -> Result<State, CodegenError> {
    if left.depth() != right.depth() {
        return Err(CodegenError::InconsistentStack(ip));
    }
    let meta = left
        .meta
        .iter()
        .zip(&right.meta)
        .map(|(a, b)| if a == b { a.clone() } else { None })
        .collect();
    Ok(State { meta })
}

fn format_float(value: f64) -> String {
    if value.is_nan() {
        "0x7FF8000000000000".to_string()
    } else if value.is_infinite() {
        if value.is_sign_negative() {
            "0xFFF0000000000000".to_string()
        } else {
            "0x7FF0000000000000".to_string()
        }
    } else {
        format!("{value:.17e}")
    }
}
