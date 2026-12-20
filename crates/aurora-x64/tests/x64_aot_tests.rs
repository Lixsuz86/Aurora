//! Integration tests for the native x86-64 backend.

use aurora_ast::ast::Program;
use aurora_lexer::Lexer;
use aurora_mir::Module;
use aurora_parser::Parser;
use aurora_sema::SemanticAnalyzer;
use aurora_x64::{
    assemble_text, compile_assembly_text, compile_module, generate_object, toolchain_available,
    X64Options,
};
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
fn x64_generates_coff_object_with_backend_encoder() {
    let module = lower(DIFFERENTIAL_SOURCE);
    let assembly = compile_assembly_text(&module).unwrap();
    let object = generate_object(&module).unwrap();

    assert_eq!(&object[0..2], &[0x64, 0x86], "AMD64 COFF machine");
    assert!(object.windows(5).any(|window| window == b".text"));
    assert!(object.windows(6).any(|window| window == b".rdata"));
    assert!(object.windows(4).any(|window| window == b"main"));
    assert!(object.windows(8).any(|window| window == b"av_print"));
    // The public text assembler uses the same encoder and produces identical
    // bytes directly from the emitted assembly.
    assert_eq!(assemble_text(&assembly).unwrap(), object);
}

#[test]
fn x64_rejects_invalid_assembly_text() {
    let error = assemble_text("main:\n    frobnicate rax\n").unwrap_err();
    assert!(error.to_string().contains("unsupported x86-64 instruction"));
    assert!(assemble_text(".section .weird\n").is_err());
}

#[test]
fn x64_runs_scalar_and_control_flow_program() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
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
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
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
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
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
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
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
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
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
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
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

const AGGREGATE_STRUCT_SOURCE: &str = r#"
struct Point {
    x: i64
    y: i64
}

struct MutableFields {
    flag: bool
    ch: char
    small: i16
    wide: i64
    frac: f32
    fwide: f64
}

struct Pair {
    a: i64
    b: i64
}

struct Outer {
    p: Pair
    tag: bool
    vals: [i64; 2]
}

extend Pair {
    def total(self) -> i64 {
        self.a + self.b
    }

    def shifted(self, delta: i64) -> Pair {
        Pair(a: self.a + delta, b: self.b + delta)
    }
}

def make_pair(a: i64, b: i64) -> Pair {
    Pair(a: a, b: b)
}

def big_mix(a: i64, p: Pair, b: i64, q: Pair, r: Pair, out: Outer) -> i64 {
    a + p.a + p.b + b + q.a + q.b + r.total() + out.p.total() + out.vals[0] + out.vals[1]
}

def main() {
    println("sizes:", sizeof(Point), alignof(Point), sizeof(MutableFields), alignof(MutableFields), sizeof([Point; 3]), sizeof((i8, i64)))
    println("scalar:", sizeof(bool), sizeof(char), sizeof(i16), sizeof(f32), sizeof(i64), sizeof(f64), sizeof(string))

    var fields = MutableFields(flag: false, ch: 'a', small: 10, wide: 100, frac: 1.5, fwide: 2.5)
    fields.flag = true
    fields.ch = 'Z'
    fields.small = -20
    fields.wide += 25
    fields.frac = 3.25
    fields.fwide = -4.75
    println(fields.flag, fields.ch as i64, fields.small as i64, fields.wide, fields.frac as f64, fields.fwide)

    var points = [Point(x: 1, y: 2), Point(x: 3, y: 4), Point(x: 5, y: 6)]
    points[1].x = 30
    points[2].y += 4
    println(points[0].x, points[0].y, points[1].x, points[1].y, points[2].x, points[2].y)

    let base = make_pair(3, 4)
    println(base.a, base.b, base.total())
    let moved = base.shifted(10)
    println(moved.a, moved.b)

    let inner = Outer(p: base, tag: true, vals: [7, 8])
    println(inner.p.a, inner.p.b, inner.tag, inner.vals[0], inner.vals[1])
    println(big_mix(1, base, 2, moved, Pair(a: 5, b: 6), inner))
}
"#;

