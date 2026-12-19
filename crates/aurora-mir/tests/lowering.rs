//! Integration tests for AST to MIR lowering and verification.

use aurora_ast::Span;
use aurora_lexer::Lexer;
use aurora_mir::{
    lower_program, print_module, verify_module, BasicBlock, Constant, Function, LocalDecl, MirType,
    Module, Operand, Place, Rvalue, Statement, Terminator,
};
use aurora_parser::Parser;

fn parse(source: &str) -> aurora_ast::Program {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize();
    let mut parser = Parser::new(tokens);
    parser.parse_program().expect("source should parse")
}

fn lower_ok(source: &str) -> Module {
    let program = parse(source);
    let module = lower_program(&program).expect("lowering should succeed");
    verify_module(&module).expect("lowered MIR should verify");
    module
}

#[test]
fn lowers_bindings_arithmetic_and_calls() {
    let module = lower_ok(
        r#"
def abs(x: i64) -> i64 {
    if x < 0 {
        return -x
    }
    x
}

def main() {
    let name = "Aurora"
    var count = 3
    count += 1
    println(name, count, abs(-7))
}
"#,
    );

    let abs = module.function("abs").expect("abs should be lowered");
    assert_eq!(abs.return_ty, MirType::i64());
    assert_eq!(abs.params.len(), 1);
    assert_eq!(abs.local_ty(abs.params[0]), MirType::i64());
    assert!(abs.blocks.len() >= 4);
    assert!(abs.blocks.iter().all(|block| block.terminator.is_some()));

    let main = module.function("main").expect("main should be lowered");
    let count = main
        .locals
        .iter()
        .find(|local| local.name == "count")
        .expect("count local");
    assert!(count.mutable);
    assert_eq!(count.ty, MirType::i64());

    let text = print_module(&module);
    assert!(text.contains("def abs(_0: i64) -> i64"), "{text}");
    assert!(text.contains("def main("), "{text}");
    assert!(text.contains("call abs("), "{text}");
    assert!(text.contains("if _"), "{text}");
}

#[test]
fn lowers_for_while_and_loop_values() {
    let module = lower_ok(
        r"
def main() {
    var total = 0
    for n in 1..4 {
        total += n
    }

    var i = 0
    while i < 3 {
        i += 1
    }

    let answer = loop {
        break 42
    }

    println(total, i, answer)
}
",
    );

    let main = module.function("main").expect("main should be lowered");
    let answer = main
        .locals
        .iter()
        .find(|local| local.name == "answer")
        .expect("answer local");
    assert_eq!(answer.ty, MirType::i64());

    let text = print_module(&module);
    assert!(text.contains("call println("), "{text}");
    assert!(text.contains("goto -> bb"), "{text}");
}

#[test]
fn lowers_structs_constructors_and_methods() {
    let module = lower_ok(
        r"
struct Point {
    x: i64
    y: i64
}

extend Point {
    def sum(self) -> i64 {
        self.x + self.y
    }
}

def main() {
    let p = Point(x: 3, y: 4)
    println(p.sum())
}
",
    );

    let point = module.struct_def("Point").expect("Point definition");
    assert_eq!(point.fields.len(), 2);
    assert_eq!(point.fields[0].ty, MirType::i64());

    let method = module
        .function("Point.sum")
        .expect("extension method should be lowered");
    assert_eq!(method.return_ty, MirType::i64());
    assert_eq!(
        method.local_ty(method.params[0]),
        MirType::Struct("Point".into())
    );

    let main = module.function("main").expect("main should be lowered");
    assert!(main
        .blocks
        .iter()
        .any(|block| block.statements.iter().any(|statement| matches!(
            statement,
            Statement::Assign {
                value: Rvalue::Aggregate { .. },
                ..
            }
        ))));

    let text = print_module(&module);
    assert!(text.contains("struct Point {"), "{text}");
    assert!(text.contains("call _0.sum()"), "{text}");
}

