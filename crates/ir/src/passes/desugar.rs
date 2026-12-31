//! HIR desugaring/normalization pass (IR.md §HIR normalization).
//!
//! Normalizes every high-level structured HIR form before SSA construction:
//!
//! - Compound assignment expands to ordered ReadPlace -> Binary -> AssignPlace
//!   preserving line and evaluation order.
//! - Bind statements lower to primitive stores / pattern binds.
//! - Match lowers to pre-resolved pattern-head operations, TestPattern,
//!   BindPattern, guarded arm regions, arm bodies, result continuation
//!   stores, and NoMatch at the match line.
//! - ForRange constants satisfying the exact range rules lower to counted
//!   While loops; symbolic or statically invalid ranges lower to
//!   RangePrepare/RangeNext validation loops preserving the range call line.
//! - ForEnumerate lowers to ValidateEnumerate (exact enumerate type
//!   diagnostic) plus primitive For with counter and direct/pair binding.
//! - Default parameter metadata lowers to ParamBound test prologues in
//!   parameter order, allowing slots that collide with self/earlier params.
//! - Guard regions, default regions and nested child functions are
//!   normalized recursively; cleanup markers and ownership annotations are
//!   preserved verbatim.

use super::super::hir::{
    BindTarget, EnumerateBind, HirFunction, HirInst, HirInstKind, HirMatchArm, HirStmt, Region,
};
use super::super::{
    ConstId, Constant, ConstructHead, FormatPart, Line, LocalDecl, LocalId, MethodReceiver,
    NameId, Operand, ParamDecl, Pattern, PatternHeadRoot, PatternId, Place, PlaceSegment,
    SliceBounds, SlotRef, ValueClass, ValueId, ValueTarget,
};
use levitas_core::ops::{to_i64, BinaryOp, UnaryOp};
use levitas_core::value::Value;
use std::collections::HashMap;

/// Summary of one desugaring run over a function tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DesugarStats {
    /// Compound `AssignPlace` operations expanded into read/binary/write.
    pub compound_assigns: usize,
    /// `Bind` statements lowered to stores / pattern binds.
    pub binds: usize,
    /// `Match` statements normalized into tests/binds/branches.
    pub matches: usize,
    /// `ForRange` statements lowered to counted `While` loops.
    pub for_ranges: usize,
    /// `ForEnumerate` statements lowered to indexed `For` iteration.
    pub for_enumerates: usize,
    /// Default-parameter prologue branches synthesized.
    pub default_prologues: usize,
    /// `ForRange` statements left unchanged (symbolic/invalid or allocation
    /// exhaustion).
    pub skipped_for_ranges: usize,
    /// `ForEnumerate` statements left unchanged (allocation exhaustion).
    pub skipped_for_enumerates: usize,
    /// `Match` statements left unchanged (allocation exhaustion).
    pub skipped_matches: usize,
    /// `Bind` statements left unchanged (unsupported value-inst shape).
    pub skipped_binds: usize,
    /// Number of `HirFunction` nodes visited (including children).
    pub functions: usize,
}

/// Desugar `function` and all nested child functions in place.
pub fn desugar_function(function: &mut HirFunction) -> DesugarStats {
    let mut stats = DesugarStats::default();
    desugar_function_inner(function, &mut stats);
    stats
}

fn desugar_function_inner(function: &mut HirFunction, stats: &mut DesugarStats) {
    stats.functions += 1;
    let const_values = collect_const_values(function);
    let max_value = scan_max_value(function);
    let max_local = scan_max_local(function);
    let next_value = match max_value {
        Some(u32::MAX) => None,
        Some(value) => Some(value + 1),
        None => Some(0),
    };
    let next_local = max_local.map_or(0, |local| u32::from(local) + 1);

    {
        let constants = &mut function.constants;
        let names = &mut function.names;
        let patterns = &mut function.patterns;
        let local_decls = &mut function.local_decls;
        let value_classes = &mut function.value_classes;
        let params = &mut function.params;
        let body = &mut function.body;
        let mut ctx = Ctx {
            constants,
            names,
            patterns,
            local_decls,
            value_classes,
            params,
            next_value,
            next_local,
            const_values,
            stats: *stats,
        };
        ctx.desugar_region(body);
        ctx.lower_defaults_prologue(body);
        *stats = ctx.stats;
    }
    for child in &mut function.children {
        desugar_function_inner(child, stats);
    }
}

struct Ctx<'a> {
    constants: &'a mut Vec<Constant>,
    names: &'a mut Vec<String>,
    patterns: &'a mut Vec<Pattern>,
    local_decls: &'a mut Vec<LocalDecl>,
    value_classes: &'a mut HashMap<ValueId, ValueClass>,
    params: &'a mut Vec<ParamDecl>,
    next_value: Option<u32>,
    next_local: u32,
    const_values: HashMap<ValueId, Value>,
    stats: DesugarStats,
}