#[test]
fn x64_runs_struct_fields_methods_and_layouts() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(AGGREGATE_STRUCT_SOURCE);
    assert_eq!(
        run_x64(&module, "aggregate-structs"),
        "sizes: 16 8 40 8 48 16\n\
scalar: 1 4 2 4 8 8 8\n\
true 90 -20 125 3.25 -4.75\n\
1 2 30 4 5 10\n\
3 4 7\n\
13 14\n\
3 4 true 7 8\n\
70\n"
    );
}

#[test]
fn x64_runs_enum_variants_discriminants_and_guards() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r#"
enum Shape {
    Empty
    Circle(f64)
    Rect(width: i64, height: i64)
}

enum Message {
    Quit
    Move { x: i64, y: i64 }
    Change(i64, i64, i64)
}

enum Payload {
    None
    Text(string)
    Flag(value: bool)
    Letter(value: char)
    Ratio(value: f32)
    Two(first: i64, second: string)
}

def area(shape: Shape) -> f64 {
    match shape {
        Shape.Empty => 0.0
        Shape.Circle(radius) => 3.0 * radius * radius
        Shape.Rect(width, height) => (width * height) as f64
    }
}

def magnitude(message: Message) -> i64 {
    match message {
        Message.Move { x, y } if x > y => 1,
        Message.Move { x, y } => 2,
        Message.Change(a, b, c) => a + b + c,
        _ => 0
    }
}

def make_payload(kind: i64) -> Payload {
    if kind == 0 {
        return Payload.None
    }
    if kind == 1 {
        return Payload.Text("ready")
    }
    if kind == 2 {
        return Payload.Flag(value: true)
    }
    if kind == 3 {
        return Payload.Letter(value: 'Z')
    }
    if kind == 4 {
        return Payload.Ratio(value: 1.5)
    }
    Payload.Two(first: 9, second: "nine")
}

def describe(payload: Payload) -> string {
    match payload {
        Payload.None => "none"
        Payload.Text(text) => text
        Payload.Flag { value: _ } => "flag"
        Payload.Letter { value: _ } => "letter"
        Payload.Ratio { value: _ } => "ratio"
        Payload.Two { first, second } => second
    }
}

def unpack_flag(payload: Payload) -> bool {
    match payload {
        Payload.None => false
        Payload.Flag { value } => value
        _ => false
    }
}

def unpack_letter(payload: Payload) -> char {
    match payload {
        Payload.None => '?'
        Payload.Letter { value } => value
        _ => '?'
    }
}

def unpack_ratio(payload: Payload) -> f32 {
    match payload {
        Payload.None => 0.0 as f32
        Payload.Ratio { value } => value
        _ => 0.0 as f32
    }
}

def main() {
    println("area:", area(Shape.Empty), area(Shape.Circle(2.0)), area(Shape.Rect(3, 4)))
    println("magnitude:", magnitude(Message.Move(x: 5, y: 1)), magnitude(Message.Move(x: 1, y: 5)))
    println(magnitude(Message.Change(1, 2, 3)), magnitude(Message.Quit))

    println(describe(Payload.None))
    println(describe(Payload.Text("hello")))
    println(describe(Payload.Flag(value: true)))
    println(describe(Payload.Letter(value: 'Z')))
    println(describe(Payload.Ratio(value: 1.5)))
    println(describe(Payload.Two(first: 9, second: "nine")))
    println(describe(make_payload(1)))

    println("unpack:", unpack_flag(Payload.Flag(value: true)), unpack_flag(Payload.None))
    println("letter:", unpack_letter(Payload.Letter(value: 'K')) as i64)
    println("ratio:", unpack_ratio(Payload.Ratio(value: 2.25)) as f64)

    let shapes = [Payload.Text("a"), Payload.Two(first: 1, second: "b")]
    var count = 0
    for Payload.Text(text) in shapes {
        count += 1
    }
    println("enum-array:", count)
}
"#,
    );

    assert_eq!(
        run_x64(&module, "aggregate-enums"),
        "area: 0.0 12.0 12.0\n\
magnitude: 1 2\n\
6 0\n\
none\n\
hello\n\
flag\n\
letter\n\
ratio\n\
nine\n\
ready\n\
unpack: true false\n\
letter: 75\n\
ratio: 2.25\n\
enum-array: 1\n"
    );
}

