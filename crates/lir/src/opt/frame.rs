//! Frame register compaction pass over assembled LIR functions.
//!
//! Drops unreferenced temporary frame slots and repacks the remaining temps
//! densely above the lexical locals. Every register reference, loop block,
//! watermark boundary, and metadata slot is remapped with the same monotonic
//! slot map so cleanup ranges keep covering exactly the same live registers.

use crate::*;
use std::collections::BTreeSet;

pub(crate) fn mark_compact_reg(used: &mut BTreeSet<Register>, local_count: Register, reg: Register) {
    if reg >= local_count {
        used.insert(reg);
    }
}

pub(crate) fn mark_compact_value(used: &mut BTreeSet<Register>, local_count: Register, value: &LirValue) {
    if let LirValue::Reg(reg) = value {
        mark_compact_reg(used, local_count, *reg);
    }
}

pub(crate) fn mark_compact_place(used: &mut BTreeSet<Register>, local_count: Register, place: &PlaceDesc) {
    for segment in &place.segments {
        if let PlaceSegmentDesc::Index(value) = segment {
            mark_compact_value(used, local_count, value);
        }
    }
}

pub(crate) fn mark_compact_pattern(used: &mut BTreeSet<Register>, local_count: Register, pattern: &PatternDesc) {
    match pattern {
        PatternDesc::Bind(LirBindingTarget::Register(reg)) => {
            mark_compact_reg(used, local_count, *reg);
        }
        PatternDesc::TypedBind { target: LirBindingTarget::Register(reg), .. } => {
            mark_compact_reg(used, local_count, *reg);
        }
        PatternDesc::List(items) => {
            for item in items {
                mark_compact_pattern(used, local_count, item);
            }
        }
        PatternDesc::Variant { resolved_head, fields, .. } => {
            if let Some(value) = resolved_head {
                mark_compact_value(used, local_count, value);
            }
            for (_, field) in fields {
                mark_compact_pattern(used, local_count, field);
            }
        }
        PatternDesc::Wildcard
        | PatternDesc::Bind(_)
        | PatternDesc::TypedBind { .. }
        | PatternDesc::TypeTest(_)
        | PatternDesc::Literal(_) => {}
    }
}

pub(crate) fn mark_compact_construct_head(
    used: &mut BTreeSet<Register>,
    local_count: Register,
    head: &ConstructHeadDesc,
) {
    match head {
        ConstructHeadDesc::Value(value) => mark_compact_value(used, local_count, value),
        ConstructHeadDesc::Dotted { head, variant_selected, .. } => {
            mark_compact_value(used, local_count, head);
            mark_compact_value(used, local_count, variant_selected);
        }
    }
}

