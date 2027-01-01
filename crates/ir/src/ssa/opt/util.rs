//! Shared operand traversal/substitution helpers for SSA optimization passes.
//!
//! These mirror the verifier's operand traversal exactly (including place
//! index segments, slice bounds, format parts, construct heads, and pattern
//! table references). Pattern table entries are treated as immutable
//! metadata: passes only rewrite instruction and terminator operands.

use super::super::{CFunction, InstKind, Terminator};
use super::super::super::*;
use levitas_core::value::Value;
use std::collections::{HashMap, HashSet};

/// Visit every value operand of an SSA instruction (excluding pattern table
/// operands, which are consulted separately by the verifier).
pub(crate) fn visit_inst_operands(kind: &InstKind, mut visit: impl FnMut(Operand)) {
    match kind {
        InstKind::Const(_)
        | InstKind::ParamBound(_)
        | InstKind::LoadSlot(_)
        | InstKind::MakeClosure(_)
        | InstKind::Safepoint
        | InstKind::SafepointWaived
        | InstKind::CleanupPoint(_)
        | InstKind::ClearRange { .. }
        | InstKind::IterNext { .. }
        | InstKind::Raise { .. }
        | InstKind::LoadUndefined(_) => {}

        InstKind::Clone(value)
        | InstKind::Truthy(value)
        | InstKind::Guard(value)
        | InstKind::CheckConstructHead(value)
        | InstKind::ValidateMapKey(value)
        | InstKind::ValidateEnumerate(value) => visit(*value),
        InstKind::Drop(value) => visit(*value),
        InstKind::StoreSlot { value, .. } => visit(*value),
        InstKind::Unary { value, .. } => visit(*value),
        InstKind::Binary { lhs, rhs, .. } => {
            visit(*lhs);
            visit(*rhs);
        }
        InstKind::Index { base, key } => {
            visit(*base);
            visit(*key);
        }
        InstKind::GetAttr { base, .. } => visit(*base),
        InstKind::Slice { base, bounds } => {
            visit(*base);
            visit_slice_operands(bounds, &mut visit);
        }
        InstKind::Format(parts) => visit_format_operands(parts, &mut visit),
        InstKind::MakeList(elems) => {
            for elem in elems {
                visit(*elem);
            }
        }
        InstKind::MakeMap(pairs) => {
            for &(key, value) in pairs {
                visit(key);
                visit(value);
            }
        }
        InstKind::PrepareConstructHead { head, .. } => visit(*head),
        InstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(operand) => visit(*operand),
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    visit(*head);
                    visit(*variant_selected);
                }
            }
            for &(_, value) in fields {
                visit(value);
            }
        }
        InstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            visit(*callee);
            for arg in args {
                visit(*arg);
            }
            for &(_, value) in kwargs {
                visit(value);
            }
        }
        InstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(operand) => visit(*operand),
                MethodReceiver::Place(place) => visit_place_operands(place, &mut visit),
            }
            for arg in args {
                visit(*arg);
            }
            for &(_, value) in kwargs {
                visit(value);
            }
        }
        InstKind::AssignPlace { place, value, .. } => {
            visit_place_operands(place, &mut visit);
            visit(*value);
        }
        InstKind::TestPattern { value, .. } | InstKind::BindPattern { value, .. } => visit(*value),
        InstKind::ResolveVariantHead { head, .. } => visit(*head),
        InstKind::NoMatch(value) => visit(*value),
        InstKind::RangePrepare { start, stop, step } => {
            visit(*start);
            visit(*stop);
            if let Some(operand) = step {
                visit(*operand);
            }
        }
        InstKind::RangeNext { state } => visit(*state),
        InstKind::IterPrepare { iter, .. } => visit(*iter),
        InstKind::Throw(value) => visit(*value),
    }
}

fn visit_place_operands(place: &Place, visit: &mut impl FnMut(Operand)) {
    for segment in &place.segments {
        if let PlaceSegment::Index(operand) = segment {
            visit(*operand);
        }
    }
}

fn visit_slice_operands(bounds: &SliceBounds, visit: &mut impl FnMut(Operand)) {
    for operand in [bounds.start, bounds.stop, bounds.step].into_iter().flatten() {
        visit(operand);
    }
}

fn visit_format_operands(parts: &[FormatPart], visit: &mut impl FnMut(Operand)) {
    for part in parts {
        if let FormatPart::Value(operand) = part {
            visit(*operand);
        }
    }
}