#[test]
fn x64_runs_tuples_fixed_and_dynamic_arrays() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r#"
def make_tuple(a: i64, b: string) -> (i64, string) {
    (a, b)
}

def tuple_label(t: (i64, string)) -> string {
    var out = ""
    for (n, s) in [t] {
        out = s + n as string
    }
    out
}

def main() {
    let tup = make_tuple(10, "hi")
    let tup2 = make_tuple(20, "yo")
    println("tuple:", tuple_label(tup), tuple_label(tup2))

    let pairs = [(1, 10), (2, 20), (3, 30)]
    var total = 0
    for (x, y) in pairs {
        total += x + y
    }
    println("pairs:", total)

    let big = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20]
    let big_copy = big
    println("big:", big_copy[0], big_copy[10], big_copy[19])

    var flags = [true, false, true]
    flags[1] = true
    flags[2] = false
    var letters = ['a', 'b', 'c']
    letters[1] = 'X'
    println("small:", flags[0], flags[1], flags[2], letters[0] as i64, letters[1] as i64, letters[2] as i64)

    var dyn: [i64] = [1, 2, 3]
    push(dyn, 4)
    dyn[2] = 30
    var sum = 0
    for v in dyn {
        sum += v
    }
    println("dyn:", len(dyn), dyn[0], dyn[1], dyn[2], dyn[3], sum)
}
"#,
    );

    assert_eq!(
        run_x64(&module, "aggregate-arrays"),
        "tuple: hi10 yo20\n\
pairs: 66\n\
big: 1 11 20\n\
small: true true false 97 88 99\n\
dyn: 4 1 2 30 4 37\n"
    );
}

#[test]
fn x64_runs_raw_memory_pointers_and_references() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r"
struct Pair {
    a: i64
    b: i64
}

def main() {
    raw {
        let cells = mem.alloc::<i64>(3)
        cells[0] = 11
        cells[1] = 22
        cells[2] = cells[0] + cells[1]
        println(cells[0], cells[1], cells[2])
        mem.free(cells)

        let raw_bytes: MutPtr<i64> = alloc(16)
        ptr.write_i64(raw_bytes, 123)
        raw_bytes[1] = 456
        println(ptr.read_i64(raw_bytes), raw_bytes[1])
        free(raw_bytes)
        let raw_b: MutPtr<i64> = alloc(8)
        ptr.write_i64(raw_b, 321)
        println(ptr.read_i64(raw_b))
        free(raw_b)

        let pairs = mem.alloc::<Pair>(2)
        pairs[0] = Pair(a: 11, b: 12)
        pairs[1].a = 21
        pairs[1].b = 22
        println(pairs[0].a + pairs[0].b, pairs[1].a + pairs[1].b)
        mem.free(pairs)

        let flags = mem.alloc::<bool>(2)
        flags[0] = true
        flags[1] = false
        println(flags[0], flags[1])
        mem.free(flags)
    }

    var target = 5
    raw {
        let r = ref mut target
        r[0] = r[0] * 3
    }
    let ro = ref target
    raw {
        println(ro[0])
    }
    println(target)
}
",
    );

    assert_eq!(
        run_x64(&module, "aggregate-memory"),
        "11 22 33\n\
123 456\n\
321\n\
23 43\n\
true false\n\
15\n\
15\n"
    );
}

