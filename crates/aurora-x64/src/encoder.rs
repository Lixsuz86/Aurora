//! Minimal x86-64 instruction encoder and object image builder.
//!
//! The function emitter and its backend-local optimiser produce a small,
//! well-defined subset of Intel-syntax assembly. This module parses that
//! subset and encodes the instructions directly to x86-64 machine code,
//! resolving same-section labels and recording relocations for external or
//! cross-section targets. The resulting [`crate::coff::ObjectArtifact`] is
//! written as a Windows x64 COFF object without invoking an external
//! assembler.

use crate::X64Error;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SectionId {
    Text,
    RData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelocKind {
    Rel32,
}

#[derive(Debug, Clone)]
pub(crate) struct Relocation {
    pub section: SectionId,
    pub offset: u32,
    pub symbol: String,
    pub kind: RelocKind,
}

#[derive(Debug, Clone)]
pub(crate) struct SymbolDef {
    pub name: String,
    pub section: Option<SectionId>,
    pub offset: u32,
    pub is_global: bool,
    pub is_function: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ObjectArtifact {
    pub text: Vec<u8>,
    pub rdata: Vec<u8>,
    pub relocations: Vec<Relocation>,
    pub symbols: Vec<SymbolDef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Gpr {
    code: u8,
    width: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reg {
    Gpr(Gpr),
    Xmm(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MemBase {
    Gpr(u8),
    Rip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Mem {
    width: Option<u8>,
    base: MemBase,
    disp: i64,
    symbol: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Operand {
    Reg(Reg),
    Imm(u64),
    Mem(Mem),
}

impl Operand {
    fn as_reg(&self) -> Option<Reg> {
        match self {
            Operand::Reg(reg) => Some(*reg),
            _ => None,
        }
    }

    fn as_mem(&self) -> Option<&Mem> {
        match self {
            Operand::Mem(mem) => Some(mem),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct Fixup {
    offset: usize,
    target: String,
}

#[derive(Debug, Default)]
struct Code {
    bytes: Vec<u8>,
    fixups: Vec<Fixup>,
}

impl Code {
    fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, byte: u8) {
        self.bytes.push(byte);
    }

    fn extend(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn fixup(&mut self, target: String) {
        let offset = self.bytes.len();
        self.bytes.extend_from_slice(&[0, 0, 0, 0]);
        self.fixups.push(Fixup { offset, target });
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct RmTailInfo {
    rex_r: bool,
    rex_x: bool,
    rex_b: bool,
}

const GPR64: [&str; 16] = [
    "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13",
    "r14", "r15",
];
const GPR32: [&str; 16] = [
    "eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi", "r8d", "r9d", "r10d", "r11d", "r12d",
    "r13d", "r14d", "r15d",
];
const GPR16: [&str; 16] = [
    "ax", "cx", "dx", "bx", "sp", "bp", "si", "di", "r8w", "r9w", "r10w", "r11w", "r12w", "r13w",
    "r14w", "r15w",
];
const GPR8: [&str; 16] = [
    "al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil", "r8b", "r9b", "r10b", "r11b", "r12b",
    "r13b", "r14b", "r15b",
];

fn parse_gpr(name: &str) -> Option<Gpr> {
    let lowered = name.trim().to_ascii_lowercase();
    for (width, table) in [(8u8, &GPR64), (4, &GPR32), (2, &GPR16), (1, &GPR8)] {
        if let Some(code) = table.iter().position(|candidate| *candidate == lowered) {
            return Some(Gpr {
                code: code as u8,
                width,
            });
        }
    }
    None
}

fn parse_register(name: &str) -> Option<Reg> {
    if let Some(gpr) = parse_gpr(name) {
        return Some(Reg::Gpr(gpr));
    }
    let lowered = name.trim().to_ascii_lowercase();
    let index = lowered.strip_prefix("xmm")?;
    let code = index.parse::<u8>().ok()?;
    if code < 16 && index == code.to_string() {
        Some(Reg::Xmm(code))
    } else {
        None
    }
}

fn parse_u64_literal(text: &str) -> Result<u64, String> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|_| format!("invalid hex literal `{text}`"))
    } else {
        text.parse::<u64>()
            .map_err(|_| format!("invalid integer literal `{text}`"))
    }
}

fn parse_immediate(text: &str) -> Result<u64, String> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('-') {
        let magnitude = parse_u64_literal(rest)?;
        Ok(magnitude.wrapping_neg())
    } else if let Some(rest) = text.strip_prefix('+') {
        parse_u64_literal(rest)
    } else {
        parse_u64_literal(text)
    }
}

fn parse_memory(text: &str) -> Result<Mem, String> {
    let mut rest = text.trim();
    let width = if let Some(after) = rest.strip_prefix("byte ptr ") {
        rest = after.trim();
        Some(1)
    } else if let Some(after) = rest.strip_prefix("word ptr ") {
        rest = after.trim();
        Some(2)
    } else if let Some(after) = rest.strip_prefix("dword ptr ") {
        rest = after.trim();
        Some(4)
    } else if let Some(after) = rest.strip_prefix("qword ptr ") {
        rest = after.trim();
        Some(8)
    } else {
        None
    };

    if !rest.starts_with('[') || !rest.ends_with(']') {
        return Err(format!("invalid memory operand `{text}`"));
    }
    let inside = rest[1..rest.len() - 1].trim();
    let lowered = inside.to_ascii_lowercase();
    if lowered.starts_with("rip") {
        let after = inside[3..].trim();
        let symbol = after
            .strip_prefix('+')
            .map(str::trim)
            .filter(|symbol| !symbol.is_empty())
            .ok_or_else(|| format!("invalid RIP-relative operand `{text}`"))?;
        return Ok(Mem {
            width,
            base: MemBase::Rip,
            disp: 0,
            symbol: Some(symbol.to_string()),
        });
    }

    let mut pieces = inside.split_whitespace();
    let base_name = pieces
        .next()
        .ok_or_else(|| format!("missing base register in `{text}`"))?;
    let base = parse_gpr(base_name)
        .filter(|gpr| gpr.width == 8)
        .ok_or_else(|| format!("invalid base register in `{text}`"))?;
    let remainder: String = pieces.collect::<Vec<_>>().join("");
    let disp = if remainder.is_empty() {
        0
    } else if let Some(offset) = remainder.strip_prefix('+') {
        let value = parse_u64_literal(offset)?;
        i64::try_from(value).map_err(|_| format!("displacement out of range in `{text}`"))?
    } else if let Some(offset) = remainder.strip_prefix('-') {
        let value = parse_u64_literal(offset)?;
        let value =
            i64::try_from(value).map_err(|_| format!("displacement out of range in `{text}`"))?;
        -value
    } else {
        return Err(format!("invalid address expression `{text}`"));
    };

    Ok(Mem {
        width,
        base: MemBase::Gpr(base.code),
        disp,
        symbol: None,
    })
}

fn parse_operand(text: &str) -> Result<Operand, String> {
    let trimmed = text.trim();
    if trimmed.contains('[') || trimmed.ends_with(" ptr") || trimmed.contains("ptr [") {
        return parse_memory(trimmed).map(Operand::Mem);
    }
    if let Some(register) = parse_register(trimmed) {
        return Ok(Operand::Reg(register));
    }
    if trimmed
        .chars()
        .next()
        .is_some_and(|c| c == '-' || c == '+' || c.is_ascii_digit())
    {
        return parse_immediate(trimmed).map(Operand::Imm);
    }
    Err(format!("unrecognized operand `{text}`"))
}

fn gpr_operand(reg: Reg) -> Option<Gpr> {
    match reg {
        Reg::Gpr(gpr) => Some(gpr),
        Reg::Xmm(_) => None,
    }
}

fn operand_gpr(op: &Operand) -> Option<Gpr> {
    op.as_reg().and_then(gpr_operand)
}

fn operand_xmm(op: &Operand) -> Option<u8> {
    match op.as_reg() {
        Some(Reg::Xmm(code)) => Some(code),
        _ => None,
    }
}

fn build_rex(w: bool, info: RmTailInfo, force: bool) -> Option<u8> {
    let mut rex = 0x40;
    if w {
        rex |= 0x08;
    }
    if info.rex_r {
        rex |= 0x04;
    }
    if info.rex_x {
        rex |= 0x02;
    }
    if info.rex_b {
        rex |= 0x01;
    }
    if rex == 0x40 && !force {
        None
    } else {
        Some(rex)
    }
}

fn byte_reg_requires_rex(gpr: Gpr) -> bool {
    gpr.width == 1 && (4..8).contains(&gpr.code)
}

fn assemble(
    prefix: Option<u8>,
    rex_w: bool,
    force_rex: bool,
    opcode: &[u8],
    tail: Code,
    info: RmTailInfo,
    suffix: &[u8],
) -> Code {
    let mut code = Code::new();
    if let Some(prefix) = prefix {
        code.push(prefix);
    }
    if let Some(rex) = build_rex(rex_w, info, force_rex) {
        code.push(rex);
    }
    code.extend(opcode);
    let base = code.bytes.len();
    code.extend(&tail.bytes);
    for fixup in tail.fixups {
        code.fixups.push(Fixup {
            offset: base + fixup.offset,
            target: fixup.target,
        });
    }
    code.extend(suffix);
    code
}

fn encode_modrm(tail: &mut Code, reg_code: u8, rm: &Operand) -> Result<RmTailInfo, String> {
    let mut info = RmTailInfo {
        rex_r: reg_code >= 8,
        rex_x: false,
        rex_b: false,
    };
    match rm {
        Operand::Reg(register) => {
            let rm_code = match register {
                Reg::Gpr(gpr) => {
                    if gpr.width == 1 && (4..8).contains(&gpr.code) {
                        // The caller forces REX through `force_rex`.
                    }
                    gpr.code
                }
                Reg::Xmm(code) => *code,
            };
            info.rex_b = rm_code >= 8;
            tail.push(0xC0 | ((reg_code & 0x07) << 3) | (rm_code & 0x07));
            Ok(info)
        }
        Operand::Mem(mem) => {
            let reg_bits = (reg_code & 0x07) << 3;
            match &mem.base {
                MemBase::Rip => {
                    let symbol = mem
                        .symbol
                        .clone()
                        .ok_or_else(|| "RIP-relative memory operand has no symbol".to_string())?;
                    tail.push(reg_bits | 0x05);
                    tail.fixup(symbol);
                }
                MemBase::Gpr(base) => {
                    info.rex_b = *base >= 8;
                    let base_bits = base & 0x07;
                    let needs_sib = base_bits == 4;
                    let disp = mem.disp;
                    let mod_bits = if disp == 0 && base_bits != 5 {
                        0x00
                    } else if (-128..=127).contains(&disp) {
                        0x01
                    } else {
                        0x02
                    };
                    tail.push((mod_bits << 6) | reg_bits | base_bits);
                    if needs_sib {
                        tail.push(0x24);
                    }
                    match mod_bits {
                        0x00 => {}
                        0x01 => tail.push(disp as i8 as u8),
                        _ => {
                            let disp = i32::try_from(disp)
                                .map_err(|_| format!("displacement {disp} exceeds 32 bits"))?;
                            tail.extend(&disp.to_le_bytes());
                        }
                    }
                }
            }
            Ok(info)
        }
        Operand::Imm(_) => Err("immediate cannot be encoded as a ModRM target".to_string()),
    }
}

fn operand_width(operands: &[Operand], mem_width: Option<u8>) -> Result<u8, String> {
    if let Some(gpr) = operands.iter().find_map(operand_gpr) {
        return Ok(gpr.width);
    }
    if let Some(mem) = operands.iter().find_map(|operand| operand.as_mem()) {
        if let Some(width) = mem.width {
            return Ok(width);
        }
    }
    if let Some(width) = mem_width {
        return Ok(width);
    }
    Err("cannot determine operand width".to_string())
}

fn opcode_binary_rm_r(width: u8, base: u8) -> u8 {
    if width == 1 {
        base
    } else {
        base + 1
    }
}

fn operand_size_prefix(width: u8) -> Option<u8> {
    if width == 2 {
        Some(0x66)
    } else {
        None
    }
}

fn encode_immediate_for_width(value: u64, width: u8) -> Result<Vec<u8>, String> {
    match width {
        1 => Ok(vec![value as u8]),
        2 => Ok((value as u16).to_le_bytes().to_vec()),
        4 => Ok((value as u32).to_le_bytes().to_vec()),
        8 => {
            let as_i64 = value as i64;
            let low = as_i64 as i32;
            if i64::from(low) != as_i64 {
                return Err(format!(
                    "64-bit immediate 0x{value:016x} does not fit a sign-extended imm32"
                ));
            }
            Ok(low.to_le_bytes().to_vec())
        }
        other => Err(format!("unsupported immediate width {other}")),
    }
}

fn encode_binary_alu(mnemonic: &str, operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err(format!("`{mnemonic}` expects two operands"));
    }
    let base = match mnemonic {
        "add" => 0x00,
        "or" => 0x08,
        "and" => 0x20,
        "sub" => 0x28,
        "xor" => 0x30,
        "cmp" => 0x38,
        _ => unreachable!("caller only passes ALU mnemonics"),
    };
    let digit = match mnemonic {
        "add" => 0,
        "or" => 1,
        "and" => 4,
        "sub" => 5,
        "xor" => 6,
        "cmp" => 7,
        _ => unreachable!(),
    };
    let width = operand_width(operands, None)?;
    let rex_w = width == 8;
    let prefix = operand_size_prefix(width);
    let force_rex = operands
        .iter()
        .any(|operand| operand_gpr(operand).is_some_and(byte_reg_requires_rex));

    match (&operands[0], &operands[1]) {
        (Operand::Imm(_), _) => Err(format!("`{mnemonic}` cannot have an immediate destination")),
        (destination, Operand::Imm(value)) => {
            let mut tail = Code::new();
            let info = encode_modrm(&mut tail, digit, destination)?;
            let fits_imm8 = match width {
                2 => {
                    let extended = *value as u16 as i16;
                    (-128..=127).contains(&extended)
                }
                4 => {
                    let extended = *value as u32 as i32;
                    (-128..=127).contains(&extended)
                }
                8 => {
                    let extended = *value as i64;
                    (-128..=127).contains(&extended)
                }
                _ => false,
            };
            if width != 1 && fits_imm8 {
                let immediate = (*value as i64 as i8) as u8;
                return Ok(assemble(
                    prefix,
                    rex_w,
                    force_rex,
                    &[0x83],
                    tail,
                    info,
                    &[immediate],
                ));
            }
            let opcode = if width == 1 { 0x80 } else { 0x81 };
            let immediate = encode_immediate_for_width(*value, width)?;
            Ok(assemble(
                prefix,
                rex_w,
                force_rex,
                &[opcode],
                tail,
                info,
                &immediate,
            ))
        }
        (destination, source @ Operand::Reg(_)) => {
            let source_code = match source
                .as_reg()
                .ok_or_else(|| "expected source register".to_string())?
            {
                Reg::Gpr(gpr) => gpr.code,
                Reg::Xmm(_) => return Err(format!("`{mnemonic}` does not accept XMM operands")),
            };
            let mut tail = Code::new();
            let info = encode_modrm(&mut tail, source_code, destination)?;
            let opcode = opcode_binary_rm_r(width, base);
            Ok(assemble(
                prefix,
                rex_w,
                force_rex,
                &[opcode],
                tail,
                info,
                &[],
            ))
        }
        (Operand::Reg(destination_reg), Operand::Mem(_)) => {
            let destination_code = match *destination_reg {
                Reg::Gpr(gpr) => gpr.code,
                Reg::Xmm(_) => return Err(format!("`{mnemonic}` does not accept XMM operands")),
            };
            let mut tail = Code::new();
            let info = encode_modrm(&mut tail, destination_code, &operands[1])?;
            let opcode = opcode_binary_rm_r(width, base) + 2;
            Ok(assemble(
                prefix,
                rex_w,
                force_rex,
                &[opcode],
                tail,
                info,
                &[],
            ))
        }
        _ => Err(format!("unsupported `{mnemonic}` operand combination")),
    }
}

fn encode_modrm_instruction(
    prefix: Option<u8>,
    rex_w: bool,
    force_rex: bool,
    opcode: &[u8],
    reg_code: u8,
    rm: &Operand,
    suffix: &[u8],
) -> Result<Code, String> {
    let mut tail = Code::new();
    let info = encode_modrm(&mut tail, reg_code, rm)?;
    Ok(assemble(
        prefix, rex_w, force_rex, opcode, tail, info, suffix,
    ))
}

fn encode_mov(operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err("`mov` expects two operands".to_string());
    }
    let destination = &operands[0];
    let source = &operands[1];
    if let Operand::Reg(destination_reg) = destination {
        if let Some(gpr) = gpr_operand(*destination_reg) {
            if let Operand::Imm(value) = source {
                let rex_w = gpr.width == 8;
                let opcode = match gpr.width {
                    1 => 0xB0 + (gpr.code & 0x07),
                    2 | 4 | 8 => 0xB8 + (gpr.code & 0x07),
                    other => return Err(format!("unsupported mov register width {other}")),
                };
                let force_rex = byte_reg_requires_rex(gpr) || gpr.code >= 8;
                // The low three bits of the opcode select the register; the
                // REX.B bit must not be applied twice. Emit the extended
                // register opcode through the low bits only, with REX.B set
                // for r8-r15.
                let mut code = Code::new();
                let prefix = operand_size_prefix(gpr.width);
                if let Some(prefix) = prefix {
                    code.push(prefix);
                }
                let rex = build_rex(
                    rex_w,
                    RmTailInfo {
                        rex_b: gpr.code >= 8,
                        ..RmTailInfo::default()
                    },
                    force_rex,
                );
                if let Some(rex) = rex {
                    code.push(rex);
                }
                code.push(opcode);
                match gpr.width {
                    1 => code.push(*value as u8),
                    2 => code.extend(&(*value as u16).to_le_bytes()),
                    4 => code.extend(&(*value as u32).to_le_bytes()),
                    8 => code.extend(&value.to_le_bytes()),
                    _ => unreachable!(),
                }
                return Ok(code);
            }
        }
    }

    let width = operand_width(operands, None)?;
    let rex_w = width == 8;
    let prefix = operand_size_prefix(width);
    let force_rex = operands
        .iter()
        .any(|operand| operand_gpr(operand).is_some_and(byte_reg_requires_rex));

    match (destination, source) {
        (Operand::Reg(destination_reg), Operand::Reg(source_reg)) => {
            let (dest_code, src_code) = (
                match destination_reg {
                    Reg::Gpr(gpr) => gpr.code,
                    Reg::Xmm(_) => return Err("`mov` XMM register needs a width suffix".into()),
                },
                match source_reg {
                    Reg::Gpr(gpr) => gpr.code,
                    Reg::Xmm(_) => return Err("`mov` XMM register needs a width suffix".into()),
                },
            );
            let opcode = if width == 1 { 0x88 } else { 0x89 };
            encode_modrm_instruction(
                prefix,
                rex_w,
                force_rex,
                &[opcode],
                src_code,
                &Operand::Reg(Reg::Gpr(Gpr {
                    code: dest_code,
                    width,
                })),
                &[],
            )
        }
        (Operand::Reg(destination_reg), Operand::Mem(_)) => {
            let dest_code = match destination_reg {
                Reg::Gpr(gpr) => gpr.code,
                Reg::Xmm(_) => return Err("`mov` XMM register needs a width suffix".into()),
            };
            let opcode = if width == 1 { 0x8A } else { 0x8B };
            encode_modrm_instruction(prefix, rex_w, force_rex, &[opcode], dest_code, source, &[])
        }
        (Operand::Mem(_), Operand::Reg(source_reg)) => {
            let src_code = match source_reg {
                Reg::Gpr(gpr) => gpr.code,
                Reg::Xmm(_) => return Err("`mov` XMM register needs a width suffix".into()),
            };
            let opcode = if width == 1 { 0x88 } else { 0x89 };
            encode_modrm_instruction(
                prefix,
                rex_w,
                force_rex,
                &[opcode],
                src_code,
                destination,
                &[],
            )
        }
        (Operand::Mem(_), Operand::Imm(value)) => {
            let mut tail = Code::new();
            let info = encode_modrm(&mut tail, 0, destination)?;
            let opcode = if width == 1 { 0xC6 } else { 0xC7 };
            let immediate = encode_immediate_for_width(*value, width)?;
            Ok(assemble(
                prefix,
                rex_w,
                force_rex,
                &[opcode],
                tail,
                info,
                &immediate,
            ))
        }
        _ => Err("unsupported `mov` operand combination".to_string()),
    }
}

fn encode_movzx_movsx(mnemonic: &str, operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err(format!("`{mnemonic}` expects two operands"));
    }
    let destination = operand_gpr(&operands[0])
        .ok_or_else(|| format!("`{mnemonic}` destination must be a GPR"))?;
    let source_width = match &operands[1] {
        Operand::Reg(Reg::Gpr(gpr)) => gpr.width,
        Operand::Reg(Reg::Xmm(_)) => {
            return Err(format!("`{mnemonic}` source cannot be an XMM register"));
        }
        Operand::Mem(mem) => mem
            .width
            .ok_or_else(|| format!("`{mnemonic}` memory source needs an explicit width"))?,
        Operand::Imm(_) => return Err(format!("`{mnemonic}` source cannot be an immediate")),
    };
    if destination.width < 4 {
        return Err(format!("`{mnemonic}` destination must be 32 or 64 bits"));
    }
    let opcode = match (mnemonic, source_width) {
        ("movzx", 1) => 0xB6,
        ("movzx", 2) => 0xB7,
        ("movsx", 1) => 0xBE,
        ("movsx", 2) => 0xBF,
        ("movsx", 4) => {
            return encode_modrm_instruction(
                None,
                true,
                false,
                &[0x63],
                destination.code,
                &operands[1],
                &[],
            );
        }
        _ => {
            return Err(format!(
                "unsupported `{mnemonic}` source width {source_width}"
            ))
        }
    };
    let force_rex = operands
        .iter()
        .any(|operand| operand_gpr(operand).is_some_and(byte_reg_requires_rex));
    encode_modrm_instruction(
        None,
        destination.width == 8,
        force_rex,
        &[0x0F, opcode],
        destination.code,
        &operands[1],
        &[],
    )
}

fn encode_movsxd(operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err("`movsxd` expects two operands".to_string());
    }
    let destination = operand_gpr(&operands[0])
        .ok_or_else(|| "`movsxd` destination must be a GPR".to_string())?;
    let source_width = match &operands[1] {
        Operand::Reg(Reg::Gpr(gpr)) => gpr.width,
        Operand::Mem(mem) => mem.width.unwrap_or(4),
        _ => return Err("`movsxd` source must be a register or memory".to_string()),
    };
    if source_width != 4 {
        return Err(format!(
            "`movsxd` source width must be 32 bits, got {source_width}"
        ));
    }
    encode_modrm_instruction(
        None,
        destination.width == 8,
        false,
        &[0x63],
        destination.code,
        &operands[1],
        &[],
    )
}

fn encode_lea(operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err("`lea` expects two operands".to_string());
    }
    let destination =
        operand_gpr(&operands[0]).ok_or_else(|| "`lea` destination must be a GPR".to_string())?;
    let memory = operands[1]
        .as_mem()
        .ok_or_else(|| "`lea` source must be a memory operand".to_string())?;
    if memory.base == MemBase::Rip && memory.symbol.is_none() {
        return Err("`lea` RIP-relative operand is missing a symbol".to_string());
    }
    encode_modrm_instruction(
        None,
        destination.width == 8,
        false,
        &[0x8D],
        destination.code,
        &operands[1],
        &[],
    )
}

fn encode_movabs(operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err("`movabs` expects two operands".to_string());
    }
    let destination = operand_gpr(&operands[0])
        .filter(|gpr| gpr.width == 8)
        .ok_or_else(|| "`movabs` destination must be a 64-bit GPR".to_string())?;
    let Operand::Imm(value) = operands[1] else {
        return Err("`movabs` source must be an immediate".to_string());
    };
    let mut code = Code::new();
    let rex = build_rex(
        true,
        RmTailInfo {
            rex_b: destination.code >= 8,
            ..RmTailInfo::default()
        },
        destination.code >= 8,
    );
    if let Some(rex) = rex {
        code.push(rex);
    }
    code.push(0xB8 + (destination.code & 0x07));
    code.extend(&value.to_le_bytes());
    Ok(code)
}

fn encode_test(operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err("`test` expects two operands".to_string());
    }
    let width = operand_width(operands, None)?;
    let rex_w = width == 8;
    let prefix = operand_size_prefix(width);
    let force_rex = operands
        .iter()
        .any(|operand| operand_gpr(operand).is_some_and(byte_reg_requires_rex));
    if let Operand::Imm(value) = &operands[1] {
        let mut tail = Code::new();
        let info = encode_modrm(&mut tail, 0, &operands[0])?;
        let opcode = if width == 1 { 0xF6 } else { 0xF7 };
        let immediate = encode_immediate_for_width(*value, width)?;
        return Ok(assemble(
            prefix,
            rex_w,
            force_rex,
            &[opcode],
            tail,
            info,
            &immediate,
        ));
    }
    let source = operand_gpr(&operands[1])
        .ok_or_else(|| "`test` source must be a GPR or immediate".to_string())?;
    let opcode = if width == 1 { 0x84 } else { 0x85 };
    encode_modrm_instruction(
        prefix,
        rex_w,
        force_rex,
        &[opcode],
        source.code,
        &operands[0],
        &[],
    )
}

fn encode_unary(mnemonic: &str, operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 1 {
        return Err(format!("`{mnemonic}` expects one operand"));
    }
    let width = operand_width(operands, None)?;
    let rex_w = width == 8;
    let prefix = operand_size_prefix(width);
    let force_rex = operands
        .iter()
        .any(|operand| operand_gpr(operand).is_some_and(byte_reg_requires_rex));
    let (opcode, digit) = match mnemonic {
        "not" => (if width == 1 { 0xF6 } else { 0xF7 }, 2),
        "neg" => (if width == 1 { 0xF6 } else { 0xF7 }, 3),
        "inc" => (if width == 1 { 0xFE } else { 0xFF }, 0),
        "dec" => (if width == 1 { 0xFE } else { 0xFF }, 1),
        "div" => (if width == 1 { 0xF6 } else { 0xF7 }, 6),
        "idiv" => (if width == 1 { 0xF6 } else { 0xF7 }, 7),
        "mul" => (if width == 1 { 0xF6 } else { 0xF7 }, 4),
        _ => return Err(format!("unsupported unary `{mnemonic}`")),
    };
    let mut tail = Code::new();
    let info = encode_modrm(&mut tail, digit, &operands[0])?;
    Ok(assemble(
        prefix,
        rex_w,
        force_rex,
        &[opcode],
        tail,
        info,
        &[],
    ))
}

fn encode_shift(mnemonic: &str, operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err(format!("`{mnemonic}` expects two operands"));
    }
    let digit = match mnemonic {
        "rol" => 0,
        "ror" => 1,
        "shl" | "sal" => 4,
        "shr" => 5,
        "sar" => 7,
        _ => return Err(format!("unsupported shift `{mnemonic}`")),
    };
    let destination = &operands[0];
    let width = operand_width(std::slice::from_ref(destination), None)?;
    let rex_w = width == 8;
    let prefix = operand_size_prefix(width);
    let force_rex = operand_gpr(destination).is_some_and(byte_reg_requires_rex);
    match &operands[1] {
        Operand::Reg(Reg::Gpr(gpr)) if gpr.width == 1 && gpr.code == 1 => {
            let mut tail = Code::new();
            let info = encode_modrm(&mut tail, digit, destination)?;
            let opcode = if width == 1 { 0xD2 } else { 0xD3 };
            Ok(assemble(
                prefix,
                rex_w,
                force_rex,
                &[opcode],
                tail,
                info,
                &[],
            ))
        }
        Operand::Imm(value) => {
            let mut tail = Code::new();
            let info = encode_modrm(&mut tail, digit, destination)?;
            let opcode = if width == 1 { 0xC0 } else { 0xC1 };
            Ok(assemble(
                prefix,
                rex_w,
                force_rex,
                &[opcode],
                tail,
                info,
                &[*value as u8],
            ))
        }
        _ => Err(format!("unsupported `{mnemonic}` count operand")),
    }
}

fn encode_imul(operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err("`imul` expects two operands in the x86-64 backend".to_string());
    }
    let destination =
        operand_gpr(&operands[0]).ok_or_else(|| "`imul` destination must be a GPR".to_string())?;
    let width = destination.width;
    encode_modrm_instruction(
        operand_size_prefix(width),
        width == 8,
        false,
        &[0x0F, 0xAF],
        destination.code,
        &operands[1],
        &[],
    )
}

