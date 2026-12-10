//! End-to-end integration tests for Aurora compiler and Virtual Machine.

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

#[test]
fn test_end_to_end_factorial_recursion() {
    let src = r"
    fn factorial(n: i64) -> i64 {
        if n <= 1 {
            return 1;
        } else {
            return n * factorial(n - 1);
        }
    }

    fn main() -> i64 {
        return factorial(5);
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(120));
}

#[test]
fn test_end_to_end_while_loop_sum() {
    let src = r"
    fn sum_to(limit: i64) -> i64 {
        let mut total: i64 = 0;
        let mut i: i64 = 1;
        while i <= limit {
            total += i;
            i += 1;
        }
        return total;
    }

    fn main() -> i64 {
        return sum_to(100);
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(5050));
}

#[test]
fn test_end_to_end_pipeline_operator() {
    let src = r"
    fn double(x: i64) -> i64 {
        return x * 2;
    }

    fn add_three(x: i64) -> i64 {
        return x + 3;
    }

    fn main() -> i64 {
        let result: i64 = 5 |> double() |> add_three();
        return result;
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(13));
}

#[test]
fn test_end_to_end_unsafe_pointer_operations() {
    let src = r"
    unsafe fn test_pointers() -> i64 {
        let ptr: *mut i64 = alloc(8);
        *ptr = 1337;
        let read_val: i64 = *ptr;
        free(ptr);
        return read_val;
    }

    fn main() -> i64 {
        return unsafe { test_pointers() };
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(1337));
}

#[test]
fn test_end_to_end_array_indexing() {
    let src = r"
    fn main() -> i64 {
        let numbers: [i64] = [10, 20, 30, 40];
        return numbers[2];
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(30));
}

#[test]
fn test_end_to_end_captured_stdout() {
    let src = r#"
    fn main() {
        println("Aurora Language Engine:", "v0.1.0");
        print("Status:", "Operational");
    }
    "#;

    let (res, output) = run_aurora_source(src);
    assert!(res.is_ok());
    let out = output.unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], "Aurora Language Engine: v0.1.0");
    assert_eq!(out[1], "Status: Operational");
}

#[test]
fn test_end_to_end_for_range_loop() {
    let src = r"
    fn main() -> i64 {
        let mut sum: i64 = 0;
        for i in 1..=10 {
            sum += i;
        }
        return sum;
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(55));
}

#[test]
fn test_end_to_end_power_operator() {
    let src = r"
    fn main() -> i64 {
        return 2 ** 10;
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(1024));
}

#[test]
fn test_end_to_end_power_float() {
    let src = r"
    fn main() -> f64 {
        return 2.0 ** 0.5;
    }
    ";

    let (res, _) = run_aurora_source(src);
    match res.unwrap() {
        Value::Float(value) => assert!((value - 2.0_f64.sqrt()).abs() < 1e-12),
        other => panic!("expected float result, got {other:?}"),
    }
}

#[test]
fn test_end_to_end_null_coalescing() {
    let src = r"
    fn main() -> i64 {
        let empty = nil;
        let present = 5;
        assert_eq(empty ?? 42, 42);
        assert_eq(present ?? 42, 5);
        return empty ?? 7;
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(7));
}

#[test]
fn test_end_to_end_runtime_casts() {
    let src = r#"
    fn main() -> f64 {
        let ratio = (7 as f64) / 2;
        assert_eq(3.9 as i64, 3);
        assert_eq('A' as i64, 65);
        assert_eq(65 as string, "65");
        return ratio;
    }
    "#;

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Float(3.5));
}

#[test]
fn test_end_to_end_match_statement() {
    let src = r"
    fn classify(x: i64) -> i64 {
        return match x {
            1 => 100,
            2 => 200,
            _ => 999,
        };
    }

    fn main() -> i64 {
        return classify(2);
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(200));
}

#[test]
fn test_end_to_end_struct_literals_and_methods() {
    let src = r"
    struct Point {
        x: i64,
        y: i64,
    }

    impl Point {
        fn sum(self) -> i64 {
            return self.x + self.y;
        }

        fn scaled(self, factor: i64) -> i64 {
            return self.x * factor;
        }
    }

    fn main() -> i64 {
        let p = Point { x: 3, y: 4 };
        assert_eq(p.x, 3);
        assert_eq(p.sum(), 7);
        assert_eq(p.scaled(10), 30);
        return p.sum() + p.scaled(2);
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(13));
}

#[test]
fn test_end_to_end_enum_construction_and_destructuring() {
    let src = r"
    enum Shape {
        Empty,
        Circle(f64),
        Rect { width: i64, height: i64 },
    }

    fn area(shape: Shape) -> f64 {
        return match shape {
            Shape::Empty => 0.0,
            Shape::Circle(radius) => radius * radius * 3.0,
            Shape::Rect { width, height } => (width * height) as f64,
        };
    }

    fn main() -> f64 {
        let empty = Shape::Empty;
        let circle = Shape::Circle(2.0);
        let rect = Shape::Rect { width: 3, height: 5 };
        assert_eq(area(empty), 0.0);
        assert_eq(area(circle), 12.0);
        return area(rect);
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Float(15.0));
}

#[test]
fn test_end_to_end_struct_field_assignment() {
    let src = r"
    struct Counter {
        value: i64,
    }

    fn main() -> i64 {
        let mut counter = Counter { value: 1 };
        counter.value = counter.value + 41;
        return counter.value;
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(42));
}

#[test]
fn test_end_to_end_generics() {
    let src = r"
    struct Pair<T> {
        first: T,
        second: T,
    }

    impl<T> Pair<T> {
        fn first_value(self) -> T {
            return self.first;
        }
    }

    enum Holder<T> {
        Empty,
        Value(T),
    }

    fn pair_up<T>(a: T, b: T) -> Pair<T> {
        return Pair { first: a, second: b };
    }

    fn main() -> i64 {
        let pair: Pair<i64> = pair_up(4, 5);
        let holder: Holder<i64> = Holder::Value(9);
        let payload = match holder {
            Holder::Value(value) => value,
            Holder::Empty => 0,
        };
        return pair.first_value() + payload;
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(13));
}

#[test]
fn test_end_to_end_nested_generics() {
    let src = r"
    struct Box<T> {
        value: T,
    }

    fn main() -> i64 {
        let inner = Box { value: 20 };
        let outer: Box<Box<i64>> = Box { value: inner };
        return outer.value.value + 22;
    }
    ";

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::Int(42));
}

#[test]
fn test_end_to_end_traits_and_default_methods() {
    let src = r#"
    trait Greeter {
        fn name(self) -> string;
        fn greet(self) -> string {
            return "Hello, " + self.name();
        }
    }

    struct English {
        name: string,
    }

    struct Spanish {
        name: string,
    }

    impl Greeter for English {
        fn name(self) -> string {
            return self.name;
        }

        fn greet(self) -> string {
            return "Hi, " + self.name + "!";
        }
    }

    impl Greeter for Spanish {
        fn name(self) -> string {
            return self.name;
        }
    }

    fn welcome(person: Greeter) -> string {
        return person.greet();
    }

    fn main() -> string {
        let ada = English { name: "Ada" };
        let luis = Spanish { name: "Luis" };
        return welcome(ada) + " " + welcome(luis);
    }
    "#;

    let (res, _) = run_aurora_source(src);
    assert_eq!(res.unwrap(), Value::from("Hi, Ada! Hello, Luis"));
}