#[test]
fn x64_emits_aggregate_and_memory_lowering() {
    let module = lower(
        r"
struct Pair {
    a: i64
    b: i64
}

enum Choice {
    None
    Some(value: i64)
}

def make(a: i64) -> Pair {
    Pair(a: a, b: a + 1)
}

def pick(c: Choice) -> i64 {
    match c {
        Choice.None => 0
        Choice.Some { value } => value
    }
}

def main() {
    let p = make(3)
    println(p.a, p.b, pick(Choice.Some(value: 9)))

    var dyn: [i64] = [1, 2, 3]
    push(dyn, 4)
    println(len(dyn), dyn[3])

    raw {
        let cells = mem.alloc::<Pair>(2)
        cells[0] = p
        println(cells[0].a)
        mem.free(cells)
    }
}
",
    );
    let assembly = compile_assembly_text(&module).unwrap();

    // Enum payloads are tagged with an i32 discriminant read with sign extension.
    assert!(assembly.contains("movsxd rax, dword ptr"), "{assembly}");
    // Aggregate copies use register-based memcpy helpers.
    assert!(assembly.contains("lea r10, [rbp"), "{assembly}");
    assert!(assembly.contains("lea r11, [rbp"), "{assembly}");
    // Dynamic arrays and raw memory cross the shared C runtime boundary.
    assert!(assembly.contains("call av_array_boxed_new"), "{assembly}");
    assert!(assembly.contains("call av_copy"), "{assembly}");
    assert!(assembly.contains("call av_native_alloc"), "{assembly}");
    assert!(assembly.contains("call av_native_free"), "{assembly}");
    assert!(!assembly.contains("bytecode"), "{assembly}");
}

const PROTOCOL_SOURCE: &str = r#"
protocol Describable {
    def describe(self) -> string
    def shout(self) -> string {
        self.describe() + "!"
    }
}

struct User {
    name: string
}

extend User: Describable {
    def describe(self) -> string {
        "User " + self.name
    }
}

struct Robot {
    id: i64
}

extend Robot: Describable {
    def describe(self) -> string {
        "Robot #" + (self.id as string)
    }
}

def introduce(thing: Describable) -> string {
    thing.shout()
}

def main() {
    println(introduce(User(name: "Ada")))
    println(introduce(Robot(id: 7)))
}
"#;

#[test]
fn x64_runs_protocol_dispatch() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(PROTOCOL_SOURCE);
    assert_eq!(
        run_x64(&module, "protocol-dispatch"),
        "User Ada!\nRobot #7!\n"
    );
}

#[test]
fn x64_runs_protocol_values_across_functions() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r#"
protocol Named {
    def name(self) -> string
}

struct User {
    name: string
}

extend User: Named {
    def name(self) -> string {
        "User " + self.name
    }
}

struct Robot {
    id: i64
}

extend Robot: Named {
    def name(self) -> string {
        "Robot #" + (self.id as string)
    }
}

def make_user() -> Named {
    User(name: "Ada")
}

def make_robot() -> Named {
    Robot(id: 7)
}

def hello(who: Named) -> string {
    "Hello " + who.name()
}

def main() {
    let a = make_user()
    let b = make_robot()
    println(hello(a))
    println(hello(b))
    println(a.name())
}
"#,
    );

    assert_eq!(
        run_x64(&module, "protocol-values"),
        "Hello User Ada\nHello Robot #7\nUser Ada\n"
    );
}

#[test]
fn x64_runs_lambdas_closures_and_function_values() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r"
def inc(n: i64) -> i64 {
    n + 1
}

def main() {
    let add = |a: i64, b: i64| -> i64 { a + b }
    println(add(2, 3))
    let base = 10
    let bump = |x: i64| x + base
    println(bump(5))
    var acc = 0
    let add_to = |x: i64| { acc = acc + x; acc }
    println(add_to(4))
    println(add_to(6))
    let scaled: def(i64) -> i64 = |x| x * 2
    println(scaled(21))
    let f = inc
    println(f(41))
    let compose = |x: i64| { let g = |y: i64| x + y; g(1) }
    println(compose(10))
    let outer = 100
    let nested = |x: i64| { let inner = |y: i64| outer + x + y; inner(2) }
    println(nested(3))
}
",
    );

    assert_eq!(
        run_x64(&module, "closures"),
        "5\n15\n4\n10\n42\n42\n11\n105\n"
    );
}