impl Ctx<'_> {
    fn desugar_region(&mut self, region: &mut Region) {
        let stmts = std::mem::take(&mut region.stmts);
        let mut out = Vec::with_capacity(stmts.len());
        for stmt in stmts {
            self.desugar_stmt(stmt, &mut out);
        }
        region.stmts = out;
    }

    fn desugar_stmt(&mut self, stmt: HirStmt, out: &mut Vec<HirStmt>) {
        match stmt {
            HirStmt::Inst(inst) => {
                if matches!(
                    inst.kind,
                    HirInstKind::AssignPlace {
                        op: Some(_),
                        ..
                    }
                ) {
                    match self.lower_compound_assign(&inst) {
                        Some(stmts) => out.extend(stmts),
                        None => {
                            // Allocation exhaustion: preserve the original
                            // compound operation rather than dropping it.
                            out.push(HirStmt::Inst(inst));
                        }
                    }
                } else {
                    out.push(HirStmt::Inst(inst));
                }
            }
            HirStmt::Bind {
                line,
                target,
                value_insts,
            } => match self.lower_bind(&target, &value_insts, line) {
                Some(stmts) => out.extend(stmts),
                None => {
                    self.stats.skipped_binds += 1;
                    out.push(HirStmt::Bind {
                        line,
                        target,
                        value_insts,
                    });
                }
            },
            HirStmt::If {
                line,
                cond,
                mut then_region,
                mut else_region,
            } => {
                self.desugar_region(&mut then_region);
                self.desugar_region(&mut else_region);
                out.push(HirStmt::If {
                    line,
                    cond,
                    then_region,
                    else_region,
                });
            }
            HirStmt::While {
                line,
                cond,
                mut body,
            } => {
                self.desugar_region(&mut body);
                out.push(HirStmt::While { line, cond, body });
            }
            HirStmt::For {
                line,
                pattern,
                iter,
                mut body,
            } => {
                self.desugar_region(&mut body);
                out.push(HirStmt::For {
                    line,
                    pattern,
                    iter,
                    body,
                });
            }
            HirStmt::ForRange {
                line,
                iter_line,
                target,
                start,
                stop,
                step,
                mut body,
            } => {
                self.desugar_region(&mut body);
                match self.lower_for_range(
                    line, iter_line, &target, &start, &stop, &step, body,
                ) {
                    Ok(stmts) => out.extend(stmts),
                    Err(body) => {
                        self.stats.skipped_for_ranges += 1;
                        out.push(HirStmt::ForRange {
                            line,
                            iter_line,
                            target,
                            start,
                            stop,
                            step,
                            body,
                        });
                    }
                }
            }
            HirStmt::ForEnumerate {
                line,
                iter_line,
                bind,
                iter,
                mut body,
            } => {
                self.desugar_region(&mut body);
                match self.lower_for_enumerate(line, iter_line, &bind, &iter, body) {
                    Ok(stmts) => out.extend(stmts),
                    Err(body) => {
                        self.stats.skipped_for_enumerates += 1;
                        out.push(HirStmt::ForEnumerate {
                            line,
                            iter_line,
                            bind,
                            iter,
                            body,
                        });
                    }
                }
            }
            HirStmt::Match {
                line,
                scrutinee,
                mut arms,
                result,
            } => {
                for arm in &mut arms {
                    if let Some(guard) = &mut arm.guard {
                        self.desugar_region(&mut guard.region);
                    }
                    self.desugar_region(&mut arm.body);
                }
                match self.lower_match(line, &scrutinee, &arms, &result) {
                    Some(stmts) => out.extend(stmts),
                    None => {
                        self.stats.skipped_matches += 1;
                        out.push(HirStmt::Match {
                            line,
                            scrutinee,
                            arms,
                            result,
                        });
                    }
                }
            }
            HirStmt::Try {
                line,
                mut try_region,
                catch_binding,
                mut catch_region,
                mut finally_region,
            } => {
                self.desugar_region(&mut try_region);
                if let Some(catch_region) = &mut catch_region {
                    self.desugar_region(catch_region);
                }
                if let Some(finally_region) = &mut finally_region {
                    self.desugar_region(finally_region);
                }
                out.push(HirStmt::Try {
                    line,
                    try_region,
                    catch_binding,
                    catch_region,
                    finally_region,
                });
            }
            HirStmt::InlineRegion {
                callee,
                mut body,
                cleanup,
            } => {
                self.desugar_region(&mut body);
                out.push(HirStmt::InlineRegion {
                    callee,
                    body,
                    cleanup,
                });
            }
            HirStmt::Return { .. }
            | HirStmt::ReplResult { .. }
            | HirStmt::Break { .. }
            | HirStmt::Continue { .. }
            | HirStmt::Throw { .. }
            | HirStmt::Cleanup(_) => out.push(stmt),
        }
    }

    fn lower_compound_assign(&mut self, inst: &HirInst) -> Option<Vec<HirStmt>> {
        let HirInstKind::AssignPlace {
            place,
            value,
            op: Some(op),
        } = &inst.kind
        else {
            return None;
        };
        if !inst.results.is_empty() {
            return None;
        }
        let old = self.alloc_value(ValueClass::Unknown)?;
        let rhs_class = self.operand_class(value);
        let result_class = binary_result_class(*op, Some(ValueClass::Unknown), rhs_class);
        let result = self.alloc_value(result_class)?;
        let line = inst.line;
        self.stats.compound_assigns += 1;
        Some(vec![
            HirStmt::Inst(HirInst::new(
                HirInstKind::ReadPlace(place.clone()),
                vec![old],
                line,
            )),
            HirStmt::Inst(HirInst::new(
                HirInstKind::Binary {
                    op: *op,
                    lhs: Operand::Value(old),
                    rhs: value.clone(),
                },
                vec![result],
                line,
            )),
            HirStmt::Inst(HirInst::new(
                HirInstKind::AssignPlace {
                    place: place.clone(),
                    value: Operand::Value(result),
                    op: None,
                },
                Vec::new(),
                line,
            )),
        ])
    }

    fn lower_bind(
        &mut self,
        target: &BindTarget,
        value_insts: &[HirInst],
        _line: Line,
    ) -> Option<Vec<HirStmt>> {
        let last = value_insts.last()?;
        if last.kind.result_count() != 1 || last.results.len() != 1 {
            return None;
        }
        if value_insts.iter().any(|inst| {
            matches!(
                inst.kind,
                HirInstKind::AssignPlace {
                    op: Some(_),
                    ..
                }
            )
        }) {
            return None;
        }
        let result = last.results[0];
        let bind_line = last.line;
        let mut out: Vec<HirStmt> = value_insts
            .iter()
            .cloned()
            .map(HirStmt::Inst)
            .collect();
        out.extend(self.bind_operand(target, Operand::Value(result), bind_line));
        self.stats.binds += 1;
        Some(out)
    }

    /// Synthesize the default-parameter prologue in parameter order:
    /// `if not param_bound(i) { <default region>; param_slot = value }`.
    fn lower_defaults_prologue(&mut self, body: &mut Region) {
        let mut prologue = Vec::new();
        for index in 0..self.params.len() {
            let Some(mut default) = self.params[index].default.take() else {
                continue;
            };
            self.desugar_region(&mut default.region);
            let Some(bound) = self.alloc_value(ValueClass::Scalar) else {
                self.params[index].default = Some(default);
                continue;
            };
            let local = self.params[index].local;
            let line = default.line;
            let Some(bound_index) = u16::try_from(index).ok() else {
                self.params[index].default = Some(default);
                continue;
            };
            let mut else_region = default.region;
            else_region.stmts.push(HirStmt::Inst(HirInst::new(
                HirInstKind::StoreLocal {
                    local,
                    value: default.value,
                },
                Vec::new(),
                line,
            )));
            prologue.push(HirStmt::Inst(HirInst::new(
                HirInstKind::ParamBound(bound_index),
                vec![bound],
                line,
            )));
            prologue.push(HirStmt::If {
                line,
                cond: Operand::Value(bound),
                then_region: Region::default(),
                else_region,
            });
            self.stats.default_prologues += 1;
        }
        if !prologue.is_empty() {
            let mut stmts = prologue;
            stmts.append(&mut body.stmts);
            body.stmts = stmts;
        }
    }

    /// Emit the primitive binding operations for `target <- value` at
    /// `line`, preserving pattern errors in a single `BindPattern` operation.
    fn bind_operand(&mut self, target: &BindTarget, value: Operand, line: Line) -> Vec<HirStmt> {
        let mut out = Vec::new();
        match target {
            BindTarget::Slot(ValueTarget::Local(local)) => out.push(HirStmt::Inst(HirInst::new(
                HirInstKind::StoreLocal {
                    local: *local,
                    value,
                },
                Vec::new(),
                line,
            ))),
            BindTarget::Slot(ValueTarget::Global(global)) => out.push(HirStmt::Inst(HirInst::new(
                HirInstKind::StoreGlobal {
                    global: *global,
                    value,
                },
                Vec::new(),
                line,
            ))),
            BindTarget::Slot(ValueTarget::Import { .. }) => {
                let pattern = self.intern_pattern(Pattern::Bind(match target {
                    BindTarget::Slot(slot) => *slot,
                    BindTarget::Pattern(_) => unreachable!(),
                }));
                out.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::BindPattern { pattern, value },
                    Vec::new(),
                    line,
                )));
            }
            BindTarget::Pattern(pattern_id) => {
                let pattern = self.patterns.get(pattern_id.index()).cloned();
                match pattern {
                    Some(Pattern::Wildcard) => {}
                    Some(Pattern::Bind(ValueTarget::Local(local))) => {
                        out.push(HirStmt::Inst(HirInst::new(
                            HirInstKind::StoreLocal { local, value },
                            Vec::new(),
                            line,
                        )));
                    }
                    Some(Pattern::Bind(ValueTarget::Global(global))) => {
                        out.push(HirStmt::Inst(HirInst::new(
                            HirInstKind::StoreGlobal { global, value },
                            Vec::new(),
                            line,
                        )));
                    }
                    _ => {
                        out.push(HirStmt::Inst(HirInst::new(
                            HirInstKind::BindPattern {
                                pattern: *pattern_id,
                                value,
                            },
                            Vec::new(),
                            line,
                        )));
                    }
                }
            }
        }
        out
    }

    fn lower_for_range(
        &mut self,
        line: Line,
        iter_line: Line,
        target: &BindTarget,
        start: &Operand,
        stop: &Operand,
        step: &Option<Operand>,
        body: Region,
    ) -> Result<Vec<HirStmt>, Region> {
        // All ranges lower through the exact runtime validation/iteration
        // primitive (and then FOR_PREPARE/FOR_NEXT) so constant ranges get
        // the same tight loop shape as symbolic ranges instead of an expanded
        // counted while-loop with extra local slots and per-iteration guards.
        let Some(state_local) = self.alloc_local("range state") else {
            return Err(body);
        };
        let Some(state_init) = self.alloc_value(ValueClass::Scalar) else {
            return Err(body);
        };
        let Some(state_load) = self.alloc_value(ValueClass::Scalar) else {
            return Err(body);
        };
        let Some(item) = self.alloc_value(ValueClass::Scalar) else {
            return Err(body);
        };
        let Some(has_next) = self.alloc_value(ValueClass::Scalar) else {
            return Err(body);
        };
        let Some(next_state) = self.alloc_value(ValueClass::Scalar) else {
            return Err(body);
        };
        let c_true = self.add_const(Value::Bool(true));
        let prepare = HirStmt::Inst(HirInst::new(
            HirInstKind::RangePrepare {
                start: start.clone(),
                stop: stop.clone(),
                step: step.clone(),
            },
            vec![state_init],
            iter_line,
        ));
        let store_init = HirStmt::Inst(HirInst::new(
            HirInstKind::StoreLocal {
                local: state_local,
                value: Operand::Value(state_init),
            },
            Vec::new(),
            line,
        ));
        let mut then_region = Region::new(vec![HirStmt::Inst(HirInst::new(
            HirInstKind::StoreLocal {
                local: state_local,
                value: Operand::Value(next_state),
            },
            Vec::new(),
            line,
        ))]);
        then_region
            .stmts
            .extend(self.bind_operand(target, Operand::Value(item), line));
        then_region.stmts.extend(body.stmts);
        let loop_body = Region::new(vec![
            HirStmt::Inst(HirInst::new(
                HirInstKind::LoadLocal(state_local),
                vec![state_load],
                line,
            )),
            HirStmt::Inst(HirInst::new(
                HirInstKind::RangeNext {
                    state: Operand::Value(state_load),
                },
                vec![item, has_next, next_state],
                line,
            )),
            HirStmt::If {
                line,
                cond: Operand::Value(has_next),
                then_region,
                else_region: Region::new(vec![HirStmt::Break { line }]),
            },
        ]);
        self.stats.for_ranges += 1;
        Ok(vec![
            prepare,
            store_init,
            HirStmt::While {
                line,
                cond: Operand::Const(c_true),
                body: loop_body,
            },
        ])
    }

    fn range_spec(
        &self,
        start: &Operand,
        stop: &Operand,
        step: &Option<Operand>,
    ) -> Option<RangeSpec> {
        let start_value = self.resolve_constant(start)?;
        let stop_value = self.resolve_constant(stop)?;
        let step_value = match step {
            None => Value::int(1),
            Some(step) => self.resolve_constant(step)?,
        };
        let start = to_i64(&start_value, 0, "range() argument").ok()?;
        let stop = to_i64(&stop_value, 0, "range() argument").ok()?;
        let step = to_i64(&step_value, 0, "range() argument").ok()?;
        if step == 0 {
            return None;
        }
        if (step > 0 && start >= stop) || (step < 0 && start <= stop) {
            return Some(RangeSpec {
                start,
                step,
                count: 0,
            });
        }
        let diff = (stop as i128 - start as i128).unsigned_abs();
        let step_abs = (step as i128).unsigned_abs();
        let count = (diff + step_abs - 1) / step_abs;
        if count > 10_000_000 {
            return None;
        }
        Some(RangeSpec {
            start,
            step,
            count: count as usize,
        })
    }

    fn lower_for_enumerate(
        &mut self,
        line: Line,
        iter_line: Line,
        bind: &EnumerateBind,
        iter: &Operand,
        body: Region,
    ) -> Result<Vec<HirStmt>, Region> {
        let Some(counter) = self.alloc_local("enumerate index") else {
            return Err(body);
        };
        let Some(item) = self.alloc_local("enumerate item") else {
            return Err(body);
        };
        let Some(idx_val) = self.alloc_value(ValueClass::Scalar) else {
            return Err(body);
        };
        // The item's ownership class is dynamic (iterables may hold scalars,
        // owned values, or handles); annotate conservatively as Unknown and
        // let ownership repair/drops handle it.
        let Some(item_val) = self.alloc_value(ValueClass::Unknown) else {
            return Err(body);
        };
        let pair_val = if matches!(bind, EnumerateBind::Pair(_)) {
            let Some(value) = self.alloc_value(ValueClass::Owned) else {
                return Err(body);
            };
            Some(value)
        } else {
            None
        };
        let Some(idx2_val) = self.alloc_value(ValueClass::Scalar) else {
            return Err(body);
        };
        let Some(next_val) = self.alloc_value(ValueClass::Scalar) else {
            return Err(body);
        };
        let item_pattern = self.intern_pattern(Pattern::Bind(ValueTarget::Local(item)));
        let c_zero = self.add_const(Value::int(0));
        let c_one = self.add_const(Value::int(1));
        let c_none = self.add_const(Value::None);

        let mut loop_body = Vec::new();
        match bind {
            EnumerateBind::Direct { index, value } => {
                // Load the loop item first so the SSA builder's store of the
                // hidden loop item is immediately followed by its only load;
                // the optimizer can then forward the item directly.
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::LoadLocal(item),
                    vec![item_val],
                    line,
                )));
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::LoadLocal(counter),
                    vec![idx_val],
                    line,
                )));
                loop_body.extend(self.bind_operand(index, Operand::Value(idx_val), line));
                loop_body.extend(self.bind_operand(value, Operand::Value(item_val), line));
            }
            EnumerateBind::Pair(target) => {
                let pair_value = pair_val.expect("allocated for pair binding");
                let pair_head = self.add_const(Value::RecordType(
                    levitas_core::value::prelude_record_type("Pair")
                        .expect("prelude Pair record type"),
                ));
                let first_name = self.intern_name("first");
                let second_name = self.intern_name("second");
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::LoadLocal(item),
                    vec![item_val],
                    line,
                )));
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::LoadLocal(counter),
                    vec![idx_val],
                    line,
                )));
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::Construct {
                        head: ConstructHead::Value(Operand::Const(pair_head)),
                        fields: vec![
                            (first_name, Operand::Value(idx_val)),
                            (second_name, Operand::Value(item_val)),
                        ],
                    },
                    vec![pair_value],
                    line,
                )));
                loop_body.extend(self.bind_operand(target, Operand::Value(pair_value), line));
            }
        }
        // Drop the extra hidden item reference now; the loop snapshot and the
        // user target keep their normal reachability.
        loop_body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::StoreLocal {
                local: item,
                value: Operand::Const(c_none),
            },
            Vec::new(),
            line,
        )));
        loop_body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadLocal(counter),
            vec![idx2_val],
            line,
        )));
        loop_body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Binary {
                op: BinaryOp::Add,
                lhs: Operand::Value(idx2_val),
                rhs: Operand::Const(c_one),
            },
            vec![next_val],
            line,
        )));
        loop_body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::StoreLocal {
                local: counter,
                value: Operand::Value(next_val),
            },
            Vec::new(),
            line,
        )));
        loop_body.extend(body.stmts);

        self.stats.for_enumerates += 1;
        Ok(vec![
            HirStmt::Inst(HirInst::new(
                HirInstKind::ValidateEnumerate(iter.clone()),
                Vec::new(),
                iter_line,
            )),
            HirStmt::Inst(HirInst::new(
                HirInstKind::StoreLocal {
                    local: counter,
                    value: Operand::Const(c_zero),
                },
                Vec::new(),
                line,
            )),
            HirStmt::For {
                line,
                pattern: item_pattern,
                iter: iter.clone(),
                body: Region::new(loop_body),
            },
        ])
    }

    fn emit_pattern_head_root(
        &mut self,
        root: PatternHeadRoot,
        line: Line,
        out: &mut Vec<HirStmt>,
    ) -> Option<Operand> {
        let (kind, class) = match root {
            PatternHeadRoot::Slot(ref slot) => {
                let kind = match slot {
                    SlotRef::Local(local) => HirInstKind::LoadLocal(*local),
                    SlotRef::Capture(idx) => HirInstKind::LoadCapture(*idx),
                    SlotRef::Global(slot) => HirInstKind::LoadGlobal(*slot),
                    SlotRef::Import { slot, name } => HirInstKind::LoadImport {
                        slot: *slot,
                        name: *name,
                    },
                    SlotRef::Name(name) => HirInstKind::LoadName(*name),
                };
                (kind, ValueClass::Unknown)
            }
            PatternHeadRoot::Const(id) => return Some(Operand::Const(id)),
            PatternHeadRoot::Undefined(name) => {
                (HirInstKind::LoadUndefined(name), ValueClass::Scalar)
            }
        };
        let value = self.alloc_value(class)?;
        out.push(HirStmt::Inst(HirInst::new(
            kind,
            vec![value],
            line,
        )));
        Some(Operand::Value(value))
    }

    fn resolve_pattern_tree(
        &mut self,
        pattern: Pattern,
        line: Line,
        out: &mut Vec<HirStmt>,
        head_cache: &mut HashMap<
            (PatternHeadRoot, Vec<NameId>),
            (Operand, Vec<(NameId, Vec<NameId>)>),
        >,
    ) -> Option<Pattern> {
        match pattern {
            Pattern::List(items) => {
                let mut resolved = Vec::with_capacity(items.len());
                for item in items {
                    resolved.push(self.resolve_pattern_tree(item, line, out, head_cache)?);
                }
                Some(Pattern::List(resolved))
            }
            Pattern::Variant {
                root,
                head,
                variant,
                fields,
                resolved_head,
            } => {
                let field_names: Vec<NameId> =
                    fields.iter().map(|(name, _)| *name).collect();
                let resolved_head = match resolved_head {
                    Some(operand) => Some(operand),
                    None => {
                        let head_key = (root, head.clone());
                        let current = if let Some((operand, _)) = head_cache.get(&head_key) {
                            *operand
                        } else {
                            let mut current = self.emit_pattern_head_root(root, line, out)?;
                            for segment in head.iter().skip(1) {
                                let attr = *segment;
                                let value = self.alloc_value(ValueClass::Unknown)?;
                                out.push(HirStmt::Inst(HirInst::new(
                                    HirInstKind::GetAttr {
                                        base: current,
                                        attr,
                                        export: None,
                                    },
                                    vec![value],
                                    line,
                                )));
                                current = Operand::Value(value);
                            }
                            head_cache
                                .insert(head_key.clone(), (current, Vec::new()));
                            current
                        };
                        let validation_key = (variant, field_names.clone());
                        let entry = head_cache.get_mut(&head_key)?;
                        if !entry.1.contains(&validation_key) {
                            out.push(HirStmt::Inst(HirInst::new(
                                HirInstKind::ResolveVariantHead {
                                    head: current.clone(),
                                    variant,
                                    fields: field_names,
                                },
                                Vec::new(),
                                line,
                            )));
                            entry.1.push(validation_key);
                        }
                        Some(current)
                    }
                };
                let mut resolved_fields = Vec::with_capacity(fields.len());
                for (name, subpattern) in fields {
                    resolved_fields.push((
                        name,
                        self.resolve_pattern_tree(subpattern, line, out, head_cache)?,
                    ));
                }
                Some(Pattern::Variant {
                    root,
                    head,
                    variant,
                    fields: resolved_fields,
                    resolved_head,
                })
            }
            other => Some(other),
        }
    }

    fn resolve_pattern_heads(
        &mut self,
        pattern_id: PatternId,
        line: Line,
        out: &mut Vec<HirStmt>,
        head_cache: &mut HashMap<
            (PatternHeadRoot, Vec<NameId>),
            (Operand, Vec<(NameId, Vec<NameId>)>),
        >,
    ) -> Option<()> {
        let pattern = self.patterns.get(pattern_id.index())?.clone();
        let resolved = self.resolve_pattern_tree(pattern, line, out, head_cache)?;
        *self.patterns.get_mut(pattern_id.index())? = resolved;
        Some(())
    }

    fn append_bind_operand(
        &mut self,
        stmts: &mut Vec<HirStmt>,
        target: &BindTarget,
        value: Operand,
        line: Line,
    ) {
        let ops = self.bind_operand(target, value, line);
        stmts.extend(ops);
    }

    fn lower_match(
        &mut self,
        line: Line,
        scrutinee: &Operand,
        arms: &[HirMatchArm],
        result: &Option<BindTarget>,
    ) -> Option<Vec<HirStmt>> {
        let mut out = Vec::new();
        let mut head_cache = HashMap::new();
        for arm in arms {
            self.resolve_pattern_heads(arm.pattern, line, &mut out, &mut head_cache)?;
        }
        if arms.is_empty() {
            out.push(HirStmt::Inst(HirInst::new(
                HirInstKind::NoMatch(scrutinee.clone()),
                Vec::new(),
                line,
            )));
            self.stats.matches += 1;
            return Some(out);
        }
        let exhaustive_idx = arms
            .iter()
            .position(|arm| self.pattern_always_matches(arm.pattern) && arm.guard.is_none());
        let emit_count = exhaustive_idx.map_or(arms.len(), |idx| idx + 1);
        let exhaustive = exhaustive_idx.is_some();
        let none_const = self.add_const(Value::None);

        if emit_count == 1 && exhaustive {
            let arm = &arms[0];
            if !matches!(
                self.patterns.get(arm.pattern.index()),
                Some(Pattern::Wildcard)
            ) {
                out.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::BindPattern {
                        pattern: arm.pattern,
                        value: scrutinee.clone(),
                    },
                    Vec::new(),
                    line,
                )));
            }
            out.extend(arm.body.stmts.clone());
            if let Some(target) = result {
                let value = arm
                    .result
                    .clone()
                    .unwrap_or(Operand::Const(none_const));
                self.append_bind_operand(&mut out, target, value, arm.result_line);
            }
            self.stats.matches += 1;
            return Some(out);
        }

        let mut needed = 0usize;
        for arm in arms.iter().take(emit_count) {
            needed += 2; // !matched load + unary not wrapper
            if !self.pattern_always_matches(arm.pattern) {
                needed += 1; // TestPattern boolean result
            }
        }
        if !exhaustive {
            needed += 2; // final !matched check
        }
        let mut pool = Vec::with_capacity(needed);
        for _ in 0..needed {
            pool.push(self.alloc_value(ValueClass::Scalar)?);
        }
        let matched_local = self.alloc_local("match matched")?;
        let c_false = self.add_const(Value::Bool(false));
        let c_true = self.add_const(Value::Bool(true));

        let mut pool = pool.into_iter();
        let mut take_value = || pool.next().expect("preallocated match value");
        out.push(HirStmt::Inst(HirInst::new(
            HirInstKind::StoreLocal {
                local: matched_local,
                value: Operand::Const(c_false),
            },
            Vec::new(),
            line,
        )));

        for arm in arms.iter().take(emit_count) {
            let pattern = self.patterns.get(arm.pattern.index()).cloned();
            let wildcard = matches!(pattern, Some(Pattern::Wildcard));
            let always = matches!(
                pattern,
                Some(Pattern::Wildcard) | Some(Pattern::Bind(_))
            );
            let load_value = take_value();
            let not_value = take_value();

            let mut action = Vec::new();
            if !wildcard {
                action.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::BindPattern {
                        pattern: arm.pattern,
                        value: scrutinee.clone(),
                    },
                    Vec::new(),
                    line,
                )));
            }
            let mut matched_body = Vec::new();
            matched_body.push(HirStmt::Inst(HirInst::new(
                HirInstKind::StoreLocal {
                    local: matched_local,
                    value: Operand::Const(c_true),
                },
                Vec::new(),
                line,
            )));
            matched_body.extend(arm.body.stmts.clone());
            if let Some(target) = result {
                let value = arm
                    .result
                    .clone()
                    .unwrap_or(Operand::Const(none_const));
                self.append_bind_operand(&mut matched_body, target, value, arm.result_line);
            }
            if let Some(guard) = &arm.guard {
                action.extend(guard.region.stmts.clone());
                action.push(HirStmt::If {
                    line: guard.line,
                    cond: guard.value.clone(),
                    then_region: Region::new(matched_body),
                    else_region: Region::default(),
                });
            } else {
                action.extend(matched_body);
            }

            let mut arm_region = Vec::new();
            if always {
                arm_region.extend(action);
            } else {
                let test_value = take_value();
                arm_region.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::TestPattern {
                        pattern: arm.pattern,
                        value: scrutinee.clone(),
                    },
                    vec![test_value],
                    line,
                )));
                arm_region.push(HirStmt::If {
                    line,
                    cond: Operand::Value(test_value),
                    then_region: Region::new(action),
                    else_region: Region::default(),
                });
            }

            out.push(HirStmt::Inst(HirInst::new(
                HirInstKind::LoadLocal(matched_local),
                vec![load_value],
                line,
            )));
            out.push(HirStmt::Inst(HirInst::new(
                HirInstKind::Unary {
                    op: UnaryOp::Not,
                    value: Operand::Value(load_value),
                },
                vec![not_value],
                line,
            )));
            out.push(HirStmt::If {
                line,
                cond: Operand::Value(not_value),
                then_region: Region::new(arm_region),
                else_region: Region::default(),
            });
        }

        if !exhaustive {
            let load_value = take_value();
            let not_value = take_value();
            out.push(HirStmt::Inst(HirInst::new(
                HirInstKind::LoadLocal(matched_local),
                vec![load_value],
                line,
            )));
            out.push(HirStmt::Inst(HirInst::new(
                HirInstKind::Unary {
                    op: UnaryOp::Not,
                    value: Operand::Value(load_value),
                },
                vec![not_value],
                line,
            )));
            out.push(HirStmt::If {
                line,
                cond: Operand::Value(not_value),
                then_region: Region::new(vec![HirStmt::Inst(HirInst::new(
                    HirInstKind::NoMatch(scrutinee.clone()),
                    Vec::new(),
                    line,
                ))]),
                else_region: Region::default(),
            });
        }
        debug_assert_eq!(pool.len(), 0);
        self.stats.matches += 1;
        Some(out)
    }

    fn pattern_always_matches(&self, pattern: PatternId) -> bool {
        matches!(
            self.patterns.get(pattern.index()),
            Some(Pattern::Wildcard) | Some(Pattern::Bind(_))
        )
    }

    fn resolve_constant(&self, operand: &Operand) -> Option<Value> {
        match operand {
            Operand::Const(id) => self.constants.get(id.index()).cloned(),
            Operand::Value(id) => self.const_values.get(id).cloned(),
        }
    }

    fn operand_class(&self, operand: &Operand) -> Option<ValueClass> {
        match operand {
            Operand::Value(value) => self.value_classes.get(value).copied(),
            Operand::Const(id) => self.constants.get(id.index()).map(class_of_value),
        }
    }

    fn alloc_value(&mut self, class: ValueClass) -> Option<ValueId> {
        let id = self.next_value?;
        self.next_value = id.checked_add(1);
        let value = ValueId(id);
        self.value_classes.insert(value, class);
        Some(value)
    }

    fn alloc_local(&mut self, hint: &str) -> Option<LocalId> {
        let id = u16::try_from(self.next_local).ok()?;
        while self.local_decls.len() <= usize::from(id) {
            let index = self.local_decls.len();
            self.local_decls.push(LocalDecl {
                name: format!("<{hint}#{index}>"),
            });
        }
        self.next_local += 1;
        Some(LocalId(id))
    }

    fn intern_pattern(&mut self, pattern: Pattern) -> PatternId {
        let id = PatternId(self.patterns.len() as u32);
        self.patterns.push(pattern);
        id
    }

    fn add_const(&mut self, value: Value) -> ConstId {
        let id = ConstId(self.constants.len() as u32);
        self.constants.push(value);
        id
    }

    fn intern_name(&mut self, name: &str) -> NameId {
        if let Some(index) = self.names.iter().position(|existing| existing == name) {
            return NameId(index as u32);
        }
        let id = NameId(self.names.len() as u32);
        self.names.push(name.to_string());
        id
    }
}

