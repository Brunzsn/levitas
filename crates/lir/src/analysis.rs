//! Pre-lowering SSA analysis helpers.
//!
//! Operand traversal, liveness and initialized-local dataflow, scalar-local
//! inference, deterministic block layout, and SSA-pattern conversion. These
//! are pure analyses over `CFunction`; lowering consumes their results to
//! lay out the frame and emit LIR.

use super::*;
use levitas_core::value::Value;
use levitas_ir::ssa::{Block, CFunction, Inst, InstKind, Terminator};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

// ---- operand traversal helpers ---------------------------------------------

pub(crate) fn visit_pattern_operands(pattern: &Pattern, visit: &mut impl FnMut(Operand)) {
    match pattern {
        Pattern::Wildcard
        | Pattern::Bind(_)
        | Pattern::TypedBind { .. }
        | Pattern::TypeTest(_)
        | Pattern::Literal(_) => {}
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
    }
}

pub(crate) fn visit_pattern_id_operands(
    kind: &InstKind,
    patterns: &[Pattern],
    visit: &mut impl FnMut(Operand),
) {
    let id = match kind {
        InstKind::TestPattern { pattern, .. } | InstKind::BindPattern { pattern, .. } => *pattern,
        _ => return,
    };
    if let Some(pattern) = patterns.get(id.index()) {
        visit_pattern_operands(pattern, visit);
    }
}

pub(crate) fn visit_place_operands(place: &Place, visit: &mut impl FnMut(Operand)) {
    for segment in &place.segments {
        if let PlaceSegment::Index(operand) = segment {
            visit(*operand);
        }
    }
}

pub(crate) fn visit_slice_operands(bounds: &SliceBounds, visit: &mut impl FnMut(Operand)) {
    for operand in [bounds.start, bounds.stop, bounds.step]
        .into_iter()
        .flatten()
    {
        visit(operand);
    }
}

pub(crate) fn visit_inst_operands(kind: &InstKind, visit: &mut impl FnMut(Operand)) {
    match kind {
        InstKind::Const(_)
        | InstKind::ParamBound(_)
        | InstKind::LoadSlot(_)
        | InstKind::MakeClosure(_)
        | InstKind::IterNext { .. }
        | InstKind::CleanupPoint(_)
        | InstKind::ClearRange { .. }
        | InstKind::Raise { .. }
        | InstKind::LoadUndefined(_)
        | InstKind::Safepoint
        | InstKind::SafepointWaived => {}
        InstKind::Clone(value)
        | InstKind::Truthy(value)
        | InstKind::Guard(value)
        | InstKind::CheckConstructHead(value)
        | InstKind::ValidateMapKey(value)
        | InstKind::ValidateEnumerate(value)
        | InstKind::TestPattern { value, .. }
        | InstKind::ResolveVariantHead { head: value, .. }
        | InstKind::NoMatch(value) => visit(*value),
        InstKind::Drop(value)
        | InstKind::StoreSlot { value, .. }
        | InstKind::BindPattern { value, .. }
        | InstKind::RangeNext { state: value } => visit(*value),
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
            visit_slice_operands(bounds, visit);
        }
        InstKind::Format(parts) => {
            for part in parts {
                if let FormatPart::Value(operand) = part {
                    visit(*operand);
                }
            }
        }
        InstKind::MakeList(elems) => {
            for elem in elems {
                visit(*elem);
            }
        }
        InstKind::MakeMap(pairs) => {
            for (key, value) in pairs {
                visit(*key);
                visit(*value);
            }
        }
        InstKind::PrepareConstructHead { head, .. } => visit(*head),
        InstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(value) => visit(*value),
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    visit(*head);
                    visit(*variant_selected);
                }
            }
            for (_, value) in fields {
                visit(*value);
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
            for (_, value) in kwargs {
                visit(*value);
            }
        }
        InstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(value) => visit(*value),
                MethodReceiver::Place(place) => visit_place_operands(place, visit),
            }
            for arg in args {
                visit(*arg);
            }
            for (_, value) in kwargs {
                visit(*value);
            }
        }
        InstKind::AssignPlace { place, value, .. } => {
            visit_place_operands(place, visit);
            visit(*value);
        }
        InstKind::RangePrepare { start, stop, step } => {
            visit(*start);
            visit(*stop);
            if let Some(step) = step {
                visit(*step);
            }
        }
        InstKind::IterPrepare { iter, .. } => visit(*iter),
        InstKind::Throw(value) => visit(*value),
    }
}