/// Drop unreferenced temporary frame slots and repack the remaining temps
/// densely above the lexical locals. Every actual register reference,
/// loop block, watermark boundary, and metadata slot is remapped with the
/// same monotonic slot map so cleanup ranges keep covering exactly the same
/// live registers. Locals/parameters/self slots never move.
pub(super) fn compact_frame_registers(function: &mut LFunction) {
    let local_count = function.local_count;
    let mut used: BTreeSet<Register> = BTreeSet::new();

    for inst in &function.insts {
        if inst.op != CoreOp::ClearTemps {
            for operand in [inst.a, inst.b, inst.c] {
                if let LirOperand::Register(reg) = operand {
                    mark_compact_reg(&mut used, local_count, reg);
                }
            }
            if matches!(inst.op, CoreOp::ForPrepare | CoreOp::ForNext) {
                if let LirOperand::Register(base) = inst.a {
                    for offset in 0..4u16 {
                        if let Some(reg) = base.checked_add(offset) {
                            mark_compact_reg(&mut used, local_count, reg);
                        }
                    }
                }
            }
        }
    }
    for desc in &function.list_descs {
        for value in &desc.items {
            mark_compact_value(&mut used, local_count, value);
        }
    }
    for desc in &function.map_descs {
        for (key, value) in &desc.entries {
            mark_compact_value(&mut used, local_count, key);
            mark_compact_value(&mut used, local_count, value);
        }
    }
    for desc in &function.index_descs {
        mark_compact_value(&mut used, local_count, &desc.key);
    }
    for desc in &function.slice_descs {
        for value in [desc.start, desc.stop, desc.step].into_iter().flatten() {
            mark_compact_value(&mut used, local_count, &value);
        }
    }
    for desc in &function.format_descs {
        for part in &desc.parts {
            if let FormatPartDesc::Value(value) = part {
                mark_compact_value(&mut used, local_count, value);
            }
        }
    }
    for desc in &function.calls {
        mark_compact_value(&mut used, local_count, &desc.callee);
        for arg in &desc.args {
            mark_compact_value(&mut used, local_count, arg);
        }
        for (_, value) in &desc.kwargs {
            mark_compact_value(&mut used, local_count, value);
        }
    }
    for desc in &function.methods {
        match &desc.receiver {
            MethodReceiverDesc::Value(value) => mark_compact_value(&mut used, local_count, value),
            MethodReceiverDesc::Place(place) => mark_compact_place(&mut used, local_count, place),
        }
        for arg in &desc.args {
            mark_compact_value(&mut used, local_count, arg);
        }
        for (_, value) in &desc.kwargs {
            mark_compact_value(&mut used, local_count, value);
        }
    }
    for desc in &function.assigns {
        mark_compact_place(&mut used, local_count, &desc.place);
        mark_compact_value(&mut used, local_count, &desc.value);
    }
    for pattern in &function.patterns {
        mark_compact_pattern(&mut used, local_count, pattern);
    }
    for desc in &function.constructs {
        match desc {
            ConstructDesc::CheckHead { head } => mark_compact_value(&mut used, local_count, head),
            ConstructDesc::PrepareHead { head, variant_selected, .. } => {
                mark_compact_value(&mut used, local_count, head);
                mark_compact_reg(&mut used, local_count, *variant_selected);
            }
            ConstructDesc::Construct { head, fields } => {
                mark_compact_construct_head(&mut used, local_count, head);
                for (_, value) in fields {
                    mark_compact_value(&mut used, local_count, value);
                }
            }
        }
    }
    for target in &function.binding_targets {
        if let LirBindingTarget::Register(reg) = target {
            mark_compact_reg(&mut used, local_count, *reg);
        }
    }
    for desc in &function.for_descs {
        match desc {
            ForDesc::PrepareRange { start, stop, step } => {
                mark_compact_value(&mut used, local_count, start);
                mark_compact_value(&mut used, local_count, stop);
                if let Some(step) = step {
                    mark_compact_value(&mut used, local_count, step);
                }
            }
            ForDesc::ValidateEnumerate { source } => {
                mark_compact_value(&mut used, local_count, source);
            }
            ForDesc::IterNext { item, .. } => mark_compact_reg(&mut used, local_count, *item),
            ForDesc::RangeNext { item, next_state, .. } => {
                mark_compact_reg(&mut used, local_count, *item);
                mark_compact_reg(&mut used, local_count, *next_state);
            }
            ForDesc::PrepareIter => {}
        }
    }
    for state in &function.try_states {
        mark_compact_reg(&mut used, local_count, state.catch_register);
    }
    for meta in &function.awaits {
        mark_compact_reg(&mut used, local_count, meta.result_register);
        mark_compact_reg(&mut used, local_count, meta.task_register);
        for slot in &meta.spilled_slots {
            mark_compact_reg(&mut used, local_count, *slot);
        }
    }
    for range in &function.inline_ranges {
        if let Some(reg) = range.result_register {
            mark_compact_reg(&mut used, local_count, reg);
        }
    }

    let used_vec: Vec<Register> = used.into_iter().collect();
    let old_max = function.max_registers;
    let new_max = (local_count as u32 + used_vec.len() as u32).max(1) as Register;
    let mut map = vec![0u16; old_max as usize + 1];
    let mut used_before = 0usize;
    for old in 0..=old_max as u32 {
        let mapped = if old == 0 || old <= local_count as u32 {
            old as u16
        } else {
            while used_before < used_vec.len() && (used_vec[used_before] as u32) < old {
                used_before += 1;
            }
            local_count + used_before as u16
        };
        map[old as usize] = mapped;
    }
    let map_slot = |value: u32| -> Register {
        if value == 0 {
            0
        } else {
            map.get(value as usize).copied().unwrap_or(new_max)
        }
    };
    let map_opt = |value: Option<Register>| -> Option<Register> {
        value.map(|reg| map_slot(reg as u32))
    };

    for inst in &mut function.insts {
        if let LirOperand::Register(reg) = &mut inst.a {
            *reg = map_slot(*reg as u32);
        }
        if let LirOperand::Register(reg) = &mut inst.b {
            *reg = map_slot(*reg as u32);
        }
        if let LirOperand::Register(reg) = &mut inst.c {
            *reg = map_slot(*reg as u32);
        }
    }
    for desc in &mut function.list_descs {
        for value in &mut desc.items {
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.map_descs {
        for (key, value) in &mut desc.entries {
            remap_value(key, map_slot);
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.index_descs {
        remap_value(&mut desc.key, map_slot);
    }
    for desc in &mut function.slice_descs {
        for value in [&mut desc.start, &mut desc.stop, &mut desc.step]
            .into_iter()
            .flatten()
        {
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.format_descs {
        for part in &mut desc.parts {
            if let FormatPartDesc::Value(value) = part {
                remap_value(value, map_slot);
            }
        }
    }
    for desc in &mut function.calls {
        remap_value(&mut desc.callee, map_slot);
        for arg in &mut desc.args {
            remap_value(arg, map_slot);
        }
        for (_, value) in &mut desc.kwargs {
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.methods {
        match &mut desc.receiver {
            MethodReceiverDesc::Value(value) => remap_value(value, map_slot),
            MethodReceiverDesc::Place(place) => remap_place(place, map_slot),
        }
        for arg in &mut desc.args {
            remap_value(arg, map_slot);
        }
        for (_, value) in &mut desc.kwargs {
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.assigns {
        remap_place(&mut desc.place, map_slot);
        remap_value(&mut desc.value, map_slot);
    }
    for pattern in &mut function.patterns {
        remap_pattern(pattern, map_slot);
    }
    for desc in &mut function.constructs {
        match desc {
            ConstructDesc::CheckHead { head } => remap_value(head, map_slot),
            ConstructDesc::PrepareHead { head, variant_selected, .. } => {
                remap_value(head, map_slot);
                *variant_selected = map_slot(*variant_selected as u32);
            }
            ConstructDesc::Construct { head, fields } => {
                match head {
                    ConstructHeadDesc::Value(value) => remap_value(value, map_slot),
                    ConstructHeadDesc::Dotted { head, variant_selected, .. } => {
                        remap_value(head, map_slot);
                        remap_value(variant_selected, map_slot);
                    }
                }
                for (_, value) in fields {
                    remap_value(value, map_slot);
                }
            }
        }
    }
    for target in &mut function.binding_targets {
        if let LirBindingTarget::Register(reg) = target {
            *reg = map_slot(*reg as u32);
        }
    }
    for desc in &mut function.for_descs {
        match desc {
            ForDesc::PrepareRange { start, stop, step } => {
                remap_value(start, map_slot);
                remap_value(stop, map_slot);
                if let Some(step) = step {
                    remap_value(step, map_slot);
                }
            }
            ForDesc::ValidateEnumerate { source } => remap_value(source, map_slot),
            ForDesc::IterNext { item, clear, .. } => {
                *item = map_slot(*item as u32);
                if let Some(clear) = clear {
                    remap_watermark(clear, map_slot);
                }
            }
            ForDesc::RangeNext { item, next_state, clear, .. } => {
                *item = map_slot(*item as u32);
                *next_state = map_slot(*next_state as u32);
                if let Some(clear) = clear {
                    remap_watermark(clear, map_slot);
                }
            }
            ForDesc::PrepareIter => {}
        }
    }
    for handler in &mut function.exception_table {
        handler.waterline = map_slot(handler.waterline as u32);
    }
    for state in &mut function.try_states {
        state.catch_register = map_slot(state.catch_register as u32);
        state.waterline = map_slot(state.waterline as u32);
    }
    for meta in &mut function.awaits {
        meta.result_register = map_slot(meta.result_register as u32);
        meta.task_register = map_slot(meta.task_register as u32);
        for slot in &mut meta.spilled_slots {
            *slot = map_slot(*slot as u32);
        }
    }
    for range in &mut function.inline_ranges {
        remap_watermark(&mut range.clear, map_slot);
        range.result_register = map_opt(range.result_register);
    }
    for cleanup in &mut function.cleanups {
        cleanup.base = map_slot(cleanup.base) as u32;
        cleanup.end = map_slot(cleanup.end) as u32;
    }
    for reg in function.value_registers.values_mut() {
        let mapped = map_slot(*reg as u32);
        *reg = if mapped >= new_max {
            new_max.saturating_sub(1)
        } else {
            mapped
        };
    }
    function.max_registers = new_max;
}

pub(crate) fn remap_value(value: &mut LirValue, map_slot: impl Fn(u32) -> Register + Copy) {
    if let LirValue::Reg(reg) = value {
        *reg = map_slot(*reg as u32);
    }
}

pub(crate) fn remap_place(place: &mut PlaceDesc, map_slot: impl Fn(u32) -> Register + Copy) {
    for segment in &mut place.segments {
        if let PlaceSegmentDesc::Index(value) = segment {
            remap_value(value, map_slot);
        }
    }
}

pub(crate) fn remap_pattern(pattern: &mut PatternDesc, map_slot: impl Fn(u32) -> Register + Copy) {
    match pattern {
        PatternDesc::Bind(LirBindingTarget::Register(reg)) => {
            *reg = map_slot(*reg as u32);
        }
        PatternDesc::TypedBind { target: LirBindingTarget::Register(reg), .. } => {
            *reg = map_slot(*reg as u32);
        }
        PatternDesc::List(items) => {
            for item in items {
                remap_pattern(item, map_slot);
            }
        }
        PatternDesc::Variant { resolved_head, fields, .. } => {
            if let Some(value) = resolved_head {
                remap_value(value, map_slot);
            }
            for (_, field) in fields {
                remap_pattern(field, map_slot);
            }
        }
        PatternDesc::Wildcard
        | PatternDesc::Bind(_)
        | PatternDesc::TypedBind { .. }
        | PatternDesc::TypeTest(_)
        | PatternDesc::Literal(_) => {}
    }
}

pub(crate) fn remap_watermark(watermark: &mut Watermark, map_slot: impl Fn(u32) -> Register + Copy) {
    watermark.base = map_slot(watermark.base) as u32;
    watermark.end = map_slot(watermark.end) as u32;
}