fn condition_code(name: &str) -> Option<u8> {
    let suffix = name
        .strip_prefix("set")
        .or_else(|| name.strip_prefix('j'))?;
    let code = match suffix {
        "o" => 0,
        "no" => 1,
        "b" | "c" | "nae" => 2,
        "ae" | "nb" | "nc" => 3,
        "e" | "z" => 4,
        "ne" | "nz" => 5,
        "be" | "na" => 6,
        "a" | "nbe" => 7,
        "s" => 8,
        "ns" => 9,
        "p" | "pe" => 0xA,
        "np" | "po" => 0xB,
        "l" | "nge" => 0xC,
        "ge" | "nl" => 0xD,
        "le" | "ng" => 0xE,
        "g" | "nle" => 0xF,
        _ => return None,
    };
    Some(code)
}

fn encode_setcc(mnemonic: &str, operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 1 {
        return Err(format!("`{mnemonic}` expects one operand"));
    }
    let code = condition_code(mnemonic)
        .ok_or_else(|| format!("unsupported condition mnemonic `{mnemonic}`"))?;
    let destination = operand_gpr(&operands[0])
        .filter(|gpr| gpr.width == 1)
        .ok_or_else(|| format!("`{mnemonic}` destination must be an 8-bit GPR"))?;
    let force_rex = byte_reg_requires_rex(destination);
    let mut suffix = Code::new();
    suffix.push(0xC0 | (destination.code & 0x07));
    let mut code_bytes = Code::new();
    if let Some(rex) = build_rex(
        false,
        RmTailInfo {
            rex_b: destination.code >= 8,
            ..RmTailInfo::default()
        },
        force_rex,
    ) {
        code_bytes.push(rex);
    }
    code_bytes.extend(&[0x0F, 0x90 + code]);
    code_bytes.extend(&suffix.bytes);
    Ok(code_bytes)
}

