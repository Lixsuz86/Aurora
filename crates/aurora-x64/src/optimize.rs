//! Backend-local assembly optimisation passes for the x86-64 code generator.
//!
//! The emitter starts from a simple, correct stack-slot model: every scalar
//! temporary and local lives in an eight-byte frame slot and operations go
//! through a small set of scratch registers. These passes tighten that output
//! without changing the ABI boundary:
//!
//! - [`peephole_pass`] forwards frame-slot stores to loads and removes
//!   redundant moves inside straight-line regions.
//! - [`allocate_registers`] runs a linear-scan register allocator over the
//!   frame-slot references and promotes non-escaping scalar slots to
//!   ABI-defined callee-saved GPRs. Slots that cannot be promoted remain on the
//!   stack (the spill path is the original slot code).
//! - [`eliminate_dead_frame_stores`] removes stores to frame slots that are
//!   never read and never have their address taken.
//!
//! The passes operate on the backend's own Intel-syntax assembly, after MIR
//! lowering and before the prologue/epilogue wrapper is attached. They are
//! intentionally self-contained and have no dependency on LLVM or the VM.

use crate::abi;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

/// A frame allocation recorded by the emitter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlotAllocation {
    /// Offset of the slot base from `rbp` (`[rbp - offset]`).
    pub offset: usize,
    /// Size of the slot in bytes.
    pub size: usize,
}

/// Result of optimising one function body.
pub(crate) struct OptimizedBody {
    pub body: String,
    /// Callee-saved registers used by the optimised body, in save order.
    pub saved_registers: Vec<&'static str>,
}

/// Optimises one function body and reports which callee-saved registers it uses.
///
/// The register pool is deliberately restricted to ABI callee-saved GPRs that
/// the MIR emitter never uses as scratch registers. That keeps the first
/// peephole pass (which forwards values through emitter scratch registers)
/// disjoint from the registers later assigned to frame slots.
pub(crate) fn optimize_body(body: &str, slots: &[SlotAllocation]) -> OptimizedBody {
    let mut lines: Vec<String> = body.lines().map(str::to_owned).collect();

    lines = run_peephole(lines);
    lines = eliminate_dead_frame_stores(lines, slots);
    lines = run_peephole(lines);

    // Removing forwarded stores before allocation keeps slots that are only
    // written and read through the peephole cache from consuming a register.
    let assignments = allocate_registers(&lines, slots);
    let mut saved_registers = Vec::new();
    if !assignments.is_empty() {
        let used: BTreeSet<usize> = assignments.values().copied().collect();
        for name in abi::CALLEE_SAVED_REGS {
            if let Some(index) = gpr_index(name) {
                if used.contains(&index) {
                    saved_registers.push(name);
                }
            }
        }
        for line in &mut lines {
            *line = rewrite_line_for_registers(line, &assignments);
        }
    }

    lines = run_peephole(lines);
    lines = eliminate_dead_frame_stores(lines, slots);
    lines = run_peephole(lines);

    let mut optimized = lines.join("\n");
    if !optimized.is_empty() {
        optimized.push('\n');
    }

    OptimizedBody {
        body: optimized,
        saved_registers,
    }
}

// ---------------------------------------------------------------------------
// Instruction parsing helpers
// ---------------------------------------------------------------------------

struct ParsedInstruction<'a> {
    mnemonic: &'a str,
    operands: Vec<&'a str>,
    indent: &'a str,
}

fn parse_instruction(line: &str) -> Option<ParsedInstruction<'_>> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.ends_with(':') {
        return None;
    }
    let indent_len = line.len() - line.trim_start().len();
    let indent = &line[..indent_len];
    let split = trimmed.find(char::is_whitespace);
    let (mnemonic, rest) = match split {
        Some(index) => (&trimmed[..index], trimmed[index..].trim()),
        None => (trimmed, ""),
    };
    let operands = if rest.is_empty() {
        Vec::new()
    } else {
        rest.split(',').map(str::trim).collect()
    };
    Some(ParsedInstruction {
        mnemonic,
        operands,
        indent,
    })
}

fn format_instruction(indent: &str, mnemonic: &str, operands: &[String]) -> String {
    if operands.is_empty() {
        format!("{indent}{mnemonic}")
    } else {
        format!("{indent}{mnemonic} {}", operands.join(", "))
    }
}

