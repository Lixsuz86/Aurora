//! Native x86-64 backend for Aurora's typed MIR.
//!
//! Typed MIR is lowered directly to Intel-syntax x86-64 assembly for the host
//! (Windows x64 MS ABI first). The backend encodes that assembly itself into
//! x86-64 machine code and writes a relocatable COFF object without invoking
//! an external assembler. Only the shared C runtime compilation and the final
//! link use the system toolchain (`AURORA_CC`/`AURORA_LINKER`, clang, gcc/cc,
//! lld-link, link). The backend has no dependency on `aurora-vm`, bytecode, or
//! LLVM IR.

mod abi;
mod assembler;
mod coff;
mod encoder;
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
    /// The backend's object encoder rejected the generated assembly.
    #[error("x86-64 encoding error: {0}")]
    Encoding(String),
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

/// Assembles backend-generated Intel-syntax text into a COFF object image.
///
/// Instruction selection, encoding and object layout are all performed inside
/// the backend; no external assembler is invoked.
///
/// # Errors
///
/// Returns [`X64Error::Encoding`] when the text contains an instruction form or
/// directive outside the backend's encoder subset.
pub fn assemble_text(assembly: &str) -> Result<Vec<u8>, X64Error> {
    let artifact = encoder::assemble_assembly(assembly)?;
    coff::write_coff(&artifact)
}

/// Generates a Windows x64 COFF object file for a MIR module.
///
/// The returned bytes are a relocatable `IMAGE_FILE_MACHINE_AMD64` object with
/// the backend's own machine code in `.text` and string literals in `.rdata`.
///
/// # Errors
///
/// Returns [`X64Error::Unsupported`] for unsupported MIR and
/// [`X64Error::Encoding`] if code generation produces an invalid instruction.
pub fn generate_object(module: &Module) -> Result<Vec<u8>, X64Error> {
    let assembly = generate_assembly(module)?;
    assemble_text(&assembly)
}

/// Compiles a MIR module to a native executable at `output`.
///
/// The backend encodes the module directly to a COFF object with its own
/// x86-64 encoder. Only the shared C runtime compilation and final linker
/// invocation use the system toolchain, discovered through `AURORA_CC`,
/// `AURORA_LINKER`, `clang`, `gcc`/`cc`, `lld-link` and `link`.
///
/// # Errors
///
/// Returns [`X64Error`] when code generation, object encoding, toolchain
/// invocation or linking fails.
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

    let object = generate_object(module)?;
    let compilers = c_compiler_candidates();
    if compilers.is_empty() {
        return Err(X64Error::Toolchain(
            "no C compiler was found for the runtime. Install clang or gcc/cc, or set AURORA_CC."
                .to_string(),
        ));
    }

    let workspace = temp_directory();
    std::fs::create_dir_all(&workspace).map_err(|error| io_error(&error))?;
    let module_object = workspace.join("module.obj");
    let runtime_path = workspace.join("aurora_runtime.c");
    let runtime_object = workspace.join("aurora_runtime.obj");
    std::fs::write(&module_object, object).map_err(|error| io_error(&error))?;
    std::fs::write(&runtime_path, aurora_runtime::runtime_c()).map_err(|error| io_error(&error))?;

    // 1. Compile the shared C runtime, falling back through discovered C
    //    compilers when the preferred candidate fails.
    let mut compile_failures = Vec::new();
    let mut selected_compiler = None;
    for compiler in &compilers {
        let mut compile = Command::new(compiler);
        compile
            .arg("-c")
            .arg(&runtime_path)
            .arg("-o")
            .arg(&runtime_object)
            .arg(format!("-O{}", options.opt_level.min(3)));
        if is_clang_like(compiler) {
            compile.arg("-Wno-override-module");
        }
        match compile.output() {
            Ok(result) if result.status.success() => {
                selected_compiler = Some(compiler.clone());
                break;
            }
            Ok(result) => {
                let stderr = String::from_utf8_lossy(&result.stderr);
                compile_failures.push(format!(
                    "'{}' exited with {}: {}",
                    compiler.display(),
                    result.status,
                    stderr.trim()
                ));
            }
            Err(error) => {
                compile_failures.push(format!("'{}': {error}", compiler.display()));
            }
        }
    }
    let Some(compiler) = selected_compiler else {
        cleanup(&workspace);
        return Err(X64Error::Toolchain(format!(
            "C runtime compilation failed with all discovered compilers: {}",
            compile_failures.join("; ")
        )));
    };

    // 2. Link the module object and runtime object, trying every discovered
    //    compiler driver or system linker candidate in order.
    let linkers = linker_candidates(&compiler);
    if linkers.is_empty() {
        cleanup(&workspace);
        return Err(X64Error::Toolchain(
            "no linker was found. Install clang, gcc, lld-link or link, or set AURORA_LINKER."
                .to_string(),
        ));
    }
    let mut failures = Vec::new();
    for linker in &linkers {
        let mut command = Command::new(&linker.path);
        match linker.style {
            LinkerStyle::Driver => {
                command
                    .arg(&module_object)
                    .arg(&runtime_object)
                    .arg("-o")
                    .arg(output)
                    .arg(format!("-O{}", options.opt_level.min(3)));
                if is_clang_like(&linker.path) {
                    command.arg("-Wno-override-module");
                }
            }
            LinkerStyle::Msvc => {
                command
                    .arg("/nologo")
                    .arg("/subsystem:console")
                    .arg(format!("/out:{}", output.display()))
                    .arg(&module_object)
                    .arg(&runtime_object)
                    .arg("libcmt.lib")
                    .arg("oldnames.lib")
                    .arg("kernel32.lib");
            }
        }
        match command.output() {
            Ok(result) if result.status.success() => {
                cleanup(&workspace);
                return Ok(());
            }
            Ok(result) => {
                let stderr = String::from_utf8_lossy(&result.stderr);
                failures.push(format!(
                    "'{}' exited with {}: {}",
                    linker.path.display(),
                    result.status,
                    stderr.trim()
                ));
            }
            Err(error) => {
                failures.push(format!("'{}': {error}", linker.path.display()));
            }
        }
    }

    cleanup(&workspace);
    Err(X64Error::Toolchain(format!(
        "linking failed with all discovered linkers: {}",
        failures.join("; ")
    )))
}

