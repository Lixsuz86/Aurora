//! Integration tests for the LLVM native AOT backend.

use aurora_ast::ast::Program;
use aurora_codegen::{compile_native, find_clang, generate_ir, NativeOptions};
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
        "aurora-aot-test-{}-{nanos}-{name}.{extension}",
        std::process::id()
    ))
}

fn run_native(source: &str, name: &str) -> String {
    let program = analyze(source);
    let output = temp_output(name);
    let options = NativeOptions::default();
    compile_native(&program, &output, &options).unwrap();

    let result = Command::new(&output).output().unwrap();
    let _ = std::fs::remove_file(&output);
    assert!(
        result.status.success(),
        "native program failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8_lossy(&result.stdout).replace("\r\n", "\n")
}

#[test]
fn test_generate_ir_contains_runtime_declarations() {
    let program = analyze("fn main() { println(1 + 2); }");
    let ir = generate_ir(&program, None).unwrap();
    assert!(ir.contains("%av = type"));
    assert!(ir.contains("declare void @av_add"));
    assert!(ir.contains("define void @fn.1"));
    assert!(ir.contains("define i32 @main()"));
}

#[test]
fn test_generate_ir_embeds_target_triple() {
    let program = analyze("fn main() {}");
    let ir = generate_ir(&program, Some("x86_64-unknown-linux-gnu")).unwrap();
    assert!(ir.contains("target triple = \"x86_64-unknown-linux-gnu\""));
}

#[test]
fn test_unsupported_native_is_rejected() {
    let program = analyze("fn main() { let m = map::new(); }");
    let error = generate_ir(&program, None).unwrap_err();
    assert!(
        error.to_string().contains("map::new"),
        "unexpected error: {error}"
    );
}

#[test]
fn test_native_arithmetic_and_printing() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }
    let stdout = run_native(
        r#"
        fn main() {
            println("sum:", 2 + 3 * 4);
            println("div:", 17 / 5, "mod:", 17 % 5);
        }
        "#,
        "arithmetic",
    );
    assert_eq!(stdout, "sum: 14\ndiv: 3 mod: 2\n");
}

#[test]
fn test_native_recursive_calls() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }
    let stdout = run_native(
        r#"
        fn fib(n: i64) -> i64 {
            if n <= 1 {
                return n;
            }
            return fib(n - 1) + fib(n - 2);
        }

        fn main() {
            println("fib(12) =", fib(12));
        }
        "#,
        "recursion",
    );
    assert_eq!(stdout, "fib(12) = 144\n");
}

#[test]
fn test_native_arrays_and_stdlib() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }
    let stdout = run_native(
        r#"
        fn main() {
            let values: [i64] = [3, 1, 2];
            array::sort(values);
            println(values);
            println(str::upper("aurora"));
            println("len:", len(values));
        }
        "#,
        "arrays",
    );
    assert_eq!(stdout, "[1, 2, 3]\nAURORA\nlen: 3\n");
}

#[test]
fn test_native_power_coalesce_and_casts() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }
    let stdout = run_native(
        r#"
        fn main() {
            println("pow:", 2 ** 10);
            let empty = nil;
            let present = 5;
            println("coalesce:", empty ?? 42);
            println("present:", present ?? 42);
            println("cast:", (7 as f64) / 2);
            println("trunc:", 3.9 as i64);
            println("text:", 65 as string);
        }
        "#,
        "fixes",
    );
    assert_eq!(
        stdout,
        "pow: 1024\ncoalesce: 42\npresent: 5\ncast: 3.5\ntrunc: 3\ntext: 65\n"
    );
}

#[test]
fn test_native_raw_pointers_and_ffi() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }
    let stdout = run_native(
        r#"
        extern "C" {
            fn malloc(size: usize) -> *mut i64;
            fn free(ptr: *mut i64);
        }

        fn main() {
            unsafe {
                let cell: *mut i64 = malloc(8);
                *cell = 1337;
                println("value:", *cell);
                free(cell);
            }
        }
        "#,
        "ffi",
    );
    assert_eq!(stdout, "value: 1337\n");
}

#[test]
fn test_native_branching_and_loops() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }
    let stdout = run_native(
        r#"
        fn main() {
            let mut total: i64 = 0;
            let mut i: i64 = 1;
            while i <= 5 {
                if i % 2 == 0 {
                    total += i;
                } else {
                    total += i * 10;
                }
                i += 1;
            }
            println("total:", total);
        }
        "#,
        "loops",
    );
    assert_eq!(stdout, "total: 96\n");
}

#[test]
fn test_native_lto_build() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }
    let program = analyze(
        r#"
        fn main() {
            println("lto:", 6 * 7);
        }
        "#,
    );
    let output = temp_output("lto");
    let options = NativeOptions {
        opt_level: 3,
        target: None,
        lto: true,
    };
    if compile_native(&program, &output, &options).is_err() {
        // Some clang installations do not ship lld; LTO is opt-in.
        eprintln!("lld/lto not available; skipping LTO execution test");
        return;
    }
    let result = Command::new(&output).output().unwrap();
    let _ = std::fs::remove_file(&output);
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8_lossy(&result.stdout).replace("\r\n", "\n"),
        "lto: 42\n"
    );
}
