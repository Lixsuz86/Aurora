//! CLI argument parsing and definitions using Clap.

use clap::{Parser as ClapParser, Subcommand};
use std::path::PathBuf;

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

    /// Check syntax and types without executing
    Check {
        /// Source file path (*.au)
        file: PathBuf,
    },

    /// Format Aurora source files
    Fmt {
        /// Source file path(s) to format
        files: Vec<PathBuf>,
        /// Check if files are formatted without writing changes
        #[arg(long)]
        check: bool,
    },

    /// Start the interactive Read-Eval-Print Loop (REPL)
    Repl,

    /// Show version and build info
    Version,
}
