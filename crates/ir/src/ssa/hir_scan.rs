//! HIR/SSA value-id scanning and source-line helpers shared by the builder.

use super::*;
use crate::hir::{HirFunction, HirInst, HirInstKind, HirStmt, Region};

pub(super) fn hir_inst_name(kind: &HirInstKind) -> &'static str {
    match kind {
        HirInstKind::Const(_) => "Const",
        HirInstKind::List(_) => "List",
        HirInstKind::Map(_) => "Map",
        HirInstKind::MakeClosure(_) => "MakeClosure",
        HirInstKind::LoadLocal(_) => "LoadLocal",
        HirInstKind::StoreLocal { .. } => "StoreLocal",
        HirInstKind::LoadCapture(_) => "LoadCapture",
        HirInstKind::LoadGlobal(_) => "LoadGlobal",
        HirInstKind::StoreGlobal { .. } => "StoreGlobal",
        HirInstKind::LoadImport { .. } => "LoadImport",
        HirInstKind::LoadName(_) => "LoadName",
        HirInstKind::LoadUndefined(_) => "LoadUndefined",
        HirInstKind::ParamBound(_) => "ParamBound",
        HirInstKind::Unary { .. } => "Unary",
        HirInstKind::Binary { .. } => "Binary",
        HirInstKind::Truthy(_) => "Truthy",
        HirInstKind::Index { .. } => "Index",
        HirInstKind::GetAttr { .. } => "GetAttr",
        HirInstKind::Slice { .. } => "Slice",
        HirInstKind::Format(_) => "Format",
        HirInstKind::CheckConstructHead(_) => "CheckConstructHead",
        HirInstKind::PrepareConstructHead { .. } => "PrepareConstructHead",
        HirInstKind::Construct { .. } => "Construct",
        HirInstKind::Call { .. } => "Call",
        HirInstKind::MethodCall { .. } => "MethodCall",
        HirInstKind::Await(_) => "Await",
        HirInstKind::AssignPlace { .. } => "AssignPlace",
        HirInstKind::ReadPlace(_) => "ReadPlace",
        HirInstKind::TestPattern { .. } => "TestPattern",
        HirInstKind::BindPattern { .. } => "BindPattern",
        HirInstKind::ResolveVariantHead { .. } => "ResolveVariantHead",
        HirInstKind::NoMatch(_) => "NoMatch",
        HirInstKind::ValidateMapKey(_) => "ValidateMapKey",
        HirInstKind::ValidateEnumerate(_) => "ValidateEnumerate",
        HirInstKind::RangePrepare { .. } => "RangePrepare",
        HirInstKind::RangeNext { .. } => "RangeNext",
        HirInstKind::Raise { .. } => "Raise",
        HirInstKind::Throw(_) => "Throw",
    }
}

// ---- HIR value-id scan (fresh synthetic ids must never collide) --------------

fn bump_value(max: &mut Option<ValueId>, value: ValueId) {
    if max.is_none_or(|current| value > current) {
        *max = Some(value);
    }
}

fn scan_operand(max: &mut Option<ValueId>, operand: Operand) {
    if let Operand::Value(value) = operand {
        bump_value(max, value);
    }
}

fn scan_place(max: &mut Option<ValueId>, place: &Place) {
    for segment in &place.segments {
        if let PlaceSegment::Index(operand) = segment {
            scan_operand(max, *operand);
        }
    }
}

fn scan_inst(max: &mut Option<ValueId>, inst: &HirInst) {
    for &result in &inst.results {
        bump_value(max, result);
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
        HirInstKind::List(operands) => {
            for &operand in operands {
                scan_operand(max, operand);
            }
        }
        HirInstKind::Map(pairs) => {
            for &(key, value) in pairs {
                scan_operand(max, key);
                scan_operand(max, value);
            }
        }
        HirInstKind::StoreLocal { value, .. } | HirInstKind::StoreGlobal { value, .. } => {
            scan_operand(max, *value);
        }
        HirInstKind::Unary { value, .. }
        | HirInstKind::Truthy(value)
        | HirInstKind::Await(value)
        | HirInstKind::Throw(value)
        | HirInstKind::NoMatch(value)
        | HirInstKind::ValidateMapKey(value)
        | HirInstKind::ValidateEnumerate(value)
        | HirInstKind::RangeNext { state: value }
        | HirInstKind::CheckConstructHead(value)
        | HirInstKind::PrepareConstructHead { head: value, .. }
        | HirInstKind::ResolveVariantHead { head: value, .. } => scan_operand(max, *value),
        HirInstKind::Binary { lhs, rhs, .. } => {
            scan_operand(max, *lhs);
            scan_operand(max, *rhs);
        }
        HirInstKind::Index { base, key } => {
            scan_operand(max, *base);
            scan_operand(max, *key);
        }
        HirInstKind::GetAttr { base, .. } => scan_operand(max, *base),
        HirInstKind::Slice { base, bounds } => {
            scan_operand(max, *base);
            for operand in [bounds.start, bounds.stop, bounds.step]
                .into_iter()
                .flatten()
            {
                scan_operand(max, operand);
            }
        }
        HirInstKind::Format(parts) => {
            for part in parts {
                if let FormatPart::Value(operand) = part {
                    scan_operand(max, *operand);
                }
            }
        }
        HirInstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(operand) => scan_operand(max, *operand),
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    scan_operand(max, *head);
                    scan_operand(max, *variant_selected);
                }
            }
            for &(_, value) in fields {
                scan_operand(max, value);
            }
        }
        HirInstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            scan_operand(max, *callee);
            for &arg in args {
                scan_operand(max, arg);
            }
            for &(_, value) in kwargs {
                scan_operand(max, value);
            }
        }
        HirInstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(operand) => scan_operand(max, *operand),
                MethodReceiver::Place(place) => scan_place(max, place),
            }
            for &arg in args {
                scan_operand(max, arg);
            }
            for &(_, value) in kwargs {
                scan_operand(max, value);
            }
        }
        HirInstKind::RangePrepare { start, stop, step } => {
            scan_operand(max, *start);
            scan_operand(max, *stop);
            if let Some(step) = step {
                scan_operand(max, *step);
            }
        }
        HirInstKind::AssignPlace { place, value, .. } => {
            scan_place(max, place);
            scan_operand(max, *value);
        }
        HirInstKind::ReadPlace(place) => scan_place(max, place),
        HirInstKind::TestPattern { value, .. } | HirInstKind::BindPattern { value, .. } => {
            scan_operand(max, *value);
        }
    }
}