/// Visit every operand contained in a pattern descriptor (its resolved head
/// and nested fields). Bind targets are slots, not SSA operands.
pub(crate) fn visit_pattern_operands(pattern: &Pattern, visit: &mut impl FnMut(Operand)) {
    match pattern {
        Pattern::List(items) => {
            for item in items {
                visit_pattern_operands(item, visit);
            }
        }
        Pattern::Variant {
            fields,
            resolved_head,
            ..
        } => {
            if let Some(operand) = resolved_head {
                visit(*operand);
            }
            for (_, field) in fields {
                visit_pattern_operands(field, visit);
            }
        }
        _ => {}
    }
}

/// Visit the pattern table operands referenced by an instruction (matching
/// the verifier's pattern-use traversal).
pub(crate) fn visit_inst_pattern_operands(
    kind: &InstKind,
    patterns: &[Pattern],
    mut visit: impl FnMut(Operand),
) {
    let pattern_id = match kind {
        InstKind::TestPattern { pattern, .. } | InstKind::BindPattern { pattern, .. } => *pattern,
        _ => return,
    };
    if let Some(pattern) = patterns.get(pattern_id.index()) {
        visit_pattern_operands(pattern, &mut visit);
    }
}

/// Visit every operand of a terminator.
pub(crate) fn visit_terminator_operands(term: &Terminator, mut visit: impl FnMut(Operand)) {
    match term {
        Terminator::Jump(_, args) => {
            for arg in args {
                visit(*arg);
            }
        }
        Terminator::Branch {
            cond,
            then_target,
            else_target,
        } => {
            visit(*cond);
            for arg in &then_target.1 {
                visit(*arg);
            }
            for arg in &else_target.1 {
                visit(*arg);
            }
        }
        Terminator::Switch {
            scrutinee,
            cases,
            default,
        } => {
            visit(*scrutinee);
            for case in cases {
                visit(case.value);
                for &arg in &case.args {
                    visit(arg);
                }
            }
            for &arg in &default.1 {
                visit(arg);
            }
        }
        Terminator::Return(Some(value)) => visit(*value),
        Terminator::Return(None) | Terminator::Flow { .. } | Terminator::Unreachable => {}
        Terminator::Throw { value, .. } => visit(*value),
        Terminator::Await { task, .. } => visit(*task),
    }
}

fn map_place_operands(place: &mut Place, map: &mut impl FnMut(Operand) -> Operand) {
    for segment in &mut place.segments {
        if let PlaceSegment::Index(operand) = segment {
            *operand = map(*operand);
        }
    }
}

fn map_slice_operands(bounds: &mut SliceBounds, map: &mut impl FnMut(Operand) -> Operand) {
    if let Some(operand) = bounds.start.as_mut() {
        *operand = map(*operand);
    }
    if let Some(operand) = bounds.stop.as_mut() {
        *operand = map(*operand);
    }
    if let Some(operand) = bounds.step.as_mut() {
        *operand = map(*operand);
    }
}

fn map_format_operands(parts: &mut [FormatPart], map: &mut impl FnMut(Operand) -> Operand) {
    for part in parts {
        if let FormatPart::Value(operand) = part {
            *operand = map(*operand);
        }
    }
}