/// Parses an operand of the form `<width> ptr [rbp - <offset>]`.
fn parse_frame_slot_mem(operand: &str) -> Option<(usize, u8)> {
    let trimmed = operand.trim();
    if !trimmed.ends_with(']') {
        return None;
    }
    let width = if trimmed.starts_with("qword ptr ") {
        8
    } else if trimmed.starts_with("dword ptr ") {
        4
    } else if trimmed.starts_with("word ptr ") {
        2
    } else if trimmed.starts_with("byte ptr ") {
        1
    } else {
        return None;
    };
    let bracket = trimmed.find('[')?;
    if !trimmed[bracket..].ends_with(']') {
        return None;
    }
    let inside = trimmed[bracket + 1..trimmed.len() - 1].trim();
    let offset_text = inside.strip_prefix("rbp - ")?.trim();
    if offset_text.is_empty() || !offset_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    offset_text.parse().ok().map(|offset| (offset, width))
}

/// Finds every exact `[rbp - N]` reference in a line.
fn find_frame_refs(line: &str) -> Vec<usize> {
    let mut refs = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = line[cursor..].find('[') {
        let start = cursor + relative;
        let Some(end_relative) = line[start + 1..].find(']') else {
            break;
        };
        let end = start + 1 + end_relative;
        let inside = line[start + 1..end].trim();
        if let Some(offset_text) = inside.strip_prefix("rbp - ") {
            let offset_text = offset_text.trim();
            if !offset_text.is_empty() && offset_text.bytes().all(|byte| byte.is_ascii_digit()) {
                if let Ok(offset) = offset_text.parse::<usize>() {
                    refs.push(offset);
                }
            }
        }
        cursor = end + 1;
    }
    refs
}

fn allocation_index_for_offset(slots: &[SlotAllocation], offset: usize) -> Option<usize> {
    slots.iter().position(|slot| {
        let low = slot.offset.saturating_sub(slot.size.saturating_sub(1));
        offset >= low && offset <= slot.offset
    })
}

// ---------------------------------------------------------------------------
// General-purpose register names
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct GprName {
    full: &'static str,
    dword: &'static str,
    word: &'static str,
    byte: &'static str,
}

const GPRS: [GprName; 16] = [
    GprName {
        full: "rax",
        dword: "eax",
        word: "ax",
        byte: "al",
    },
    GprName {
        full: "rcx",
        dword: "ecx",
        word: "cx",
        byte: "cl",
    },
    GprName {
        full: "rdx",
        dword: "edx",
        word: "dx",
        byte: "dl",
    },
    GprName {
        full: "rbx",
        dword: "ebx",
        word: "bx",
        byte: "bl",
    },
    GprName {
        full: "rsp",
        dword: "esp",
        word: "sp",
        byte: "spl",
    },
    GprName {
        full: "rbp",
        dword: "ebp",
        word: "bp",
        byte: "bpl",
    },
    GprName {
        full: "rsi",
        dword: "esi",
        word: "si",
        byte: "sil",
    },
    GprName {
        full: "rdi",
        dword: "edi",
        word: "di",
        byte: "dil",
    },
    GprName {
        full: "r8",
        dword: "r8d",
        word: "r8w",
        byte: "r8b",
    },
    GprName {
        full: "r9",
        dword: "r9d",
        word: "r9w",
        byte: "r9b",
    },
    GprName {
        full: "r10",
        dword: "r10d",
        word: "r10w",
        byte: "r10b",
    },
    GprName {
        full: "r11",
        dword: "r11d",
        word: "r11w",
        byte: "r11b",
    },
    GprName {
        full: "r12",
        dword: "r12d",
        word: "r12w",
        byte: "r12b",
    },
    GprName {
        full: "r13",
        dword: "r13d",
        word: "r13w",
        byte: "r13b",
    },
    GprName {
        full: "r14",
        dword: "r14d",
        word: "r14w",
        byte: "r14b",
    },
    GprName {
        full: "r15",
        dword: "r15d",
        word: "r15w",
        byte: "r15b",
    },
];

fn gpr_index(name: &str) -> Option<usize> {
    GPRS.iter().position(|register| {
        register.full == name
            || register.dword == name
            || register.word == name
            || register.byte == name
    })
}