#[test]
fn x64_runs_closure_arguments_and_returns() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r"
struct Pair {
    a: i64
    b: i64
}

def apply(f: def(i64) -> i64, x: i64) -> i64 {
    f(x)
}

def make_adder(base: i64) -> def(i64) -> i64 {
    |x: i64| -> i64 { x + base }
}

def make_pair_sum() -> def(i64) -> i64 {
    let p = Pair(a: 10, b: 20)
    |x: i64| -> i64 { p.a + p.b + x }
}

def spring(x: i64) -> Pair {
    Pair(a: x, b: x + 1)
}

def main() {
    let f = make_adder(5)
    println(f(37))
    println(apply(f, 10))
    println(apply(|x: i64| -> i64 { x * 2 }, 21))
    let g = make_pair_sum()
    println(g(12))
    let m = |x: i64| -> Pair { Pair(a: x, b: x * 2) }
    let p = m(5)
    println(p.a, p.b)
    let h: def(i64) -> Pair = spring
    let r = h(7)
    println(r.a, r.b)
}
",
    );

    assert_eq!(
        run_x64(&module, "closure-higher-order"),
        "42\n15\n42\n42\n5 10\n7 8\n"
    );
}

#[test]
fn x64_runs_memory_intrinsics() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r"
def main() {
    raw {
        let src = mem.alloc::<i64>(2)
        src[0] = 7
        src[1] = 35
        let dst = mem.alloc::<i64>(2)
        mem.fill(dst, 0, 16)
        println(dst[0], dst[1])
        mem.copy(dst, src, 16)
        println(dst[0], dst[1])
        mem.free(src)
        mem.free(dst)
    }
}
",
    );

    assert_eq!(run_x64(&module, "memory-intrinsics"), "0 0\n7 35\n");
}

#[test]
fn x64_emits_closure_protocol_and_intrinsic_lowering() {
    let module = lower(
        r#"
protocol Named {
    def name(self) -> string
}

struct User {
    name: string
}

extend User: Named {
    def name(self) -> string {
        self.name
    }
}

def greet(who: Named) -> string {
    who.name()
}

def apply(f: def(i64) -> i64, x: i64) -> i64 {
    f(x)
}

def main() {
    let base = 10
    let add = |x: i64| -> i64 { x + base }
    println(apply(add, 5))
    println(greet(User(name: "Ada")))
    raw {
        let a = mem.alloc::<i64>(2)
        let b = mem.alloc::<i64>(2)
        mem.fill(a, 0, 16)
        mem.copy(b, a, 16)
        mem.free(a)
        mem.free(b)
    }
}
"#,
    );
    let assembly = compile_assembly_text(&module).unwrap();

    // Closures store a function pointer plus a heap-allocated environment and
    // indirect calls dispatch through the loaded function address.
    assert!(
        assembly.contains("lea rax, [rip + aurora_fn_"),
        "{assembly}"
    );
    assert!(assembly.contains("call r11"), "{assembly}");
    assert!(assembly.contains("call malloc"), "{assembly}");
    // Protocol tag dispatch compares against implementor tags and boxes values.
    assert!(assembly.contains("cmp rax, rcx"), "{assembly}");
    // Memory intrinsics lower to native libc primitives.
    assert!(assembly.contains("call memcpy"), "{assembly}");
    assert!(assembly.contains("call memset"), "{assembly}");
    // Allocation still crosses the shared av_* runtime boundary.
    assert!(assembly.contains("call av_native_alloc"), "{assembly}");
    assert!(assembly.contains("call av_native_free"), "{assembly}");
    assert!(!assembly.contains("bytecode"), "{assembly}");
}

