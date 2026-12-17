//! Tests for MIR optimisation passes.

use aurora_lexer::Lexer;
use aurora_mir::{lower_program, optimize_module, print_module, verify_module, Rvalue, Statement};
use aurora_parser::Parser;

fn parse(source: &str) -> aurora_ast::Program {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize();
    let mut parser = Parser::new(tokens);
    parser.parse_program().expect("source should parse")
}

#[test]
fn mem2reg_promotes_loop_values_to_phi_nodes() {
    let program = parse(
        r"
def sum(n: i64) -> i64 {
    var total = 0
    var i = 0
    while i < n {
        total += i
        i += 1
    }
    total
}
",
    );
    let mut module = lower_program(&program).expect("lowering should succeed");
    verify_module(&module).expect("lowered MIR should verify");

    optimize_module(&mut module);
    verify_module(&module).expect("optimized MIR should verify");

    let function = module.function("sum").expect("sum should be lowered");
    assert!(function
        .locals
        .iter()
        .any(|local| local.name.starts_with("__phi.")));
    assert!(function
        .locals
        .iter()
        .any(|local| local.name.starts_with("__ssa.")));
    assert!(function.blocks.iter().any(|block| {
        block.statements.iter().any(|statement| {
            matches!(
                statement,
                Statement::Assign {
                    value: Rvalue::Phi(edges),
                    ..
                } if edges.len() >= 2
            )
        })
    }));

    let text = print_module(&module);
    assert!(text.contains("phi ["), "{text}");
}

#[test]
fn optimize_module_is_stable_when_repeated() {
    let program = parse(
        r"
def choose(flag: bool) -> i64 {
    var value = 1
    if flag {
        value = 2
    }
    value
}
",
    );
    let mut module = lower_program(&program).expect("lowering should succeed");
    optimize_module(&mut module);
    verify_module(&module).expect("optimized MIR should verify");
    let first = print_module(&module);

    optimize_module(&mut module);
    verify_module(&module).expect("re-optimized MIR should verify");
    let second = print_module(&module);
    assert_eq!(first, second);
}

#[test]
fn mem2reg_rewrites_projection_index_operands() {
    let program = parse(
        r"
def first(values: [i64]) -> i64 {
    var index = 0
    var value = values[0]
    while index < 2 {
        value = values[index]
        index += 1
    }
    value
}
",
    );
    let mut module = lower_program(&program).expect("lowering should succeed");
    optimize_module(&mut module);
    verify_module(&module).expect("optimized MIR should verify");

    let function = module.function("first").expect("first should be lowered");
    assert!(function
        .blocks
        .iter()
        .any(|block| block.statements.iter().any(|statement| {
            matches!(
                statement,
                Statement::Assign {
                    value: Rvalue::Phi(_),
                    ..
                }
            )
        })));
}

#[test]
fn simplify_preserves_address_taken_values() {
    let program = parse(
        r"
def main() {
    var value = 1
    let pointer = ref mut value
    raw {
        pointer[0] = 7
    }
    println(value)
}
",
    );
    let mut module = lower_program(&program).expect("lowering should succeed");
    optimize_module(&mut module);
    verify_module(&module).expect("optimized MIR should verify");

    let main = module.function("main").expect("main should be lowered");
    let value_local = main
        .locals
        .iter()
        .position(|local| local.name == "value")
        .expect("value local");
    let assignments = main
        .blocks
        .iter()
        .flat_map(|block| block.statements.iter())
        .filter(|statement| {
            matches!(
                statement,
                Statement::Assign { place, .. } if place.local == value_local && place.projections.is_empty()
            )
        })
        .count();
    assert!(
        assignments >= 1,
        "address-taken local stores must be preserved"
    );
}
