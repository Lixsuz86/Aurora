//! End-to-end tests for Phase 8 low-level systems features:
//! `unsafe` blocks, raw pointers, manual memory management, C ABI/FFI, and
//! bit-level manipulation.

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

fn run_value(source: &str) -> Value {
    let (result, _) = run_aurora_source(source);
    result.unwrap_or_else(|err| panic!("Aurora source failed: {err}"))
}

fn assert_int(source: &str, expected: i64) {
    assert_eq!(run_value(source), Value::Int(expected));
}

#[test]
fn test_extern_c_abs_and_strlen() {
    let src = r#"
    extern "C" {
        fn malloc(size: usize) -> *mut u8;
        fn strlen(ptr: *const u8) -> usize;
        fn cstr_from(ptr: *mut u8, text: string) -> *mut u8;
        fn abs(x: i64) -> i64;
    }

    fn main() -> i64 {
        unsafe {
            let buf: *mut u8 = malloc(16);
            cstr_from(buf, "aurora");
            assert_eq(strlen(buf), 6);
            return abs(-42);
        }
    }
    "#;

    assert_int(src, 42);
}

#[test]
fn test_extern_c_memory_roundtrip() {
    let src = r#"
    extern "C" {
        fn malloc(size: usize) -> *mut u8;
        fn memset(dst: *mut u8, byte: i64, n: usize) -> *mut u8;
        fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
        fn memcmp(a: *const u8, b: *const u8, n: usize) -> i64;
    }

    fn main() -> i64 {
        unsafe {
            let a: *mut u8 = malloc(8);
            let b: *mut u8 = malloc(8);
            memset(a, 65, 8);
            memcpy(b, a, 8);
            assert_eq(memcmp(a, b, 8), 0);
            return ptr::read_u8(b);
        }
    }
    "#;

    assert_int(src, 65);
}

#[test]
fn test_realloc_preserves_contents() {
    let src = r#"
    extern "C" {
        fn malloc(size: usize) -> *mut i64;
        fn realloc(ptr: *mut i64, size: usize) -> *mut i64;
    }

    fn main() -> i64 {
        unsafe {
            let p: *mut i64 = malloc(8);
            *p = 41;
            let q: *mut i64 = realloc(p, 16);
            return *q;
        }
    }
    "#;

    assert_int(src, 41);
}

#[test]
fn test_address_of_and_deref() {
    let src = r"
    fn main() -> i64 {
        let x = 123;
        let p = &x;
        return unsafe { *p };
    }
    ";

    assert_int(src, 123);
}

#[test]
fn test_sizeof_and_alignof_layout() {
    // 8 (i64) + 1 (u8) + 4 (alignof i32) + 8 (*mut i64) = 21
    let src = r"
    fn main() -> i64 {
        return sizeof(i64) + sizeof(u8) + alignof(i32) + sizeof(*mut i64);
    }
    ";

    assert_int(src, 21);
}

#[test]
fn test_bit_manipulation_helpers() {
    let src = r#"
    fn main() -> i64 {
        assert_eq(bit::count_ones(0b1011), 3);
        assert_eq(bit::and(0b1100, 0b1010), 0b1000);
        assert_eq(bit::or(0b1000, 0b0010), 0b1010);
        assert_eq(bit::shl(1, 4), 16);
        assert_eq(bit::shr(16, 4), 1);
        assert_eq(bit::rotl(1, 4), 16);
        assert_eq(bit::rotr(16, 4), 1);
        assert_eq(bit::swap_bytes(1), 72057594037927936);
        assert_eq(bit::from_hex("0xff"), 255);
        assert_eq(bit::to_hex(255), "0xff");
        return bit::xor(0b1010, 0b0110);
    }
    "#;

    assert_int(src, 12);
}

#[test]
fn test_ptr_namespace_roundtrip() {
    let src = r"
    fn main() -> i64 {
        assert(ptr::is_null(ptr::null()));
        unsafe {
            let q: *mut i64 = alloc(8);
            ptr::write_i64(q, 77);
            assert_eq(ptr::read_i64(q), 77);
            assert_eq(ptr::offset(q, 0), q);
            return ptr::read_i64(q);
        }
    }
    ";

    assert_int(src, 77);
}

#[test]
fn test_cpu_platform_queries() {
    let src = r"
    fn main() -> string {
        assert(cpu::cores() >= 1);
        assert(cpu::page_size() > 0);
        return cpu::arch();
    }
    ";

    match run_value(src) {
        Value::String(arch) => assert!(!arch.is_empty()),
        other => panic!("expected architecture string, got {other:?}"),
    }
}

#[test]
fn test_unsafe_required_for_raw_pointer_access() {
    let src = r"
    fn main() -> i64 {
        let ptr: *mut i64 = alloc(8);
        *ptr = 1;
        return *ptr;
    }
    ";

    let (result, _) = run_aurora_source(src);
    assert!(result.is_err(), "raw pointer access should require unsafe");
    let message = result.unwrap_err();
    assert!(
        message.contains("unsafe"),
        "expected an unsafe-context diagnostic, got: {message}"
    );
}
