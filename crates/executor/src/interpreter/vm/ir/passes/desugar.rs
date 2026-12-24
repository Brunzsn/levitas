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
        let patterns = &mut function.patterns;
        let local_decls = &mut function.local_decls;
        let value_classes = &mut function.value_classes;
        let params = &mut function.params;
        let body = &mut function.body;
        let mut ctx = Ctx {
            constants,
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
        let Some(spec) = self.range_spec(start, stop, step) else {
            // Symbolic or statically invalid ranges lower through the exact
            // runtime validation primitive; the diagnostic line is the
            // original range(...) call line.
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
            let mut then_region = Region::new(vec![
                HirStmt::Inst(HirInst::new(
                    HirInstKind::StoreLocal {
                        local: state_local,
                        value: Operand::Value(next_state),
                    },
                    Vec::new(),
                    line,
                )),
            ]);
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
            return Ok(vec![
                prepare,
                store_init,
                HirStmt::While {
                    line,
                    cond: Operand::Const(c_true),
                    body: loop_body,
                },
            ]);
        };
        if spec.count == 0 {
            let false_const = self.add_const(Value::Bool(false));
            self.stats.for_ranges += 1;
            return Ok(vec![HirStmt::While {
                line,
                cond: Operand::Const(false_const),
                body,
            }]);
        }
        let Some(cur) = self.alloc_local("range current") else {
            return Err(body);
        };
        let Some(remaining) = self.alloc_local("range remaining") else {
            return Err(body);
        };
        let mut values = Vec::new();
        for _ in 0..8 {
            let Some(value) = self.alloc_value(ValueClass::Scalar) else {
                return Err(body);
            };
            values.push(value);
        }
        let v_rem = values[0];
        let v_has = values[1];
        let v_cur = values[2];
        let v_rem2 = values[3];
        let v_rem_next = values[4];
        let v_more = values[5];
        let v_cur2 = values[6];
        let v_next = values[7];

        let c_start = self.add_const(Value::int(spec.start));
        let c_count = self.add_const(Value::int(spec.count as i64));
        let c_step = self.add_const(Value::int(spec.step));
        let c_zero = self.add_const(Value::int(0));
        let c_one = self.add_const(Value::int(1));
        let c_true = self.add_const(Value::Bool(true));

        let bind_target = self.bind_operand(target, Operand::Value(v_cur), line);
        let mut then_body = Vec::new();
        then_body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadLocal(cur),
            vec![v_cur],
            line,
        )));
        then_body.extend(bind_target);
        then_body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadLocal(remaining),
            vec![v_rem2],
            line,
        )));
        then_body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Binary {
                op: BinaryOp::Sub,
                lhs: Operand::Value(v_rem2),
                rhs: Operand::Const(c_one),
            },
            vec![v_rem_next],
            line,
        )));
        then_body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::StoreLocal {
                local: remaining,
                value: Operand::Value(v_rem_next),
            },
            Vec::new(),
            line,
        )));
        then_body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Binary {
                op: BinaryOp::Gt,
                lhs: Operand::Value(v_rem_next),
                rhs: Operand::Const(c_zero),
            },
            vec![v_more],
            line,
        )));
        let advance_body = Region::new(vec![
            HirStmt::Inst(HirInst::new(
                HirInstKind::LoadLocal(cur),
                vec![v_cur2],
                line,
            )),
            HirStmt::Inst(HirInst::new(
                HirInstKind::Binary {
                    op: BinaryOp::Add,
                    lhs: Operand::Value(v_cur2),
                    rhs: Operand::Const(c_step),
                },
                vec![v_next],
                line,
            )),
            HirStmt::Inst(HirInst::new(
                HirInstKind::StoreLocal {
                    local: cur,
                    value: Operand::Value(v_next),
                },
                Vec::new(),
                line,
            )),
        ]);
        then_body.push(HirStmt::If {
            line,
            cond: Operand::Value(v_more),
            then_region: advance_body,
            else_region: Region::default(),
        });
        then_body.extend(body.stmts);

        let loop_body = Region::new(vec![
            HirStmt::Inst(HirInst::new(
                HirInstKind::LoadLocal(remaining),
                vec![v_rem],
                line,
            )),
            HirStmt::Inst(HirInst::new(
                HirInstKind::Binary {
                    op: BinaryOp::Gt,
                    lhs: Operand::Value(v_rem),
                    rhs: Operand::Const(c_zero),
                },
                vec![v_has],
                line,
            )),
            HirStmt::If {
                line,
                cond: Operand::Value(v_has),
                then_region: Region::new(then_body),
                else_region: Region::new(vec![HirStmt::Break { line }]),
            },
        ]);
        self.stats.for_ranges += 1;
        Ok(vec![
            HirStmt::Inst(HirInst::new(
                HirInstKind::StoreLocal {
                    local: cur,
                    value: Operand::Const(c_start),
                },
                Vec::new(),
                line,
            )),
            HirStmt::Inst(HirInst::new(
                HirInstKind::StoreLocal {
                    local: remaining,
                    value: Operand::Const(c_count),
                },
                Vec::new(),
                line,
            )),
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
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::LoadLocal(counter),
                    vec![idx_val],
                    line,
                )));
                loop_body.extend(self.bind_operand(index, Operand::Value(idx_val), line));
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::LoadLocal(item),
                    vec![item_val],
                    line,
                )));
                loop_body.extend(self.bind_operand(value, Operand::Value(item_val), line));
            }
            EnumerateBind::Pair(target) => {
                let pair_value = pair_val.expect("allocated for pair binding");
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::LoadLocal(counter),
                    vec![idx_val],
                    line,
                )));
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::LoadLocal(item),
                    vec![item_val],
                    line,
                )));
                loop_body.push(HirStmt::Inst(HirInst::new(
                    HirInstKind::List(vec![Operand::Value(idx_val), Operand::Value(item_val)]),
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
    ) -> Option<Pattern> {
        match pattern {
            Pattern::List(items) => {
                let mut resolved = Vec::with_capacity(items.len());
                for item in items {
                    resolved.push(self.resolve_pattern_tree(item, line, out)?);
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
                let resolved_head = match resolved_head {
                    Some(operand) => Some(operand),
                    None => {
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
                        let field_names: Vec<NameId> =
                            fields.iter().map(|(name, _)| *name).collect();
                        out.push(HirStmt::Inst(HirInst::new(
                            HirInstKind::ResolveVariantHead {
                                head: current.clone(),
                                variant,
                                fields: field_names,
                            },
                            Vec::new(),
                            line,
                        )));
                        Some(current)
                    }
                };
                let mut resolved_fields = Vec::with_capacity(fields.len());
                for (name, subpattern) in fields {
                    resolved_fields.push((
                        name,
                        self.resolve_pattern_tree(subpattern, line, out)?,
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
    ) -> Option<()> {
        let pattern = self.patterns.get(pattern_id.index())?.clone();
        let resolved = self.resolve_pattern_tree(pattern, line, out)?;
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
        for arm in arms {
            self.resolve_pattern_heads(arm.pattern, line, &mut out)?;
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
        Pattern::Wildcard | Pattern::Literal(_) => {}
        Pattern::Bind(ValueTarget::Local(local)) => update_local_max(max, *local),
        Pattern::Bind(_) => {}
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
mod tests {
    use super::super::super::{
        CleanupId, CleanupPoint, Effects, GlobalSlot, ImportSlot, NameId, ParamDecl,
        ParamDefault,
    };
    use super::*;
    use levitas_core::ops::BinaryOp;
    use levitas_core::value::Value;

    fn inst(kind: HirInstKind, results: Vec<ValueId>, line: u32) -> HirStmt {
        HirStmt::Inst(HirInst::new(kind, results, Line::new(line)))
    }

    fn value_inst(kind: HirInstKind, result: u32, line: u32) -> HirStmt {
        inst(kind, vec![ValueId(result)], line)
    }

    fn function(constants: Vec<Value>, stmts: Vec<HirStmt>) -> HirFunction {
        let mut function = HirFunction::new("test");
        function.constants = constants;
        function.body = Region::new(stmts);
        function
    }

    fn local(target: u16) -> BindTarget {
        BindTarget::Slot(ValueTarget::Local(LocalId(target)))
    }

    fn walk_region(region: &Region, visit: &mut impl FnMut(&HirStmt)) {
        for stmt in &region.stmts {
            visit(stmt);
            match stmt {
                HirStmt::If {
                    then_region,
                    else_region,
                    ..
                } => {
                    walk_region(then_region, visit);
                    walk_region(else_region, visit);
                }
                HirStmt::While { body, .. }
                | HirStmt::For { body, .. }
                | HirStmt::ForRange { body, .. }
                | HirStmt::ForEnumerate { body, .. }
                | HirStmt::InlineRegion { body, .. } => walk_region(body, visit),
                HirStmt::Match { arms, .. } => {
                    for arm in arms {
                        walk_region(&arm.body, visit);
                    }
                }
                HirStmt::Try {
                    try_region,
                    catch_region,
                    finally_region,
                    ..
                } => {
                    walk_region(try_region, visit);
                    if let Some(region) = catch_region {
                        walk_region(region, visit);
                    }
                    if let Some(region) = finally_region {
                        walk_region(region, visit);
                    }
                }
                _ => {}
            }
        }
    }

    fn region_has(region: &Region, mut pred: impl FnMut(&HirStmt) -> bool) -> bool {
        let mut found = false;
        walk_region(region, &mut |stmt| {
            if pred(stmt) {
                found = true;
            }
        });
        found
    }

    fn cleanup_order(region: &Region) -> Vec<CleanupId> {
        let mut out = Vec::new();
        walk_region(region, &mut |stmt| {
            if let HirStmt::Cleanup(id) = stmt {
                out.push(*id);
            }
        });
        out
    }

    fn find_stmt<'a>(region: &'a Region, pred: &impl Fn(&HirStmt) -> bool) -> Option<&'a HirStmt> {
        for stmt in &region.stmts {
            if pred(stmt) {
                return Some(stmt);
            }
            let nested = match stmt {
                HirStmt::If {
                    then_region,
                    else_region,
                    ..
                } => find_stmt(then_region, pred).or_else(|| find_stmt(else_region, pred)),
                HirStmt::While { body, .. }
                | HirStmt::For { body, .. }
                | HirStmt::ForRange { body, .. }
                | HirStmt::ForEnumerate { body, .. }
                | HirStmt::InlineRegion { body, .. } => find_stmt(body, pred),
                HirStmt::Match { arms, .. } => arms
                    .iter()
                    .find_map(|arm| find_stmt(&arm.body, pred)),
                HirStmt::Try {
                    try_region,
                    catch_region,
                    finally_region,
                    ..
                } => find_stmt(try_region, pred)
                    .or_else(|| catch_region.as_ref().and_then(|r| find_stmt(r, pred)))
                    .or_else(|| finally_region.as_ref().and_then(|r| find_stmt(r, pred))),
                _ => None,
            };
            if nested.is_some() {
                return nested;
            }
        }
        None
    }

    #[test]
    fn compound_assignment_expands_in_order_with_line_and_annotations() {
        let place = Place {
            root: SlotRef::Local(LocalId(1)),
            segments: vec![PlaceSegment::Attr(NameId(0)), PlaceSegment::Index(Operand::Const(ConstId(0)))],
        };
        let mut function = function(
            vec![Value::int(1)],
            vec![
                HirStmt::Cleanup(CleanupId(0)),
                inst(
                    HirInstKind::AssignPlace {
                        place: place.clone(),
                        value: Operand::Const(ConstId(0)),
                        op: Some(BinaryOp::Add),
                    },
                    Vec::new(),
                    20,
                ),
                HirStmt::Cleanup(CleanupId(1)),
            ],
        );
        function.local_decls = vec![
            LocalDecl { name: "x".into() },
            LocalDecl { name: "y".into() },
        ];
        function.cleanups = vec![
            CleanupPoint { line: Line::new(19), base: 0, end: 1 },
            CleanupPoint { line: Line::new(21), base: 1, end: 2 },
        ];
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        let classes_before = function.value_classes.clone();

        let stats = desugar_function(&mut function);
        assert_eq!(stats.compound_assigns, 1);
        assert_eq!(function.body.stmts.len(), 5);
        assert!(matches!(function.body.stmts[0], HirStmt::Cleanup(CleanupId(0))));
        assert!(matches!(function.body.stmts[4], HirStmt::Cleanup(CleanupId(1))));

        let HirStmt::Inst(read_place) = &function.body.stmts[1] else {
            panic!("expected ReadPlace Inst");
        };
        assert_eq!(read_place.kind, HirInstKind::ReadPlace(place.clone()));
        assert_eq!(read_place.line, Line::new(20));
        let HirStmt::Inst(binary) = &function.body.stmts[2] else {
            panic!("expected Binary Inst");
        };
        assert!(matches!(
            binary.kind,
            HirInstKind::Binary {
                op: BinaryOp::Add,
                lhs: Operand::Value(_),
                rhs: Operand::Const(ConstId(0)),
            }
        ));
        assert_eq!(binary.line, Line::new(20));
        assert_eq!(binary.effects(), Effects::CAN_ERROR);
        let HirStmt::Inst(write) = &function.body.stmts[3] else {
            panic!("expected AssignPlace Inst");
        };
        assert!(matches!(
            write.kind,
            HirInstKind::AssignPlace {
                op: None,
                ..
            }
        ));
        assert_eq!(write.line, Line::new(20));
        assert_eq!(write.effects(), Effects::PLACE_WRITE);
        let lhs_value = match &binary.kind {
            HirInstKind::Binary { lhs: Operand::Value(lhs), .. } => *lhs,
            _ => unreachable!(),
        };
        assert_eq!(lhs_value, ValueId(1));
        assert_eq!(read_place.results, vec![ValueId(1)]);
        assert_eq!(binary.results, vec![ValueId(2)]);
        assert_ne!(read_place.results[0], binary.results[0]);
        // Original ownership annotation stayed, and synthetic values got
        // coherent classes (unknown place read is linear; Add result Owned).
        assert_eq!(function.value_class(ValueId(0)), Some(ValueClass::Scalar));
        assert_eq!(classes_before.get(&ValueId(0)), function.value_classes.get(&ValueId(0)));
        assert_eq!(function.value_class(ValueId(1)), Some(ValueClass::Unknown));
        assert_eq!(function.value_class(ValueId(2)), Some(ValueClass::Unknown));
        assert_eq!(cleanup_order(&function.body), vec![CleanupId(0), CleanupId(1)]);
        assert_eq!(function.cleanups.len(), 2);
    }

    #[test]
    fn bind_statements_lower_to_stores_and_pattern_binds() {
        let mut function = function(
            vec![Value::int(7), Value::list(vec![Value::int(1), Value::int(2)])],
            vec![
                HirStmt::Bind { line: Line::INTERNAL,
                    target: local(0),
                    value_insts: vec![HirInst::new(
                        HirInstKind::Const(ConstId(0)),
                        vec![ValueId(0)],
                        Line::new(7),
                    )],
                },
                HirStmt::Cleanup(CleanupId(0)),
                HirStmt::Bind { line: Line::INTERNAL,
                    target: BindTarget::Pattern(PatternId(0)),
                    value_insts: vec![HirInst::new(
                        HirInstKind::Const(ConstId(1)),
                        vec![ValueId(1)],
                        Line::new(8),
                    )],
                },
                HirStmt::Bind { line: Line::INTERNAL,
                    target: BindTarget::Slot(ValueTarget::Import {
                        slot: ImportSlot(0),
                        name: NameId(0),
                    }),
                    value_insts: vec![HirInst::new(
                        HirInstKind::Const(ConstId(0)),
                        vec![ValueId(2)],
                        Line::new(9),
                    )],
                },
                HirStmt::Bind { line: Line::INTERNAL,
                    target: BindTarget::Slot(ValueTarget::Global(GlobalSlot(2))),
                    value_insts: vec![HirInst::new(
                        HirInstKind::Const(ConstId(0)),
                        vec![ValueId(3)],
                        Line::new(10),
                    )],
                },
                // Unsupported empty value_insts stays untouched and counted.
                HirStmt::Bind { line: Line::INTERNAL,
                    target: local(0),
                    value_insts: Vec::new(),
                },
            ],
        );
        function.local_decls = vec![
            LocalDecl { name: "a".into() },
            LocalDecl { name: "b".into() },
        ];
        function.names = vec!["dep".into()];
        function.patterns = vec![Pattern::List(vec![
            Pattern::Bind(ValueTarget::Local(LocalId(1))),
            Pattern::Wildcard,
        ])];
        function.annotate_value(ValueId(0), ValueClass::Owned);
        let cleanup_before = function.cleanups.clone();

        let stats = desugar_function(&mut function);
        assert_eq!(stats.binds, 4);
        assert_eq!(stats.skipped_binds, 1);
        assert_eq!(function.body.stmts.len(), 10);
        assert!(matches!(
            &function.body.stmts[0],
            HirStmt::Inst(inst)
                if inst.kind == HirInstKind::Const(ConstId(0)) && inst.line == Line::new(7)
        ));
        assert!(matches!(
            &function.body.stmts[1],
            HirStmt::Inst(inst)
                if inst.kind
                    == HirInstKind::StoreLocal {
                        local: LocalId(0),
                        value: Operand::Value(ValueId(0)),
                    }
                    && inst.line == Line::new(7)
                    && inst.results.is_empty()
        ));
        assert!(matches!(function.body.stmts[2], HirStmt::Cleanup(CleanupId(0))));
        assert!(matches!(
            &function.body.stmts[4],
            HirStmt::Inst(inst)
                if inst.kind
                    == HirInstKind::BindPattern {
                        pattern: PatternId(0),
                        value: Operand::Value(ValueId(1)),
                    }
                    && inst.line == Line::new(8)
        ));
        let HirStmt::Inst(import_bind) = &function.body.stmts[6] else {
            panic!("expected import BindPattern");
        };
        assert_eq!(import_bind.line, Line::new(9));
        assert!(matches!(
            import_bind.kind,
            HirInstKind::BindPattern {
                pattern: PatternId(1),
                value: Operand::Value(ValueId(2)),
            }
        ));
        assert_eq!(
            function.patterns[1],
            Pattern::Bind(ValueTarget::Import {
                slot: ImportSlot(0),
                name: NameId(0),
            })
        );
        assert!(matches!(
            &function.body.stmts[9],
            HirStmt::Bind { target, value_insts, ..}
                if *target == local(0) && value_insts.is_empty()
        ));
        // StoreGlobal is at position 8 after the import bind.
        let HirStmt::Inst(global_store) = &function.body.stmts[8] else {
            panic!("expected StoreGlobal");
        };
        assert_eq!(
            global_store.kind,
            HirInstKind::StoreGlobal {
                global: GlobalSlot(2),
                value: Operand::Value(ValueId(3)),
            }
        );
        assert_eq!(global_store.line, Line::new(10));
        assert_eq!(function.value_class(ValueId(0)), Some(ValueClass::Owned));
        assert_eq!(cleanup_order(&function.body), vec![CleanupId(0)]);
        assert_eq!(function.cleanups, cleanup_before);
    }

    #[test]
    fn match_lowers_to_tests_binds_guard_branches_and_no_match() {
        let mut function = function(
            vec![Value::int(1), Value::int(2), Value::Bool(true)],
            vec![
                value_inst(HirInstKind::Const(ConstId(0)), 0, 5),
                HirStmt::Cleanup(CleanupId(0)),
                HirStmt::Match { line: Line::INTERNAL, result: None,
                    scrutinee: Operand::Value(ValueId(0)),
                    arms: vec![
                        HirMatchArm { result_line: Line::INTERNAL,
                            pattern: PatternId(0),
                            guard: None,
                            body: Region::new(vec![
                                HirStmt::Cleanup(CleanupId(1)),
                                value_inst(
                                    HirInstKind::Const(ConstId(1)),
                                    1,
                                    20,
                                ),
                            ]),
                            result: None,
                        },
                        HirMatchArm { result_line: Line::INTERNAL,
                            pattern: PatternId(1),
                            guard: Some(crate::interpreter::vm::ir::hir::HirMatchGuard { region: Region::default(), value: Operand::Const(ConstId(2)), line: Line::new(20) }),
                            body: Region::new(vec![HirStmt::Cleanup(CleanupId(2))]),
                            result: Some(Operand::Const(ConstId(0))),
                        },
                    ],
                },
                HirStmt::Cleanup(CleanupId(3)),
            ],
        );
        function.local_decls = vec![LocalDecl { name: "tmp".into() }];
        function.patterns = vec![
            Pattern::Literal(ConstId(0)),
            Pattern::Literal(ConstId(1)),
        ];
        function.cleanups = (0..4)
            .map(|i| CleanupPoint {
                line: Line::new(10 + i),
                base: i,
                end: i + 1,
            })
            .collect();
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        let classes_before = function.value_classes.clone();
        let cleanups_before = function.cleanups.clone();

        let stats = desugar_function(&mut function);
        assert_eq!(stats.matches, 1);
        assert_eq!(stats.skipped_matches, 0);
        assert!(!region_has(&function.body, |stmt| matches!(stmt, HirStmt::Match { .. })));
        assert!(region_has(&function.body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst { kind: HirInstKind::TestPattern { .. }, .. })
        )));
        assert!(region_has(&function.body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst { kind: HirInstKind::BindPattern { .. }, .. })
        )));
        assert!(region_has(&function.body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst { kind: HirInstKind::NoMatch(_), .. })
        )));
        // Guard is preserved as an If condition.
        assert!(region_has(&function.body, |stmt| matches!(
            stmt,
            HirStmt::If { cond: Operand::Const(ConstId(2)), .. }
        )));
        // Body lines and cleanup markers are preserved in order.
        assert!(region_has(&function.body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst {
                kind: HirInstKind::Const(ConstId(1)),
                line,
                ..
            }) if *line == Line::new(20)
        )));
        assert_eq!(
            cleanup_order(&function.body),
            vec![
                CleanupId(0),
                CleanupId(1),
                CleanupId(2),
                CleanupId(3)
            ]
        );
        assert_eq!(function.cleanups, cleanups_before);
        // Original annotation preserved; synthetic match values are scalar booleans.
        assert_eq!(function.value_class(ValueId(0)), Some(ValueClass::Scalar));
        assert_eq!(classes_before.get(&ValueId(0)), function.value_classes.get(&ValueId(0)));
        let synthetic: Vec<_> = function
            .value_classes
            .iter()
            .filter(|(id, _)| !classes_before.contains_key(id))
            .collect();
        assert!(!synthetic.is_empty());
        for (_, class) in synthetic {
            assert_eq!(*class, ValueClass::Scalar);
        }
        // Hidden matched local was allocated and initialised false.
        assert_eq!(function.local_decls.len(), 2);
        assert!(function.local_decls[1].name.contains("match matched"));
        assert!(region_has(&function.body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst {
                kind: HirInstKind::StoreLocal {
                    local: LocalId(1),
                    value: Operand::Const(_),
                },
                ..
            })
        )));
    }

    #[test]
    fn match_exhaustive_and_single_wildcard_behavior() {
        // Two arms with an unconditional wildcard second: arms after the
        // wildcard are unreachable and no NoMatch is emitted.
        let mut first = function(
            vec![Value::int(1)],
            vec![HirStmt::Match { line: Line::INTERNAL, result: None,
                scrutinee: Operand::Const(ConstId(0)),
                arms: vec![
                    HirMatchArm { result_line: Line::INTERNAL,
                        pattern: PatternId(0),
                        guard: None,
                        body: Region::new(vec![HirStmt::Cleanup(CleanupId(0))]),
                        result: None,
                    },
                    HirMatchArm { result_line: Line::INTERNAL,
                        pattern: PatternId(1),
                        guard: None,
                        body: Region::new(vec![HirStmt::Cleanup(CleanupId(1))]),
                        result: None,
                    },
                    HirMatchArm { result_line: Line::INTERNAL,
                        pattern: PatternId(0),
                        guard: None,
                        body: Region::new(vec![HirStmt::Cleanup(CleanupId(2))]),
                        result: None,
                    },
                ],
            }],
        );
        first.local_decls = vec![LocalDecl { name: "tmp".into() }];
        first.patterns = vec![
            Pattern::Literal(ConstId(0)),
            Pattern::Wildcard,
        ];
        let stats = desugar_function(&mut first);
        assert_eq!(stats.matches, 1);
        assert!(!region_has(&first.body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst { kind: HirInstKind::NoMatch(_), .. })
        )));
        let cleanup = cleanup_order(&first.body);
        assert_eq!(cleanup, vec![CleanupId(0), CleanupId(1)]);
        assert!(!region_has(&first.body, |stmt| matches!(
            stmt,
            HirStmt::Cleanup(CleanupId(2))
        )));

        // First arm is an unconditional binding: direct binding + body, no
        // hidden matched local and no test/NoMatch instructions.
        let mut direct = function(
            vec![Value::int(1)],
            vec![HirStmt::Match { line: Line::INTERNAL, result: None,
                scrutinee: Operand::Const(ConstId(0)),
                arms: vec![
                    HirMatchArm { result_line: Line::INTERNAL,
                        pattern: PatternId(0),
                        guard: None,
                        body: Region::new(vec![HirStmt::Cleanup(CleanupId(0))]),
                        result: None,
                    },
                    HirMatchArm { result_line: Line::INTERNAL,
                        pattern: PatternId(1),
                        guard: None,
                        body: Region::new(vec![HirStmt::Cleanup(CleanupId(1))]),
                        result: None,
                    },
                ],
            }],
        );
        direct.local_decls = vec![LocalDecl { name: "x".into() }];
        direct.patterns = vec![
            Pattern::Bind(ValueTarget::Local(LocalId(0))),
            Pattern::Wildcard,
        ];
        let stats = desugar_function(&mut direct);
        assert_eq!(stats.matches, 1);
        assert_eq!(direct.local_decls.len(), 1);
        assert!(matches!(
            direct.body.stmts[0],
            HirStmt::Inst(HirInst {
                kind: HirInstKind::BindPattern { pattern: PatternId(0), .. },
                ..
            })
        ));
        assert!(matches!(direct.body.stmts[1], HirStmt::Cleanup(CleanupId(0))));
        assert!(!region_has(&direct.body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst { kind: HirInstKind::TestPattern { .. }, .. })
        )));
        assert!(!region_has(&direct.body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst { kind: HirInstKind::NoMatch(_), .. })
        )));
        assert_eq!(cleanup_order(&direct.body), vec![CleanupId(0)]);
    }

    #[test]
    fn for_range_constant_bounds_lowers_to_counted_while_and_preserves_body() {
        let mut function = function(
            vec![Value::int(0), Value::int(5), Value::int(2)],
            vec![
                HirStmt::Cleanup(CleanupId(0)),
                HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
                    target: local(0),
                    start: Operand::Const(ConstId(0)),
                    stop: Operand::Const(ConstId(1)),
                    step: Some(Operand::Const(ConstId(2))),
                    body: Region::new(vec![
                        HirStmt::Cleanup(CleanupId(1)),
                        value_inst(
                            HirInstKind::StoreLocal {
                                local: LocalId(0),
                                value: Operand::Const(ConstId(1)),
                            },
                            // StoreLocal has no result, use a separate marker below.
                            0,
                            40,
                        ),
                    ]),
                },
                HirStmt::Cleanup(CleanupId(2)),
            ],
        );
        // Replace body marker with a valid 0-result StoreLocal instruction.
        if let HirStmt::ForRange { body, .. } = &mut function.body.stmts[1] {
            body.stmts[1] = inst(
                HirInstKind::StoreLocal {
                    local: LocalId(0),
                    value: Operand::Const(ConstId(1)),
                },
                Vec::new(),
                40,
            );
        }
        function.local_decls = vec![LocalDecl { name: "i".into() }];
        function.cleanups = (0..3)
            .map(|i| CleanupPoint {
                line: Line::new(10 + i),
                base: i,
                end: i + 1,
            })
            .collect();
        let cleanups_before = function.cleanups.clone();

        let stats = desugar_function(&mut function);
        assert_eq!(stats.for_ranges, 1);
        assert_eq!(stats.skipped_for_ranges, 0);
        assert!(!region_has(&function.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
        // Hidden scalar locals: current and remaining.
        assert_eq!(function.local_decls.len(), 3);
        assert!(function.local_decls[1].name.contains("range current"));
        assert!(function.local_decls[2].name.contains("range remaining"));
        // Top-level preserves original cleanup markers around the lowered loop.
        assert_eq!(function.body.stmts.len(), 5);
        assert!(matches!(function.body.stmts[0], HirStmt::Cleanup(CleanupId(0))));
        assert!(matches!(function.body.stmts[4], HirStmt::Cleanup(CleanupId(2))));
        assert!(matches!(function.body.stmts[1], HirStmt::Inst(HirInst { kind: HirInstKind::StoreLocal { .. }, .. })));
        assert!(matches!(function.body.stmts[2], HirStmt::Inst(HirInst { kind: HirInstKind::StoreLocal { .. }, .. })));
        let HirStmt::While { cond, body, ..} = &function.body.stmts[3] else {
            panic!("expected While");
        };
        assert!(matches!(cond, Operand::Const(_)));
        // The lowered body still ends in the original cleanup + body line.
        assert!(region_has(body, |stmt| matches!(stmt, HirStmt::Cleanup(CleanupId(1)))));
        assert!(region_has(body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst {
                kind: HirInstKind::StoreLocal { .. },
                line,
                ..
            }) if *line == Line::new(40)
        )));
        assert!(region_has(body, |stmt| matches!(
            stmt,
            HirStmt::If { else_region, .. }
                if matches!(else_region.stmts.as_slice(), [HirStmt::Break { .. }])
        )));
        // Counted arithmetic uses count=3, step=2, start=0.
        let constants = &function.constants;
        assert!(constants.contains(&Value::int(3)));
        assert!(constants.contains(&Value::int(2)));
        assert!(constants.contains(&Value::int(0)));
        assert!(constants.contains(&Value::Bool(true)));
        // All synthetic values in this function are scalar.
        for (id, class) in &function.value_classes {
            assert_eq!(*class, ValueClass::Scalar, "value {id:?}");
        }
        assert_eq!(function.cleanups, cleanups_before);
        assert_eq!(
            cleanup_order(&function.body),
            vec![CleanupId(0), CleanupId(1), CleanupId(2)]
        );
    }

    #[test]
    fn for_range_negative_empty_invalid_and_symbolic_cases() {
        // Negative step: 5, 3, 1 -> count 3.
        let mut negative = function(
            vec![Value::int(5), Value::int(0), Value::int(-2)],
            vec![HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
                target: local(0),
                start: Operand::Const(ConstId(0)),
                stop: Operand::Const(ConstId(1)),
                step: Some(Operand::Const(ConstId(2))),
                body: Region::default(),
            }],
        );
        negative.local_decls = vec![LocalDecl { name: "i".into() }];
        let stats = desugar_function(&mut negative);
        assert_eq!(stats.for_ranges, 1);
        assert!(!region_has(&negative.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
        assert!(negative.constants.contains(&Value::int(3)));

        // Empty range: preserved as a never-entered loop with body/cleanup kept.
        let mut empty = function(
            vec![Value::int(5), Value::int(5)],
            vec![HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
                target: local(0),
                start: Operand::Const(ConstId(0)),
                stop: Operand::Const(ConstId(1)),
                step: None,
                body: Region::new(vec![HirStmt::Cleanup(CleanupId(0))]),
            }],
        );
        empty.local_decls = vec![LocalDecl { name: "i".into() }];
        let stats = desugar_function(&mut empty);
        assert_eq!(stats.for_ranges, 1);
        assert_eq!(empty.local_decls.len(), 1);
        let HirStmt::While { cond, body, ..} = &empty.body.stmts[0] else {
            panic!("expected While");
        };
        assert!(matches!(
            cond,
            Operand::Const(id) if empty.constants[id.index()] == Value::Bool(false)
        ));
        assert_eq!(cleanup_order(body), vec![CleanupId(0)]);

        // Zero step is invalid: left high-level so runtime error semantics stay
        // with the future primitive lowering, counted as skipped.
        let mut invalid = function(
            vec![Value::int(0), Value::int(5), Value::int(0)],
            vec![HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
                target: local(0),
                start: Operand::Const(ConstId(0)),
                stop: Operand::Const(ConstId(1)),
                step: Some(Operand::Const(ConstId(2))),
                body: Region::default(),
            }],
        );
        invalid.local_decls = vec![LocalDecl { name: "i".into() }];
        let stats = desugar_function(&mut invalid);
        assert_eq!(stats.for_ranges, 1);
        assert_eq!(stats.skipped_for_ranges, 0);
        assert!(!region_has(&invalid.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
        assert!(region_has(&invalid.body, |stmt| matches!(
            stmt,
            HirStmt::Inst(HirInst { kind: HirInstKind::RangePrepare { .. }, .. })
        )));

        // Symbolic operands are also left intact.
        let mut symbolic = function(
            vec![Value::int(5)],
            vec![
                value_inst(HirInstKind::LoadLocal(LocalId(0)), 0, 1),
                HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
                    target: local(0),
                    start: Operand::Value(ValueId(0)),
                    stop: Operand::Const(ConstId(0)),
                    step: None,
                    body: Region::default(),
                },
            ],
        );
        symbolic.local_decls = vec![LocalDecl { name: "i".into() }];
        let stats = desugar_function(&mut symbolic);
        assert_eq!(stats.skipped_for_ranges, 0);
        assert!(!region_has(&symbolic.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
        assert!(matches!(
            symbolic.body.stmts[1],
            HirStmt::Inst(HirInst { kind: HirInstKind::RangePrepare { .. }, .. })
        ));
    }

    #[test]
    fn for_enumerate_lowers_to_primitive_for_with_index_counter() {
        let mut function = function(
            vec![Value::list(vec![Value::int(10), Value::int(20)])],
            vec![
                value_inst(HirInstKind::Const(ConstId(0)), 0, 12),
                HirStmt::Cleanup(CleanupId(0)),
                HirStmt::ForEnumerate {
                    line: Line::new(12),
                    iter_line: Line::new(12),
                    bind: EnumerateBind::Direct { index: local(0), value: local(1) },
                    iter: Operand::Value(ValueId(0)),
                    body: Region::new(vec![
                        HirStmt::Cleanup(CleanupId(1)),
                        inst(
                            HirInstKind::StoreLocal {
                                local: LocalId(1),
                                value: Operand::Const(ConstId(0)),
                            },
                            Vec::new(),
                            50,
                        ),
                    ]),
                },
                HirStmt::Cleanup(CleanupId(2)),
            ],
        );
        function.local_decls = vec![
            LocalDecl { name: "i".into() },
            LocalDecl { name: "v".into() },
        ];
        function.annotate_value(ValueId(0), ValueClass::Owned);
        // Add cleanup table entries so preserved IDs refer to valid points.
        function.cleanups = (0..3)
            .map(|i| CleanupPoint {
                line: Line::new(20 + i),
                base: i,
                end: i + 1,
            })
            .collect();
        let cleanups_before = function.cleanups.clone();

        let stats = desugar_function(&mut function);
        assert_eq!(stats.for_enumerates, 1);
        assert_eq!(stats.skipped_for_enumerates, 0);
        assert!(!region_has(&function.body, |stmt| matches!(stmt, HirStmt::ForEnumerate { .. })));
        // Hidden counter and item locals appended.
        assert_eq!(function.local_decls.len(), 4);
        assert!(function.local_decls[2].name.contains("enumerate index"));
        assert!(function.local_decls[3].name.contains("enumerate item"));
        assert!(function.constants.contains(&Value::int(0)));
        assert!(function.constants.contains(&Value::int(1)));
        assert!(function.constants.contains(&Value::None));
        // Top-level preserves iterable evaluation, surrounding cleanups, and
        // keeps the original iter operand value.
        assert_eq!(function.body.stmts.len(), 6);
        assert!(matches!(function.body.stmts[1], HirStmt::Cleanup(CleanupId(0))));
        assert!(matches!(function.body.stmts[2], HirStmt::Inst(HirInst { kind: HirInstKind::ValidateEnumerate(_), .. })));
        assert!(matches!(function.body.stmts[5], HirStmt::Cleanup(CleanupId(2))));
        let HirStmt::For { pattern, iter, body, ..} = &function.body.stmts[4] else {
            panic!("expected For");
        };
        assert_eq!(*iter, Operand::Value(ValueId(0)));
        assert_eq!(*pattern, PatternId(0));
        assert_eq!(
            function.patterns[0],
            Pattern::Bind(ValueTarget::Local(LocalId(3)))
        );
        // Index bound first, then value target, then hidden item cleared,
        // then counter increment, then original body/cleanup.
        let HirStmt::Inst(idx_load) = &body.stmts[0] else {
            panic!("expected index LoadLocal");
        };
        assert!(matches!(idx_load.kind, HirInstKind::LoadLocal(LocalId(2))));
        let HirStmt::Inst(idx_store) = &body.stmts[1] else {
            panic!("expected index StoreLocal");
        };
        assert!(matches!(
            idx_store.kind,
            HirInstKind::StoreLocal { local: LocalId(0), .. }
        ));
        let HirStmt::Inst(item_load) = &body.stmts[2] else {
            panic!("expected item LoadLocal");
        };
        assert!(matches!(item_load.kind, HirInstKind::LoadLocal(LocalId(3))));
        let HirStmt::Inst(value_store) = &body.stmts[3] else {
            panic!("expected value StoreLocal");
        };
        assert!(matches!(
            value_store.kind,
            HirInstKind::StoreLocal { local: LocalId(1), .. }
        ));
        let HirStmt::Inst(clear_item) = &body.stmts[4] else {
            panic!("expected item clear");
        };
        assert!(matches!(
            clear_item.kind,
            HirInstKind::StoreLocal {
                local: LocalId(3),
                value: Operand::Const(_),
            }
        ));
        let HirStmt::Inst(counter_reload) = &body.stmts[5] else {
            panic!("expected counter reload");
        };
        assert!(matches!(
            counter_reload.kind,
            HirInstKind::LoadLocal(LocalId(2))
        ));
        let HirStmt::Inst(increment) = &body.stmts[6] else {
            panic!("expected increment");
        };
        assert!(matches!(
            increment.kind,
            HirInstKind::Binary {
                op: BinaryOp::Add,
                ..
            }
        ));
        let HirStmt::Inst(counter_store) = &body.stmts[7] else {
            panic!("expected counter store");
        };
        assert!(matches!(
            counter_store.kind,
            HirInstKind::StoreLocal { local: LocalId(2), .. }
        ));
        assert!(matches!(body.stmts[8], HirStmt::Cleanup(CleanupId(1))));
        assert!(matches!(
            &body.stmts[9],
            HirStmt::Inst(HirInst { line, .. }) if *line == Line::new(50)
        ));
        assert_eq!(
            cleanup_order(&function.body),
            vec![CleanupId(0), CleanupId(1), CleanupId(2)]
        );
        assert_eq!(function.cleanups, cleanups_before);
        assert_eq!(function.value_class(ValueId(0)), Some(ValueClass::Owned));
        // Synthetic values: index/counter scalar, loaded item conservative Owned.
        assert!(function.value_classes.keys().any(|id| id.0 > 0));
    }

    #[test]
    fn default_parameters_lower_to_bound_parameter_prologue() {
        let mut function = function(
            vec![Value::int(1)],
            vec![HirStmt::Return { value: None, line: Line::new(2) }],
        );
        function.is_function = true;
        function.params = vec![ParamDecl {
            name: "x".into(),
            local: LocalId(0),
            has_default: true,
            default: Some(ParamDefault {
                region: Region::new(vec![value_inst(HirInstKind::Const(ConstId(0)), 0, 30)]),
                value: Operand::Value(ValueId(0)),
                line: Line::new(30),
            }),
        }];
        function.local_decls = vec![LocalDecl { name: "x".into() }];
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        let params_before = function.params.clone();
        let locals_before = function.local_decls.clone();

        let stats = desugar_function(&mut function);
        assert_eq!(stats.default_prologues, 1);
        assert_eq!(stats.binds, 0);
        assert_eq!(function.params[0].default, None);
        assert_eq!(function.params[0].has_default, true);
        assert_eq!(function.local_decls, locals_before);
        assert_eq!(function.body.stmts.len(), 3);
        let HirStmt::Inst(bound) = &function.body.stmts[0] else {
            panic!("expected ParamBound inst");
        };
        assert!(matches!(bound.kind, HirInstKind::ParamBound(0)));
        assert_eq!(bound.line, Line::new(30));
        assert_eq!(bound.results.len(), 1);
        let HirStmt::If {
            line, cond, then_region, else_region,
        } = &function.body.stmts[1]
        else {
            panic!("expected bound-parameter branch");
        };
        assert_eq!(*line, Line::new(30));
        assert_eq!(*cond, Operand::Value(bound.results[0]));
        assert!(then_region.stmts.is_empty());
        assert_eq!(else_region.stmts.len(), 2);
        assert!(matches!(
            else_region.stmts[0],
            HirStmt::Inst(HirInst { kind: HirInstKind::Const(ConstId(0)), line, .. })
                if line == Line::new(30)
        ));
        assert!(matches!(
            else_region.stmts[1],
            HirStmt::Inst(HirInst {
                kind: HirInstKind::StoreLocal { local: LocalId(0), value: Operand::Value(ValueId(0)) },
                line,
                ..
            }) if line == Line::new(30)
        ));
        assert!(matches!(function.body.stmts[2], HirStmt::Return { value: None, .. }));
        assert_eq!(function.params[0].name, params_before[0].name);
    }

    #[test]
    fn normalize_function_pipeline_folds_constant_range_operands() {
        let mut function = function(
            vec![Value::int(1), Value::int(2), Value::int(4)],
            vec![
                value_inst(
                    HirInstKind::Binary {
                        op: BinaryOp::Add,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(1)),
                    },
                    0,
                    6,
                ),
                HirStmt::Cleanup(CleanupId(0)),
                HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
                    target: local(0),
                    start: Operand::Value(ValueId(0)),
                    stop: Operand::Const(ConstId(2)),
                    step: None,
                    body: Region::new(vec![HirStmt::Cleanup(CleanupId(1))]),
                },
            ],
        );
        function.local_decls = vec![LocalDecl { name: "i".into() }];
        function.cleanups = vec![
            CleanupPoint { line: Line::new(5), base: 0, end: 1 },
            CleanupPoint { line: Line::new(8), base: 0, end: 2 },
        ];
        let stats = crate::interpreter::vm::ir::passes::normalize_function(&mut function);
        assert_eq!(stats.fold.folded_insts, 1);
        assert_eq!(stats.desugar.for_ranges, 1);
        assert!(!region_has(&function.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
        assert!(matches!(function.body.stmts[0], HirStmt::Inst(HirInst { kind: HirInstKind::Const(_), line, .. }) if line == Line::new(6)));
        assert_eq!(
            cleanup_order(&function.body),
            vec![CleanupId(0), CleanupId(1)]
        );
    }

    #[test]
    fn children_functions_are_desugared_independently() {
        let mut parent = function(Vec::new(), Vec::new());
        let mut child = function(
            vec![Value::int(1)],
            vec![inst(
                HirInstKind::AssignPlace {
                    place: Place {
                        root: SlotRef::Local(LocalId(0)),
                        segments: Vec::new(),
                    },
                    value: Operand::Const(ConstId(0)),
                    op: Some(BinaryOp::Mul),
                },
                Vec::new(),
                9,
            )],
        );
        child.local_decls = vec![LocalDecl { name: "x".into() }];
        parent.children.push(child);
        let stats = desugar_function(&mut parent);
        assert_eq!(stats.functions, 2);
        assert_eq!(stats.compound_assigns, 1);
        assert_eq!(parent.children[0].body.stmts.len(), 3);
    }
}
