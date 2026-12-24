//! HIR normalization passes (IR.md §HIR normalization).
//!
//! These passes operate purely on the committed structured HIR data model and
//! are not wired into the legacy compiler/runtime yet.
//!
//! - [`fold`] performs exact constant folding/evaluation of pure
//!   literal/scalar/container expressions using `levitas_core` semantics,
//!   leaving any potentially failing operation at runtime with its original
//!   line.
//! - [`desugar`] expands ordered compound assignments, binding statements,
//!   match decision flow, constant-bounded `ForRange` loops, and
//!   `ForEnumerate` indexed loops using the primitive HIR operations.
//!
//! Model gaps and the exact supported subset are documented on
//! [`desugar`]; the main gaps are statement lines on `HirStmt`, a primitive
//! range-validation/enumerate-check operation, a per-iteration `While`
//! condition region, default-parameter expression/prologue fields, and
//! match-expression result continuations.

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