pub(crate) fn visit_terminator_operands(term: &Terminator, visit: &mut impl FnMut(Operand)) {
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
                for arg in &case.args {
                    visit(*arg);
                }
            }
            for arg in &default.1 {
                visit(*arg);
            }
        }
        Terminator::Return(Some(value)) => visit(*value),
        Terminator::Return(None) | Terminator::Flow { .. } | Terminator::Unreachable => {}
        Terminator::Throw { value, .. } => visit(*value),
        Terminator::Await { task, .. } => visit(*task),
    }
}

/// Deterministic trace layout: start at entry and prefer a block's
/// unconditional target / branch-then target as the next contiguous block so
/// jumps can fall through. Remaining successors stay queued and unplaced
/// blocks are appended in original SSA order.
pub(crate) fn layout_block_order(blocks: &[Block], entry: BlockId) -> Vec<BlockId> {
    let n = blocks.len();
    let mut placed = vec![false; n];
    let mut order = Vec::with_capacity(n);
    let mut queue: VecDeque<BlockId> = VecDeque::new();
    if entry.index() < n {
        queue.push_back(entry);
    }
    while let Some(id) = queue.pop_front() {
        if id.index() >= n || placed[id.index()] {
            continue;
        }
        placed[id.index()] = true;
        order.push(id);
        let block = &blocks[id.index()];
        match &block.term {
            Terminator::Jump(target, _) => {
                if target.index() < n && !placed[target.index()] {
                    queue.push_front(*target);
                }
            }
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                if else_target.0.index() < n && !placed[else_target.0.index()] {
                    queue.push_back(else_target.0);
                }
                if then_target.0.index() < n && !placed[then_target.0.index()] {
                    queue.push_front(then_target.0);
                }
            }
            Terminator::Switch { cases, default, .. } => {
                for case in cases {
                    if case.target.index() < n && !placed[case.target.index()] {
                        queue.push_back(case.target);
                    }
                }
                if default.0.index() < n && !placed[default.0.index()] {
                    queue.push_front(default.0);
                }
            }
            Terminator::Await { resume, .. } => {
                if resume.0.index() < n && !placed[resume.0.index()] {
                    queue.push_front(resume.0);
                }
            }
            _ => {}
        }
    }
    for (index, was_placed) in placed.iter().enumerate() {
        if !was_placed {
            order.push(BlockId(index as u32));
        }
    }
    order
}

#[inline]
pub(crate) fn bitset_set(bits: &mut [u64], index: u16) {
    let index = index as usize;
    if index / 64 < bits.len() {
        bits[index / 64] |= 1u64 << (index % 64);
    }
}

#[inline]
pub(crate) fn bitset_has(bits: &[u64], index: u16) -> bool {
    let index = index as usize;
    bits.get(index / 64)
        .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
}

pub(crate) fn lower_const_is_scalar(value: &Value) -> bool {
    matches!(
        value,
        Value::Number(_)
            | Value::Bool(_)
            | Value::None
            | Value::Builtin(_)
            | Value::BuiltinRef(_)
            | Value::EnumType(_)
            | Value::RecordType(_)
    )
}

pub(crate) fn lower_operand_is_scalar(function: &CFunction, operand: Operand) -> bool {
    match operand {
        Operand::Const(id) => function
            .constants
            .get(id.index())
            .is_some_and(lower_const_is_scalar),
        Operand::Value(value) => function.value_class(value) == Some(ValueClass::Scalar),
    }
}