struct RangeSpec {
    start: i64,
    step: i64,
    count: usize,
}

fn class_of_value(value: &Value) -> ValueClass {
    match value {
        Value::Number(_)
        | Value::Bool(_)
        | Value::None
        | Value::Builtin(_)
        | Value::BuiltinRef(_)
        | Value::EnumType(_)
        | Value::RecordType(_) => ValueClass::Scalar,
        Value::Cell(_) | Value::Task(_) | Value::Channel(_) => ValueClass::SharedHandle,
        _ => ValueClass::Owned,
    }
}

fn class_join(left: ValueClass, right: ValueClass) -> ValueClass {
    if left == ValueClass::SharedHandle || right == ValueClass::SharedHandle {
        ValueClass::SharedHandle
    } else if left == ValueClass::Unknown || right == ValueClass::Unknown {
        ValueClass::Unknown
    } else if left == ValueClass::Owned || right == ValueClass::Owned {
        ValueClass::Owned
    } else {
        ValueClass::Scalar
    }
}

fn binary_result_class(
    op: BinaryOp,
    lhs: Option<ValueClass>,
    rhs: Option<ValueClass>,
) -> ValueClass {
    match op {
        BinaryOp::Eq
        | BinaryOp::NotEq
        | BinaryOp::Lt
        | BinaryOp::LtEq
        | BinaryOp::Gt
        | BinaryOp::GtEq
        | BinaryOp::In
        | BinaryOp::And
        | BinaryOp::Or => ValueClass::Scalar,
        BinaryOp::Sub
        | BinaryOp::Div
        | BinaryOp::Rem
        | BinaryOp::Pow
        | BinaryOp::BitAnd
        | BinaryOp::BitOr
        | BinaryOp::BitXor
        | BinaryOp::Shl
        | BinaryOp::Shr => ValueClass::Scalar,
        BinaryOp::Add | BinaryOp::Mul => {
            if lhs == Some(ValueClass::Scalar) && rhs == Some(ValueClass::Scalar) {
                ValueClass::Scalar
            } else {
                ValueClass::Unknown
            }
        }
    }
}