#[test]
fn lowers_enum_variants() {
    let module = lower_ok(
        r"
enum Shape {
    Empty
    Circle(f64)
    Rect(width: i64, height: i64)
}

def main() {
    let unit = Shape.Empty
    let circle = Shape.Circle(2.0)
    let rect = Shape.Rect(width: 3, height: 5)
    println(unit, circle, rect)
}
",
    );

    let shape = module.enum_def("Shape").expect("Shape definition");
    assert_eq!(shape.variants.len(), 3);

    let main = module.function("main").expect("main should be lowered");
    for name in ["unit", "circle", "rect"] {
        let local = main
            .locals
            .iter()
            .find(|local| local.name == name)
            .expect("variant local");
        assert_eq!(local.ty, MirType::Enum("Shape".into()));
    }

    let text = print_module(&module);
    assert!(text.contains("variant Shape.Empty()"), "{text}");
    assert!(text.contains("variant Shape.Circle("), "{text}");
    assert!(text.contains("variant Shape.Rect("), "{text}");
}

#[test]
fn lowers_enum_match_expressions() {
    let module = lower_ok(
        r#"
enum Shape {
    Empty
    Circle(f64)
    Rect(width: i64, height: i64)
}

def describe(shape: Shape) -> string {
    match shape {
        Shape.Empty => "empty"
        Shape.Circle(radius) => "circle"
        Shape.Rect { width: 1, height: 1 } => "unit rect"
        Shape.Rect(_, _) => "rect"
    }
}

def main() {
    let shape = Shape.Circle(2.0)
    println(describe(shape))
}
"#,
    );

    let describe = module
        .function("describe")
        .expect("describe should be lowered");
    assert!(
        describe
            .blocks
            .iter()
            .any(|block| block.statements.iter().any(|statement| matches!(
                statement,
                Statement::Assign {
                    value: Rvalue::Discriminant(_),
                    ..
                }
            ))),
        "match should read the enum discriminant"
    );

    let text = print_module(&module);
    assert!(text.contains("discriminant(_0)"), "{text}");
    assert!(text.contains("as Circle[0]"), "{text}");
    assert!(text.contains("as Rect.width"), "{text}");
    assert!(text.contains("if _"), "{text}");
}

#[test]
fn lowers_literal_match_and_rejects_string_patterns() {
    let module = lower_ok(
        r#"
def label(n: i64) -> string {
    match n {
        0 => "zero"
        _ => "other"
    }
}

def main() {
    println(label(0))
}
"#,
    );

    let text = print_module(&module);
    assert!(text.contains("\"zero\""), "{text}");
    assert!(text.contains("== 0"), "{text}");

    let program = parse(
        r#"
def main() {
    match "aurora" {
        "aurora" => 1
        _ => 2
    }
}
"#,
    );
    let errors = lower_program(&program).expect_err("string patterns are not supported");
    assert!(
        errors
            .iter()
            .any(|error| error.message.contains("string literal patterns")),
        "{errors:?}"
    );
}

