//! Typed mid-level intermediate representation for Aurora.
//!
//! MIR sits between semantic analysis and code generation. It provides:
//!
//! - a control-flow graph of basic blocks with explicit terminators,
//! - typed locals and places instead of untyped stack slots,
//! - explicit aggregate construction for structs, enums, tuples and arrays,
//! - a textual printer and a verifier used by tests and tooling.
//!
//! The first P1 slice lowers the core language. Constructs that are not
//! lowered yet produce [`LowerError`] diagnostics rather than malformed MIR.

pub mod lower;
pub mod mir;
pub mod pass;
pub mod print;
pub mod types;
pub mod verify;

pub use lower::{lower_program, LowerError};
pub use mir::*;
pub use pass::{
    mem2reg, mem2reg_function, optimize_function, optimize_module, simplify_function,
    simplify_module,
};
pub use print::{print_function, print_module};
pub use types::{mir_type_from_ast, mir_type_from_name, MirType};
pub use verify::{verify_module, MirError};
