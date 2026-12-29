//! SSA optimization passes (IR.md "SSA optimization passes").
//!
//! The passes operate on a block-parameter SSA `CFunction` and are gated by
//! [`verify_function`] in the [`optimize_function`] driver: the function is
//! verified before optimization and after every individual pass, and any
//! verifier failure is reported as [`OptError::Verify`].
//!
//! - [`simplify`]: scalar constant propagation/folding with exact
//!   number/error/line semantics, scalar copy propagation (never for
//!   `Owned`/`SharedHandle`/`Unknown`), truthiness/branch simplification,
//!   dead pure scalar instruction elimination, and unreachable pruning.
//! - [`cse`]: intra-block CSE for `Pure` operations with `Scalar` results
//!   only, with every effecting/ownership/marker/erroring operation acting
//!   as an ordering barrier.
//! - [`cfg`]: unreachable block cleanup and single-edge scalar block-param
//!   forwarding.
//!
//! All passes preserve source lines, value ids/classes, and table metadata
//! (constants are only appended; existing tables are never shrunk or
//! reindexed). No runtime wiring is performed.

use super::{CFunction, VerifyError, verify_function};
use std::fmt;

pub mod cfg;
pub mod cse;
pub mod scalar;
pub mod simplify;
mod util;

#[cfg(test)]
pub(crate) mod test_support;

pub use cfg::{CfgStats, cleanup_cfg};
pub use cse::{CseStats, cse_function};
pub use scalar::{ScalarStats, optimize_scalars};
pub use simplify::{SimplifyStats, simplify_function};

/// Optimization failure (currently only verifier invariant violations).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptError {
    Verify(Vec<VerifyError>),
}

impl fmt::Display for OptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Verify(errors) => {
                write!(
                    f,
                    "SSA optimization verification failed with {} error(s): {:?}",
                    errors.len(),
                    errors
                )
            }
        }
    }
}

impl std::error::Error for OptError {}

/// Aggregate statistics from [`optimize_function`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OptStats {
    pub scalar: ScalarStats,
    pub simplify: SimplifyStats,
    pub cse: CseStats,
    pub cfg: CfgStats,
    pub iterations: usize,
}

const MAX_OPTIMIZATION_ITERATIONS: usize = 32;

fn verify_or_err(function: &CFunction) -> Result<(), OptError> {
    verify_function(function).map_err(OptError::Verify)
}

/// Run the verifier-gated SSA optimization pipeline to a fixed point
/// (bounded deterministic iteration count).
///
/// Order per iteration: simplify -> CSE/GVN -> CFG cleanup, with
/// `verify_function` checked before optimization, after each pass, and after
/// the loop. Returns [`OptError::Verify`] without rewriting on an invariant
/// violation.
pub fn optimize_function(function: &mut CFunction) -> Result<OptStats, OptError> {
    verify_or_err(function)?;
    optimize_function_verified(function)
}