// ---- pre-scan helpers -------------------------------------------------------

fn collect_const_values(function: &HirFunction) -> HashMap<ValueId, Value> {
    let mut map = HashMap::new();
    for param in &function.params {
        if let Some(default) = &param.default {
            collect_const_region(&default.region, &function.constants, &mut map);
        }
    }
    collect_const_region(&function.body, &function.constants, &mut map);
    map
}

fn collect_const_region(
    region: &Region,
    constants: &[Constant],
    out: &mut HashMap<ValueId, Value>,
) {
    for stmt in &region.stmts {
        match stmt {
            HirStmt::Inst(inst) => collect_const_inst(inst, constants, out),
            HirStmt::Bind { value_insts, .. } => {
                for inst in value_insts {
                    collect_const_inst(inst, constants, out);
                }
            }
            HirStmt::If {
                then_region,
                else_region,
                ..
            } => {
                collect_const_region(then_region, constants, out);
                collect_const_region(else_region, constants, out);
            }
            HirStmt::While { body, .. }
            | HirStmt::For { body, .. }
            | HirStmt::ForRange { body, .. }
            | HirStmt::ForEnumerate { body, .. }
            | HirStmt::InlineRegion { body, .. } => {
                collect_const_region(body, constants, out);
            }
            HirStmt::Match { arms, .. } => {
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        collect_const_region(&guard.region, constants, out);
                    }
                    collect_const_region(&arm.body, constants, out);
                }
            }
            HirStmt::Try {
                try_region,
                catch_region,
                finally_region,
                ..
            } => {
                collect_const_region(try_region, constants, out);
                if let Some(region) = catch_region {
                    collect_const_region(region, constants, out);
                }
                if let Some(region) = finally_region {
                    collect_const_region(region, constants, out);
                }
            }
            HirStmt::Return { .. }
            | HirStmt::ReplResult { .. }
            | HirStmt::Break { .. }
            | HirStmt::Continue { .. }
            | HirStmt::Throw { .. }
            | HirStmt::Cleanup(_) => {}
        }
    }
}

