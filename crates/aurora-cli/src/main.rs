//! Aurora CLI entrypoint and command runner.

mod cli;
mod formatter;
mod json;
mod migrate;
mod repl;

use clap::Parser as ClapParser;
use cli::{AotBackend, Cli, Commands};
use repl::Repl;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::rc::Rc;

fn main() {
    let args = Cli::parse();

    let exit_code = match args.command {
        Some(Commands::Run { file, disasm, args }) => run_file(&file, disasm, &args),
        Some(Commands::Build {
            file,
            output,
            optimize: _,
            disasm,
        }) => build_file(&file, output.as_deref(), disasm),
        Some(Commands::Aot {
            file,
            output,
            opt,
            target,
            lto,
            emit_llvm,
            emit_asm,
            backend,
        }) => aot_file(
            &file,
            output.as_deref(),
            opt,
            target.as_deref(),
            lto,
            emit_llvm,
            emit_asm,
            backend,
        ),
        Some(Commands::Mir { file }) => mir_file(&file),
        Some(Commands::Check { file, json }) => check_file(&file, json),
        Some(Commands::Fmt { files, check, json }) => fmt_files(&files, check, json),
        Some(Commands::Migrate { files, check, json }) => migrate_files(&files, check, json),
        Some(Commands::Repl) => run_repl(),
        Some(Commands::Version) => {
            print_banner();
            0
        }
        None => {
            if let Some(file) = args.file {
                run_file(&file, false, &[])
            } else {
                print_banner();
                println!("Use `aurora --help` to view available commands.\n");
                0
            }
        }
    };

    if exit_code != 0 {
        process::exit(exit_code);
    }
}

