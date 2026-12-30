//! Post-lowering LIR optimization pipeline.
//!
//! Lowering emits a straightforward, fully verified LIR function. These
//! passes then clean up the emitted stream without changing observable
//! behaviour: peephole elimination of redundant copies/loads/clears, followed
//! by dense repacking of temporary frame registers.

use crate::LFunction;

mod frame;
mod peephole;

pub(crate) use peephole::PeepholeFacts;

/// Run all post-lowering optimization passes on a freshly lowered function.
pub(crate) fn optimize(function: &mut LFunction, facts: &PeepholeFacts) {
    peephole::optimize(function, facts);
    frame::compact_frame_registers(function);
}