fn collect_const_inst(inst: &HirInst, constants: &[Constant], out: &mut HashMap<ValueId, Value>) {
    if let HirInstKind::Const(id) = &inst.kind {
        if inst.results.len() == 1 {
            if let Some(value) = constants.get(id.index()) {
                out.insert(inst.results[0], value.clone());
            }
        }
    }
}

fn max_value_in_operand(operand: &Operand, max: &mut Option<u32>) {
    if let Operand::Value(id) = operand {
        update_max(max, id.0);
    }
}

fn update_max(max: &mut Option<u32>, value: u32) {
    *max = Some(max.map_or(value, |current| current.max(value)));
}

fn scan_operand_opt(operand: &Option<Operand>, max: &mut Option<u32>) {
    if let Some(operand) = operand {
        max_value_in_operand(operand, max);
    }
}

fn scan_place(place: &Place, max: &mut Option<u32>) {
    for segment in &place.segments {
        if let PlaceSegment::Index(operand) = segment {
            max_value_in_operand(operand, max);
        }
    }
}

fn scan_slice_bounds(bounds: &SliceBounds, max: &mut Option<u32>) {
    scan_operand_opt(&bounds.start, max);
    scan_operand_opt(&bounds.stop, max);
    scan_operand_opt(&bounds.step, max);
}

