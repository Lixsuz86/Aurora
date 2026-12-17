//! Integration tests for the native x86-64 backend.

use aurora_ast::ast::Program;
use aurora_lexer::Lexer;
use aurora_mir::Module;
use aurora_parser::Parser;
use aurora_sema::SemanticAnalyzer;
use aurora_x64::{compile_assembly_text, compile_module, find_clang, X64Options};
use std::path::PathBuf;
use std::process::Command;

fn analyze(source: &str) -> Program {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize();
    let mut parser = Parser::new(tokens);
    let program = parser.parse_program().unwrap();
    let mut analyzer = SemanticAnalyzer::new();
    analyzer.analyze_program(&program).unwrap();
    program
}

fn lower(source: &str) -> Module {
    let program = analyze(source);
    let mut module = aurora_mir::lower_program(&program).unwrap();
    aurora_mir::optimize_module(&mut module);
    aurora_mir::verify_module(&module).unwrap();
    module
}

fn temp_output(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let extension = if cfg!(windows) { "exe" } else { "bin" };
    std::env::temp_dir().join(format!(
        "aurora-x64-test-{}-{nanos}-{name}.{extension}",
        std::process::id()
    ))
}

fn run_x64(module: &Module, name: &str) -> String {
    let output = temp_output(name);
    compile_module(module, &output, &X64Options::default()).unwrap();

    let result = Command::new(&output).output().unwrap();
    let _ = std::fs::remove_file(&output);
    assert!(
        result.status.success(),
        "x86-64 program failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8_lossy(&result.stdout).replace("\r\n", "\n")
}

const DIFFERENTIAL_SOURCE: &str = r#"
def fib(n: i64) -> i64 {
    if n <= 1 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

def classify(n: i64) -> string {
    if n < 0 {
        return "negative"
    }
    if n == 0 {
        return "zero"
    }
    "positive"
}

def main() {
    var total = 0
    var i = 0
    while i < 10 {
        total += fib(i)
        i += 1
    }

    println("total:", total)
    println(classify(-3), classify(0), classify(5))
    println("half:", total / 2, "rest:", total % 3)

    let ratio = total as f64 / 4.0
    println("ratio:", ratio)
    println("ok:", total == 88 && !(total < 0))
}
"#;

#[test]
fn x64_emits_intel_assembly_for_typed_mir() {
    let module = lower(DIFFERENTIAL_SOURCE);
    let assembly = compile_assembly_text(&module).unwrap();

    assert!(assembly.contains(".intel_syntax noprefix"), "{assembly}");
    assert!(assembly.contains("aurora_fn_"), "{assembly}");
    assert!(assembly.contains(".globl main"), "{assembly}");
    assert!(assembly.contains("call av_print"), "{assembly}");
    assert!(assembly.contains(".section .rdata,\"dr\"") || assembly.contains(".section .rodata"));
    // The backend must lower directly from MIR, not bytecode.
    assert!(!assembly.contains("bytecode"), "{assembly}");
}

#[test]
fn x64_runs_scalar_and_control_flow_program() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(DIFFERENTIAL_SOURCE);
    let output = run_x64(&module, "differential");
    assert_eq!(
        output,
        "total: 88\nnegative zero positive\nhalf: 44 rest: 1\nratio: 22.0\nok: true\n"
    );
}

#[test]
fn x64_runs_fibonacci_and_string_returns() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r#"
def fib(n: i64) -> i64 {
    if n <= 1 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

def describe(flag: bool) -> string {
    if flag {
        "yes"
    } else {
        "no"
    }
}

def main() {
    println("fib(15) =", fib(15))
    println(describe(true), describe(false))
}
"#,
    );

    assert_eq!(run_x64(&module, "fib"), "fib(15) = 610\nyes no\n");
}

#[test]
fn x64_runs_mixed_register_and_stack_arguments() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r"
def mix(a: i64, b: f64, c: i64, d: f64, e: i64, f: f64) -> f64 {
    (a + c + e) as f64 + b * d + f
}

def main() {
    println(mix(1, 2.5, 3, 4.0, 5, 0.5))
}
",
    );

    assert_eq!(run_x64(&module, "mixed-args"), "19.5\n");
}

#[test]
fn x64_runs_strings_concat_and_print() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r#"
def main() {
    let joined: string = "au" + "rora"
    print(joined, "a" == "a", "a" != "b")
    println()
}
"#,
    );

    assert_eq!(run_x64(&module, "strings-print"), "aurora true true\n");
}
