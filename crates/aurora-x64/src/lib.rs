//! Native x86-64 backend for Aurora's typed MIR.
//!
//! P2.1 provides the end-to-end pipeline: typed MIR is lowered directly to
//! Intel-syntax x86-64 assembly for the host (Windows x64 MS ABI first), then
//! assembled and linked with the shared C runtime through the system toolchain.
//! The backend has no dependency on `aurora-vm`, bytecode, or LLVM IR.

mod abi;
mod assembler;
mod layout;
mod optimize;

use aurora_mir::Module;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

pub use assembler::generate_assembly;

/// Errors produced by the x86-64 backend.
#[derive(Debug, Error, PartialEq, Clone)]
pub enum X64Error {
    /// A MIR construct has not been implemented in the x86-64 backend yet.
    #[error("unsupported construct in x86-64 backend: {0}")]
    Unsupported(String),
    /// Assembler/linker invocation failed.
    #[error("x86-64 toolchain error: {0}")]
    Toolchain(String),
    /// Filesystem operation failed.
    #[error("I/O error: {0}")]
    Io(String),
}

/// Options controlling x86-64 code generation and linking.
#[derive(Debug, Clone)]
pub struct X64Options {
    /// Optimization level forwarded to the C runtime compilation.
    pub opt_level: u8,
    /// Optional target triple; cross-target compilation is not supported yet.
    pub target: Option<String>,
    /// Link-time optimization; reserved for future toolchain integration.
    pub lto: bool,
}

impl Default for X64Options {
    fn default() -> Self {
        Self {
            opt_level: 2,
            target: None,
            lto: false,
        }
    }
}

/// Generates x86-64 assembly text for a MIR module.
///
/// # Errors
///
/// Returns [`X64Error::Unsupported`] when the module uses a MIR construct not
/// yet implemented by the x86-64 backend.
pub fn compile_assembly_text(module: &Module) -> Result<String, X64Error> {
    generate_assembly(module)
}

/// Compiles a MIR module to a native executable at `output`.
///
/// The generated assembly and the shared C runtime are written to a temporary
/// directory, assembled and linked with the system `clang`, and the temporary
/// files are cleaned up afterwards.
///
/// # Errors
///
/// Returns [`X64Error`] when code generation, toolchain invocation or linking
/// fails.
pub fn compile_module(
    module: &Module,
    output: &Path,
    options: &X64Options,
) -> Result<(), X64Error> {
    if options.target.is_some() {
        return Err(X64Error::Unsupported(
            "cross-target compilation is not supported by the x86-64 backend yet".to_string(),
        ));
    }
    if options.lto {
        return Err(X64Error::Unsupported(
            "LTO is not supported by the x86-64 backend yet".to_string(),
        ));
    }

    let assembly = generate_assembly(module)?;
    let clang = find_clang().ok_or_else(|| {
        X64Error::Toolchain(
            "clang was not found. Install LLVM or set the AURORA_CLANG environment variable."
                .to_string(),
        )
    })?;

    let workspace = temp_directory();
    std::fs::create_dir_all(&workspace).map_err(|error| io_error(&error))?;
    let assembly_path = workspace.join("module.s");
    let runtime_path = workspace.join("aurora_runtime.c");
    std::fs::write(&assembly_path, assembly).map_err(|error| io_error(&error))?;
    std::fs::write(&runtime_path, aurora_runtime::runtime_c()).map_err(|error| io_error(&error))?;

    let mut command = Command::new(&clang);
    command
        .arg(&assembly_path)
        .arg(&runtime_path)
        .arg("-o")
        .arg(output)
        .arg(format!("-O{}", options.opt_level.min(3)))
        .arg("-Wno-override-module");

    let result = command.output().map_err(|error| io_error(&error))?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        cleanup(&workspace);
        return Err(X64Error::Toolchain(format!(
            "clang exited with {}: {}",
            result.status,
            stderr.trim()
        )));
    }

    cleanup(&workspace);
    Ok(())
}

/// Attempts to locate a usable `clang` executable for assembling and linking.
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

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn temp_directory() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "aurora-x64-{}-{nanos}-{sequence}",
        std::process::id()
    ))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_dir_all(path);
}

fn io_error(error: &std::io::Error) -> X64Error {
    X64Error::Io(error.to_string())
}
