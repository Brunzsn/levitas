use crate::interpreter::vm::ir::ssa::{Block, CFunction, Inst, InstKind, Terminator, verify_function};
use crate::interpreter::vm::ir::{Operand, ValueId, Line, ValueClass};
use levitas_core::value::Value;

pub(crate) fn test_function(constants: Vec<Value>) -> CFunction {
    let mut function = CFunction::new("opt_test");
    function.constants = constants;
    function.names = vec!["a".into(), "b".into(), "c".into(), "d".into()];
    function.entry = crate::interpreter::vm::ir::BlockId(0);
    function
}

pub(crate) fn test_block(
    params: Vec<ValueId>,
    insts: Vec<Inst>,
    term: Terminator,
) -> Block {
    Block::new(params, insts, term)
}

pub(crate) fn test_inst(kind: InstKind, results: Vec<ValueId>, line: u32) -> Inst {
    Inst::new(kind, results, Line::new(line))
}

pub(crate) fn verify_ok(function: &CFunction) {
    assert_eq!(verify_function(function), Ok(()));
}

#[allow(dead_code)]
pub(crate) fn annotate(function: &mut CFunction, value: u32, class: ValueClass) {
    function.annotate_value(ValueId(value), class);
}

#[allow(dead_code)]
pub(crate) fn const_operand(id: u32) -> Operand {
    Operand::Const(crate::interpreter::vm::ir::ConstId(id))
}