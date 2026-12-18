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

#[test]
fn x64_runs_scalar_widths_casts_and_float_edge_cases() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r#"
def main() {
    let i8v: i8 = 120
    let i16v: i16 = 30000
    let i32v: i32 = 100000
    let u8v: u8 = 250
    let u16v: u16 = 65000
    let u32v: u32 = 4000000000
    let u64v: u64 = 1000000000000000000
    println("widths:", i8v + 20, i16v + 10000, i32v + 1)
    println("wrap:", (i8v + 8) as i64, (u8v + 10) as i64, (i16v + 5000) as i64)
    println("u:", u8v / 3, u16v / 7, u32v / 3, u64v / 3)
    println("urem:", u8v % 7, u32v % 1000)
    println("rem:", -7 % 3, 7 % -3, -7 / 3)
    println("cmp:", -1 < 1, (-1 as i8) < (1 as i8), (200 as u8) > (100 as u8), (4000000000 as u32) > (1 as u32))
    println("bit:", 0b1010 & 0b0110, 0b1010 | 0b0110, 0b1010 ^ 0b0110, ~0, 1 << 5, -16 >> 2, 16 >> 2)
    println("smallbit:", (~(0 as u8)) as i64, (~(0 as i8)) as i64, ((1 as i8) << 6) as i64)
    println("trunc:", i8v as i64, u8v as i64, (300 as u8) as i64, (-1 as i8) as i64, (-1 as i8) as char as i64)
    println("signedext:", (-1 as i8) as i16 as i64, (255 as u8) as i16 as i64, (65535 as u16) as i32 as i64)

    let f: f64 = 7.5
    let g: f32 = 2.5
    println("float:", f + g as f64, f - 1.5, f * 2.0, f / 2.5, f % 2.0, 2.0 ** 10.0)
    println("float32:", (g + 1.25 as f32) as f64, (g % 1.0 as f32) as f64, (2.0 as f32) ** (3.0 as f32) as f64)
    println("fcasts:", f as i64, -2.9 as i64, 3 as f64, 3.5 as f32, g as i64)
    println("ucast:", (1.0e19 as u64) / 1000000000000000000, (0.0 as u64), (9223372036854775808.0 as u64) / 1000000000000000000)
    let maxu64 = u64v * 18 + 446744073709551615
    println("u2f:", (1000000000000000000 as u64) as f64, maxu64 as f64, maxu64)
    println("fcmp:", f > 7.0, f <= 7.5, f == 7.5, f != 7.5, f < 8.0)
    let nan = 0.0 / 0.0
    println("nan:", nan == nan, nan != nan, nan < 1.0, nan > 1.0, nan <= nan, nan >= nan)
    println("f32cmp:", g == 2.5 as f32, g != 2.5 as f32, g < 3.0 as f32)

    let c: char = 'A'
    let c2: char = 'B'
    let c3: char = c
    println("char:", c == c3, c == c2, c != c2, c as i64, 66 as char == c2, c as f64)
    println("bool:", !true, true == true, true == false, true != false, false == false)

    let b: bool = true
    println("boolcast:", b as i64, b as f64, b as char as i64, false as char as i64)
    println("floatcast:", 65.0 as char as i64, 2.5 as char as i64)
    println("strchar:", "A" as char as i64, "B" as char == c2, 42 as string, true as string, 'A' as string)
    println("short:", side("left-true", true) || side("right-skipped", false))
    println("short:", side("left-false", false) && side("right-skipped", false))
    println("short:", side("left-false", false) || side("right-run", true))

    let joined = "n=" + 42
    let both: string = "au" + "rora"
    let suffix = 42 as string + "!"
    println("concat:", joined, both, suffix, "a" == "a", "a" != "b")
    println("math:", math.sqrt(81.0), math.abs(-42), math.abs(-2.5), math.max(3, 7), math.min(3, 7), math.floor(2.7), math.ceil(2.1), math.round(2.5))
    println("bitlib:", bit.count_ones(0b1011_0110), bit.rotl(1, 8), bit.swap_bytes(1), bit.to_hex(48879))
    println("str:", str.len("aurora"), str.is_empty(""), str.contains("aurora", "ror"), str.starts_with("aurora", "au"), str.ends_with("aurora", "ra"), str.char_at("aurora", 1))
    println("parse:", str.parse_int("42"), str.parse_int("-7"), str.parse_float("2.5"), str.from(123), str.from(true))
}