#[test]
fn lowers_array_iteration_and_destructuring() {
    let module = lower_ok(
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

    let text = print_module(&module);
    assert!(text.contains("call len("), "{text}");
    assert!(text.contains("call array.get("), "{text}");

    let main = module.function("main").expect("main should be lowered");
    let a = main
        .locals
        .iter()
        .find(|local| local.name == "a")
        .expect("tuple destructuring binding");
    assert_eq!(a.ty, MirType::i64());
}

#[test]
fn lowers_lambdas_closures_and_destructuring() {
    let module = lower_ok(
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

    let names = module
        .functions
        .iter()
        .map(|function| function.name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"__fnref.inc"), "{names:?}");
    assert!(
        names.iter().any(|name| name.starts_with("__lambda.")),
        "{names:?}"
    );
    assert!(module
        .structs
        .iter()
        .any(|item| item.name.starts_with("__env.")));

    let text = print_module(&module);
    assert!(text.contains("closure __fnref.inc"), "{text}");
    assert!(text.contains("__env."), "{text}");

    let main = module.function("main").expect("main should be lowered");
    let lambda_ty = main
        .locals
        .iter()
        .find(|local| local.name == "scaled")
        .map(|local| local.ty.clone())
        .expect("scaled local");
    assert_eq!(
        lambda_ty,
        MirType::Function {
            params: vec![MirType::i64()],
            return_type: Box::new(MirType::i64()),
        }
    );
}

#[test]
fn reports_break_outside_loop() {
    let program = parse(
        r"
def main() {
    break 1
}
",
    );

    let errors = lower_program(&program).expect_err("break outside a loop is invalid");
    assert!(
        errors
            .iter()
            .any(|error| error.message.contains("outside of a loop")),
        "{errors:?}"
    );
}

#[test]
fn verifier_rejects_type_mismatch() {
    let module = Module {
        functions: vec![Function {
            name: "bad".into(),
            params: Vec::new(),
            return_ty: MirType::Unit,
            locals: vec![LocalDecl {
                name: "flag".into(),
                ty: MirType::Bool,
                mutable: false,
                is_param: false,
            }],
            blocks: vec![BasicBlock {
                statements: vec![Statement::Assign {
                    span: Span::default(),
                    place: Place::local(0),
                    value: Rvalue::Use(Operand::Const(Constant::Int(1))),
                }],
                terminator: Some(Terminator::Return(None)),
            }],
            entry: 0,
            is_public: false,
        }],
        ..Module::default()
    };

    let errors = verify_module(&module).expect_err("type mismatch must be rejected");
    assert!(
        errors
            .iter()
            .any(|error| error.message.contains("cannot assign")),
        "{errors:?}"
    );
}

#[test]
fn lowers_raw_memory_intrinsics() {
    let module = lower_ok(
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

    let main = module.function("main").expect("main should be lowered");
    let ptr = main
        .locals
        .iter()
        .find(|local| local.name == "ptr")
        .expect("ptr local");
    assert_eq!(
        ptr.ty,
        MirType::Ptr {
            inner: Box::new(MirType::i64()),
            mutable: true
        }
    );

    let text = print_module(&module);
    assert!(text.contains("call mem.alloc("), "{text}");
    assert!(text.contains("call mem.free("), "{text}");
}

#[test]
fn lowers_memory_intrinsics_as_intrinsic_calls() {
    let module = lower_ok(
        r"
def main() {
    raw {
        let a = mem.alloc::<i64>(2)
        let b = mem.alloc::<i64>(2)
        mem.copy(a, b, 16)
        mem.fill(a, 0, 16)
        mem.free(a)
        mem.free(b)
    }
}
",
    );

    let text = print_module(&module);
    assert!(text.contains("call intrinsic mem.copy("), "{text}");
    assert!(text.contains("call intrinsic mem.fill("), "{text}");
    assert!(text.contains("call mem.alloc("), "{text}");
    assert!(text.contains("call mem.free("), "{text}");
}

#[test]
fn lowers_dynamic_array_indexing() {
    let module = lower_ok(
        r"
def main() {
    var values: [i64] = [1, 2]
    values[0] = 3
    println(values[0])
}
",
    );

    let main = module.function("main").expect("main should be lowered");
    let values = main
        .locals
        .iter()
        .find(|local| local.name == "values")
        .expect("values local");
    assert_eq!(
        values.ty,
        MirType::Array {
            element: Box::new(MirType::i64()),
            size: None
        }
    );

    let text = print_module(&module);
    assert!(text.contains("call array.get("), "{text}");
    assert!(text.contains("call array.set("), "{text}");
}

#[test]
fn monomorphises_generic_functions() {
    let module = lower_ok(
        r#"
def identity<T>(value: T) -> T {
    value
}

def main() {
    let number = identity::<i64>(42)
    let text = identity("aurora")
    println(number, text)
}
"#,
    );

    let main = module.function("main").expect("main should be lowered");
    let text = print_module(&module);
    assert!(module.function("identity").is_none());
    assert_eq!(
        module
            .function("identity$i64")
            .expect("i64 instance")
            .return_ty,
        MirType::i64()
    );
    assert_eq!(
        module
            .function("identity$string")
            .expect("string instance")
            .return_ty,
        MirType::String
    );
    let number = main
        .locals
        .iter()
        .find(|local| local.name == "number")
        .expect("number local");
    assert_eq!(number.ty, MirType::i64());
    assert!(text.contains("call identity$i64("), "{text}");
    assert!(text.contains("call identity$string("), "{text}");
}

#[test]
fn monomorphises_generic_structs_and_methods() {
    let module = lower_ok(
        r"
struct Point<T> {
    x: T
    y: T
}

extend Point<T> {
    def first(self) -> T {
        self.x
    }
}

def make_pair<T>(a: T, b: T) -> Point<T> {
    Point(x: a, y: b)
}

def main() {
    let point: Point<i64> = Point(x: 3, y: 4)
    let pair = make_pair(10, 20)
    println(point.first(), pair.x + pair.y, point.x)
}
",
    );

    let point = module
        .structs
        .iter()
        .find(|item| item.name == "Point$i64")
        .expect("Point<i64> instance");
    assert_eq!(point.fields.len(), 2);
    assert_eq!(point.fields[0].ty, MirType::i64());
    assert!(module.function("Point").is_none());
    assert!(module.function("Point.first").is_none());
    assert_eq!(
        module
            .function("Point$i64.first")
            .expect("method instance")
            .return_ty,
        MirType::i64()
    );
    assert_eq!(
        module
            .function("make_pair$i64")
            .expect("generic function instance")
            .return_ty,
        MirType::Struct("Point$i64".to_string())
    );

    let text = print_module(&module);
    assert!(text.contains("struct Point$i64("), "{text}");
    assert!(text.contains("call _0.first()"), "{text}");
    assert!(text.contains("call make_pair$i64("), "{text}");
}

#[test]
fn monomorphises_generic_enums() {
    let module = lower_ok(
        r"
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
    println(unwrap_or(empty, 7), unwrap_or(full, 0))
}
",
    );

    let enumeration = module
        .enums
        .iter()
        .find(|item| item.name == "Maybe$i64")
        .expect("Maybe<i64> instance");
    assert_eq!(enumeration.variants.len(), 2);
    assert!(module.function("Maybe").is_none());
    assert_eq!(
        module
            .function("unwrap_or")
            .expect("unwrap_or function")
            .params
            .len(),
        2
    );

    let text = print_module(&module);
    assert!(text.contains("Maybe$i64.Some(41)"), "{text}");
    assert!(text.contains("as Some[0]"), "{text}");
}

#[test]
fn dispatches_protocol_calls() {
    let module = lower_ok(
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
        self.name
    }
}

def introduce(thing: Describable) -> string {
    thing.shout()
}

def main() {
    println(introduce(User(name: "ada")))
}
"#,
    );

    let introduce = module
        .function("introduce")
        .expect("introduce should be lowered");
    assert_eq!(
        introduce.local_ty(introduce.params[0]),
        MirType::Protocol("Describable".to_string())
    );
    assert!(module.function("User.shout").is_some());
    let text = print_module(&module);
    assert!(text.contains("protocol_tag(_0)"), "{text}");
    assert!(text.contains("unwrap(_0 as User)"), "{text}");
    assert!(text.contains("call _4.shout()"), "{text}");
    assert!(text.contains("call _0.describe()"), "{text}");
}

#[test]
fn verifier_rejects_missing_terminator() {
    let module = Module {
        functions: vec![Function {
            name: "bad".into(),
            params: Vec::new(),
            return_ty: MirType::Unit,
            locals: Vec::new(),
            blocks: vec![BasicBlock {
                statements: Vec::new(),
                terminator: None,
            }],
            entry: 0,
            is_public: false,
        }],
        ..Module::default()
    };

    let errors = verify_module(&module).expect_err("missing terminator must be rejected");
    assert!(
        errors
            .iter()
            .any(|error| error.message.contains("no terminator")),
        "{errors:?}"
    );
}