fn gpr_name(index: usize, width: u8) -> &'static str {
    let register = &GPRS[index];
    match width {
        1 => register.byte,
        2 => register.word,
        4 => register.dword,
        _ => register.full,
    }
}

// ---------------------------------------------------------------------------
// Peephole passes
// ---------------------------------------------------------------------------

fn run_peephole(mut lines: Vec<String>) -> Vec<String> {
    for _ in 0..16 {
        let next = peephole_pass(&lines);
        let next = remove_redundant_copies(&next);
        let next = remove_fallthrough_jumps(&next);
        if next == lines {
            return lines;
        }
        lines = next;
    }
    lines
}

/// Tracked value for a frame slot: canonical GPR index and accessed width.
type SlotValue = (usize, u8);

fn frame_ranges_overlap(
    first_offset: usize,
    first_width: u8,
    second_offset: usize,
    second_width: u8,
) -> bool {
    let first_low = first_offset.saturating_sub(usize::from(first_width).saturating_sub(1));
    let second_low = second_offset.saturating_sub(usize::from(second_width).saturating_sub(1));
    first_low <= second_offset && second_low <= first_offset
}

fn peephole_pass(lines: &[String]) -> Vec<String> {
    let mut output = Vec::with_capacity(lines.len());
    let mut slot_values: BTreeMap<usize, SlotValue> = BTreeMap::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.ends_with(':') {
            slot_values.clear();
            output.push(line.clone());
            continue;
        }

        let Some(inst) = parse_instruction(line) else {
            slot_values.clear();
            output.push(line.clone());
            continue;
        };

        match inst.mnemonic {
            "mov" | "movzx" | "movsx" | "movsxd" => {
                if inst.operands.len() != 2 {
                    slot_values.clear();
                    output.push(line.clone());
                    continue;
                }
                let destination = inst.operands[0];
                let source = inst.operands[1];

                // Store into an exact frame slot.
                if let Some((slot, width)) = parse_frame_slot_mem(destination) {
                    if inst.mnemonic != "mov" {
                        slot_values.clear();
                        output.push(line.clone());
                        continue;
                    }
                    // A store can partially overwrite a wider slot (or a
                    // narrower field): forget every cached value whose bytes
                    // overlap the destination range.
                    slot_values.retain(|&tracked_offset, &mut (_, tracked_width)| {
                        !frame_ranges_overlap(tracked_offset, tracked_width, slot, width)
                    });
                    if let Some(register) = gpr_index(source) {
                        slot_values.insert(slot, (register, width));
                    }
                    output.push(line.clone());
                    continue;
                }

                // Load from an exact frame slot.
                if let Some((slot, load_width)) = parse_frame_slot_mem(source) {
                    let Some(destination_register) = gpr_index(destination) else {
                        slot_values.clear();
                        output.push(line.clone());
                        continue;
                    };

                    let forwarded = slot_values.get(&slot).and_then(|&(register, width)| {
                        if width == load_width {
                            Some(gpr_name(register, width))
                        } else {
                            None
                        }
                    });

                    let candidate = if let Some(register_name) = forwarded {
                        format_instruction(
                            inst.indent,
                            inst.mnemonic,
                            &[destination.to_string(), register_name.to_string()],
                        )
                    } else {
                        line.clone()
                    };

                    // The destination now holds this slot's value in its low
                    // bits, so record the new location and forget the old
                    // contents of the destination register.
                    slot_values.retain(|_, &mut (register, _)| register != destination_register);
                    slot_values.insert(slot, (destination_register, load_width));

                    if is_self_move(&candidate) {
                        continue;
                    }
                    output.push(candidate);
                    continue;
                }

                // Register/register, register/immediate or non-frame memory.
                if let Some(destination_register) = gpr_index(destination) {
                    slot_values.retain(|_, &mut (register, _)| register != destination_register);
                    if is_self_move(line) {
                        continue;
                    }
                    output.push(line.clone());
                    continue;
                }

                // A store through an arbitrary pointer may alias any frame
                // slot; drop all forwarded state.
                slot_values.clear();
                output.push(line.clone());
            }
            "movabs" | "lea" => {
                if let Some(destination) = inst.operands.first() {
                    if let Some(destination_register) = gpr_index(destination) {
                        slot_values
                            .retain(|_, &mut (register, _)| register != destination_register);
                        output.push(line.clone());
                        continue;
                    }
                }
                slot_values.clear();
                output.push(line.clone());
            }
            _ => {
                slot_values.clear();
                output.push(line.clone());
            }
        }
    }

    output
}