fn encode_float_instruction(mnemonic: &str, operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 2 {
        return Err(format!("`{mnemonic}` expects two operands"));
    }
    let destination = &operands[0];
    let source = &operands[1];

    match mnemonic {
        "movsd" | "movss" => {
            let prefix = if mnemonic == "movsd" { 0xF2 } else { 0xF3 };
            if let Operand::Mem(_) = destination {
                let source_xmm = operand_xmm(source)
                    .ok_or_else(|| format!("`{mnemonic}` store source must be an XMM register"))?;
                return encode_modrm_instruction(
                    Some(prefix),
                    false,
                    false,
                    &[0x0F, 0x11],
                    source_xmm,
                    destination,
                    &[],
                );
            }
            let destination_xmm = operand_xmm(destination)
                .ok_or_else(|| format!("`{mnemonic}` destination must be an XMM register"))?;
            encode_modrm_instruction(
                Some(prefix),
                false,
                false,
                &[0x0F, 0x10],
                destination_xmm,
                source,
                &[],
            )
        }
        "movq" | "movd" => {
            let is_qword = mnemonic == "movq";
            let prefix = Some(0x66);
            if let Some(destination_xmm) = operand_xmm(destination) {
                if let Some(source_xmm) = operand_xmm(source) {
                    let opcode = if is_qword { 0x7E } else { 0x6E };
                    return encode_modrm_instruction(
                        Some(if is_qword { 0xF3 } else { 0x66 }),
                        false,
                        false,
                        &[0x0F, opcode],
                        destination_xmm,
                        &Operand::Reg(Reg::Xmm(source_xmm)),
                        &[],
                    );
                }
                if let Some(source_gpr) = operand_gpr(source) {
                    let width_matches = if is_qword {
                        source_gpr.width == 8
                    } else {
                        source_gpr.width == 4
                    };
                    if !width_matches {
                        return Err(format!(
                            "`{mnemonic}` source width {} does not match destination",
                            source_gpr.width
                        ));
                    }
                    return encode_modrm_instruction(
                        prefix,
                        is_qword,
                        byte_reg_requires_rex(source_gpr),
                        &[0x0F, 0x6E],
                        destination_xmm,
                        source,
                        &[],
                    );
                }
                if let Operand::Mem(_) = source {
                    return encode_modrm_instruction(
                        prefix,
                        is_qword,
                        false,
                        &[0x0F, 0x6E],
                        destination_xmm,
                        source,
                        &[],
                    );
                }
            }
            let source_xmm = operand_xmm(source)
                .ok_or_else(|| format!("`{mnemonic}` source must be an XMM register"))?;
            let destination_gpr = operand_gpr(destination);
            let width_matches = if is_qword {
                destination_gpr.is_some_and(|gpr| gpr.width == 8)
            } else {
                destination_gpr.is_some_and(|gpr| gpr.width == 4)
            };
            if !width_matches && !matches!(destination, Operand::Mem(_)) {
                return Err(format!("`{mnemonic}` destination width mismatch"));
            }
            encode_modrm_instruction(
                prefix,
                is_qword,
                destination_gpr.is_some_and(byte_reg_requires_rex),
                &[0x0F, 0x7E],
                source_xmm,
                destination,
                &[],
            )
        }
        "cvtsi2sd" | "cvtsi2ss" => {
            let prefix = if mnemonic == "cvtsi2sd" { 0xF2 } else { 0xF3 };
            let destination_xmm = operand_xmm(destination)
                .ok_or_else(|| format!("`{mnemonic}` destination must be an XMM register"))?;
            let source_width = match source {
                Operand::Reg(Reg::Gpr(gpr)) => gpr.width,
                Operand::Mem(mem) => mem.width.unwrap_or(8),
                _ => return Err(format!("`{mnemonic}` source must be GPR or memory")),
            };
            encode_modrm_instruction(
                Some(prefix),
                source_width == 8,
                false,
                &[0x0F, 0x2A],
                destination_xmm,
                source,
                &[],
            )
        }
        "cvttsd2si" | "cvttss2si" => {
            let prefix = if mnemonic == "cvttsd2si" { 0xF2 } else { 0xF3 };
            let destination_gpr = operand_gpr(destination)
                .ok_or_else(|| format!("`{mnemonic}` destination must be a GPR"))?;
            encode_modrm_instruction(
                Some(prefix),
                destination_gpr.width == 8,
                false,
                &[0x0F, 0x2C],
                destination_gpr.code,
                source,
                &[],
            )
        }
        "cvtsd2ss" | "cvtss2sd" => {
            let prefix = if mnemonic == "cvtsd2ss" { 0xF2 } else { 0xF3 };
            let destination_xmm = operand_xmm(destination)
                .ok_or_else(|| format!("`{mnemonic}` destination must be an XMM register"))?;
            encode_modrm_instruction(
                Some(prefix),
                false,
                false,
                &[0x0F, 0x5A],
                destination_xmm,
                source,
                &[],
            )
        }
        "ucomisd" | "ucomiss" | "comisd" | "comiss" => {
            let prefix = if mnemonic.ends_with("sd") {
                Some(0x66)
            } else {
                None
            };
            let opcode = if mnemonic.starts_with("ucomi") {
                0x2E
            } else {
                0x2F
            };
            let destination_xmm = operand_xmm(destination)
                .ok_or_else(|| format!("`{mnemonic}` destination must be an XMM register"))?;
            encode_modrm_instruction(
                prefix,
                false,
                false,
                &[0x0F, opcode],
                destination_xmm,
                source,
                &[],
            )
        }
        "addsd" | "addss" | "subsd" | "subss" | "mulsd" | "mulss" | "divsd" | "divss"
        | "sqrtsd" | "sqrtss" | "minsd" | "minss" | "maxsd" | "maxss" => {
            let double = mnemonic.ends_with("sd");
            let prefix = if double { 0xF2 } else { 0xF3 };
            let root = &mnemonic[..mnemonic.len() - 2];
            let opcode = match root {
                "add" => 0x58,
                "mul" => 0x59,
                "sub" => 0x5C,
                "min" => 0x5D,
                "div" => 0x5E,
                "max" => 0x5F,
                "sqrt" => 0x51,
                _ => return Err(format!("unsupported SSE arithmetic `{mnemonic}`")),
            };
            let destination_xmm = operand_xmm(destination)
                .ok_or_else(|| format!("`{mnemonic}` destination must be an XMM register"))?;
            encode_modrm_instruction(
                Some(prefix),
                false,
                false,
                &[0x0F, opcode],
                destination_xmm,
                source,
                &[],
            )
        }
        "xorpd" | "xorps" | "andpd" | "andps" | "orpd" | "orps" => {
            let prefix = if mnemonic.ends_with("pd") {
                Some(0x66)
            } else {
                None
            };
            let opcode = match &mnemonic[..mnemonic.len() - 2] {
                "xor" => 0x57,
                "and" => 0x54,
                "or" => 0x56,
                _ => unreachable!(),
            };
            let destination_xmm = operand_xmm(destination)
                .ok_or_else(|| format!("`{mnemonic}` destination must be an XMM register"))?;
            encode_modrm_instruction(
                prefix,
                false,
                false,
                &[0x0F, opcode],
                destination_xmm,
                source,
                &[],
            )
        }
        _ => Err(format!(
            "unsupported floating-point instruction `{mnemonic}`"
        )),
    }
}

