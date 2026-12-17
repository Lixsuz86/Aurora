//! CLI argument parsing and definitions using Clap.

use clap::{Parser as ClapParser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Native code generation pipeline selected by `aurora aot`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum AotBackend {
    /// Existing bytecode-to-LLVM backend (default while MIR parity is built).
    #[default]
    Bytecode,
    /// Typed MIR-to-LLVM pipeline (P1, scalar subset).
    Mir,
    /// Native x86-64 backend consuming typed MIR directly (P2, Windows x64 first).
    X64,
}

#[derive(ClapParser, Debug)]
#[command(
    name = "aurora",
    about = "Aurora: High-level ergonomics, low-level power",
    version,
    long_about = "The official compiler, runtime, and developer toolchain for the Aurora programming language."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Optional file to run directly (e.g. `aurora script.au`)
    pub file: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Execute an Aurora source file (*.au) or compiled bytecode (*.aub)
    Run {
        /// File path (*.au or *.aub)
        file: PathBuf,
        /// Dump disassembled bytecode before execution
        #[arg(short, long)]
        disasm: bool,
        /// Optional arguments passed to the script
        #[arg(last = true)]
        args: Vec<String>,
    },

    /// Compile Aurora source code to bytecode bundle (*.aub)
    Build {
        /// Source file path (*.au)
        file: PathBuf,
        /// Output path for compiled bytecode bundle (*.aub)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Enable optimizations
        #[arg(short = 'O', long)]
        optimize: bool,
        /// Dump disassembled bytecode
        #[arg(short, long)]
        disasm: bool,
    },

    /// Compile Aurora source to a native executable through LLVM (AOT)
    Aot {
        /// Source file path (*.au)
        file: PathBuf,
        /// Output executable path
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// LLVM optimization level (0-3)
        #[arg(short = 'O', long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(0..=3))]
        opt: u8,
        /// Target triple, for example x86_64-unknown-linux-gnu
        #[arg(long)]
        target: Option<String>,
        /// Enable link-time optimization (LTO)
        #[arg(long)]
        lto: bool,
        /// Also write the generated LLVM IR next to the output
        #[arg(long)]
        emit_llvm: bool,
        /// Also write the generated x86-64 assembly next to the output
        #[arg(long)]
        emit_asm: bool,
        /// Code generation pipeline
        #[arg(long, value_enum, default_value_t = AotBackend::Bytecode)]
        backend: AotBackend,
    },

    /// Lower a source file to typed MIR and print it
    Mir {
        /// Source file path (*.au)
        file: PathBuf,
    },

    /// Check syntax and types without executing
    Check {
        /// Source file path (*.au)
        file: PathBuf,
        /// Emit machine-readable JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },

    /// Format Aurora source files
    Fmt {
        /// Source file path(s) to format
        files: Vec<PathBuf>,
        /// Check if files are formatted without writing changes
        #[arg(long)]
        check: bool,
        /// Emit machine-readable JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },

    /// Rewrite Aurora sources from the pre-0.2 syntax to syntax v2
    Migrate {
        /// Source file path(s) to migrate
        files: Vec<PathBuf>,
        /// Report files that would change without writing them
        #[arg(long)]
        check: bool,
        /// Emit machine-readable JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },

    /// Start the interactive Read-Eval-Print Loop (REPL)
    Repl,

    /// Show version and build info
    Version,
}