fn is_self_move(line: &str) -> bool {
    let Some(inst) = parse_instruction(line) else {
        return false;
    };
    if inst.mnemonic != "mov" || inst.operands.len() != 2 {
        return false;
    }
    let destination = inst.operands[0];
    if destination != inst.operands[1] {
        return false;
    }
    // Only a 64-bit move is a true no-op. A 32-bit `mov eax, eax` zeroes the
    // upper half of rax and is emitted deliberately for zero-extension.
    GPRS.iter().any(|register| register.full == destination)
}

fn remove_redundant_copies(lines: &[String]) -> Vec<String> {
    let mut output: Vec<String> = Vec::with_capacity(lines.len());
    for line in lines {
        if let Some(previous) = output.last() {
            if is_redundant_copy(previous, line) {
                continue;
            }
        }
        output.push(line.clone());
    }
    output
}

fn is_redundant_copy(previous: &str, current: &str) -> bool {
    let (Some(prev_inst), Some(cur_inst)) =
        (parse_instruction(previous), parse_instruction(current))
    else {
        return false;
    };
    if prev_inst.mnemonic != "mov"
        || cur_inst.mnemonic != "mov"
        || prev_inst.operands.len() != 2
        || cur_inst.operands.len() != 2
    {
        return false;
    }
    let (prev_dst, prev_src) = (prev_inst.operands[0], prev_inst.operands[1]);
    let (cur_dst, cur_src) = (cur_inst.operands[0], cur_inst.operands[1]);
    if prev_dst == prev_src || cur_dst == cur_src {
        return false;
    }
    if prev_dst == cur_dst && prev_src == cur_src {
        // A repeated `mov reg, reg` is idempotent.
        return gpr_index(prev_dst).is_some() && gpr_index(prev_src).is_some();
    }
    if prev_dst == cur_src && prev_src == cur_dst {
        // `mov A, B` followed by `mov B, A` is a no-op for full 64-bit GPRs.
        return is_full_gpr(prev_dst) && is_full_gpr(prev_src);
    }
    false
}

fn is_full_gpr(name: &str) -> bool {
    GPRS.iter().any(|register| register.full == name)
}

fn remove_fallthrough_jumps(lines: &[String]) -> Vec<String> {
    let mut output = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if let Some(inst) = parse_instruction(line) {
            if inst.mnemonic == "jmp" && inst.operands.len() == 1 {
                let target = inst.operands[0];
                // Keep explicit jumps to phi-edge trampolines: the trampoline
                // labels are part of the edge-copy contract exercised by the
                // assembly tests and are cheap to retain.
                if target.contains("_tmp") {
                    output.push(line.clone());
                    continue;
                }
                let fallthrough_label = format!("{target}:");
                let next_is_target = lines[index + 1..]
                    .iter()
                    .find(|candidate| !candidate.trim().is_empty())
                    .is_some_and(|candidate| candidate.trim() == fallthrough_label);
                if next_is_target {
                    continue;
                }
            }
        }
        output.push(line.clone());
    }
    output
}

// ---------------------------------------------------------------------------
// Linear-scan register allocation
// ---------------------------------------------------------------------------

struct Interval {
    slot: usize,
    start: usize,
    end: usize,
    references: usize,
}

struct Active {
    end: usize,
    slot: usize,
    register: usize,
    references: usize,
}

fn line_supports_slot_rewrite(line: &str, slot: usize) -> bool {
    let Some(inst) = parse_instruction(line) else {
        return false;
    };
    match inst.mnemonic {
        "mov" | "movzx" | "movsx" | "movsxd" => {
            if inst.operands.len() != 2 {
                return false;
            }
            let mut found = false;
            for operand in &inst.operands {
                if let Some((offset, _)) = parse_frame_slot_mem(operand) {
                    if offset == slot {
                        found = true;
                    }
                } else if operand.contains("rbp - ") {
                    return false;
                }
            }
            found
        }
        "movsd" | "movss" => {
            if inst.operands.len() != 2 {
                return false;
            }
            let expected_width = if inst.mnemonic == "movsd" { 8 } else { 4 };
            let mut found = false;
            let mut other_xmm = false;
            for operand in &inst.operands {
                if let Some((offset, width)) = parse_frame_slot_mem(operand) {
                    if offset == slot {
                        if width != expected_width {
                            return false;
                        }
                        found = true;
                    }
                } else if operand.starts_with("xmm") {
                    other_xmm = true;
                } else if operand.contains("rbp - ") {
                    return false;
                }
            }
            found && other_xmm
        }
        _ => false,
    }
}