/// Rewrite every instruction operand with `map`, preserving structure.
pub(crate) fn map_inst_operands(
    kind: &mut InstKind,
    mut map: impl FnMut(Operand) -> Operand,
) {
    match kind {
        InstKind::Const(_)
        | InstKind::ParamBound(_)
        | InstKind::LoadSlot(_)
        | InstKind::MakeClosure(_)
        | InstKind::Safepoint
        | InstKind::SafepointWaived
        | InstKind::CleanupPoint(_)
        | InstKind::ClearRange { .. }
        | InstKind::IterNext { .. }
        | InstKind::Raise { .. }
        | InstKind::LoadUndefined(_) => {}

        InstKind::Clone(value)
        | InstKind::Truthy(value)
        | InstKind::Guard(value)
        | InstKind::CheckConstructHead(value)
        | InstKind::ValidateMapKey(value)
        | InstKind::ValidateEnumerate(value) => *value = map(*value),
        InstKind::Drop(value) => *value = map(*value),
        InstKind::StoreSlot { value, .. } => *value = map(*value),
        InstKind::Unary { value, .. } => *value = map(*value),
        InstKind::Binary { lhs, rhs, .. } => {
            *lhs = map(*lhs);
            *rhs = map(*rhs);
        }
        InstKind::Index { base, key } => {
            *base = map(*base);
            *key = map(*key);
        }
        InstKind::GetAttr { base, .. } => *base = map(*base),
        InstKind::Slice { base, bounds } => {
            *base = map(*base);
            map_slice_operands(bounds, &mut map);
        }
        InstKind::Format(parts) => map_format_operands(parts, &mut map),
        InstKind::MakeList(elems) => {
            for elem in elems {
                *elem = map(*elem);
            }
        }
        InstKind::MakeMap(pairs) => {
            for (key, value) in pairs {
                *key = map(*key);
                *value = map(*value);
            }
        }
        InstKind::PrepareConstructHead { head, .. } => *head = map(*head),
        InstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(operand) => *operand = map(*operand),
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    *head = map(*head);
                    *variant_selected = map(*variant_selected);
                }
            }
            for (_, value) in fields {
                *value = map(*value);
            }
        }
        InstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            *callee = map(*callee);
            for arg in args {
                *arg = map(*arg);
            }
            for (_, value) in kwargs {
                *value = map(*value);
            }
        }
        InstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(operand) => *operand = map(*operand),
                MethodReceiver::Place(place) => map_place_operands(place, &mut map),
            }
            for arg in args {
                *arg = map(*arg);
            }
            for (_, value) in kwargs {
                *value = map(*value);
            }
        }
        InstKind::AssignPlace { place, value, .. } => {
            map_place_operands(place, &mut map);
            *value = map(*value);
        }
        InstKind::TestPattern { value, .. } | InstKind::BindPattern { value, .. } => {
            *value = map(*value)
        }
        InstKind::ResolveVariantHead { head, .. } => *head = map(*head),
        InstKind::NoMatch(value) => *value = map(*value),
        InstKind::RangePrepare { start, stop, step } => {
            *start = map(*start);
            *stop = map(*stop);
            if let Some(operand) = step {
                *operand = map(*operand);
            }
        }
        InstKind::RangeNext { state } => *state = map(*state),
        InstKind::IterPrepare { iter, .. } => *iter = map(*iter),
        InstKind::Throw(value) => *value = map(*value),
    }
}

/// Rewrite every terminator operand with `map`, preserving structure.
pub(crate) fn map_terminator_operands(
    term: &mut Terminator,
    mut map: impl FnMut(Operand) -> Operand,
) {
    match term {
        Terminator::Jump(_, args) => {
            for arg in args {
                *arg = map(*arg);
            }
        }
        Terminator::Branch {
            cond,
            then_target,
            else_target,
        } => {
            *cond = map(*cond);
            for arg in &mut then_target.1 {
                *arg = map(*arg);
            }
            for arg in &mut else_target.1 {
                *arg = map(*arg);
            }
        }
        Terminator::Switch {
            scrutinee,
            cases,
            default,
        } => {
            *scrutinee = map(*scrutinee);
            for case in cases {
                case.value = map(case.value);
                for arg in &mut case.args {
                    *arg = map(*arg);
                }
            }
            for arg in &mut default.1 {
                *arg = map(*arg);
            }
        }
        Terminator::Return(Some(value)) => *value = map(*value),
        Terminator::Return(None) | Terminator::Flow { .. } | Terminator::Unreachable => {}
        Terminator::Throw { value, .. } => *value = map(*value),
        Terminator::Await { task, .. } => *task = map(*task),
    }
}

/// Collect every value referenced by the function's pattern metadata.
/// These references are preserved as metadata and keep the referenced
/// definitions alive for DCE/rewrite safety.
pub(crate) fn pattern_referenced_values(function: &CFunction) -> HashSet<ValueId> {
    let mut set = HashSet::new();
    if function.patterns.is_empty() {
        return set;
    }
    for pattern in &function.patterns {
        visit_pattern_operands(pattern, &mut |operand| {
            if let Operand::Value(value) = operand {
                set.insert(value);
            }
        });
    }
    set
}

/// A constant operand whose value is a scalar descriptor/literal, or an SSA
/// value whose ownership class is `Scalar`. `Owned`, `Unknown`, and
/// `SharedHandle` values (and constants holding owned/shared data) are never
/// treated as freely propagatable/copyable here.
pub(crate) fn operand_is_non_linear(function: &CFunction, operand: Operand) -> bool {
    match operand {
        Operand::Const(id) => function
            .constants
            .get(id.index())
            .is_some_and(constant_is_scalar_like),
        Operand::Value(value) => function.value_class(value) == Some(ValueClass::Scalar),
    }
}