/// Locates a usable `clang` executable for the LLVM pipeline and for tests.
#[must_use]
pub fn find_clang() -> Option<PathBuf> {
    if let Ok(configured) = std::env::var("AURORA_CLANG") {
        let path = PathBuf::from(configured);
        if executable_available(&path) {
            return Some(path);
        }
    }
    find_in_path("clang").or_else(|| known_clang_paths().into_iter().find(|path| path.is_file()))
}

/// Locates a C compiler for compiling the shared runtime.
///
/// Search order: `AURORA_CC`, `clang`, `gcc`, `cc`, then well-known install
/// locations for LLVM and MinGW toolchains. Unavailable or failing candidates
/// fall back to the next entry.
#[must_use]
pub fn find_c_compiler() -> Option<PathBuf> {
    c_compiler_candidates().into_iter().next()
}

fn push_unique_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

fn c_compiler_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(configured) = std::env::var("AURORA_CC") {
        let path = PathBuf::from(configured);
        if executable_available(&path) {
            push_unique_path(&mut candidates, path);
        }
    }
    for name in ["clang", "gcc", "cc"] {
        if let Some(path) = find_in_path(name) {
            push_unique_path(&mut candidates, path);
        }
    }
    for path in known_clang_paths().into_iter().chain(known_gcc_paths()) {
        if path.is_file() {
            push_unique_path(&mut candidates, path);
        }
    }
    candidates
}