/// Local frame slots whose every store/load is statically scalar. Used only
/// as a peephole proof that a scalar-guaranteeing operation consumed a Number
/// operand (so a following temp clear is a no-op).
pub(crate) fn infer_scalar_local_registers(function: &CFunction) -> HashSet<Register> {
    let n = function.locals.len();
    let mut ok = vec![true; n];
    let mut has_store = vec![false; n];
    for param in &function.param_decls {
        if let Some(flag) = ok.get_mut(param.local.index()) {
            *flag = false;
        }
    }
    if let Some(self_slot) = infer_self_slot(function) {
        if let Some(flag) = ok.get_mut(self_slot.index()) {
            *flag = false;
        }
    }
    for local in &function.captured_locals {
        if let Some(flag) = ok.get_mut(local.index()) {
            *flag = false;
        }
    }
    for (index, decl) in function.locals.iter().enumerate() {
        if decl.name.starts_with('<') {
            ok[index] = false;
        }
    }
    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::StoreSlot {
                    slot: SlotRef::Local(local),
                    value,
                } => {
                    if local.index() >= n {
                        continue;
                    }
                    has_store[local.index()] = true;
                    if !lower_operand_is_scalar(function, *value) {
                        ok[local.index()] = false;
                    }
                }
                InstKind::LoadSlot(SlotRef::Local(local)) => {
                    if local.index() >= n {
                        continue;
                    }
                    for &result in &inst.results {
                        if function.value_class(result) != Some(ValueClass::Scalar) {
                            ok[local.index()] = false;
                        }
                    }
                }
                InstKind::AssignPlace { place, value, op } => {
                    if let SlotRef::Local(local) = place.root {
                        if local.index() < n {
                            if place.segments.is_empty()
                                && op.is_none()
                                && lower_operand_is_scalar(function, *value)
                            {
                                has_store[local.index()] = true;
                            } else {
                                ok[local.index()] = false;
                            }
                        }
                    }
                }
                InstKind::MethodCall {
                    receiver: MethodReceiver::Place(place),
                    ..
                } => {
                    if let SlotRef::Local(local) = place.root {
                        if let Some(flag) = ok.get_mut(local.index()) {
                            *flag = false;
                        }
                    }
                }
                InstKind::IterPrepare { slot, .. } | InstKind::IterNext { slot } => {
                    if let Some(flag) = ok.get_mut(slot.index()) {
                        *flag = false;
                    }
                }
                InstKind::TestPattern { pattern, .. } | InstKind::BindPattern { pattern, .. } => {
                    if let Some(pattern) = function.patterns.get(pattern.index()) {
                        let mut bound = Vec::new();
                        collect_pattern_bound_locals(pattern, &mut |local| bound.push(local));
                        if let Pattern::Variant {
                            root: PatternHeadRoot::Slot(SlotRef::Local(local)),
                            ..
                        } = pattern
                        {
                            bound.push(local.0);
                        }
                        for local in bound {
                            if let Some(flag) = ok.get_mut(local as usize) {
                                *flag = false;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    (0..n)
        .filter(|&index| ok[index] && has_store[index])
        .map(|index| index as Register)
        .collect()
}

pub(crate) fn collect_pattern_bound_locals(pattern: &Pattern, out: &mut impl FnMut(u16)) {
    match pattern {
        Pattern::Bind(ValueTarget::Local(local)) => out(local.0),
        Pattern::List(items) => {
            for item in items {
                collect_pattern_bound_locals(item, out);
            }
        }
        Pattern::Variant { fields, .. } => {
            for (_, field) in fields {
                collect_pattern_bound_locals(field, out);
            }
        }
        _ => {}
    }
}

pub(crate) fn for_each_ssa_inst_def_local(
    inst: &Inst,
    function: &CFunction,
    mut out: impl FnMut(u16),
) {
    match &inst.kind {
        InstKind::StoreSlot {
            slot: SlotRef::Local(local),
            ..
        } => out(local.0),
        InstKind::AssignPlace { place, .. } => {
            if let SlotRef::Local(local) = place.root {
                out(local.0);
            }
        }
        InstKind::BindPattern { pattern, .. } => {
            if let Some(pattern) = function.patterns.get(pattern.index()) {
                collect_pattern_bound_locals(pattern, &mut out);
            }
        }
        _ => {}
    }
}

/// Must-initialized local-slot analysis over the SSA CFG, stored as a flat
/// bitset matrix (one u64 word group per block; the returned buffer has
/// three matrix regions for in/out/scratch work). Used only to gate load
/// forwarding: a LoadLocal proved initialized by this analysis cannot raise
/// the uninitialized-local diagnostic, so rewriting its single use to read
/// the local register directly preserves exact error semantics.
pub(crate) fn write_entry_initialized(slice: &mut [u64], function: &CFunction) {
    slice.fill(0);
    if let Some(self_slot) = infer_self_slot(function) {
        bitset_set(slice, self_slot.0);
    }
    for param in &function.param_decls {
        if !param.has_default && param.local.index() < function.locals.len() {
            bitset_set(slice, param.local.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn intersect_edge_state(
    dst: &mut [u64],
    in_states: &[u64],
    out_states: &[u64],
    from: usize,
    to: usize,
    is_error: bool,
    entry: usize,
    n: usize,
    words: usize,
) {
    if to == entry || to >= n {
        return;
    }
    let src = if is_error {
        &in_states[from * words..(from + 1) * words]
    } else {
        &out_states[from * words..(from + 1) * words]
    };
    let dst = &mut dst[to * words..(to + 1) * words];
    for word in 0..words {
        dst[word] &= src[word];
    }
}

pub(crate) fn compute_block_initialized_locals(function: &CFunction, words: usize) -> Vec<u64> {
    let n = function.blocks.len();
    if n == 0 {
        return Vec::new();
    }
    let matrix = n * words;
    let all_bits = u64::MAX;
    let mut states = vec![all_bits; 3 * matrix];
    let entry = function.entry.index();
    let entry_params: &[ValueId] = function
        .blocks
        .get(entry)
        .map(|block| block.params.as_slice())
        .unwrap_or(&[]);
    {
        let (in_states, rest) = states.split_at_mut(matrix);
        let (out_states, new_in) = rest.split_at_mut(matrix);
        if entry < n {
            write_entry_initialized(
                &mut in_states[entry * words..(entry + 1) * words],
                function,
            );
        }
        loop {
            out_states.copy_from_slice(in_states);
            for bi in 0..n {
                let state = &mut out_states[bi * words..(bi + 1) * words];
                for inst in &function.blocks[bi].insts {
                    let entry_param_store = bi == entry
                        && matches!(
                            &inst.kind,
                            InstKind::StoreSlot {
                                slot: SlotRef::Local(_),
                                value: Operand::Value(v),
                            } if entry_params.contains(v)
                        );
                    if entry_param_store {
                        continue;
                    }
                    for_each_ssa_inst_def_local(inst, function, |local| {
                        bitset_set(state, local);
                    });
                }
            }
            new_in.fill(all_bits);
            if entry < n {
                write_entry_initialized(
                    &mut new_in[entry * words..(entry + 1) * words],
                    function,
                );
            }
            for (bi, block) in function.blocks.iter().enumerate() {
                for inst in &block.insts {
                    if let Some(target) = inst.error_edge {
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            target.index(),
                            true,
                            entry,
                            n,
                            words,
                        );
                    }
                }
                match &block.term {
                    Terminator::Jump(target, _) => intersect_edge_state(
                        new_in,
                        in_states,
                        out_states,
                        bi,
                        target.index(),
                        false,
                        entry,
                        n,
                        words,
                    ),
                    Terminator::Branch {
                        then_target,
                        else_target,
                        ..
                    } => {
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            then_target.0.index(),
                            false,
                            entry,
                            n,
                            words,
                        );
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            else_target.0.index(),
                            false,
                            entry,
                            n,
                            words,
                        );
                    }
                    Terminator::Switch { cases, default, .. } => {
                        for case in cases {
                            intersect_edge_state(
                                new_in,
                                in_states,
                                out_states,
                                bi,
                                case.target.index(),
                                false,
                                entry,
                                n,
                                words,
                            );
                        }
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            default.0.index(),
                            false,
                            entry,
                            n,
                            words,
                        );
                    }
                    Terminator::Await {
                        resume, error_edge, ..
                    } => {
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            resume.0.index(),
                            false,
                            entry,
                            n,
                            words,
                        );
                        if let Some(target) = error_edge {
                            intersect_edge_state(
                                new_in,
                                in_states,
                                out_states,
                                bi,
                                target.index(),
                                true,
                                entry,
                                n,
                                words,
                            );
                        }
                    }
                    Terminator::Return(_)
                    | Terminator::Flow { .. }
                    | Terminator::Throw { .. }
                    | Terminator::Unreachable => {}
                }
            }
            if new_in == in_states {
                break;
            }
            in_states.copy_from_slice(new_in);
        }
    }
    states
}

pub(crate) fn convert_pattern(
    pattern: &Pattern,
    value_regs: &HashMap<ValueId, Register>,
) -> Result<PatternDesc, LowerError> {
    Ok(match pattern {
        Pattern::Wildcard => PatternDesc::Wildcard,
        Pattern::Bind(target) => PatternDesc::Bind(LirBindingTarget::from_value_target(*target)),
        Pattern::TypedBind { target, ty } => PatternDesc::TypedBind {
            target: LirBindingTarget::from_value_target(*target),
            ty: ty.clone(),
        },
        Pattern::TypeTest(ty) => PatternDesc::TypeTest(ty.clone()),
        Pattern::Literal(id) => PatternDesc::Literal(*id),
        Pattern::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(convert_pattern(item, value_regs)?);
            }
            PatternDesc::List(out)
        }
        Pattern::Variant {
            root,
            head,
            variant,
            fields,
            resolved_head,
        } => {
            let mut out_fields = Vec::with_capacity(fields.len());
            for (name, field) in fields {
                out_fields.push((*name, convert_pattern(field, value_regs)?));
            }
            let resolved_head = match resolved_head {
                Some(Operand::Value(value)) => {
                    let reg = *value_regs
                        .get(value)
                        .ok_or(LowerError::MissingValueRegister(*value))?;
                    Some(LirValue::Reg(reg))
                }
                Some(Operand::Const(id)) => Some(LirValue::Const(*id)),
                None => None,
            };
            PatternDesc::Variant {
                root: *root,
                head: head.clone(),
                variant: *variant,
                fields: out_fields,
                resolved_head,
            }
        }
    })
}

pub(crate) fn infer_self_slot(function: &CFunction) -> Option<LocalId> {
    if !function.is_function
        || function.name.is_empty()
        || function.name == "<function>"
        || function.name == "<module>"
    {
        return None;
    }
    function
        .locals
        .first()
        .is_some_and(|local| local.name == function.name)
        .then_some(LocalId(0))
}

pub(crate) fn block_successors(function: &CFunction, block: &Block) -> Vec<usize> {
    let mut out = Vec::new();
    let mut push = |target: BlockId| {
        if target.index() < function.blocks.len() {
            out.push(target.index());
        }
    };
    match &block.term {
        Terminator::Jump(target, _) => push(*target),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            push(then_target.0);
            push(else_target.0);
        }
        Terminator::Switch { cases, default, .. } => {
            for case in cases {
                push(case.target);
            }
            push(default.0);
        }
        Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
        Terminator::Await {
            resume, error_edge, ..
        } => {
            push(resume.0);
            if let Some(target) = error_edge {
                push(*target);
            }
        }
    }
    for inst in &block.insts {
        if let Some(target) = inst.error_edge {
            push(target);
        }
    }
    out
}