fn encode_stack_instruction(mnemonic: &str, operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 1 {
        return Err(format!("`{mnemonic}` expects one operand"));
    }
    let register = operand_gpr(&operands[0])
        .filter(|gpr| gpr.width == 8)
        .ok_or_else(|| format!("`{mnemonic}` operand must be a 64-bit GPR"))?;
    let mut code = Code::new();
    if register.code >= 8 {
        code.push(0x41);
    }
    let base = if mnemonic == "push" { 0x50 } else { 0x58 };
    code.push(base + (register.code & 0x07));
    Ok(code)
}

fn encode_jump_target(mnemonic: &str, operands: &[Operand]) -> Result<Code, String> {
    if operands.len() != 1 {
        return Err(format!("`{mnemonic}` expects one operand"));
    }
    let digit = if mnemonic == "call" { 2 } else { 4 };
    match &operands[0] {
        Operand::Reg(Reg::Gpr(register)) => {
            if register.width != 8 {
                return Err(format!("`{mnemonic}` register target must be 64-bit"));
            }
            encode_modrm_instruction(None, false, false, &[0xFF], digit, &operands[0], &[])
        }
        Operand::Mem(_) => {
            encode_modrm_instruction(None, false, false, &[0xFF], digit, &operands[0], &[])
        }
        Operand::Reg(Reg::Xmm(_)) => Err(format!("`{mnemonic}` target cannot be an XMM register")),
        Operand::Imm(_) => Err(format!("`{mnemonic}` target cannot be an immediate")),
    }
}

