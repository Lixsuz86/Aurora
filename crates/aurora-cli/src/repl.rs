//! Aurora Interactive Read-Eval-Print Loop (REPL).

use aurora_ast::FileId;
use aurora_lexer::{Diagnostic, DiagnosticLevel, Lexer};
use aurora_parser::Parser;
use aurora_sema::SemanticAnalyzer;
use aurora_vm::{BytecodeCompiler, Value, Vm};
use std::io::{self, BufRead, Write};

/// Interactive REPL session maintaining persistent execution state.
pub struct Repl {
    vm: Vm,
    analyzer: SemanticAnalyzer,
    show_disasm: bool,
}

impl Default for Repl {
    fn default() -> Self {
        Self::new()
    }
}

impl Repl {
    /// Creates a new REPL session.
    #[must_use]
    pub fn new() -> Self {
        Self {
            vm: Vm::new(),
            analyzer: SemanticAnalyzer::new(),
            show_disasm: false,
        }
    }

    /// Starts the interactive read-eval-print loop.
    pub fn run(&mut self) -> i32 {
        println!(
            "Aurora Interactive REPL v{} (Type ':help' for commands, ':exit' to quit)",
            env!("CARGO_PKG_VERSION")
        );

        let stdin = io::stdin();
        let mut handle = stdin.lock();
        let mut input_buffer = String::new();
        let mut brace_depth: usize = 0;

        loop {
            if brace_depth == 0 {
                print!("aurora> ");
            } else {
                print!("... ");
            }
            let _ = io::stdout().flush();

            let mut line = String::new();
            match handle.read_line(&mut line) {
                Ok(0) => break, // EOF
                Ok(_) => {
                    let trimmed = line.trim();

                    // Handle single-line REPL meta-commands
                    if brace_depth == 0 {
                        match trimmed {
                            ":exit" | ":quit" => {
                                println!("Goodbye!");
                                return 0;
                            }
                            ":help" => {
                                Self::print_help();
                                continue;
                            }
                            ":vars" => {
                                self.print_vars();
                                continue;
                            }
                            ":clear" => {
                                self.vm = Vm::new();
                                self.analyzer = SemanticAnalyzer::new();
                                println!("Environment cleared.");
                                continue;
                            }
                            ":disasm" => {
                                self.show_disasm = !self.show_disasm;
                                println!(
                                    "Disassembly display: {}",
                                    if self.show_disasm { "ON" } else { "OFF" }
                                );
                                continue;
                            }
                            _ => {}
                        }
                    }

                    // Track multiline brace nesting
                    let opens = trimmed.chars().filter(|&c| c == '{').count();
                    let closes = trimmed.chars().filter(|&c| c == '}').count();
                    brace_depth = brace_depth.saturating_add(opens).saturating_sub(closes);

                    input_buffer.push_str(&line);

                    if brace_depth > 0 {
                        continue;
                    }

                    let code_to_run = input_buffer.trim().to_string();
                    input_buffer.clear();

                    if code_to_run.is_empty() {
                        continue;
                    }

                    self.eval(&code_to_run);
                }
                Err(err) => {
                    eprintln!("Error reading input: {err}");
                    return 1;
                }
            }
        }

        0
    }

    /// Evaluates a single chunk of Aurora code in the REPL session.
    pub fn eval(&mut self, source: &str) {
        let file_id = FileId(0);
        let source_file = aurora_ast::SourceFile::new(file_id, "<repl>", source, None);

        // Lexical Analysis
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();

        let mut has_lex_errors = false;
        for diag in lexer.diagnostics() {
            eprint!("{}", diag.render(&source_file));
            if diag.level == DiagnosticLevel::Error {
                has_lex_errors = true;
            }
        }
        if has_lex_errors {
            return;
        }

        // Parsing
        let mut parser = Parser::new(tokens);
        let program = match parser.parse_program() {
            Ok(p) => p,
            Err(err) => {
                let diag = Diagnostic::error(err.to_string(), err.span());
                eprint!("{}", diag.render(&source_file));
                return;
            }
        };

        // Semantic Analysis & Type Checking
        // The analyzer is cloned so a failed chunk leaves the session's symbol
        // table untouched; a successful chunk is committed.
        let mut tentative = self.analyzer.clone();
        if let Err(errors) = tentative.analyze_program(&program) {
            for err in errors {
                eprint!("{}", err.to_diagnostic().render(&source_file));
            }
            return;
        }

        // Bytecode Compilation
        let mut compiler = BytecodeCompiler::new();
        let compiled = match compiler.compile_repl(&program) {
            Ok(c) => c,
            Err(err) => {
                eprintln!("Compilation error: {err}");
                return;
            }
        };

        self.analyzer = tentative;

        if self.show_disasm {
            println!("{}", compiled.chunk.disassemble(&compiled.name));
        }

        // VM Execution
        match self.vm.run_main(compiled) {
            Ok(val) => {
                if val != Value::Nil {
                    println!("=> {val}");
                }
            }
            Err(err) => {
                eprintln!("Runtime error: {err}");
            }
        }
    }

    fn print_help() {
        println!("Available REPL Commands:");
        println!("  :help     - Display this help message");
        println!("  :vars     - Show all defined global variables and values");
        println!("  :disasm   - Toggle disassembly bytecode dump on/off");
        println!("  :clear    - Reset environment and variables");
        println!("  :exit     - Exit REPL session");
    }

    fn print_vars(&self) {
        if self.vm.globals.is_empty() {
            println!("No variables currently defined.");
            return;
        }
        println!("Defined Globals:");
        for (name, val) in &self.vm.globals {
            println!("  {name} = {val}");
        }
    }
}