fn constant_is_scalar_like(value: &Value) -> bool {
    matches!(
        value,
        Value::None
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Builtin(_)
            | Value::BuiltinRef(_)
            | Value::EnumType(_)
            | Value::RecordType(_)
    )
}

/// True when every instruction and pattern operand is non-linear.
pub(crate) fn inst_operands_all_non_linear(function: &CFunction, kind: &InstKind) -> bool {
    let mut all = true;
    visit_inst_operands(kind, |operand| {
        if !operand_is_non_linear(function, operand) {
            all = false;
        }
    });
    visit_inst_pattern_operands(kind, &function.patterns, |operand| {
        if !operand_is_non_linear(function, operand) {
            all = false;
        }
    });
    all
}

/// Substitute one SSA value operand without allocating a replacement map.
/// Pattern table metadata is intentionally left untouched.
pub(crate) fn substitute_single_operand(
    function: &mut CFunction,
    from: ValueId,
    to: Operand,
) -> usize {
    let from_operand = Operand::Value(from);
    let mut rewritten = 0usize;
    for block in &mut function.blocks {
        for inst in &mut block.insts {
            map_inst_operands(&mut inst.kind, |operand| {
                if operand == from_operand {
                    rewritten += 1;
                    to
                } else {
                    operand
                }
            });
        }
        map_terminator_operands(&mut block.term, |operand| {
            if operand == from_operand {
                rewritten += 1;
                to
            } else {
                operand
            }
        });
    }
    rewritten
}

/// Flatten replacement chains so every key maps directly to its terminal
/// operand. Intermediate nodes are memoized so long chains collapse in linear
/// work. Entries whose chains enter a cycle (including self-maps and tails
/// leading into a cycle) are omitted: there is no terminal value to rewrite
/// them to, and redirecting a use to another key in the same map would leave
/// it referencing a definition the caller may delete.
pub(crate) fn canonical_replacements(
    replacements: &HashMap<ValueId, Operand>,
) -> HashMap<ValueId, Operand> {
    let mut canonical: HashMap<ValueId, Operand> = HashMap::with_capacity(replacements.len());
    let mut cyclic: HashSet<ValueId> = HashSet::new();
    for &start in replacements.keys() {
        if canonical.contains_key(&start) || cyclic.contains(&start) {
            continue;
        }
        let mut path: Vec<ValueId> = Vec::new();
        let mut seen: HashSet<ValueId> = HashSet::new();
        let mut current = Operand::Value(start);
        let terminal = loop {
            match current {
                Operand::Const(_) => break Some(current),
                Operand::Value(value) => {
                    if let Some(&resolved) = canonical.get(&value) {
                        break Some(resolved);
                    }
                    if cyclic.contains(&value) || !seen.insert(value) {
                        break None;
                    }
                    let Some(&next) = replacements.get(&value) else {
                        break Some(Operand::Value(value));
                    };
                    path.push(value);
                    current = next;
                }
            }
        };
        match terminal {
            Some(target) => {
                for visited in path {
                    canonical.insert(visited, target);
                }
            }
            None => {
                for visited in path {
                    cyclic.insert(visited);
                }
                cyclic.insert(start);
            }
        }
    }
    canonical
}

fn replacements_have_chains(replacements: &HashMap<ValueId, Operand>) -> bool {
    replacements.values().any(|operand| {
        matches!(operand, Operand::Value(value) if replacements.contains_key(value))
    })
}