fn assembly_function(assembly: &str, id: usize) -> &str {
    let header = format!("aurora_fn_{id}:");
    let start = assembly
        .find(&header)
        .unwrap_or_else(|| panic!("missing {header}\n{assembly}"));
    let rest = &assembly[start..];
    let end = rest[header.len()..]
        .find("\naurora_fn_")
        .map_or(rest.len(), |index| header.len() + index + 1);
    &rest[..end]
}

const CALLEE_SAVED: [&str; 7] = ["rbx", "rsi", "rdi", "r12", "r13", "r14", "r15"];

#[test]
fn x64_allocates_callee_saved_registers_and_restores_them() {
    let module = lower(
        r"
def bump(x: i64) -> i64 {
    x * 2 + 1
}

def stress(n: i64) -> i64 {
    var a = 3
    var b = 5
    var c = 7
    var d = 9
    var e = 11
    var f = 13
    var g = 17
    var h = 19
    var i = 0
    var acc = 0
    while i < n {
        a = a + bump(i)
        b = b + a
        c = c + b
        d = d + c
        e = e + d
        f = f + e
        g = g + f
        h = h + g
        acc = acc + a + b + c + d + e + f + g + h
        i = i + 1
    }
    acc + a + b + c + d + e + f + g + h
}

def main() {
    println(stress(6))
}
",
    );
    let assembly = compile_assembly_text(&module).unwrap();
    let stress = assembly_function(&assembly, 2);

    let saved: Vec<&str> = CALLEE_SAVED
        .iter()
        .copied()
        .filter(|register| {
            stress.lines().any(|line| {
                let trimmed = line.trim();
                trimmed.starts_with("mov qword ptr [rbp -")
                    && trimmed.ends_with(&format!(", {register}"))
            })
        })
        .collect();
    assert!(
        saved.len() >= 4,
        "expected loop locals to occupy callee-saved registers:\n{stress}"
    );

    for register in &saved {
        let save_count = stress
            .lines()
            .filter(|line| {
                let trimmed = line.trim();
                trimmed.starts_with("mov qword ptr [rbp -")
                    && trimmed.ends_with(&format!(", {register}"))
            })
            .count();
        let restore_count = stress
            .lines()
            .filter(|line| {
                line.trim()
                    .starts_with(&format!("mov {register}, qword ptr [rbp -"))
            })
            .count();
        assert_eq!(
            save_count, 1,
            "missing prologue save for {register}:\n{stress}"
        );
        assert_eq!(
            restore_count, 1,
            "missing epilogue restore for {register}:\n{stress}"
        );
        let used_in_body = stress
            .lines()
            .filter(|line| !line.contains("qword ptr [rbp -"))
            .any(|line| {
                line.split(|character: char| !character.is_ascii_alphanumeric())
                    .any(|token| token == *register)
            });
        assert!(
            used_in_body,
            "saved register {register} is not used in the body"
        );
    }
}