fn scan_inst_values(inst: &HirInst, max: &mut Option<u32>) {
    for result in &inst.results {
        update_max(max, result.0);
    }
    match &inst.kind {
        HirInstKind::Const(_)
        | HirInstKind::MakeClosure(_)
        | HirInstKind::LoadLocal(_)
        | HirInstKind::LoadCapture(_)
        | HirInstKind::LoadGlobal(_)
        | HirInstKind::LoadImport { .. }
        | HirInstKind::LoadName(_)
        | HirInstKind::LoadUndefined(_)
        | HirInstKind::ParamBound(_)
        | HirInstKind::Raise { .. } => {}
        HirInstKind::List(items) => {
            for item in items {
                max_value_in_operand(item, max);
            }
        }
        HirInstKind::Map(pairs) => {
            for (key, value) in pairs {
                max_value_in_operand(key, max);
                max_value_in_operand(value, max);
            }
        }
        HirInstKind::StoreLocal { value, .. }
        | HirInstKind::StoreGlobal { value, .. } => max_value_in_operand(value, max),
        HirInstKind::Unary { value, .. } | HirInstKind::Truthy(value) => {
            max_value_in_operand(value, max)
        }
        HirInstKind::Binary { lhs, rhs, .. } => {
            max_value_in_operand(lhs, max);
            max_value_in_operand(rhs, max);
        }
        HirInstKind::Index { base, key } => {
            max_value_in_operand(base, max);
            max_value_in_operand(key, max);
        }
        HirInstKind::GetAttr { base, .. } => max_value_in_operand(base, max),
        HirInstKind::Slice { base, bounds } => {
            max_value_in_operand(base, max);
            scan_slice_bounds(bounds, max);
        }
        HirInstKind::Format(parts) => {
            for part in parts {
                if let FormatPart::Value(operand) = part {
                    max_value_in_operand(operand, max);
                }
            }
        }
        HirInstKind::CheckConstructHead(operand) => max_value_in_operand(operand, max),
        HirInstKind::PrepareConstructHead { head, .. } => max_value_in_operand(head, max),
        HirInstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(operand) => max_value_in_operand(operand, max),
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    max_value_in_operand(head, max);
                    max_value_in_operand(variant_selected, max);
                }
            }
            for (_, value) in fields {
                max_value_in_operand(value, max);
            }
        }
        HirInstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            max_value_in_operand(callee, max);
            for arg in args {
                max_value_in_operand(arg, max);
            }
            for (_, value) in kwargs {
                max_value_in_operand(value, max);
            }
        }
        HirInstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(operand) => max_value_in_operand(operand, max),
                MethodReceiver::Place(place) => scan_place(place, max),
            }
            for arg in args {
                max_value_in_operand(arg, max);
            }
            for (_, value) in kwargs {
                max_value_in_operand(value, max);
            }
        }
        HirInstKind::Await(operand)
        | HirInstKind::TestPattern { value: operand, .. }
        | HirInstKind::BindPattern { value: operand, .. }
        | HirInstKind::ResolveVariantHead { head: operand, .. }
        | HirInstKind::NoMatch(operand)
        | HirInstKind::ValidateMapKey(operand)
        | HirInstKind::ValidateEnumerate(operand)
        | HirInstKind::RangeNext { state: operand }
        | HirInstKind::Throw(operand) => max_value_in_operand(operand, max),
        HirInstKind::RangePrepare { start, stop, step } => {
            max_value_in_operand(start, max);
            max_value_in_operand(stop, max);
            scan_operand_opt(step, max);
        }
        HirInstKind::AssignPlace { place, value, .. } => {
            scan_place(place, max);
            max_value_in_operand(value, max);
        }
        HirInstKind::ReadPlace(place) => scan_place(place, max),
    }
}