fn rewrite_line_for_registers(line: &str, assignments: &BTreeMap<usize, usize>) -> String {
    if assignments.is_empty() {
        return line.to_string();
    }
    let Some(inst) = parse_instruction(line) else {
        return line.to_string();
    };
    match inst.mnemonic {
        "mov" | "movzx" | "movsx" | "movsxd" => {
            if inst.operands.len() != 2 {
                return line.to_string();
            }
            let mut changed = false;
            let operands: Vec<String> = inst
                .operands
                .iter()
                .map(|operand| {
                    if let Some((offset, width)) = parse_frame_slot_mem(operand) {
                        if let Some(&register) = assignments.get(&offset) {
                            changed = true;
                            return gpr_name(register, width).to_string();
                        }
                    }
                    (*operand).to_string()
                })
                .collect();
            if changed {
                format_instruction(inst.indent, inst.mnemonic, &operands)
            } else {
                line.to_string()
            }
        }
        "movsd" | "movss" => {
            if inst.operands.len() != 2 {
                return line.to_string();
            }
            let expected_width = if inst.mnemonic == "movsd" { 8 } else { 4 };
            let new_mnemonic = if inst.mnemonic == "movsd" {
                "movq"
            } else {
                "movd"
            };
            let mut changed = false;
            let operands: Vec<String> = inst
                .operands
                .iter()
                .map(|operand| {
                    if let Some((offset, width)) = parse_frame_slot_mem(operand) {
                        if width == expected_width {
                            if let Some(&register) = assignments.get(&offset) {
                                changed = true;
                                return gpr_name(register, width).to_string();
                            }
                        }
                    }
                    (*operand).to_string()
                })
                .collect();
            if changed {
                format_instruction(inst.indent, new_mnemonic, &operands)
            } else {
                line.to_string()
            }
        }
        _ => line.to_string(),
    }
}