#[test]
fn x64_promotes_scalar_slots_and_applies_peephole_cleanup() {
    let module = lower(
        r"
def add(a: i64, b: i64) -> i64 {
    a + b
}

def main() {
    println(add(2, 3))
}
",
    );
    let assembly = compile_assembly_text(&module).unwrap();
    let add = assembly_function(&assembly, 1);

    let frame_lines: Vec<&str> = add.lines().filter(|line| line.contains("[rbp -")).collect();
    assert!(
        !frame_lines.is_empty(),
        "add should save and restore at least one callee-saved register:\n{add}"
    );
    assert_eq!(
        frame_lines.len() % 2,
        0,
        "unexpected frame slot traffic in add:\n{add}"
    );
    for line in &frame_lines {
        let trimmed = line.trim();
        let is_save = trimmed.starts_with("mov qword ptr [rbp -")
            && CALLEE_SAVED
                .iter()
                .any(|register| trimmed.ends_with(&format!(", {register}")));
        let is_restore = CALLEE_SAVED
            .iter()
            .any(|register| trimmed.starts_with(&format!("mov {register}, qword ptr [rbp -")));
        assert!(
            is_save || is_restore,
            "parameter slot should be promoted to a register:\n{line}\n{add}"
        );
    }

    let lines: Vec<&str> = assembly
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    for pair in lines.windows(2) {
        if let Some(target) = pair[0].strip_prefix("jmp ") {
            let target = target.trim();
            if !target.contains("_tmp") {
                assert_ne!(
                    pair[1],
                    format!("{target}:"),
                    "fallthrough jump was not removed: {}",
                    pair[0]
                );
            }
        }
        if let (Some(first), Some(second)) = (register_move(pair[0]), register_move(pair[1])) {
            assert!(
                first != second,
                "redundant consecutive copy was not removed: {}",
                pair[0]
            );
            if is_full_gpr(first.0) && is_full_gpr(first.1) {
                assert!(
                    !(second.0 == first.1 && second.1 == first.0),
                    "redundant swap copies were not removed: {}, {}",
                    pair[0],
                    pair[1]
                );
            }
        }
    }
}

fn register_move(line: &str) -> Option<(&str, &str)> {
    let operands = line.strip_prefix("mov ")?.trim();
    let (destination, source) = operands.split_once(',')?;
    let destination = destination.trim();
    let source = source.trim();
    if destination.contains('[')
        || source.contains('[')
        || !source.starts_with(|character: char| character.is_ascii_alphabetic())
    {
        return None;
    }
    Some((destination, source))
}

fn is_full_gpr(name: &str) -> bool {
    matches!(
        name,
        "rax"
            | "rcx"
            | "rdx"
            | "rbx"
            | "rsp"
            | "rbp"
            | "rsi"
            | "rdi"
            | "r8"
            | "r9"
            | "r10"
            | "r11"
            | "r12"
            | "r13"
            | "r14"
            | "r15"
    )
}

#[test]
fn x64_runs_register_allocated_loops_calls_floats_and_narrow_values() {
    if !toolchain_available() {
        eprintln!("C toolchain not available; skipping x86-64 execution test");
        return;
    }

    let module = lower(
        r#"
def bump(x: i64) -> i64 {
    x * 2 + 1
}

def stress(n: i64) -> i64 {
    var a = 3
    var b = 5
    var c = 7
    var d = 9
    var e = 11
    var f = 13
    var i = 0
    var acc = 0
    while i < n {
        a = a + bump(i)
        b = b + a
        c = c + b
        d = d + c
        e = e + d
        f = f + e
        acc = acc + a + b + c + d + e + f
        i = i + 1
    }
    acc + a + b + c + d + e + f
}

def floats(n: i64) -> f64 {
    var acc: f64 = 0.5
    var step: f64 = 1.25
    var i: i64 = 0
    while i < n {
        acc = acc + step * (i as f64) - 0.125
        i = i + 1
    }
    acc
}

def narrow(flag: bool, c: char) -> i64 {
    var b: bool = flag
    var x: i8 = -7
    var y: u8 = 250
    var z: char = c
    var total: i64 = 0
    var i: i64 = 0
    while i < 4 {
        x = (x as i64 + 3) as i8
        y = (y as i64 + 5) as u8
        z = (z as i64 + 1) as char
        if b {
            total = total + (x as i64) + (y as i64) + (z as i64)
        } else {
            total = total - (x as i64) + (y as i64) + (z as i64)
        }
        i = i + 1
    }
    total
}

def main() {
    println("stress:", stress(8))
    println("floats:", floats(5))
    println("narrow:", narrow(true, 'A'), narrow(false, 'a'))
}
"#,
    );

    assert_eq!(
        run_x64(&module, "register-allocation"),
        "stress: 58040\nfloats: 12.375\nnarrow: 554 678\n"
    );
}