fn scan_pattern_values(pattern: &Pattern, max: &mut Option<u32>) {
    match pattern {
        Pattern::List(items) => {
            for item in items {
                scan_pattern_values(item, max);
            }
        }
        Pattern::Variant {
            fields,
            resolved_head,
            ..
        } => {
            if let Some(operand) = resolved_head {
                max_value_in_operand(operand, max);
            }
            for (_, field) in fields {
                scan_pattern_values(field, max);
            }
        }
        _ => {}
    }
}

fn scan_max_value(function: &HirFunction) -> Option<u32> {
    let mut max = function.value_classes.keys().map(|value| value.0).max();
    for param in &function.params {
        if let Some(default) = &param.default {
            max_value_in_operand(&default.value, &mut max);
            scan_region_values(&default.region, &mut max);
        }
    }
    for pattern in &function.patterns {
        scan_pattern_values(pattern, &mut max);
    }
    scan_region_values(&function.body, &mut max);
    max
}

fn scan_region_values(region: &Region, max: &mut Option<u32>) {
    for stmt in &region.stmts {
        match stmt {
            HirStmt::Inst(inst) => scan_inst_values(inst, max),
            HirStmt::Bind { value_insts, .. } => {
                for inst in value_insts {
                    scan_inst_values(inst, max);
                }
            }
            HirStmt::If {
                cond,
                then_region,
                else_region,
                ..
            } => {
                max_value_in_operand(cond, max);
                scan_region_values(then_region, max);
                scan_region_values(else_region, max);
            }
            HirStmt::While { cond, body, .. } => {
                max_value_in_operand(cond, max);
                scan_region_values(body, max);
            }
            HirStmt::For { iter, body, .. } => {
                max_value_in_operand(iter, max);
                scan_region_values(body, max);
            }
            HirStmt::ForRange {
                start,
                stop,
                step,
                body,
                ..
            } => {
                max_value_in_operand(start, max);
                max_value_in_operand(stop, max);
                scan_operand_opt(step, max);
                scan_region_values(body, max);
            }
            HirStmt::ForEnumerate { iter, body, .. } => {
                max_value_in_operand(iter, max);
                scan_region_values(body, max);
            }
            HirStmt::Match { scrutinee, arms, .. } => {
                max_value_in_operand(scrutinee, max);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        scan_region_values(&guard.region, max);
                        max_value_in_operand(&guard.value, max);
                    }
                    scan_operand_opt(&arm.result, max);
                    scan_region_values(&arm.body, max);
                }
            }
            HirStmt::Try {
                try_region,
                catch_region,
                finally_region,
                ..
            } => {
                scan_region_values(try_region, max);
                if let Some(region) = catch_region {
                    scan_region_values(region, max);
                }
                if let Some(region) = finally_region {
                    scan_region_values(region, max);
                }
            }
            HirStmt::Return { value, .. } => scan_operand_opt(value, max),
            HirStmt::ReplResult { value, .. } => max_value_in_operand(value, max),
            HirStmt::Throw { value, .. } => max_value_in_operand(value, max),
            HirStmt::InlineRegion { body, .. } => scan_region_values(body, max),
            HirStmt::Break { .. } | HirStmt::Continue { .. } | HirStmt::Cleanup(_) => {}
        }
    }
}