fn allocate_registers(lines: &[String], slots: &[SlotAllocation]) -> BTreeMap<usize, usize> {
    let register_pool: Vec<usize> = abi::CALLEE_SAVED_REGS
        .iter()
        .filter_map(|name| gpr_index(name))
        .collect();

    let mut references: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut all_offsets: BTreeSet<usize> = BTreeSet::new();
    let mut lea_offsets: Vec<usize> = Vec::new();
    let mut label_positions: BTreeMap<String, usize> = BTreeMap::new();

    for (line_index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.ends_with(':') {
            label_positions.insert(trimmed.trim_end_matches(':').to_string(), line_index);
            continue;
        }
        let parsed = parse_instruction(line);
        let is_lea = parsed.as_ref().is_some_and(|inst| inst.mnemonic == "lea");
        for offset in find_frame_refs(line) {
            all_offsets.insert(offset);
            references.entry(offset).or_default().push(line_index);
            if is_lea {
                lea_offsets.push(offset);
            }
        }
    }

    let mut backward_spans = Vec::new();
    for (line_index, line) in lines.iter().enumerate() {
        let Some(inst) = parse_instruction(line) else {
            continue;
        };
        if inst.mnemonic.starts_with('j') && inst.operands.len() == 1 {
            if let Some(&target) = label_positions.get(inst.operands[0]) {
                if target < line_index {
                    backward_spans.push((target, line_index));
                }
            }
        }
    }

    let mut intervals = Vec::new();
    for allocation in slots {
        if allocation.size != 8 || allocation.offset == 0 {
            continue;
        }
        let base = allocation.offset;
        let low = base.saturating_sub(allocation.size - 1);

        // Address-taken slots and slots with interior accesses must remain in
        // memory; their bytes can be observed or modified through pointers.
        if lea_offsets
            .iter()
            .any(|&offset| offset >= low && offset <= base)
        {
            continue;
        }
        if all_offsets
            .iter()
            .any(|&offset| offset >= low && offset <= base && offset != base)
        {
            continue;
        }

        let Some(reference_lines) = references.get(&base) else {
            continue;
        };
        if reference_lines.is_empty() {
            continue;
        }
        if !reference_lines
            .iter()
            .all(|&line_index| line_supports_slot_rewrite(&lines[line_index], base))
        {
            continue;
        }

        let mut start = *reference_lines.iter().min().unwrap_or(&0);
        let mut end = *reference_lines.iter().max().unwrap_or(&0);

        // A linear interval is only a safe approximation of liveness when loop
        // backedges are accounted for. Any slot referenced inside a backward
        // branch span is conservatively kept live for the whole span.
        for &(span_start, span_end) in &backward_spans {
            if reference_lines
                .iter()
                .any(|&line_index| line_index >= span_start && line_index <= span_end)
            {
                start = start.min(span_start);
                end = end.max(span_end);
            }
        }

        intervals.push(Interval {
            slot: base,
            start,
            end,
            references: reference_lines.len(),
        });
    }

    intervals.sort_by_key(|interval| (interval.start, interval.end, interval.slot));

    let mut assignments = BTreeMap::new();
    let mut active: Vec<Active> = Vec::new();

    for interval in intervals {
        active.retain(|candidate| candidate.end >= interval.start);

        if let Some(register) = register_pool
            .iter()
            .copied()
            .find(|register| active.iter().all(|entry| entry.register != *register))
        {
            assignments.insert(interval.slot, register);
            active.push(Active {
                end: interval.end,
                slot: interval.slot,
                register,
                references: interval.references,
            });
            continue;
        }

        let Some((worst_index, worst)) = active
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| (entry.references, Reverse(entry.end)))
        else {
            continue;
        };

        let current_key = (interval.references, Reverse(interval.end));
        let worst_key = (worst.references, Reverse(worst.end));
        if current_key <= worst_key {
            // Spill the current interval; it simply keeps its stack slot.
            continue;
        }

        let register = worst.register;
        assignments.remove(&worst.slot);
        active.remove(worst_index);
        assignments.insert(interval.slot, register);
        active.push(Active {
            end: interval.end,
            slot: interval.slot,
            register,
            references: interval.references,
        });
    }

    assignments
}

// ---------------------------------------------------------------------------
// Dead frame-store elimination
// ---------------------------------------------------------------------------

