//! Native AOT backend for Aurora.
//!
//! The backend lowers Aurora's stack-based bytecode (the language IR) to
//! textual LLVM IR. Each Aurora value is a tagged `%av` struct that is passed
//! around by pointer, and every dynamic operation is implemented by a small C
//! runtime (`aurora_runtime.c`) that is linked into the final executable.
//!
//! The generated IR is compiled by `clang`, which emits platform-native object
//! code and links an executable for the host (or a `--target` triple).

mod ir;
mod mir_llvm;
mod natives;

use aurora_ast::ast::Program;
use aurora_mir::Module as MirModule;
use aurora_vm::BytecodeCompiler;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

pub use ir::generate_ir;
pub use mir_llvm::generate_ir as generate_mir_ir;

/// Errors produced while lowering Aurora IR or invoking the native toolchain.
#[derive(Debug, Error, PartialEq, Clone)]
pub enum CodegenError {
    #[error("unsupported construct in native backend: {0}")]
    Unsupported(String),
    #[error("indirect calls are not supported by the native backend")]
    IndirectCall,
    #[error("unknown function or native function '{0}' in native backend")]
    UnknownSymbol(String),
    #[error("native backend stack underflow at instruction {0}")]
    StackUnderflow(usize),
    #[error("inconsistent stack depth at instruction {0}")]
    InconsistentStack(usize),
    #[error("bytecode compilation failed: {0}")]
    Compilation(String),
    #[error("native toolchain error: {0}")]
    Toolchain(String),
    #[error("I/O error: {0}")]
    Io(String),
}

/// Options controlling native code generation and linking.
#[derive(Debug, Clone)]
pub struct NativeOptions {
    /// LLVM optimization level, `0` through `3`.
    pub opt_level: u8,
    /// Optional target triple, for example `x86_64-unknown-linux-gnu`.
    pub target: Option<String>,
    /// Enable link-time optimization.
    pub lto: bool,
}

impl Default for NativeOptions {
    fn default() -> Self {
        Self {
            opt_level: 2,
            target: None,
            lto: false,
        }
    }
}

/// Generates LLVM IR for `program` using the host target.
pub fn generate_program_ir(program: &Program) -> Result<String, CodegenError> {
    generate_ir(program, None)
}

/// Lowers `program` to typed MIR, verifying it before returning.
///
/// # Errors
///
/// Returns [`CodegenError::Compilation`] when lowering or verification fails.
pub fn lower_to_mir(program: &Program) -> Result<MirModule, CodegenError> {
    let mut module = aurora_mir::lower_program(program).map_err(|errors| {
        let messages = errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ");
        CodegenError::Compilation(format!("MIR lowering failed: {messages}"))
    })?;

    aurora_mir::optimize_module(&mut module);

    aurora_mir::verify_module(&module).map_err(|errors| {
        let messages = errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ");
        CodegenError::Compilation(format!("MIR verification failed: {messages}"))
    })?;

    Ok(module)
}

/// Compiles `program` into a native executable through typed MIR.
///
/// This is the P1 native path. It lowers the AST to MIR, verifies it, and then
/// emits LLVM IR directly from the typed representation.
pub fn compile_native_via_mir(
    program: &Program,
    output: &Path,
    options: &NativeOptions,
) -> Result<(), CodegenError> {
    let module = lower_to_mir(program)?;
    let ir = generate_mir_ir(&module, options.target.as_deref())?;
    compile_ir(&ir, output, options)
}

/// Compiles `program` into a native executable at `output`.
///
/// This writes the generated IR and the bundled C runtime to a temporary
/// directory, invokes `clang`, and removes the temporary files afterwards.
pub fn compile_native(
    program: &Program,
    output: &Path,
    options: &NativeOptions,
) -> Result<(), CodegenError> {
    let ir = generate_ir(program, options.target.as_deref())?;
    compile_ir(&ir, output, options)
}

fn compile_ir(ir: &str, output: &Path, options: &NativeOptions) -> Result<(), CodegenError> {
    let clang = find_clang().ok_or_else(|| {
        CodegenError::Toolchain(
            "clang was not found. Install LLVM or set the AURORA_CLANG environment variable."
                .to_string(),
        )
    })?;

    let workspace = temp_directory();
    std::fs::create_dir_all(&workspace).map_err(|error| io_error(&error))?;
    let ir_path = workspace.join("module.ll");
    let runtime_path = workspace.join("aurora_runtime.c");
    std::fs::write(&ir_path, ir).map_err(|error| io_error(&error))?;
    std::fs::write(&runtime_path, runtime_c()).map_err(|error| io_error(&error))?;

    let mut command = Command::new(&clang);
    command
        .arg(&ir_path)
        .arg(&runtime_path)
        .arg("-o")
        .arg(output);
    command.arg(format!("-O{}", options.opt_level.min(3)));
    if options.lto {
        command.arg("-flto");
        command.arg("-fuse-ld=lld");
    }
    if let Some(target) = &options.target {
        command.arg(format!("--target={target}"));
    } else {
        command.arg("-Wno-override-module");
    }

    let result = command.output().map_err(|error| io_error(&error))?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        cleanup(&workspace);
        return Err(CodegenError::Toolchain(format!(
            "clang exited with {}: {}",
            result.status,
            stderr.trim()
        )));
    }

    cleanup(&workspace);
    Ok(())
}

/// Returns the C runtime bundled with the backend.
#[must_use]
pub fn runtime_c() -> &'static str {
    include_str!("runtime/aurora_runtime.c")
}

/// Attempts to locate a usable `clang` executable.
#[must_use]
pub fn find_clang() -> Option<PathBuf> {
    if let Ok(configured) = std::env::var("AURORA_CLANG") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Some(path);
        }
    }

    if Command::new("clang")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        return Some(PathBuf::from("clang"));
    }

    let mut candidates = Vec::new();
    if cfg!(windows) {
        candidates.push(PathBuf::from(r"C:\Program Files\LLVM\bin\clang.exe"));
        candidates.push(PathBuf::from(r"C:\Program Files (x86)\LLVM\bin\clang.exe"));
    } else {
        candidates.push(PathBuf::from("/usr/bin/clang"));
        candidates.push(PathBuf::from("/usr/local/bin/clang"));
        candidates.push(PathBuf::from("/opt/homebrew/opt/llvm/bin/clang"));
    }

    candidates.into_iter().find(|path| path.is_file())
}

/// Monotonic counter that guarantees a unique temporary directory even when
/// several compilations start within the same clock tick (for example parallel
/// tests). `SystemTime` alone is too coarse on some platforms and caused
/// concurrent builds to overwrite each other's `module.ll`.
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn temp_directory() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "aurora-aot-{}-{nanos}-{sequence}",
        std::process::id()
    ))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_dir_all(path);
}

fn io_error(error: &std::io::Error) -> CodegenError {
    CodegenError::Io(error.to_string())
}

/// Compiles a `Program` to bytecode and then to LLVM IR.
pub(crate) fn compile_to_ir(
    program: &Program,
    target: Option<&str>,
) -> Result<String, CodegenError> {
    let compiled = BytecodeCompiler::new()
        .compile(program)
        .map_err(|error| CodegenError::Compilation(error.to_string()))?;
    ir::generate_module(&compiled, target)
}