def side(tag: string, value: bool) -> bool {
    println(tag)
    value
}
"#,
    );

    assert_eq!(
        run_x64(&module, "scalar-edges"),
        "widths: 140 40000 100001\n\
wrap: 128 260 35000\n\
u: 83 9285 1333333333 333333333333333333\n\
urem: 5 0\n\
rem: -1 1 -2\n\
cmp: true true true true\n\
bit: 2 14 12 -1 32 -4 4\n\
smallbit: 255 -1 64\n\
trunc: 120 250 44 -1 255\n\
signedext: -1 255 65535\n\
float: 10.0 6.0 15.0 3.0 1.5 1024.0\n\
float32: 3.75 0.5 8.0\n\
fcasts: 7 -2 3.0 3.5 2\n\
ucast: 10 0 9\n\
u2f: 1e+18 1.8446744073709552e+19 -1\n\
fcmp: true true true false true\n\
nan: false false false false false false\n\
f32cmp: true false true\n\
char: true false true 65 true 65.0\n\
bool: false true false true true\n\
boolcast: 1 1.0 1 0\n\
floatcast: 65 2\n\
strchar: 65 true 42 true 65\n\
left-true\n\
short: true\n\
left-false\n\
short: false\n\
left-false\n\
right-run\n\
short: true\n\
concat: n=42 aurora 42! true true\n\
math: 9.0 42 2.5 7 3 2.0 3.0 3.0\n\
bitlib: 5 256 72057594037927936 0xbeef\n\
str: 6 true true true true u\n\
parse: 42 -7 2.5 123 true\n"
    );
}

#[test]
fn x64_runs_control_flow_edge_cases() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r#"
def pick(c: bool, x: i64, y: i64) -> i64 {
    if c { x } else { y }
}

def sum_args(a: i64, b: f64, c: i64, d: f64, e: i64, f: f64, g: i64, h: i64) -> f64 {
    (a + c + e + g + h) as f64 + b * d + f
}

def classify(n: i64) -> string {
    match n {
        0 => "zero"
        1 => "one"
        2 => "two"
        _ => "many"
    }
}

def flag_name(b: bool) -> string {
    match b {
        true => "on"
        false => "off"
    }
}

def char_class(c: char) -> string {
    match c {
        'A' => "alpha"
        'B' => "beta"
        _ => "other"
    }
}

def main() {
    var a = 1
    var b = 2
    var i = 0
    var acc = 0
    while i < 4 {
        let t = a
        a = b
        b = t
        acc += pick(i == 2, a, b)
        i += 1
    }
    println("swap:", a, b, acc, i)

    var total = 0
    for n in 0..10 {
        if n % 2 == 0 {
            continue
        }
        if n > 7 {
            break
        }
        total += n
    }
    println("loop:", total)

    var outer = 0
    var nested = 0
    while outer < 3 {
        var inner = 0
        while inner < 4 {
            inner += 1
            if inner == 2 {
                continue
            }
            nested += 1
        }
        outer += 1
    }
    println("nested:", nested)

    let v = loop {
        break 99
    }
    println("loopval:", v)

    println("match:", classify(0), classify(1), classify(2), classify(7))
    println("flag:", flag_name(true), flag_name(false))
    println("char:", char_class('A'), char_class('B'), char_class('C'))
    println("args:", sum_args(1, 2.5, 3, 4.0, 5, 0.5, 7, 8))
}
"#,
    );

    assert_eq!(
        run_x64(&module, "control-edges"),
        "swap: 1 2 7 4\n\
loop: 16\n\
nested: 9\n\
loopval: 99\n\
match: zero one two many\n\
flag: on off\n\
char: alpha beta other\n\
args: 34.5\n"
    );
}

#[test]
fn x64_emits_edge_trampolines_for_phi_copies() {
    let module = lower(
        r"
def pick(c: bool, x: i64, y: i64) -> i64 {
    if c { x } else { y }
}

def main() {
    var a = 1
    var b = 2
    var i = 0
    while i < 2 {
        let t = a
        a = b
        b = t
        i += 1
    }
    println(pick(true, a, b))
}
",
    );
    let assembly = compile_assembly_text(&module).unwrap();

    // Phi copies are emitted in edge trampolines instead of on the target block
    // entry, so parallel copies (swap) cannot clobber each other.
    let has_trampoline_jump = assembly
        .lines()
        .any(|line| line.trim_start().starts_with("jmp .Lfn_") && line.contains("_tmp"));
    assert!(has_trampoline_jump, "{assembly}");
    assert!(
        assembly.lines().any(|line| {
            let trimmed = line.trim();
            trimmed.starts_with(".Lfn_") && trimmed.contains("_tmp") && trimmed.ends_with(':')
        }),
        "{assembly}"
    );
}