fn eliminate_dead_frame_stores(lines: Vec<String>, slots: &[SlotAllocation]) -> Vec<String> {
    let mut live = vec![false; slots.len()];
    let mut store_owner: Vec<Option<usize>> = vec![None; lines.len()];

    for (line_index, line) in lines.iter().enumerate() {
        let refs = find_frame_refs(line);
        if refs.is_empty() {
            continue;
        }
        let parsed = parse_instruction(line);
        let is_lea = parsed.as_ref().is_some_and(|inst| inst.mnemonic == "lea");
        let store_offset = parsed.as_ref().and_then(|inst| {
            if matches!(inst.mnemonic, "mov" | "movsd" | "movss") && inst.operands.len() == 2 {
                parse_frame_slot_mem(inst.operands[0]).map(|(offset, _)| offset)
            } else {
                None
            }
        });

        for offset in refs {
            let Some(allocation_index) = allocation_index_for_offset(slots, offset) else {
                continue;
            };
            if is_lea {
                live[allocation_index] = true;
            } else if store_offset == Some(offset) {
                store_owner[line_index] = Some(allocation_index);
            } else {
                live[allocation_index] = true;
            }
        }
    }

    lines
        .into_iter()
        .enumerate()
        .filter_map(|(line_index, line)| match store_owner[line_index] {
            Some(allocation_index) if !live[allocation_index] => None,
            _ => Some(line),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(source: &[&str]) -> Vec<String> {
        source.iter().map(|line| (*line).to_string()).collect()
    }

    #[test]
    fn peephole_forwards_slot_store_to_load() {
        let optimized = run_peephole(lines(&[
            "    mov qword ptr [rbp - 16], rax",
            "    mov rcx, qword ptr [rbp - 16]",
            "    mov rdx, rcx",
        ]));
        assert_eq!(
            optimized,
            lines(&[
                "    mov qword ptr [rbp - 16], rax",
                "    mov rcx, rax",
                "    mov rdx, rcx"
            ])
        );
    }

    #[test]
    fn peephole_preserves_zero_extension_self_moves() {
        let input = lines(&["    mov eax, eax", "    mov rbx, rbx"]);
        let optimized = run_peephole(input.clone());
        assert_eq!(optimized, lines(&["    mov eax, eax"]));
    }

    #[test]
    fn peephole_forwards_narrow_loads_with_sign_and_zero_extension() {
        let optimized = run_peephole(lines(&[
            "    mov byte ptr [rbp - 8], al",
            "    movzx ecx, byte ptr [rbp - 8]",
            "    mov dword ptr [rbp - 16], eax",
            "    movsxd rdx, dword ptr [rbp - 16]",
        ]));
        assert_eq!(
            optimized,
            lines(&[
                "    mov byte ptr [rbp - 8], al",
                "    movzx ecx, al",
                "    mov dword ptr [rbp - 16], eax",
                "    movsxd rdx, eax",
            ])
        );
    }

    #[test]
    fn peephole_drops_forwarding_after_alias_store() {
        let optimized = run_peephole(lines(&[
            "    mov qword ptr [rbp - 8], rax",
            "    mov qword ptr [r11], rcx",
            "    mov rdx, qword ptr [rbp - 8]",
        ]));
        assert_eq!(
            optimized,
            lines(&[
                "    mov qword ptr [rbp - 8], rax",
                "    mov qword ptr [r11], rcx",
                "    mov rdx, qword ptr [rbp - 8]",
            ])
        );
    }

    #[test]
    fn peephole_invalidates_overlapping_narrow_slot_cache() {
        let optimized = run_peephole(lines(&[
            "    mov dword ptr [rbp - 4], eax",
            "    mov qword ptr [rbp - 8], rcx",
            "    mov edx, dword ptr [rbp - 4]",
        ]));
        assert_eq!(
            optimized,
            lines(&[
                "    mov dword ptr [rbp - 4], eax",
                "    mov qword ptr [rbp - 8], rcx",
                "    mov edx, dword ptr [rbp - 4]",
            ])
        );
    }

    #[test]
    fn peephole_removes_fallthrough_block_jumps_but_keeps_trampolines() {
        let optimized = run_peephole(lines(&[
            "    jmp .Lfn_1_bb1",
            ".Lfn_1_bb1:",
            "    jmp .Lfn_1_tmp1",
            ".Lfn_1_tmp1:",
        ]));
        assert_eq!(
            optimized,
            lines(&[".Lfn_1_bb1:", "    jmp .Lfn_1_tmp1", ".Lfn_1_tmp1:",])
        );
    }

    #[test]
    fn peephole_forgets_forwarded_values_after_clobber_and_call() {
        let optimized = run_peephole(lines(&[
            "    mov qword ptr [rbp - 16], rax",
            "    movabs rax, 0x1",
            "    mov rcx, qword ptr [rbp - 16]",
            "    mov qword ptr [rbp - 24], rcx",
            "    call av_print",
            "    mov rdx, qword ptr [rbp - 24]",
        ]));
        assert!(optimized.contains(&"    mov rcx, qword ptr [rbp - 16]".to_string()));
        assert!(optimized.contains(&"    mov rdx, qword ptr [rbp - 24]".to_string()));
    }

    #[test]
    fn linear_scan_reuses_registers_for_disjoint_intervals() {
        let slots = [
            SlotAllocation { offset: 8, size: 8 },
            SlotAllocation {
                offset: 16,
                size: 8,
            },
        ];
        let input = lines(&[
            "    mov rax, qword ptr [rbp - 8]",
            "    mov rax, qword ptr [rbp - 16]",
        ]);
        let assignments = allocate_registers(&input, &slots);
        assert_eq!(assignments.len(), 2);
        assert_eq!(assignments.get(&8), assignments.get(&16));
    }

    #[test]
    fn linear_scan_spills_when_pressure_exceeds_callee_saved_pool() {
        let slots: Vec<SlotAllocation> = (0..9)
            .map(|index| SlotAllocation {
                offset: (index + 1) * 8,
                size: 8,
            })
            .collect();
        let mut input = Vec::new();
        for allocation in &slots {
            input.push(format!(
                "    mov rax, qword ptr [rbp - {}]",
                allocation.offset
            ));
        }
        for allocation in &slots {
            input.push(format!(
                "    mov rax, qword ptr [rbp - {}]",
                allocation.offset
            ));
        }
        let assignments = allocate_registers(&input, &slots);
        assert_eq!(assignments.len(), abi::CALLEE_SAVED_REGS.len());
        let registers: BTreeSet<(usize, usize)> = assignments
            .iter()
            .map(|(slot, register)| (*register, *slot))
            .collect();
        assert_eq!(registers.len(), assignments.len());
        let pool: BTreeSet<usize> = abi::CALLEE_SAVED_REGS
            .iter()
            .filter_map(|name| gpr_index(name))
            .collect();
        assert!(assignments.values().all(|register| pool.contains(register)));
    }

    #[test]
    fn linear_scan_extends_loop_referenced_slots_across_backedge() {
        let slots = [
            SlotAllocation { offset: 8, size: 8 },
            SlotAllocation {
                offset: 16,
                size: 8,
            },
            SlotAllocation {
                offset: 24,
                size: 8,
            },
        ];
        let input = lines(&[
            "    mov rax, qword ptr [rbp - 8]",
            ".Lloop:",
            "    mov rax, qword ptr [rbp - 16]",
            "    mov rax, qword ptr [rbp - 24]",
            "    jmp .Lloop",
        ]);
        let assignments = allocate_registers(&input, &slots);
        let loop_slots: BTreeSet<usize> = assignments
            .iter()
            .filter_map(|(slot, register)| {
                if *slot == 16 || *slot == 24 {
                    Some(*register)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(assignments.len(), 3);
        assert_eq!(loop_slots.len(), 2, "loop slots must not share a register");
    }

    #[test]
    fn register_rewrite_translates_widths_and_floats() {
        let assignments = BTreeMap::from([(8, gpr_index("rbx").unwrap())]);
        assert_eq!(
            rewrite_line_for_registers("    mov dword ptr [rbp - 8], eax", &assignments),
            "    mov ebx, eax"
        );
        assert_eq!(
            rewrite_line_for_registers("    movzx eax, byte ptr [rbp - 8]", &assignments),
            "    movzx eax, bl"
        );
        assert_eq!(
            rewrite_line_for_registers("    movsd xmm0, qword ptr [rbp - 8]", &assignments),
            "    movq xmm0, rbx"
        );
        assert_eq!(
            rewrite_line_for_registers("    movss dword ptr [rbp - 8], xmm0", &assignments),
            "    movd ebx, xmm0"
        );
    }

    #[test]
    fn dead_store_elimination_drops_unread_slots_only() {
        let slots = [
            SlotAllocation { offset: 8, size: 8 },
            SlotAllocation {
                offset: 16,
                size: 8,
            },
        ];
        let input = lines(&[
            "    mov qword ptr [rbp - 8], rax",
            "    mov qword ptr [rbp - 16], rax",
            "    mov rcx, qword ptr [rbp - 16]",
        ]);
        let optimized = eliminate_dead_frame_stores(input, &slots);
        assert_eq!(
            optimized,
            lines(&[
                "    mov qword ptr [rbp - 16], rax",
                "    mov rcx, qword ptr [rbp - 16]",
            ])
        );
    }

    #[test]
    fn dead_store_elimination_keeps_unread_store_when_address_is_taken() {
        let slots = [SlotAllocation { offset: 8, size: 8 }];
        let input = lines(&["    lea rax, [rbp - 8]", "    mov qword ptr [rbp - 8], rax"]);
        let optimized = eliminate_dead_frame_stores(input.clone(), &slots);
        assert_eq!(optimized, input);
    }

    #[test]
    fn address_taken_slots_are_not_register_allocated() {
        let slots = [SlotAllocation { offset: 8, size: 8 }];
        let input = lines(&[
            "    lea r10, [rbp - 8]",
            "    mov rax, qword ptr [rbp - 8]",
            "    mov qword ptr [rbp - 8], rax",
        ]);
        let assignments = allocate_registers(&input, &slots);
        assert!(assignments.is_empty());
    }
}
