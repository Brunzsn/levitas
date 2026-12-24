//! HIR normalization passes (IR.md §HIR normalization).
//!
//! These passes operate on the structured HIR data model in the default
//! AST -> HIR -> SSA -> LIR -> CoreProto pipeline.
//!
//! - fold performs exact constant folding/evaluation of pure
//!   literal/scalar/container expressions using levitas_core semantics,
//!   leaving any potentially failing operation at runtime with its original
//!   line.
//! - desugar expands ordered compound assignments, binding statements,
//!   default-parameter prologues, match decision flow/guards/results,
//!   ForRange (including symbolic/invalid validation), ForEnumerate (with
//!   validation diagnostics), and destructuring into primitive HIR operations.

pub mod desugar;
pub mod fold;

pub use desugar::{desugar_function, DesugarStats};
pub use fold::{fold_function, FoldStats};

use super::hir::HirFunction;

/// Summary of running the HIR normalization pipeline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NormalizeStats {
    pub fold: FoldStats,
    pub desugar: DesugarStats,
}

/// Run HIR normalization: constant folding followed by desugaring.
pub fn normalize_function(function: &mut HirFunction) -> NormalizeStats {
    let fold = fold_function(function);
    let desugar = desugar_function(function);
    NormalizeStats { fold, desugar }
}