/// Like optimize_function for callers whose input function was already
/// verified (for example directly after build_function). Changed passes are
/// still verified individually.
pub fn optimize_function_verified(function: &mut CFunction) -> Result<OptStats, OptError> {
    let mut stats = OptStats::default();
    for iteration in 0..MAX_OPTIMIZATION_ITERATIONS {
        let mut changed = false;

        let scalar_stats = optimize_scalars(function);
        let scalar_changed = scalar_stats.changed();
        changed |= scalar_changed;
        stats.scalar.add(scalar_stats);
        if scalar_changed {
            verify_or_err(function)?;
        }

        let simplify_stats = simplify_function(function);
        let simplify_changed = simplify_stats.changed();
        changed |= simplify_changed;
        stats.simplify.add(simplify_stats);
        if simplify_changed {
            verify_or_err(function)?;
        }

        let cse_stats = cse_function(function);
        let cse_changed = cse_stats.changed();
        changed |= cse_changed;
        stats.cse.add(cse_stats);
        if cse_changed {
            verify_or_err(function)?;
        }

        let cfg_stats = cleanup_cfg(function);
        let cfg_changed = cfg_stats.changed();
        changed |= cfg_changed;
        stats.cfg.add(cfg_stats);
        if cfg_changed {
            verify_or_err(function)?;
        }

        stats.iterations = iteration + 1;
        if !changed {
            break;
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::super::{InstKind, Terminator};
    use super::test_support::*;
    use super::*;
    use crate::{BlockId, ConstId, Operand, ValueClass, ValueId};
    use levitas_core::ops::BinaryOp;
    use levitas_core::value::Value;

    #[test]
    fn driver_rejects_invalid_functions_and_preserves_input() {
        let mut function = test_function(vec![Value::int(1)]);
        function.entry = BlockId(0);
        function.blocks = vec![
            test_block(vec![], vec![], Terminator::Return(None)),
            test_block(vec![], vec![], Terminator::Return(None)),
        ];
        let before = function.clone();
        let error = optimize_function(&mut function).expect_err("unreachable block must fail");
        match error {
            OptError::Verify(errors) => {
                assert!(errors.contains(&VerifyError::UnreachableBlock(BlockId(1))));
            }
        }
        assert_eq!(function.blocks.len(), before.blocks.len());
        assert_eq!(function.entry, before.entry);
        assert_eq!(function.params, before.params);
    }

    #[test]
    fn driver_runs_passes_to_a_fixed_point_and_verifies_output() {
        // constants: 1, 2, true
        let mut function = test_function(vec![
            Value::int(1),
            Value::int(2),
            Value::Bool(true),
        ]);
        function.entry = BlockId(0);
        for value in 0..2 {
            function.annotate_value(ValueId(value), ValueClass::Scalar);
        }
        function.blocks = vec![
            test_block(
                vec![],
                vec![
                    test_inst(
                        InstKind::Binary {
                            op: BinaryOp::Add,
                            lhs: Operand::Const(ConstId(0)),
                            rhs: Operand::Const(ConstId(1)),
                        },
                        vec![ValueId(0)],
                        5,
                    ),
                    test_inst(
                        InstKind::Truthy(Operand::Value(ValueId(0))),
                        vec![ValueId(1)],
                        6,
                    ),
                ],
                Terminator::Branch {
                    cond: Operand::Value(ValueId(1)),
                    then_target: (BlockId(1), vec![]),
                    else_target: (BlockId(2), vec![]),
                },
            ),
            test_block(
                vec![],
                vec![],
                Terminator::Return(Some(Operand::Value(ValueId(0)))),
            ),
            test_block(vec![], vec![], Terminator::Return(None)),
        ];
        verify_ok(&function);

        let stats = optimize_function(&mut function).expect("optimization succeeds");
        verify_ok(&function);

        assert!(stats.simplify.constants_folded >= 2);
        assert!(stats.simplify.branches_simplified >= 1);
        assert!(stats.simplify.unreachable_blocks_removed >= 1);

        // The unreachable else block and the merged fallthrough are gone;
        // the chosen edge breadcrumb is simplified into the entry block.
        assert_eq!(function.blocks.len(), 1);
        assert!(function.blocks[0].insts.is_empty());
        // Folded add result (1 + 2) is propagated into the Return.
        let Terminator::Return(Some(Operand::Const(const_id))) = function.blocks[0].term else {
            panic!("expected constant return");
        };
        assert_eq!(function.constants[const_id.index()], Value::int(3));
    }

    #[test]
    fn optimize_built_pipeline_functions_preserves_verifier_invariants() {
        use crate::{ModuleContext, RootOptions};
        use crate::hir::HirFunction;
        use crate::passes::normalize_function;
        use crate::ssa::{build_function, verify_function, CFunction};
        use levitas_syntax::ast::Stmt;
        use levitas_syntax::parse_source;

        let source = "enum Shape { Circle { r }, Point }\n\
function loops(xs, n) {\n\
  total = 0\n\
  if n > 0 {\n\
    while n > 0 { n = n - 1; total += n }\n\
  } else { total = 1 }\n\
  for x in xs { if x == 0 { break }; total = total + x }\n\
  for i in range(3) { total = total + i }\n\
  return total\n\
}\n\
function describe(v, n) {\n\
  label = match v {\n\
    Shape.Circle { r } if r > 0 => f\"big {n}\"\n\
    Shape.Circle => \"circle\"\n\
    Shape.Point => \"point\"\n\
    _ => \"other\"\n\
  }\n\
  return label\n\
}\n\
async function work(x) {\n\
  total = 0\n\
  try {\n\
    value = await x\n\
    if value < 0 { throw \"neg\" }\n\
    total = value\n\
  } catch e { total = 0; print(e) } finally { print(\"done\") }\n\
  return total\n\
}\n";
        let stmts: Vec<Stmt> = parse_source(source).expect("parse");
        let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(&stmts)
            .into_iter()
            .collect();
        names.sort();
        let globals = names
            .into_iter()
            .enumerate()
            .map(|(index, name)| (name, index as u16))
            .collect();
        let module = ModuleContext {
            globals,
            ..Default::default()
        };
        let mut hir = crate::hir::from_ast::lower_program(
            &stmts,
            &module,
            RootOptions::default(),
        )
        .expect("AST -> HIR");
        normalize_function(&mut hir);

        fn optimize_tree(hir: &HirFunction, optimized: &mut usize) {
            let mut function: CFunction = build_function(hir)
                .unwrap_or_else(|error| panic!("HIR -> SSA failed for '{}': {error:?}", hir.name));
            assert_eq!(verify_function(&function), Ok(()));
            optimize_function(&mut function)
                .unwrap_or_else(|error| panic!("optimize failed for '{}': {error}", hir.name));
            assert_eq!(
                verify_function(&function),
                Ok(()),
                "optimized function '{}' must verify",
                hir.name
            );
            *optimized += 1;
            for child in &hir.children {
                optimize_tree(child, optimized);
            }
        }
        let mut optimized = 0;
        optimize_tree(&hir, &mut optimized);
        assert!(optimized >= 4);
    }
}