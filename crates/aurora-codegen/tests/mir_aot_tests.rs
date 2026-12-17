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
fn mir_runs_enum_construction_and_match() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r"
enum Shape {
    Empty
    Circle(f64)
    Rect(width: i64, height: i64)
}

def area(shape: Shape) -> f64 {
    match shape {
        Shape.Empty => 0.0
        Shape.Circle(radius) => 3.0 * radius * radius
        Shape.Rect(width, height) => (width * height) as f64
    }
}

def main() {
    println(area(Shape.Empty))
    println(area(Shape.Circle(2.0)))
    println(area(Shape.Rect(3, 4)))
}
",
    );

    let module = lower_to_mir(&program).unwrap();
    let ir = generate_mir_ir(&module, None).unwrap();
    assert!(ir.contains("{ i32, ["), "{ir}");

    let output = run_native(&program, "enums-mir", true);
    assert_eq!(output, "0.0\n12.0\n12.0\n");
}

#[test]
fn mir_runs_enum_struct_variants_and_guards() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r"
enum Message {
    Quit
    Move { x: i64, y: i64 }
    Change(i64, i64, i64)
}

def magnitude(message: Message) -> i64 {
    match message {
        Message.Move { x, y } if x > y => 1,
        Message.Move { x, y } => 2,
        Message.Change(a, b, c) => a + b + c,
        _ => 0
    }
}

def main() {
    let near = Message.Move(x: 5, y: 1)
    let far = Message.Move(x: 1, y: 5)
    println(magnitude(near), magnitude(far))
    println(magnitude(Message.Change(1, 2, 3)), magnitude(Message.Quit))
}
",
    );

    let output = run_native(&program, "enum-guards-mir", true);
    assert_eq!(output, "1 2\n6 0\n");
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

#[test]
fn mir_runs_extension_methods() {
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

extend Point {
    def sum(self) -> i64 {
        self.x + self.y
    }

    def scaled(self, factor: i64) -> i64 {
        self.x * factor
    }
}

def main() {
    let point = Point(x: 3, y: 4)
    println(point.sum(), point.scaled(10))
}
",
    );

    let output = run_native(&program, "methods-mir", true);
    assert_eq!(output, "7 30\n");
}

#[test]
fn mir_runs_raw_memory_intrinsics() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r"
def main() {
    let ptr = mem.alloc::<i64>(2)
    raw {
        ptr[0] = 7
        ptr[1] = 35
        println(ptr[0] + ptr[1])
        mem.free(ptr)
    }
}
",
    );

    let output = run_native(&program, "raw-memory-mir", true);
    assert_eq!(output, "42\n");
}

#[test]
fn mir_runs_low_level_intrinsics_and_references() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r"
def main() {
    println(bit.count_ones(0b1011_0110))
    println(bit.rotl(1, 8))

    let value = 99
    let reference = ref value
    raw {
        println(reference[0])
    }

    var mutable = 1
    let writable = ref mut mutable
    raw {
        writable[0] = 5
    }
    println(mutable)

    raw {
        let cell: MutPtr<i64> = alloc(8)
        ptr.write_i64(cell, 7)
        println(ptr.read_i64(cell))
        free(cell)
    }
}
",
    );

    let output = run_native(&program, "low-level-mir", true);
    assert_eq!(output, "5\n256\n99\n5\n7\n");
}

#[test]
fn mir_runs_dynamic_arrays() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r"
def total(values: [i64]) -> i64 {
    var sum = 0
    var i = 0
    while i < len(values) {
        sum += values[i]
        i += 1
    }
    sum
}

def main() {
    var values: [i64] = [3, 4]
    push(values, 5)
    values[0] = 10
    println(total(values), len(values), values[1])
}
",
    );

    let output = run_native(&program, "dynamic-arrays-mir", true);
    assert_eq!(output, "19 3 4\n");
}

#[test]
fn mir_runs_generic_functions() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r#"
def identity<T>(value: T) -> T {
    value
}

