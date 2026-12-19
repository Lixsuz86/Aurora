//! Windows x86-64 (MS ABI) calling convention helpers.
//!
//! The backend currently targets the Windows x64 ABI only. Keeping register
//! tables and frame offsets here makes it possible to add System V AMD64 later
//! without touching instruction selection.

/// Integer argument registers in positional order (first four arguments).
pub const INT_ARG_REGS: [&str; 4] = ["rcx", "rdx", "r8", "r9"];

/// Floating-point argument registers in positional order (first four arguments).
pub const FLOAT_ARG_REGS: [&str; 4] = ["xmm0", "xmm1", "xmm2", "xmm3"];

/// Windows x64 requires 32 bytes of shadow space before every call.
pub const SHADOW_SPACE: usize = 32;

/// General-purpose registers that a Windows x64 callee must preserve.
///
/// `rbp` and `rsp` are omitted because the frame and stack pointers are managed
/// by the prologue/epilogue, not by the register allocator.
pub const CALLEE_SAVED_REGS: [&str; 7] = ["rbx", "rsi", "rdi", "r12", "r13", "r14", "r15"];

/// Rounds `value` up to the next multiple of `align`.
///
/// `align` must be non-zero.
pub const fn align_up(value: usize, align: usize) -> usize {
    if align <= 1 {
        value
    } else {
        let remainder = value % align;
        if remainder == 0 {
            value
        } else {
            value + (align - remainder)
        }
    }
}

/// Returns the stack offset from `rbp` for incoming stack argument `index`.
///
/// `index` is the zero-based argument index and must be at least four.
pub const fn incoming_stack_arg_offset(index: usize) -> usize {
    SHADOW_SPACE + 16 + (index - 4) * 8
}

/// Returns the stack offset from `rsp` for outgoing stack argument `index`.
///
/// `index` is the zero-based argument index and must be at least four.
pub const fn outgoing_stack_arg_offset(index: usize) -> usize {
    SHADOW_SPACE + (index - 4) * 8
}