fn print_banner() {
    println!(
        r"
      /\                                
     /  \  _   _ _ __ ___  _ __ __ _ 
    / /\ \| | | | '__/ _ \| '__/ _` |
   / ____ \ |_| | | | (_) | | | (_| |
  /_/    \_\__,_|_|  \___/|_|  \__,_|
  Aurora Language Toolchain v{}
  High-level elegance, low-level power.
",
        env!("CARGO_PKG_VERSION")
    );
}

fn run_file(path: &Path, show_disasm: bool, _args: &[String]) -> i32 {
    // If running a precompiled bytecode bundle (*.aub)
    if path.extension().and_then(|s| s.to_str()) == Some("aub") {
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(err) => {
                eprintln!("Error reading bytecode file '{}': {err}", path.display());
                return 1;
            }
        };

        let func = match aurora_vm::deserialize_function(&bytes) {
            Ok(f) => Rc::new(f),
            Err(err) => {
                eprintln!("Error loading bytecode file '{}': {err}", path.display());
                return 1;
            }
        };

        if show_disasm {
            println!("{}", func.chunk.disassemble(&func.name));
        }

        let mut vm = aurora_vm::Vm::new();
        match vm.run_main(func) {
            Ok(val) => {
                if val != aurora_vm::Value::Nil {
                    println!("Result: {val}");
                }
                0
            }
            Err(err) => {
                eprintln!("Runtime error: {err}");
                1
            }
        }
    } else {
        // Source file (*.au) execution
        let source = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("Error reading source file '{}': {err}", path.display());
                return 1;
            }
        };

        let file_id = aurora_ast::FileId(0);
        let source_file = aurora_ast::SourceFile::new(
            file_id,
            path.file_name().unwrap_or_default().to_string_lossy(),
            &source,
            Some(path.to_path_buf()),
        );

        // Lexical Analysis
        let mut lexer = aurora_lexer::Lexer::new(&source);
        let tokens = lexer.tokenize();

        let mut has_lex_errors = false;
        for diag in lexer.diagnostics() {
            eprint!("{}", diag.render(&source_file));
            if diag.level == aurora_lexer::DiagnosticLevel::Error {
                has_lex_errors = true;
            }
        }
        if has_lex_errors {
            eprintln!("Execution aborted due to lexical errors.");
            return 1;
        }

        // Parsing
        let mut parser = aurora_parser::Parser::new(tokens);
        let program = match parser.parse_program() {
            Ok(prog) => prog,
            Err(err) => {
                let diag = aurora_lexer::Diagnostic::error(err.to_string(), err.span());
                eprint!("{}", diag.render(&source_file));
                return 1;
            }
        };
        if !parser.errors().is_empty() {
            for err in parser.errors() {
                let diag = aurora_lexer::Diagnostic::error(err.to_string(), err.span());
                eprint!("{}", diag.render(&source_file));
            }
            eprintln!("Execution aborted due to syntax errors.");
            return 1;
        }

        // Semantic Analysis & Type Checking
        let mut analyzer = aurora_sema::SemanticAnalyzer::new();
        if let Err(sema_errors) = analyzer.analyze_program(&program) {
            for err in sema_errors {
                eprint!("{}", err.to_diagnostic().render(&source_file));
            }
            eprintln!("Execution aborted due to semantic/type errors.");
            return 1;
        }

        // Bytecode Compilation
        let mut compiler = aurora_vm::BytecodeCompiler::new();
        let compiled_function = match compiler.compile(&program) {
            Ok(func) => func,
            Err(err) => {
                eprintln!("Bytecode compilation error: {err}");
                return 1;
            }
        };

        if show_disasm {
            println!(
                "{}",
                compiled_function.chunk.disassemble(&compiled_function.name)
            );
        }

        // Virtual Machine Execution
        let mut vm = aurora_vm::Vm::new();
        match vm.run_main(compiled_function) {
            Ok(val) => {
                if val != aurora_vm::Value::Nil {
                    println!("Result: {val}");
                }
                0
            }
            Err(err) => {
                eprintln!("Runtime error: {err}");
                1
            }
        }
    }
}

fn build_file(path: &Path, output: Option<&Path>, show_disasm: bool) -> i32 {
    let source = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Error reading source file '{}': {err}", path.display());
            return 1;
        }
    };

    let file_id = aurora_ast::FileId(0);
    let source_file = aurora_ast::SourceFile::new(
        file_id,
        path.file_name().unwrap_or_default().to_string_lossy(),
        &source,
        Some(path.to_path_buf()),
    );

    let mut lexer = aurora_lexer::Lexer::new(&source);
    let tokens = lexer.tokenize();

    let mut parser = aurora_parser::Parser::new(tokens);
    let program = match parser.parse_program() {
        Ok(prog) => prog,
        Err(err) => {
            let diag = aurora_lexer::Diagnostic::error(err.to_string(), err.span());
            eprint!("{}", diag.render(&source_file));
            return 1;
        }
    };
    if !parser.errors().is_empty() {
        for err in parser.errors() {
            let diag = aurora_lexer::Diagnostic::error(err.to_string(), err.span());
            eprint!("{}", diag.render(&source_file));
        }
        eprintln!("Build aborted due to syntax errors.");
        return 1;
    }

    let mut analyzer = aurora_sema::SemanticAnalyzer::new();
    if let Err(sema_errors) = analyzer.analyze_program(&program) {
        for err in sema_errors {
            eprint!("{}", err.to_diagnostic().render(&source_file));
        }
        return 1;
    }

    let mut compiler = aurora_vm::BytecodeCompiler::new();
    let compiled = match compiler.compile(&program) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("Compilation error: {err}");
            return 1;
        }
    };

    if show_disasm {
        println!("{}", compiled.chunk.disassemble(&compiled.name));
    }

    let output_path = output.map_or_else(
        || {
            let mut out = PathBuf::from(path);
            out.set_extension("aub");
            out
        },
        Path::to_path_buf,
    );

    let serialized = match aurora_vm::serialize_function(&compiled) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("Serialization error: {err}");
            return 1;
        }
    };

    if let Err(err) = fs::write(&output_path, &serialized) {
        eprintln!(
            "Failed to write output file '{}': {err}",
            output_path.display()
        );
        return 1;
    }

    println!(
        "Compiled '{}' -> '{}' ({} bytes)",
        path.display(),
        output_path.display(),
        serialized.len()
    );
    0
}

#[allow(clippy::too_many_arguments)]
fn aot_file(
    path: &Path,
    output: Option<&Path>,
    opt: u8,
    target: Option<&str>,
    lto: bool,
    emit_llvm: bool,
    emit_asm: bool,
    backend: AotBackend,
) -> i32 {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(err) => {
            eprintln!("Error reading '{}': {err}", path.display());
            return 1;
        }
    };

    let file_id = aurora_ast::FileId(0);
    let source_file = aurora_ast::SourceFile::new(
        file_id,
        path.file_name().unwrap_or_default().to_string_lossy(),
        &source,
        Some(path.to_path_buf()),
    );

    let mut lexer = aurora_lexer::Lexer::new(&source);
    let tokens = lexer.tokenize();
    let mut has_errors = false;
    for diag in lexer.diagnostics() {
        eprint!("{}", diag.render(&source_file));
        if diag.level == aurora_lexer::DiagnosticLevel::Error {
            has_errors = true;
        }
    }
    if has_errors {
        eprintln!("AOT build aborted due to lexical errors.");
        return 1;
    }

    let mut parser = aurora_parser::Parser::new(tokens);
    let program = match parser.parse_program() {
        Ok(program) => program,
        Err(err) => {
            let diag = aurora_lexer::Diagnostic::error(err.to_string(), err.span());
            eprint!("{}", diag.render(&source_file));
            return 1;
        }
    };
    if !parser.errors().is_empty() {
        for err in parser.errors() {
            let diag = aurora_lexer::Diagnostic::error(err.to_string(), err.span());
            eprint!("{}", diag.render(&source_file));
        }
        eprintln!("AOT build aborted due to syntax errors.");
        return 1;
    }

    let mut analyzer = aurora_sema::SemanticAnalyzer::new();
    if let Err(errors) = analyzer.analyze_program(&program) {
        for error in errors {
            eprint!("{}", error.to_diagnostic().render(&source_file));
        }
        eprintln!("AOT build aborted due to semantic/type errors.");
        return 1;
    }

    let output_path = output.map_or_else(
        || {
            let mut out = PathBuf::from(path);
            out.set_extension(if cfg!(windows) { "exe" } else { "bin" });
            out
        },
        Path::to_path_buf,
    );

    if emit_llvm {
        let generated = match backend {
            AotBackend::Bytecode => aurora_codegen::generate_ir(&program, target),
            AotBackend::Mir => aurora_codegen::lower_to_mir(&program)
                .and_then(|module| aurora_codegen::generate_mir_ir(&module, target)),
            AotBackend::X64 => {
                eprintln!(
                    "LLVM IR emission is not available for --backend x64; use --emit-asm instead."
                );
                return 1;
            }
        };
        match generated {
            Ok(ir) => {
                let ir_path = output_path.with_extension("ll");
                if let Err(err) = fs::write(&ir_path, ir) {
                    eprintln!("Failed to write LLVM IR '{}': {err}", ir_path.display());
                    return 1;
                }
                println!("Wrote LLVM IR to '{}'", ir_path.display());
            }
            Err(err) => {
                eprintln!("LLVM IR generation failed: {err}");
                return 1;
            }
        }
    }

    if emit_asm {
        if backend != AotBackend::X64 {
            eprintln!("--emit-asm is only supported with --backend x64 for now.");
            return 1;
        }
        let module = match aurora_codegen::lower_to_mir(&program) {
            Ok(module) => module,
            Err(err) => {
                eprintln!("MIR lowering failed: {err}");
                return 1;
            }
        };
        match aurora_x64::generate_assembly(&module) {
            Ok(assembly) => {
                let asm_path = output_path.with_extension("s");
                if let Err(err) = fs::write(&asm_path, assembly) {
                    eprintln!("Failed to write assembly '{}': {err}", asm_path.display());
                    return 1;
                }
                println!("Wrote x86-64 assembly to '{}'", asm_path.display());
            }
            Err(err) => {
                eprintln!("x86-64 code generation failed: {err}");
                return 1;
            }
        }
    }

    let options = aurora_codegen::NativeOptions {
        opt_level: opt,
        target: target.map(ToString::to_string),
        lto,
    };

    let compiled: Result<(), String> = match backend {
        AotBackend::Bytecode => aurora_codegen::compile_native(&program, &output_path, &options)
            .map_err(|err| err.to_string()),
        AotBackend::Mir => aurora_codegen::compile_native_via_mir(&program, &output_path, &options)
            .map_err(|err| err.to_string()),
        AotBackend::X64 => aurora_codegen::lower_to_mir(&program)
            .map_err(|err| err.to_string())
            .and_then(|module| {
                let options = aurora_x64::X64Options {
                    opt_level: opt,
                    target: target.map(ToString::to_string),
                    lto,
                };
                aurora_x64::compile_module(&module, &output_path, &options)
                    .map_err(|err| err.to_string())
            }),
    };

    match compiled {
        Ok(()) => {
            println!(
                "Compiled '{}' -> '{}' (native AOT via {}, -O{}, lto={lto})",
                path.display(),
                output_path.display(),
                match backend {
                    AotBackend::Bytecode => "bytecode",
                    AotBackend::Mir => "MIR",
                    AotBackend::X64 => "x86-64",
                },
                opt.min(3)
            );
            0
        }
        Err(err) => {
            eprintln!("Native compilation failed: {err}");
            1
        }
    }
}

fn mir_file(path: &Path) -> i32 {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(err) => {
            eprintln!("Error reading '{}': {err}", path.display());
            return 1;
        }
    };

    let file_id = aurora_ast::FileId(0);
    let source_file = aurora_ast::SourceFile::new(
        file_id,
        path.file_name().unwrap_or_default().to_string_lossy(),
        &source,
        Some(path.to_path_buf()),
    );

    let mut lexer = aurora_lexer::Lexer::new(&source);
    let tokens = lexer.tokenize();
    let mut lex_errors = false;
    for diagnostic in lexer.diagnostics() {
        eprint!("{}", diagnostic.render(&source_file));
        if diagnostic.level == aurora_lexer::DiagnosticLevel::Error {
            lex_errors = true;
        }
    }
    if lex_errors {
        eprintln!("MIR lowering aborted due to lexical errors.");
        return 1;
    }

    let mut parser = aurora_parser::Parser::new(tokens);
    let program = match parser.parse_program() {
        Ok(program) => program,
        Err(err) => {
            eprintln!("Parse error: {err}");
            return 1;
        }
    };
    if !parser.errors().is_empty() {
        for err in parser.errors() {
            let diag = aurora_lexer::Diagnostic::error(err.to_string(), err.span());
            eprint!("{}", diag.render(&source_file));
        }
        eprintln!("MIR lowering aborted due to syntax errors.");
        return 1;
    }

    let mut analyzer = aurora_sema::SemanticAnalyzer::new();
    if let Err(errors) = analyzer.analyze_program(&program) {
        for error in &errors {
            eprint!("{}", error.to_diagnostic().render(&source_file));
        }
        eprintln!("MIR lowering aborted due to semantic errors.");
        return 1;
    }

    match aurora_mir::lower_program(&program) {
        Ok(module) => {
            if let Err(errors) = aurora_mir::verify_module(&module) {
                eprintln!("MIR verification failed:");
                for error in errors {
                    eprintln!("  {error}");
                }
                return 1;
            }
            print!("{module}");
            0
        }
        Err(errors) => {
            eprintln!("MIR lowering failed:");
            for error in errors {
                eprintln!("  {error}");
            }
            1
        }
    }
}

fn check_file(path: &Path, as_json: bool) -> i32 {
    let source = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            if as_json {
                println!(
                    "{{\"file\":\"{}\",\"ok\":false,\"items\":0,\"statements\":0,\"errors\":[{{\"level\":\"error\",\"message\":\"{}\",\"line\":0,\"column\":0,\"start\":0,\"end\":0,\"label\":null,\"hints\":[]}}],\"warnings\":[]}}",
                    json::escape(&path.display().to_string()),
                    json::escape(&format!("cannot read file: {err}"))
                );
            } else {
                eprintln!("Error reading '{}': {err}", path.display());
            }
            return 1;
        }
    };

    let file_id = aurora_ast::FileId(0);
    let source_file = aurora_ast::SourceFile::new(
        file_id,
        path.file_name().unwrap_or_default().to_string_lossy(),
        &source,
        Some(path.to_path_buf()),
    );

    let mut lexer = aurora_lexer::Lexer::new(&source);
    let tokens = lexer.tokenize();
    let mut diagnostics: Vec<aurora_lexer::Diagnostic> = lexer.diagnostics().to_vec();
    let mut items = 0;
    let mut statements = 0;

    let has_lex_errors = diagnostics
        .iter()
        .any(|diag| diag.level == aurora_lexer::DiagnosticLevel::Error);

    if !has_lex_errors {
        let mut parser = aurora_parser::Parser::new(tokens);
        match parser.parse_program() {
            Ok(program) => {
                items = program.items.len();
                statements = program.statements.len();

                if parser.errors().is_empty() {
                    let mut analyzer = aurora_sema::SemanticAnalyzer::new();
                    if let Err(errors) = analyzer.analyze_program(&program) {
                        diagnostics
                            .extend(errors.iter().map(aurora_sema::SemanticError::to_diagnostic));
                    }
                } else {
                    diagnostics.extend(
                        parser.errors().iter().map(|err| {
                            aurora_lexer::Diagnostic::error(err.to_string(), err.span())
                        }),
                    );
                }
            }
            Err(err) => {
                diagnostics.push(aurora_lexer::Diagnostic::error(err.to_string(), err.span()));
            }
        }
    }

    let ok = !diagnostics
        .iter()
        .any(|diag| diag.level == aurora_lexer::DiagnosticLevel::Error);

    if as_json {
        let (errors, warnings) = json::diagnostic_arrays(&diagnostics, &source_file);
        println!(
            "{{\"file\":\"{}\",\"ok\":{},\"items\":{},\"statements\":{},\"errors\":[{}],\"warnings\":[{}]}}",
            json::escape(&path.display().to_string()),
            ok,
            items,
            statements,
            errors,
            warnings
        );
    } else {
        for diag in &diagnostics {
            eprint!("{}", diag.render(&source_file));
        }
        if ok {
            println!(
                "Check passed: syntax and types are valid ({items} items, {statements} statements)."
            );
        } else {
            eprintln!("Check failed due to syntax or semantic/type errors.");
        }
    }

    i32::from(!ok)
}

fn fmt_files(paths: &[PathBuf], check_only: bool, as_json: bool) -> i32 {
    if paths.is_empty() {
        if as_json {
            println!("{{\"ok\":false,\"files\":[],\"error\":\"no files specified\"}}");
        } else {
            eprintln!("Error: No files specified to format.");
        }
        return 1;
    }

    let files = match expand_aurora_paths(paths) {
        Ok(files) => files,
        Err(err) => {
            if as_json {
                println!(
                    "{{\"ok\":false,\"files\":[],\"error\":\"{}\"}}",
                    json::escape(&err)
                );
            } else {
                eprintln!("Error: {err}");
            }
            return 1;
        }
    };

    if files.is_empty() {
        if as_json {
            println!("{{\"ok\":false,\"files\":[],\"error\":\"no Aurora files found\"}}");
        } else {
            eprintln!("Error: No Aurora (*.au) files found in the given paths.");
        }
        return 1;
    }

    let mut all_formatted = true;
    let mut entries = Vec::new();

    for file in &files {
        let file_name = json::escape(&file.display().to_string());
        match formatter::format_file(file, check_only) {
            Ok(formatted) => {
                if !formatted {
                    all_formatted = false;
                }
                if !as_json {
                    if !check_only {
                        println!("Formatted: {}", file.display());
                    } else if !formatted {
                        println!("Unformatted: {}", file.display());
                    }
                }
                entries.push(format!(
                    "{{\"file\":\"{file_name}\",\"formatted\":{formatted},\"error\":null}}"
                ));
            }
            Err(err) => {
                all_formatted = false;
                if !as_json {
                    eprintln!("Error formatting '{}': {err}", file.display());
                }
                entries.push(format!(
                    "{{\"file\":\"{file_name}\",\"formatted\":false,\"error\":\"{}\"}}",
                    json::escape(&err.to_string())
                ));
            }
        }
    }

    let ok = all_formatted;
    if as_json {
        println!("{{\"ok\":{ok},\"files\":[{}]}}", entries.join(","));
    }

    i32::from(check_only && !all_formatted)
}

fn migrate_files(paths: &[PathBuf], check_only: bool, as_json: bool) -> i32 {
    if paths.is_empty() {
        if as_json {
            println!("{{\"ok\":false,\"files\":[],\"error\":\"no files specified\"}}");
        } else {
            eprintln!("Error: No files specified to migrate.");
        }
        return 1;
    }

    let files = match expand_aurora_paths(paths) {
        Ok(files) => files,
        Err(err) => {
            if as_json {
                println!(
                    "{{\"ok\":false,\"files\":[],\"error\":\"{}\"}}",
                    json::escape(&err)
                );
            } else {
                eprintln!("Error: {err}");
            }
            return 1;
        }
    };

    if files.is_empty() {
        if as_json {
            println!("{{\"ok\":false,\"files\":[],\"error\":\"no Aurora files found\"}}");
        } else {
            eprintln!("Error: No Aurora (*.au) files found in the given paths.");
        }
        return 1;
    }

    let mut needs_migration = false;
    let mut had_error = false;
    let mut entries = Vec::new();

    for file in &files {
        let file_name = json::escape(&file.display().to_string());
        let source = match fs::read_to_string(file) {
            Ok(source) => source,
            Err(err) => {
                had_error = true;
                if !as_json {
                    eprintln!("Error reading '{}': {err}", file.display());
                }
                entries.push(format!(
                    "{{\"file\":\"{file_name}\",\"changed\":false,\"notes\":[],\"error\":\"{}\"}}",
                    json::escape(&err.to_string())
                ));
                continue;
            }
        };

        let report = migrate::migrate_source(&source);
        let notes = report
            .notes
            .iter()
            .map(|note| format!("\"{}\"", json::escape(note)))
            .collect::<Vec<_>>()
            .join(",");

        if report.changed {
            needs_migration = true;
            if check_only {
                if !as_json {
                    println!("Needs migration: {}", file.display());
                }
            } else if let Err(err) = fs::write(file, &report.output) {
                had_error = true;
                if !as_json {
                    eprintln!("Error writing '{}': {err}", file.display());
                }
                entries.push(format!(
                    "{{\"file\":\"{file_name}\",\"changed\":false,\"notes\":[{}],\"error\":\"{}\"}}",
                    notes,
                    json::escape(&err.to_string())
                ));
                continue;
            } else if !as_json {
                println!("Migrated: {}", file.display());
            }
        } else if !as_json && !check_only {
            println!("Already v2: {}", file.display());
        }

        if !as_json {
            for note in &report.notes {
                println!("  note: {note}");
            }
        }
        entries.push(format!(
            "{{\"file\":\"{file_name}\",\"changed\":{},\"notes\":[{}],\"error\":null}}",
            report.changed, notes
        ));
    }

    let failed = had_error || (check_only && needs_migration);
    if as_json {
        println!("{{\"ok\":{},\"files\":[{}]}}", !failed, entries.join(","));
    }

    i32::from(failed)
}

fn expand_aurora_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            collect_aurora_files(path, &mut files)?;
        } else {
            files.push(path.clone());
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn collect_aurora_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries = fs::read_dir(dir)
        .map_err(|err| format!("cannot read directory '{}': {err}", dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    entries.sort();

    for path in entries {
        if path.is_dir() {
            collect_aurora_files(&path, files)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("au") {
            files.push(path);
        }
    }
    Ok(())
}

fn run_repl() -> i32 {
    let mut repl = Repl::new();
    repl.run()
}