def choose<T>(a: T, b: T) -> T {
    a
}

def main() {
    let number = identity::<i64>(42)
    let text = identity("aurora")
    let picked = choose(7, 8)
    println(number, text, picked)
}
"#,
    );

    let output = run_native(&program, "generic-functions-mir", true);
    assert_eq!(output, "42 aurora 7\n");
}

#[test]
fn mir_runs_generic_structs_and_methods() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r#"
struct Point<T> {
    x: T
    y: T
}

extend Point<T> {
    def first(self) -> T {
        self.x
    }

    def copy(self) -> Point<T> {
        Point(x: self.x, y: self.y)
    }
}

def make_pair<T>(a: T, b: T) -> Point<T> {
    Point(x: a, y: b)
}

def main() {
    let point: Point<i64> = Point(x: 3, y: 4)
    let pair = make_pair(10, 20)
    let copied = point.copy()
    let text = Point(x: "a", y: "b")
    println(point.first(), pair.x + pair.y, copied.y, text.x)
}
"#,
    );

    let output = run_native(&program, "generic-structs-mir", true);
    assert_eq!(output, "3 30 4 a\n");
}

#[test]
fn mir_runs_generic_enums() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r#"
enum Maybe<T> {
    None
    Some(T)
}

def unwrap_or(value: Maybe<i64>, fallback: i64) -> i64 {
    match value {
        Maybe.None => fallback
        Maybe.Some(x) => x
    }
}

def main() {
    let empty: Maybe<i64> = Maybe.None
    let full: Maybe<i64> = Maybe.Some(41)
    let boxed: Maybe<string> = Maybe.Some("ok")
    let label = match boxed {
        Maybe.None => "none"
        Maybe.Some(text) => text
    }
    println(unwrap_or(empty, 7), unwrap_or(full, 0), label)
}
"#,
    );

    let output = run_native(&program, "generic-enums-mir", true);
    assert_eq!(output, "7 41 ok\n");
}

#[test]
fn mir_runs_protocol_dispatch() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r#"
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
"#,
    );

    let output = run_native(&program, "protocol-mir", true);
    assert_eq!(output, "User Ada!\nRobot #7!\n");
}

#[test]
fn mir_infers_script_return_type() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r"
let answer = 40 + 2
return answer
",
    );

    let module = lower_to_mir(&program).unwrap();
    let main = module.function("main").expect("script main");
    assert_eq!(main.return_ty, aurora_mir::MirType::i64());

    let bytecode = run_native(&program, "script-bytecode", false);
    let mir = run_native(&program, "script-mir", true);
    assert_eq!(mir, bytecode);
}

#[test]
fn mir_runs_array_iteration_and_destructuring() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
        r"
enum Shape {
    Empty
    Circle(i64)
}

def main() {
    var total = 0
    let numbers = [1, 2, 3]
    for n in numbers {
        total += n
    }
    let pairs = [(1, 10), (2, 20)]
    for (a, b) in pairs {
        total += a + b
    }
    let shapes = [Shape.Circle(4), Shape.Empty]
    for Shape.Circle(radius) in shapes {
        total += radius
    }
    var dynamic: [i64] = [4, 5]
    for value in dynamic {
        total += value
    }
    println(total)
}
",
    );

    let output = run_native(&program, "array-iter-mir", true);
    assert_eq!(output, "52\n");
}

#[test]
fn mir_runs_lambdas_closures_and_function_values() {
    if find_clang().is_none() {
        eprintln!("clang not available; skipping native execution test");
        return;
    }

    let program = analyze(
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

    let module = lower_to_mir(&program).unwrap();
    let ir = generate_mir_ir(&module, None).unwrap();
    assert!(ir.contains("{ ptr, ptr }"), "{ir}");

    let output = run_native(&program, "lambda-mir", true);
    assert_eq!(output, "5\n15\n4\n10\n42\n42\n11\n105\n");
}