/// Returns true when both a C runtime compiler and a linker candidate are
/// available on this machine.
#[must_use]
pub fn toolchain_available() -> bool {
    find_c_compiler().is_some_and(|compiler| !linker_candidates(&compiler).is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkerStyle {
    /// Compiler driver (`clang`, `gcc`, `cc`) that links objects and CRT.
    Driver,
    /// Direct MSVC-style linker (`lld-link`, `link`).
    Msvc,
}

#[derive(Debug, Clone)]
struct LinkerCandidate {
    path: PathBuf,
    style: LinkerStyle,
}

fn linker_style_for(path: &Path) -> LinkerStyle {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.contains("lld-link") || name == "link" || name == "link.exe" {
        LinkerStyle::Msvc
    } else {
        LinkerStyle::Driver
    }
}

fn linker_candidates(compiler: &Path) -> Vec<LinkerCandidate> {
    let mut candidates: Vec<LinkerCandidate> = Vec::new();
    let mut push_candidate = |path: PathBuf, style: LinkerStyle| {
        if !candidates.iter().any(|candidate| candidate.path == path) {
            candidates.push(LinkerCandidate { path, style });
        }
    };

    if let Ok(configured) = std::env::var("AURORA_LINKER") {
        let path = PathBuf::from(configured);
        if executable_available(&path) {
            push_candidate(path.clone(), linker_style_for(&path));
        }
    }
    if executable_available(compiler) {
        push_candidate(compiler.to_path_buf(), LinkerStyle::Driver);
    }
    for name in ["clang", "gcc", "cc"] {
        if let Some(path) = find_in_path(name) {
            push_candidate(path, LinkerStyle::Driver);
        }
    }
    for name in ["lld-link", "link"] {
        if let Some(path) = find_in_path(name) {
            push_candidate(path, LinkerStyle::Msvc);
        }
    }
    for path in known_clang_paths() {
        if path.is_file() {
            push_candidate(path, LinkerStyle::Driver);
        }
    }
    for name in ["lld-link", "link"] {
        for path in known_linker_paths(name) {
            if path.is_file() {
                push_candidate(path, LinkerStyle::Msvc);
            }
        }
    }
    candidates
}

fn is_clang_like(path: &Path) -> bool {
    path.file_stem().is_some_and(|stem| {
        stem.to_string_lossy()
            .to_ascii_lowercase()
            .contains("clang")
    })
}

fn known_clang_paths() -> Vec<PathBuf> {
    if cfg!(windows) {
        vec![
            PathBuf::from(r"C:\Program Files\LLVM\bin\clang.exe"),
            PathBuf::from(r"C:\Program Files (x86)\LLVM\bin\clang.exe"),
        ]
    } else {
        vec![
            PathBuf::from("/usr/bin/clang"),
            PathBuf::from("/usr/local/bin/clang"),
            PathBuf::from("/opt/homebrew/opt/llvm/bin/clang"),
        ]
    }
}

fn known_gcc_paths() -> Vec<PathBuf> {
    if cfg!(windows) {
        vec![
            PathBuf::from(r"C:\msys64\mingw64\bin\gcc.exe"),
            PathBuf::from(r"C:\msys64\ucrt64\bin\gcc.exe"),
            PathBuf::from(r"C:\mingw64\bin\gcc.exe"),
        ]
    } else {
        vec![
            PathBuf::from("/usr/bin/gcc"),
            PathBuf::from("/usr/bin/cc"),
            PathBuf::from("/usr/local/bin/cc"),
        ]
    }
}

fn known_linker_paths(name: &str) -> Vec<PathBuf> {
    if cfg!(windows) {
        let executable = format!("{name}.exe");
        let mut paths = vec![
            PathBuf::from(r"C:\Program Files\LLVM\bin").join(&executable),
            PathBuf::from(r"C:\Program Files (x86)\LLVM\bin").join(&executable),
        ];
        // MSVC link.exe commonly lives in the Visual Studio Build Tools tree.
        for root in [
            r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC",
            r"C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Tools\MSVC",
            r"C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Tools\MSVC",
        ] {
            let root = Path::new(root);
            if let Ok(entries) = std::fs::read_dir(root) {
                for entry in entries.flatten() {
                    let candidate = entry
                        .path()
                        .join("bin")
                        .join("Hostx64")
                        .join("x64")
                        .join(&executable);
                    if candidate.is_file() {
                        paths.push(candidate);
                    }
                }
            }
        }
        paths
    } else {
        vec![
            PathBuf::from("/usr/bin/lld-link"),
            PathBuf::from("/usr/bin/ld"),
        ]
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            let direct = directory.join(name);
            if direct.is_file() {
                return Some(direct);
            }
            if cfg!(windows) && !name.to_ascii_lowercase().ends_with(".exe") {
                let with_exe = directory.join(format!("{name}.exe"));
                if with_exe.is_file() {
                    return Some(with_exe);
                }
            }
        }
    }
    None
}

fn executable_available(path: &Path) -> bool {
    if path.components().count() > 1 || path.is_absolute() {
        return path.is_file();
    }
    let name = path.to_string_lossy();
    find_in_path(&name).is_some()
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