fn scan_region(max: &mut Option<ValueId>, region: &Region) {
    for stmt in &region.stmts {
        match stmt {
            HirStmt::Inst(inst) => scan_inst(max, inst),
            HirStmt::Bind {
                target,
                value_insts,
                ..
            } => {
                let _ = target;
                for inst in value_insts {
                    scan_inst(max, inst);
                }
            }
            HirStmt::If {
                cond,
                then_region,
                else_region,
                ..
            } => {
                scan_operand(max, *cond);
                scan_region(max, then_region);
                scan_region(max, else_region);
            }
            HirStmt::While { cond, body, .. } => {
                scan_operand(max, *cond);
                scan_region(max, body);
            }
            HirStmt::For {
                pattern: _,
                iter,
                body,
                ..
            } => {
                scan_operand(max, *iter);
                scan_region(max, body);
            }
            HirStmt::ForRange {
                target,
                start,
                stop,
                step,
                body,
                ..
            } => {
                let _ = target;
                scan_operand(max, *start);
                scan_operand(max, *stop);
                if let Some(step) = step {
                    scan_operand(max, *step);
                }
                scan_region(max, body);
            }
            HirStmt::ForEnumerate {
                bind,
                iter,
                body,
                ..
            } => {
                let _ = bind;
                scan_operand(max, *iter);
                scan_region(max, body);
            }
            HirStmt::Match {
                scrutinee,
                arms,
                ..
            } => {
                scan_operand(max, *scrutinee);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        scan_operand(max, guard.value);
                        scan_region(max, &guard.region);
                    }
                    if let Some(result) = arm.result {
                        scan_operand(max, result);
                    }
                    scan_region(max, &arm.body);
                }
            }
            HirStmt::Try {
                try_region,
                catch_binding,
                catch_region,
                finally_region,
                ..
            } => {
                let _ = catch_binding;
                scan_region(max, try_region);
                if let Some(region) = catch_region {
                    scan_region(max, region);
                }
                if let Some(region) = finally_region {
                    scan_region(max, region);
                }
            }
            HirStmt::Return { value: Some(value), .. } => scan_operand(max, *value),
            HirStmt::ReplResult { value, .. } => scan_operand(max, *value),
            HirStmt::Return { value: None, .. }
            | HirStmt::Break { .. }
            | HirStmt::Continue { .. } => {}
            HirStmt::Throw { value, .. } => scan_operand(max, *value),
            HirStmt::Cleanup(_) => {}
            HirStmt::InlineRegion { body, .. } => scan_region(max, body),
        }
    }
}

pub(super) fn hir_stmt_source_line(stmt: &HirStmt) -> Option<Line> {
    match stmt {
        HirStmt::Inst(inst) => Some(inst.line),
        HirStmt::Bind { line, .. }
        | HirStmt::If { line, .. }
        | HirStmt::While { line, .. }
        | HirStmt::For { line, .. }
        | HirStmt::ForRange { line, .. }
        | HirStmt::ForEnumerate { line, .. }
        | HirStmt::Match { line, .. }
        | HirStmt::Try { line, .. }
        | HirStmt::Return { line, .. }
        | HirStmt::ReplResult { line, .. }
        | HirStmt::Break { line }
        | HirStmt::Continue { line }
        | HirStmt::Throw { line, .. } => Some(*line),
        HirStmt::Cleanup(_) | HirStmt::InlineRegion { .. } => None,
    }
}

pub(super) fn max_hir_value_id(hir: &HirFunction) -> Option<ValueId> {
    let mut max = hir.value_classes.keys().copied().max();
    scan_region(&mut max, &hir.body);
    max
}