pub(crate) fn compute_live_in(function: &CFunction) -> Vec<BTreeSet<ValueId>> {
    let n = function.blocks.len();
    let mut use_up: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
    let mut defs: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
    for (bi, block) in function.blocks.iter().enumerate() {
        let mut defined: BTreeSet<ValueId> = block.params.iter().copied().collect();
        let mut uses = BTreeSet::new();
        for inst in &block.insts {
            let mut record_use = |operand: Operand| {
                if let Operand::Value(value) = operand {
                    if !defined.contains(&value) {
                        uses.insert(value);
                    }
                }
            };
            visit_inst_operands(&inst.kind, &mut record_use);
            visit_pattern_id_operands(&inst.kind, &function.patterns, &mut record_use);
            defined.extend(inst.results.iter().copied());
        }
        visit_terminator_operands(&block.term, &mut |operand| {
            if let Operand::Value(value) = operand {
                if !defined.contains(&value) {
                    uses.insert(value);
                }
            }
        });
        defs[bi] = defined;
        use_up[bi] = uses;
    }
    let successors: Vec<Vec<usize>> = function
        .blocks
        .iter()
        .map(|block| block_successors(function, block))
        .collect();
    let mut live_in: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
    loop {
        let mut changed = false;
        for bi in 0..n {
            let mut live_out = BTreeSet::new();
            for &succ in &successors[bi] {
                live_out.extend(live_in[succ].iter().copied());
            }
            let mut incoming = use_up[bi].clone();
            for value in live_out {
                if !defs[bi].contains(&value) {
                    incoming.insert(value);
                }
            }
            if incoming != live_in[bi] {
                live_in[bi] = incoming;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    live_in
}