/// Substitute value operands according to `replacements`, visiting every
/// instruction in every block and every terminator. Pattern table metadata is
/// intentionally left untouched. Replacement chains are flattened transitively
/// before rewriting so every use targets the final operand. Returns the number
/// of rewritten operands.
pub(crate) fn substitute_operands(
    function: &mut CFunction,
    replacements: &HashMap<ValueId, Operand>,
) -> usize {
    if replacements.is_empty() {
        return 0;
    }
    let canonical;
    let replacements = if replacements_have_chains(replacements) {
        canonical = canonical_replacements(replacements);
        &canonical
    } else {
        replacements
    };
    let mut rewritten = 0usize;
    for block in &mut function.blocks {
        for inst in &mut block.insts {
            map_inst_operands(&mut inst.kind, |operand| {
                if let Operand::Value(value) = operand {
                    if let Some(replacement) = replacements.get(&value) {
                        rewritten += 1;
                        return *replacement;
                    }
                }
                operand
            });
        }
        map_terminator_operands(&mut block.term, |operand| {
            if let Operand::Value(value) = operand {
                if let Some(replacement) = replacements.get(&value) {
                    rewritten += 1;
                    return *replacement;
                }
            }
            operand
        });
    }
    rewritten
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use crate::ssa::{BlockId, InstKind, Terminator};
    use crate::{ConstId, Operand, ValueId};
    use std::collections::HashMap;

    #[test]
    fn substitute_operands_flattens_transitive_replacement_chains() {
        let mut replacements = HashMap::new();
        replacements.insert(ValueId(0), Operand::Value(ValueId(1)));
        replacements.insert(ValueId(1), Operand::Const(ConstId(0)));

        let mut f = test_function(vec![]);
        f.entry = BlockId(0);
        f.blocks = vec![test_block(
            vec![],
            vec![test_inst(
                InstKind::Truthy(Operand::Value(ValueId(0))),
                vec![ValueId(2)],
                1,
            )],
            Terminator::Return(Some(Operand::Value(ValueId(1)))),
        )];
        assert_eq!(substitute_operands(&mut f, &replacements), 2);
        assert_eq!(
            f.blocks[0].insts[0].kind,
            InstKind::Truthy(Operand::Const(ConstId(0)))
        );
        assert_eq!(
            f.blocks[0].term,
            Terminator::Return(Some(Operand::Const(ConstId(0))))
        );
    }

    #[test]
    fn canonical_replacements_flattens_long_chains() {
        let mut replacements = HashMap::new();
        for value in 0..100u32 {
            let target = if value == 99 {
                Operand::Const(ConstId(0))
            } else {
                Operand::Value(ValueId(value + 1))
            };
            replacements.insert(ValueId(value), target);
        }
        let canonical = canonical_replacements(&replacements);
        for value in 0..100u32 {
            assert_eq!(
                canonical.get(&ValueId(value)),
                Some(&Operand::Const(ConstId(0)))
            );
        }
    }

    #[test]
    fn canonical_replacements_omits_self_map_and_tail_into_cycle() {
        let mut replacements = HashMap::new();
        // Acyclic chain: 1 -> 2 -> const.
        replacements.insert(ValueId(1), Operand::Value(ValueId(2)));
        replacements.insert(ValueId(2), Operand::Const(ConstId(0)));
        // Self-map: 10 -> 10.
        replacements.insert(ValueId(10), Operand::Value(ValueId(10)));
        // Tail into cycle: 11 -> 12 -> 13 -> 12.
        replacements.insert(ValueId(11), Operand::Value(ValueId(12)));
        replacements.insert(ValueId(12), Operand::Value(ValueId(13)));
        replacements.insert(ValueId(13), Operand::Value(ValueId(12)));
        // Another tail into the same cycle.
        replacements.insert(ValueId(14), Operand::Value(ValueId(12)));

        let canonical = canonical_replacements(&replacements);
        assert_eq!(
            canonical.get(&ValueId(1)),
            Some(&Operand::Const(ConstId(0)))
        );
        assert_eq!(
            canonical.get(&ValueId(2)),
            Some(&Operand::Const(ConstId(0)))
        );
        for cyclic in [10u32, 11, 12, 13, 14] {
            assert!(
                !canonical.contains_key(&ValueId(cyclic)),
                "cyclic entry {cyclic} must not be canonicalized"
            );
        }
        assert!(canonical.values().all(|operand| match operand {
            Operand::Const(_) => true,
            Operand::Value(value) => !replacements.contains_key(value),
        }));

        let mut f = test_function(vec![]);
        f.entry = BlockId(0);
        f.blocks = vec![test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::Truthy(Operand::Value(ValueId(1))),
                    vec![ValueId(20)],
                    1,
                ),
                test_inst(
                    InstKind::Truthy(Operand::Value(ValueId(10))),
                    vec![ValueId(21)],
                    2,
                ),
                test_inst(
                    InstKind::Truthy(Operand::Value(ValueId(11))),
                    vec![ValueId(22)],
                    3,
                ),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(2)))),
        )];
        assert_eq!(substitute_operands(&mut f, &replacements), 2);
        assert_eq!(
            f.blocks[0].insts[0].kind,
            InstKind::Truthy(Operand::Const(ConstId(0)))
        );
        assert_eq!(
            f.blocks[0].insts[1].kind,
            InstKind::Truthy(Operand::Value(ValueId(10)))
        );
        assert_eq!(
            f.blocks[0].insts[2].kind,
            InstKind::Truthy(Operand::Value(ValueId(11)))
        );
        assert_eq!(
            f.blocks[0].term,
            Terminator::Return(Some(Operand::Const(ConstId(0))))
        );
    }
}