fn encode_branch_to_label(mnemonic: &str, target: &str) -> Code {
    let mut code = Code::new();
    match mnemonic {
        "call" => code.push(0xE8),
        "jmp" => code.push(0xE9),
        other => {
            let condition = condition_code(other).expect("caller checked condition mnemonic");
            code.extend(&[0x0F, 0x80 + condition]);
        }
    }
    code.fixup(target.to_string());
    code
}

fn parse_instruction_operands(text: &str) -> Result<Vec<Operand>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut operands = Vec::new();
    let mut current = String::new();
    let mut bracket_depth = 0usize;
    for ch in text.chars() {
        match ch {
            '[' => {
                bracket_depth += 1;
                current.push(ch);
            }
            ']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if bracket_depth == 0 => {
                operands.push(parse_operand(current.trim())?);
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() {
        operands.push(parse_operand(current.trim())?);
    }
    Ok(operands)
}

fn split_operand_texts(text: &str) -> Vec<&str> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut bracket_depth = 0usize;
    for (index, ch) in text.char_indices() {
        match ch {
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            ',' if bracket_depth == 0 => {
                parts.push(text[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts
}

fn encode_instruction_line(line: &str) -> Result<Code, String> {
    let trimmed = line.trim();
    let split = trimmed.find(char::is_whitespace);
    let (mnemonic, rest) = match split {
        Some(index) => (&trimmed[..index], trimmed[index..].trim()),
        None => (trimmed, ""),
    };
    let mnemonic = mnemonic.to_ascii_lowercase();

    if mnemonic == "ret" || mnemonic == "retq" {
        if !rest.is_empty() {
            return Err("`ret` does not take operands in the x86-64 backend".to_string());
        }
        let mut code = Code::new();
        code.push(0xC3);
        return Ok(code);
    }
    if mnemonic == "cqo" || mnemonic == "cqto" {
        let mut code = Code::new();
        code.extend(&[0x48, 0x99]);
        return Ok(code);
    }
    if mnemonic == "cdq" {
        let mut code = Code::new();
        code.push(0x99);
        return Ok(code);
    }
    if mnemonic == "ud2" {
        let mut code = Code::new();
        code.extend(&[0x0F, 0x0B]);
        return Ok(code);
    }
    if mnemonic == "nop" {
        let mut code = Code::new();
        code.push(0x90);
        return Ok(code);
    }
    if mnemonic == "int3" {
        let mut code = Code::new();
        code.push(0xCC);
        return Ok(code);
    }

    let raw_operands = split_operand_texts(rest);

    if mnemonic == "call" || mnemonic == "jmp" {
        if raw_operands.len() != 1 {
            return Err(format!("`{mnemonic}` expects one operand"));
        }
        let operand_text = raw_operands[0];
        if let Ok(operand) = parse_operand(operand_text) {
            if matches!(operand, Operand::Reg(_) | Operand::Mem(_)) {
                return encode_jump_target(&mnemonic, &[operand]);
            }
        }
        if mnemonic == "jmp" && parse_operand(operand_text).is_ok() {
            return Err("`jmp` immediate target is not supported".to_string());
        }
        if is_identifier(operand_text) {
            return Ok(encode_branch_to_label(&mnemonic, operand_text));
        }
        return Err(format!("invalid `{mnemonic}` target `{operand_text}`"));
    }

    if mnemonic.starts_with('j') && mnemonic.len() > 1 && condition_code(&mnemonic).is_some() {
        if raw_operands.len() != 1 {
            return Err(format!("`{mnemonic}` expects one operand"));
        }
        let target = raw_operands[0];
        if !is_identifier(target) {
            return Err(format!("invalid branch target `{target}` for `{mnemonic}`"));
        }
        return Ok(encode_branch_to_label(&mnemonic, target));
    }

    if mnemonic == "set" {
        return Err("truncated `set` mnemonic".to_string());
    }

    let operands = parse_instruction_operands(rest)?;
    if mnemonic == "push" || mnemonic == "pop" {
        return encode_stack_instruction(&mnemonic, &operands);
    }

    match mnemonic.as_str() {
        "mov" => encode_mov(&operands),
        "movzx" | "movsx" => encode_movzx_movsx(&mnemonic, &operands),
        "movsxd" => encode_movsxd(&operands),
        "lea" => encode_lea(&operands),
        "movabs" => encode_movabs(&operands),
        "add" | "or" | "and" | "sub" | "xor" | "cmp" => encode_binary_alu(&mnemonic, &operands),
        "test" => encode_test(&operands),
        "not" | "neg" | "inc" | "dec" | "div" | "idiv" | "mul" => {
            encode_unary(&mnemonic, &operands)
        }
        "shl" | "sal" | "shr" | "sar" | "rol" | "ror" => encode_shift(&mnemonic, &operands),
        "imul" => encode_imul(&operands),
        "movsd" | "movss" | "movq" | "movd" | "cvtsi2sd" | "cvtsi2ss" | "cvttsd2si"
        | "cvttss2si" | "cvtsd2ss" | "cvtss2sd" | "ucomisd" | "ucomiss" | "comisd" | "comiss"
        | "addsd" | "addss" | "subsd" | "subss" | "mulsd" | "mulss" | "divsd" | "divss"
        | "sqrtsd" | "sqrtss" | "minsd" | "minss" | "maxsd" | "maxss" | "xorpd" | "xorps"
        | "andpd" | "andps" | "orpd" | "orps" => encode_float_instruction(&mnemonic, &operands),
        other if other.starts_with("set") => encode_setcc(other, &operands),
        other => Err(format!("unsupported x86-64 instruction `{other}`")),
    }
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '.' || first == '$') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '$' | '@' | '?'))
}

#[derive(Debug, Clone)]
struct PendingLabel {
    name: String,
    section: SectionId,
    offset: u32,
    is_global: bool,
}

/// Assembles the backend's Intel-syntax text into a relocatable object image
/// description with sections, relocations and symbols.
pub(crate) fn assemble_assembly(assembly: &str) -> Result<ObjectArtifact, X64Error> {
    let mut text = Code::new();
    let mut rdata = Code::new();
    let mut section = SectionId::Text;
    let mut labels: BTreeMap<String, (SectionId, u32)> = BTreeMap::new();
    let mut label_order: Vec<PendingLabel> = Vec::new();
    let mut globals: BTreeSet<String> = BTreeSet::new();

    for (line_index, raw_line) in assembly.lines().enumerate() {
        let line_number = line_index + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == ".intel_syntax noprefix" || trimmed == ".text" {
            if trimmed == ".text" {
                section = SectionId::Text;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(".globl ") {
            let name = rest.trim();
            globals.insert(name.to_string());
            if let Some(entry) = label_order
                .iter_mut()
                .rev()
                .find(|label| label.name == name)
            {
                entry.is_global = true;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(".global ") {
            let name = rest.trim();
            globals.insert(name.to_string());
            if let Some(entry) = label_order
                .iter_mut()
                .rev()
                .find(|label| label.name == name)
            {
                entry.is_global = true;
            }
            continue;
        }
        if trimmed.starts_with(".section") {
            if trimmed.contains(".rdata")
                || trimmed.contains(".rodata")
                || trimmed.contains(".data")
            {
                section = SectionId::RData;
            } else if trimmed.contains(".text") {
                section = SectionId::Text;
            } else {
                return Err(X64Error::Encoding(format!(
                    "line {line_number}: unsupported section directive `{trimmed}`"
                )));
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(".byte") {
            if section != SectionId::RData {
                return Err(X64Error::Encoding(format!(
                    "line {line_number}: `.byte` is only supported in read-only data"
                )));
            }
            for value in rest.split(',') {
                let value = value.trim();
                let byte = value.parse::<u8>().map_err(|_| {
                    X64Error::Encoding(format!("line {line_number}: invalid data byte `{value}`"))
                })?;
                rdata.push(byte);
            }
            continue;
        }
        if trimmed.starts_with('.') && !trimmed.ends_with(':') {
            return Err(X64Error::Encoding(format!(
                "line {line_number}: unsupported assembler directive `{trimmed}`"
            )));
        }
        if let Some(label) = trimmed.strip_suffix(':') {
            let label = label.trim();
            if !is_identifier(label) {
                return Err(X64Error::Encoding(format!(
                    "line {line_number}: invalid label `{label}`"
                )));
            }
            if labels.contains_key(label) {
                return Err(X64Error::Encoding(format!(
                    "line {line_number}: duplicate label `{label}`"
                )));
            }
            let code = match section {
                SectionId::Text => &text,
                SectionId::RData => &rdata,
            };
            let offset = u32::try_from(code.bytes.len()).map_err(|_| {
                X64Error::Encoding(format!("line {line_number}: section exceeds 4 GiB"))
            })?;
            labels.insert(label.to_string(), (section, offset));
            let is_global = globals.contains(label);
            label_order.push(PendingLabel {
                name: label.to_string(),
                section,
                offset,
                is_global,
            });
            continue;
        }

        let encoded = encode_instruction_line(trimmed).map_err(|message| {
            X64Error::Encoding(format!("line {line_number}: {message}: `{trimmed}`"))
        })?;
        let target = match section {
            SectionId::Text => &mut text,
            SectionId::RData => &mut rdata,
        };
        let base = target.bytes.len();
        target.bytes.extend_from_slice(&encoded.bytes);
        for fixup in encoded.fixups {
            target.fixups.push(Fixup {
                offset: base + fixup.offset,
                target: fixup.target,
            });
        }
    }

    let mut relocations = Vec::new();
    for fixup in &text.fixups {
        if fixup.offset + 4 > text.bytes.len() {
            return Err(X64Error::Encoding(
                "internal error: relocation outside text section".to_string(),
            ));
        }
        if let Some((SectionId::Text, target_offset)) = labels.get(&fixup.target) {
            let displacement = i64::from(*target_offset) - (fixup.offset as i64 + 4);
            let displacement = i32::try_from(displacement).map_err(|_| {
                X64Error::Encoding(format!(
                    "relative branch target `{}` is out of 32-bit range",
                    fixup.target
                ))
            })?;
            text.bytes[fixup.offset..fixup.offset + 4].copy_from_slice(&displacement.to_le_bytes());
        } else {
            relocations.push(Relocation {
                section: SectionId::Text,
                offset: u32::try_from(fixup.offset)
                    .map_err(|_| X64Error::Encoding("text section exceeds 4 GiB".to_string()))?,
                symbol: fixup.target.clone(),
                kind: RelocKind::Rel32,
            });
        }
    }

    let mut symbols = Vec::new();
    for label in &label_order {
        let keep = !label.name.starts_with(".L") || label.name.starts_with(".Lstr.");
        if !keep {
            continue;
        }
        symbols.push(SymbolDef {
            name: label.name.clone(),
            section: Some(label.section),
            offset: label.offset,
            is_global: label.is_global && !label.name.starts_with(".L"),
            is_function: label.section == SectionId::Text,
        });
    }

    let mut external: BTreeSet<String> = BTreeSet::new();
    for relocation in &relocations {
        if !labels.contains_key(&relocation.symbol) {
            external.insert(relocation.symbol.clone());
        }
    }
    for name in external {
        symbols.push(SymbolDef {
            name,
            section: None,
            offset: 0,
            is_global: true,
            is_function: false,
        });
    }

    Ok(ObjectArtifact {
        text: text.bytes,
        rdata: rdata.bytes,
        relocations,
        symbols,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_line(line: &str) -> Vec<u8> {
        encode_instruction_line(line)
            .unwrap_or_else(|error| panic!("failed to encode `{line}`: {error}"))
            .bytes
    }

    #[test]
    fn encodes_common_integer_instruction_forms() {
        assert_eq!(encode_line("push rbp"), vec![0x55]);
        assert_eq!(encode_line("pop rbp"), vec![0x5D]);
        assert_eq!(encode_line("push r15"), vec![0x41, 0x57]);
        assert_eq!(encode_line("mov rbp, rsp"), vec![0x48, 0x89, 0xE5]);
        assert_eq!(encode_line("sub rsp, 32"), vec![0x48, 0x83, 0xEC, 0x20]);
        assert_eq!(
            encode_line("mov qword ptr [rbp - 8], rax"),
            vec![0x48, 0x89, 0x45, 0xF8]
        );
        assert_eq!(encode_line("add r11, 8"), vec![0x49, 0x83, 0xC3, 0x08]);
        assert_eq!(
            encode_line("xor eax, 0x80000000"),
            vec![0x81, 0xF0, 0x00, 0x00, 0x00, 0x80]
        );
        assert_eq!(
            encode_line("movabs rax, 0x1122334455667788"),
            vec![0x48, 0xB8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]
        );
        assert_eq!(
            encode_line("mov r12d, 7"),
            vec![0x41, 0xB8 + 4, 0x07, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            encode_line("mov rcx, 8"),
            vec![0x48, 0xB9, 8, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(encode_line("ret"), vec![0xC3]);
        assert_eq!(encode_line("cqo"), vec![0x48, 0x99]);
        assert_eq!(encode_line("ud2"), vec![0x0F, 0x0B]);
    }

    #[test]
    fn encodes_extension_and_float_instruction_forms() {
        assert_eq!(encode_line("movzx eax, al"), vec![0x0F, 0xB6, 0xC0]);
        assert_eq!(
            encode_line("movzx eax, byte ptr [rbp - 8]"),
            vec![0x0F, 0xB6, 0x45, 0xF8]
        );
        assert_eq!(encode_line("movsx rax, al"), vec![0x48, 0x0F, 0xBE, 0xC0]);
        assert_eq!(encode_line("movsx rax, ax"), vec![0x48, 0x0F, 0xBF, 0xC0]);
        assert_eq!(
            encode_line("movsxd rax, dword ptr [r11]"),
            vec![0x49, 0x63, 0x03]
        );
        assert_eq!(encode_line("movsxd rax, eax"), vec![0x48, 0x63, 0xC0]);
        assert_eq!(encode_line("setne al"), vec![0x0F, 0x95, 0xC0]);
        assert_eq!(encode_line("setnp cl"), vec![0x0F, 0x9B, 0xC1]);
        assert_eq!(
            encode_line("movq xmm0, rax"),
            vec![0x66, 0x48, 0x0F, 0x6E, 0xC0]
        );
        assert_eq!(
            encode_line("movq rax, xmm0"),
            vec![0x66, 0x48, 0x0F, 0x7E, 0xC0]
        );
        assert_eq!(encode_line("movd xmm0, eax"), vec![0x66, 0x0F, 0x6E, 0xC0]);
        assert_eq!(encode_line("movd eax, xmm0"), vec![0x66, 0x0F, 0x7E, 0xC0]);
        assert_eq!(
            encode_line("cvtsi2sd xmm0, rax"),
            vec![0xF2, 0x48, 0x0F, 0x2A, 0xC0]
        );
        assert_eq!(
            encode_line("cvttsd2si rax, xmm0"),
            vec![0xF2, 0x48, 0x0F, 0x2C, 0xC0]
        );
        assert_eq!(
            encode_line("ucomisd xmm0, xmm1"),
            vec![0x66, 0x0F, 0x2E, 0xC1]
        );
        assert_eq!(
            encode_line("addsd xmm0, xmm1"),
            vec![0xF2, 0x0F, 0x58, 0xC1]
        );
        assert_eq!(
            encode_line("xorpd xmm0, xmm0"),
            vec![0x66, 0x0F, 0x57, 0xC0]
        );
        assert_eq!(
            encode_line("movsd xmm0, qword ptr [rbp - 8]"),
            vec![0xF2, 0x0F, 0x10, 0x45, 0xF8]
        );
        assert_eq!(
            encode_line("movsd qword ptr [rbp - 8], xmm0"),
            vec![0xF2, 0x0F, 0x11, 0x45, 0xF8]
        );
    }

    #[test]
    fn encodes_branches_calls_and_rip_relative_operands() {
        assert_eq!(encode_line("call r11"), vec![0x41, 0xFF, 0xD3]);
        assert_eq!(encode_line("jmp rax"), vec![0xFF, 0xE0]);
        assert_eq!(
            encode_line("call malloc"),
            vec![0xE8, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            encode_line("jmp .Lloop"),
            vec![0xE9, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            encode_line("je .Ldone"),
            vec![0x0F, 0x84, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            encode_line("jae .Lhigh"),
            vec![0x0F, 0x83, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            encode_line("jns .Lsmall"),
            vec![0x0F, 0x89, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            encode_line("jnz .Lloop"),
            vec![0x0F, 0x85, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            encode_line("lea rax, [rip + .Lstr.0]"),
            vec![0x48, 0x8D, 0x05, 0x00, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn assembles_labels_sections_and_relocations_into_artifact() {
        let assembly = "\
.intel_syntax noprefix
.text
aurora_fn_1:
    push rbp
    mov rbp, rsp
    sub rsp, 32
    jmp .Lentry
.Lloop:
    call av_print
    lea rax, [rip + .Lstr.0]
    jmp .Lloop
.Lentry:
    call aurora_fn_1
    pop rbp
    ret

.globl main
main:
    call aurora_fn_1
    xor eax, eax
    ret
.section .rdata,\"dr\"
.Lstr.0:
    .byte 104, 105, 0
";
        let object = assemble_assembly(assembly).unwrap();
        assert_eq!(&object.text[..4], &[0x55, 0x48, 0x89, 0xE5]);
        assert_eq!(object.rdata, vec![104, 105, 0]);
        assert!(object
            .symbols
            .iter()
            .any(|symbol| symbol.name == "main" && symbol.is_global));
        assert!(object.symbols.iter().any(|symbol| symbol.name == ".Lstr.0"));
        assert!(object.symbols.iter().any(|symbol| {
            symbol.name == "av_print" && symbol.section.is_none() && symbol.is_global
        }));
        // External call and cross-section string reference need relocations;
        // internal labels and calls are resolved directly.
        assert_eq!(object.relocations.len(), 2);
        assert!(object
            .relocations
            .iter()
            .any(|reloc| reloc.symbol == "av_print"));
        assert!(object
            .relocations
            .iter()
            .any(|reloc| reloc.symbol == ".Lstr.0"));
        // The first `jmp .Lentry` skips the loop body: verify the encoded target
        // is resolved to a nonzero relative displacement.
        assert_eq!(&object.text[9..13], &[17, 0, 0, 0]);
    }
}
