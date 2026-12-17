//! Shared native runtime support for Aurora AOT backends.
//!
//! The runtime is written in C and exposes a stable C ABI (`av_*` helpers) so
//! both the LLVM backend and the native x86-64 backend share the same dynamic
//! value representation without depending on the VM or bytecode pipeline.

pub mod natives;

/// Returns the C runtime bundled with the backend.
#[must_use]
pub fn runtime_c() -> &'static str {
    include_str!("aurora_runtime.c")
}
