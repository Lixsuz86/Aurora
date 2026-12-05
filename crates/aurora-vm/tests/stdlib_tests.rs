//! End-to-end tests for the Aurora Core standard library (Phase 7).

use aurora_lexer::Lexer;
use aurora_parser::Parser;
use aurora_sema::SemanticAnalyzer;
use aurora_vm::{BytecodeCompiler, Value, Vm};

fn run_aurora_source(source: &str) -> (Result<Value, String>, Option<Vec<String>>) {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize();

    let mut parser = Parser::new(tokens);
    let program = match parser.parse_program() {
        Ok(p) => p,
        Err(e) => return (Err(format!("Parse error: {e}")), None),
    };

    let mut sema = SemanticAnalyzer::new();
    if let Err(errors) = sema.analyze_program(&program) {
        let err_msgs = errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        return (Err(format!("Semantic errors: {err_msgs}")), None);
    }

    let mut compiler = BytecodeCompiler::new();
    let compiled = match compiler.compile(&program) {
        Ok(c) => c,
        Err(e) => return (Err(format!("Compile error: {e}")), None),
    };

    let mut vm = Vm::new().with_output_capture();
    let result = vm.run_main(compiled).map_err(|e| format!("VM error: {e}"));
    let captured = vm.captured_lines();

    (result, captured)
}

fn assert_int(source: &str, expected: i64) {
    let (result, _) = run_aurora_source(source);
    assert_eq!(result.unwrap(), Value::Int(expected));
}

#[test]
fn test_stdlib_math_and_strings() {
    let src = r#"
    fn main() -> string {
        let root: f64 = math::sqrt(81.0);
        assert_eq(root, 9.0);
        assert_eq(math::abs(-42), 42);
        assert_eq(math::max(3, 7), 7);

        let text: string = str::upper(str::trim("  aurora  "));
        assert_eq(text, "AURORA");
        assert_eq(str::replace("a-b-c", "-", "+"), "a+b+c");
        assert_eq(str::substring("aurora", 0, 3), "aur");
        assert_eq(str::index_of("aurora", "ror"), 2);
        return str::join(str::split("a,b,c", ","), "|");
    }
    "#;

    let (result, _) = run_aurora_source(src);
    assert_eq!(result.unwrap(), Value::from("a|b|c"));
}

#[test]
fn test_stdlib_array_helpers() {
    let src = r"
    fn main() -> i64 {
        let numbers = [5, 3, 9, 1, 7];
        array::sort(numbers);
        assert_eq(array::sum(numbers), 25);
        assert_eq(array::min(numbers), 1);
        assert_eq(array::max(numbers), 9);
        assert_eq(array::index_of(numbers, 9), 4);

        array::push(numbers, 11);
        array::reverse(numbers);
        assert_eq(numbers[0], 11);
        assert_eq(len(numbers), 6);

        let tail = array::slice(numbers, 0, 3);
        assert_eq(array::sum(tail), 27);
        return array::sum(numbers);
    }
    ";

    assert_int(src, 36);
}

#[test]
fn test_stdlib_map_and_set() {
    let src = r#"
    fn main() -> i64 {
        let scores = map::new();
        map::set(scores, "alice", 95);
        map::set(scores, "bob", 87);
        assert(map::has(scores, "alice"));
        assert_eq(map::get(scores, "bob"), 87);
        assert_eq(map::len(scores), 2);
        assert_eq(map::get_or(scores, "carol", 60), 60);

        let keys = map::keys(scores);
        assert_eq(str::join(keys, ","), "alice,bob");

        let seen = set::new();
        set::add(seen, "aurora");
        set::add(seen, "aurora");
        set::add(seen, "vm");
        assert_eq(set::len(seen), 2);
        assert(set::has(seen, "vm"));
        assert_eq(array::sum(map::values(scores)), 182);

        return set::len(seen) + map::len(scores);
    }
    "#;

    assert_int(src, 4);
}

#[test]
fn test_stdlib_channel_queue() {
    let src = r#"
    fn main() -> i64 {
        let ch = channel::new();
        channel::send(ch, "hello");
        channel::send(ch, 42);
        assert_eq(channel::len(ch), 2);
        assert_eq(channel::recv(ch), "hello");
        assert_eq(channel::recv(ch), 42);
        assert_eq(channel::recv(ch), nil);
        channel::close(ch);
        assert(channel::is_closed(ch));
        return channel::len(ch);
    }
    "#;

    assert_int(src, 0);
}

#[test]
fn test_stdlib_file_io_roundtrip() {
    let mut path = std::env::temp_dir();
    path.push(format!("aurora_stdlib_io_{}.tmp", std::process::id()));
    let display_path = path.to_string_lossy().replace('\\', "/");

    let source = format!(
        r#"
        fn main() -> string {{
            assert_eq(io::file_exists("{display_path}"), false);
            io::write_file("{display_path}", "hello stdlib");
            assert(io::file_exists("{display_path}"));
            io::append_file("{display_path}", "!");
            let text: string = io::read_file("{display_path}");
            io::remove_file("{display_path}");
            assert_eq(io::file_exists("{display_path}"), false);
            return text;
        }}
        "#
    );

    let (result, _) = run_aurora_source(&source);
    let _ = std::fs::remove_file(&path);
    assert_eq!(result.unwrap(), Value::from("hello stdlib!"));
}

#[test]
fn test_stdlib_write_file_returns_runtime_error_for_bad_path() {
    let src = r#"
    fn main() {
        io::write_file("", "content");
    }
    "#;

    let (result, _) = run_aurora_source(src);
    assert!(result.is_err(), "expected an I/O error");
}
