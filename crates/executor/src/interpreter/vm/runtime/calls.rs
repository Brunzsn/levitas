//! Module-export call helpers shared by the core VM's call dispatch.

use super::*;

impl Interpreter {
    pub(in crate::interpreter) fn vm_call_module_export(&mut self, receiver: &Value, name: &str, args: EvaluatedArgs, line: usize) -> IResult<Value> {
        self.call_module_export_value(receiver, name, args, line)
    }

    pub(in crate::interpreter) fn vm_call_module_export_slot_args(
        &mut self,
        receiver: &Value,
        slot: u16,
        name: &str,
        positional: &[Value],
        keywords: &[(String, Value)],
        line: usize,
    ) -> IResult<Value> {
        if keywords.is_empty() {
            self.call_module_export_value_slot_slice(receiver, slot, name, positional, line)
        } else {
            self.call_module_export_value_slot_args(
                receiver,
                slot,
                name,
                EvaluatedArgs { positional: positional.to_vec(), keywords: keywords.to_vec() },
                line,
            )
        }
    }

    /// Module-export call from evaluated slices: keywords-free calls borrow
    /// the positional slice end to end; calls with keywords materialize an
    /// owned `EvaluatedArgs` for the positional/keyword entry point.
    pub(in crate::interpreter) fn vm_call_module_export_args(&mut self, receiver: &Value, name: &str, positional: &[Value], keywords: &[(String, Value)], line: usize) -> IResult<Value> {
        if keywords.is_empty() {
            self.call_module_export_value_slice(receiver, name, positional, line)
        } else {
            self.vm_call_module_export(
                receiver,
                name,
                EvaluatedArgs { positional: positional.to_vec(), keywords: keywords.to_vec() },
                line,
            )
        }
    }
}
