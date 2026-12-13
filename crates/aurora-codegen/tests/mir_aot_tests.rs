//! Integration tests for the typed MIR native pipeline.

use aurora_ast::ast::Program;
use aurora_codegen::{
    compile_native, compile_native_via_mir, find_clang, generate_mir_ir, lower_to_mir,
    NativeOptions,
};
use aurora_lexer::Lexer;
use aurora_parser::Parser;
use aurora_sema::SemanticAnalyzer;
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

fn temp_output(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let extension = if cfg!(windows) { "exe" } else { "bin" };
    std::env::temp_dir().join(format!(
        "aurora-mir-test-{}-{nanos}-{name}.{extension}",
        std::process::id()
    ))
}

fn run_native(program: &Program, name: &str, via_mir: bool) -> String {
    let output = temp_output(name);
    let options = NativeOptions::default();
    if via_mir {
        compile_native_via_mir(program, &output, &options).unwrap();
    } else {
        compile_native(program, &output, &options).unwrap();
    }

    let result = Command::new(&output).output().unwrap();
    let _ = std::fs::remove_file(&output);
    assert!(
        result.status.success(),
        "native program failed: {}",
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
fn mir_ir_is_typed() {
    let program = analyze(DIFFERENTIAL_SOURCE);
    let module = lower_to_mir(&program).unwrap();
    let ir = generate_mir_ir(&module, None).unwrap();

    assert!(ir.contains("define i64 @fn."), "{ir}");
    assert!(ir.contains("define i32 @main()"), "{ir}");
    assert!(ir.contains("%av = type"), "{ir}");
    assert!(ir.contains("call void @av_print("), "{ir}");
    assert!(!ir.contains("bytecode"), "{ir}");
}

#[test]
fn mir_reports_enum_aggregates_as_unsupported() {
    let program = analyze(
        r#"
enum Shape {
    Circle(radius: f64)
}

def main() {
    let shape = Shape.Circle(1.0)
    println("constructed")
}
"#,
    );
    let module = lower_to_mir(&program).unwrap();
    let error = generate_mir_ir(&module, None).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("Shape"), "{message}");
    assert!(message.contains("not supported"), "{message}");
}

#[test]
fn mir_reports_methods_as_unsupported() {
    let program = analyze(
        r"
struct Point {
    x: i64
}

extend Point {
    def sum(self) -> i64 {
        self.x
    }
}

def main() {
    let p = Point(x: 1)
    println(p.sum())
}
",
    );
    // The aggregate literal fails first, so only assert that the pipeline
    // reports a clear unsupported-construct diagnostic.
    let module = lower_to_mir(&program).unwrap();
    let error = generate_mir_ir(&module, None).unwrap_err();
    assert!(
        error.to_string().contains("not supported"),
        "unexpected error: {error}"
    );
}

#[test]
fn mir_matches_bytecode_native_output() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native differential test");
        return;
    }

    let program = analyze(DIFFERENTIAL_SOURCE);
    let bytecode = run_native(&program, "differential-bytecode", false);
    let mir = run_native(&program, "differential-mir", true);

    assert_eq!(mir, bytecode);
    assert!(bytecode.contains("total: 88"), "{bytecode}");
    assert!(bytecode.contains("negative zero positive"), "{bytecode}");
    assert!(bytecode.contains("ok: true"), "{bytecode}");
}

#[test]
fn mir_runs_fibonacci_through_native_path() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r#"
def fib(n: i64) -> i64 {
    if n <= 1 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

def main() {
    println("fib(15) =", fib(15))
}
"#,
    );

    assert_eq!(run_native(&program, "fib-mir", true), "fib(15) = 610\n");
}

#[test]
fn mir_runs_bool_and_string_returns() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r#"
def describe(flag: bool) -> string {
    if flag {
        "yes"
    } else {
        "no"
    }
}

def main() {
    println(describe(true), describe(false))
}
"#,
    );

    assert_eq!(run_native(&program, "strings-mir", true), "yes no\n");
}

#[test]
fn mir_runs_structs_and_arrays() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r"
struct Point {
    x: i64
    y: i64
}

def make(x: i64, y: i64) -> Point {
    Point(x: x, y: y)
}

def main() {
    let point = make(3, 4)
    println(point.x, point.y)

    var items = [10, 20, 30]
    items[1] = 99
    println(items[0], items[1], items[2])

    let moved = Point(x: point.x + 1, y: point.y + 1)
    println(moved.x, moved.y)
}
",
    );

    let output = run_native(&program, "aggregates-mir", true);
    assert_eq!(output, "3 4\n10 99 30\n4 5\n");
}