fn scan_pattern_locals(pattern: &Pattern, max: &mut Option<u16>) {
    match pattern {
        Pattern::Wildcard | Pattern::Literal(_) | Pattern::TypeTest(_) => {}
        Pattern::Bind(ValueTarget::Local(local)) => update_local_max(max, *local),
        Pattern::Bind(_) => {}
        Pattern::TypedBind { target, .. } => {
            if let ValueTarget::Local(local) = target {
                update_local_max(max, *local);
            }
        }
        Pattern::List(items) => {
            for item in items {
                scan_pattern_locals(item, max);
            }
        }
        Pattern::Variant { root, fields, .. } => {
            if let PatternHeadRoot::Slot(SlotRef::Local(local)) = root {
                update_local_max(max, *local);
            }
            for (_, field) in fields {
                scan_pattern_locals(field, max);
            }
        }
    }
}

fn update_local_max(max: &mut Option<u16>, local: LocalId) {
    *max = Some(max.map_or(local.0, |current| current.max(local.0)));
}

fn scan_bind_target(target: &BindTarget, patterns: &[Pattern], max: &mut Option<u16>) {
    match target {
        BindTarget::Slot(ValueTarget::Local(local)) => update_local_max(max, *local),
        BindTarget::Slot(_) => {}
        BindTarget::Pattern(id) => {
            if let Some(pattern) = patterns.get(id.index()) {
                scan_pattern_locals(pattern, max);
            }
        }
    }
}

fn scan_slot_ref(slot: SlotRef, max: &mut Option<u16>) {
    if let SlotRef::Local(local) = slot {
        update_local_max(max, local);
    }
}

fn scan_place_locals(place: &Place, max: &mut Option<u16>) {
    scan_slot_ref(place.root, max);
}

fn scan_inst_locals(inst: &HirInst, patterns: &[Pattern], max: &mut Option<u16>) {
    match &inst.kind {
        HirInstKind::LoadLocal(local) | HirInstKind::StoreLocal { local, .. } => {
            update_local_max(max, *local)
        }
        HirInstKind::AssignPlace { place, .. }
        | HirInstKind::ReadPlace(place)
        | HirInstKind::MethodCall {
            receiver: MethodReceiver::Place(place),
            ..
        } => scan_place_locals(place, max),
        HirInstKind::TestPattern { pattern, .. } | HirInstKind::BindPattern { pattern, .. } => {
            if let Some(pattern) = patterns.get(pattern.index()) {
                scan_pattern_locals(pattern, max);
            }
        }
        _ => {}
    }
}

fn scan_region_locals(
    region: &Region,
    patterns: &[Pattern],
    max: &mut Option<u16>,
) {
    for stmt in &region.stmts {
        match stmt {
            HirStmt::Inst(inst) => scan_inst_locals(inst, patterns, max),
            HirStmt::Bind { target, value_insts, .. } => {
                scan_bind_target(target, patterns, max);
                for inst in value_insts {
                    scan_inst_locals(inst, patterns, max);
                }
            }
            HirStmt::If {
                then_region,
                else_region,
                ..
            } => {
                scan_region_locals(then_region, patterns, max);
                scan_region_locals(else_region, patterns, max);
            }
            HirStmt::While { body, .. } | HirStmt::For { body, .. } | HirStmt::InlineRegion { body, .. } => {
                scan_region_locals(body, patterns, max)
            }
            HirStmt::ForRange { target, body, .. } => {
                scan_bind_target(target, patterns, max);
                scan_region_locals(body, patterns, max);
            }
            HirStmt::ForEnumerate { bind, body, .. } => {
                match bind {
                    EnumerateBind::Pair(target) => scan_bind_target(target, patterns, max),
                    EnumerateBind::Direct { index, value } => {
                        scan_bind_target(index, patterns, max);
                        scan_bind_target(value, patterns, max);
                    }
                }
                scan_region_locals(body, patterns, max);
            }
            HirStmt::Match { arms, .. } => {
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        scan_region_locals(&guard.region, patterns, max);
                    }
                    scan_region_locals(&arm.body, patterns, max);
                }
            }
            HirStmt::Try {
                try_region,
                catch_binding,
                catch_region,
                finally_region,
                ..
            } => {
                if let Some(catch_binding) = catch_binding {
                    scan_bind_target(catch_binding, patterns, max);
                }
                scan_region_locals(try_region, patterns, max);
                if let Some(region) = catch_region {
                    scan_region_locals(region, patterns, max);
                }
                if let Some(region) = finally_region {
                    scan_region_locals(region, patterns, max);
                }
            }
            HirStmt::Return { .. }
            | HirStmt::ReplResult { .. }
            | HirStmt::Break { .. }
            | HirStmt::Continue { .. }
            | HirStmt::Throw { .. }
            | HirStmt::Cleanup(_) => {}
        }
    }
}

fn scan_max_local(function: &HirFunction) -> Option<u16> {
    let mut max = function
        .local_decls
        .len()
        .checked_sub(1)
        .and_then(|index| u16::try_from(index).ok());
    for param in &function.params {
        update_local_max(&mut max, param.local);
    }
    if let Some(self_slot) = function.self_slot {
        update_local_max(&mut max, self_slot);
    }
    for pattern in &function.patterns {
        scan_pattern_locals(pattern, &mut max);
    }
    for param in &function.params {
        if let Some(default) = &param.default {
            scan_region_locals(&default.region, &function.patterns, &mut max);
        }
    }
    scan_region_locals(&function.body, &function.patterns, &mut max);
    max
}

#[cfg(test)]
mod tests;
