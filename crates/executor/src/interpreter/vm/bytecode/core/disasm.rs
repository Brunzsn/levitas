//! Deterministic core bytecode disassembler.

use std::fmt::Write as _;

use super::*;
use crate::interpreter::vm::bytecode::core_isa::{
    CoreOp, OperandKind, OperandSlot, CORE_OPCODE_COUNT,
};

/// Static opcode totals for one proto, in ascending opcode order (excluding
/// the `WIDE` encoding prefix, which is counted separately by the printer).
pub fn opcode_totals(proto: &CoreProto) -> Vec<(CoreOp, usize)> {
    let mut counts = [0usize; CORE_OPCODE_COUNT];
    for item in proto.decode() {
        if let Ok(inst) = item {
            let opcode = inst.op.opcode() as usize;
            if opcode < counts.len() {
                counts[opcode] += 1;
            }
        }
    }
    CoreOp::ALL
        .into_iter()
        .filter(|op| *op != CoreOp::Wide)
        .filter_map(|op| {
            let count = counts[op.opcode() as usize];
            (count > 0).then_some((op, count))
        })
        .collect()
}

/// Human-readable deterministic disassembly of one core proto.
pub fn disassemble_proto(proto: &CoreProto) -> String {
    let mut out = String::new();
    let kind = if proto.is_function { "function" } else { "module" };
    let _ = writeln!(
        out,
        "=== core proto \"{}\" [{}] async={} flow_line_zero={} repl_result={} ===",
        proto.name,
        kind,
        proto.is_async,
        proto.flow_line_zero,
        proto.repl_result
    );
    let _ = writeln!(
        out,
        "entry={} words={} instructions={} wide_prefixes={} locals={} temp_base={} max_registers={} copy_scratch={:?} self_slot={:?}",
        proto.entry,
        proto.code.len(),
        proto.decode().filter(Result::is_ok).count(),
        proto
            .decode()
            .filter_map(Result::ok)
            .map(|inst| inst.wides.len())
            .sum::<usize>(),
        proto.local_count,
        proto.temp_base,
        proto.max_registers,
        proto.copy_scratch_local,
        proto.self_slot
    );

    if !proto.params.is_empty() {
        let _ = writeln!(out, "params:");
        for (index, param) in proto.params.iter().enumerate() {
            let _ = writeln!(
                out,
                "  [{}] {} slot=l{} has_default={}",
                index, param.name, param.slot, param.has_default
            );
        }
    }
    if !proto.capture_names.is_empty() {
        let _ = writeln!(out, "captures:");
        for (index, (name, source)) in proto
            .capture_names
            .iter()
            .zip(proto.capture_sources.iter())
            .enumerate()
        {
            let _ = writeln!(out, "  [{}] {} <- {:?}", index, name, source);
        }
    }
    if !proto.local_names.is_empty() {
        let _ = writeln!(out, "locals:");
        for (index, name) in proto.local_names.iter().enumerate() {
            let _ = writeln!(out, "  l{} = \"{}\"", index, name);
        }
    }
    if !proto.constants.is_empty() {
        let _ = writeln!(out, "constants:");
        for (index, value) in proto.constants.iter().enumerate() {
            let _ = writeln!(out, "  k{} = {}", index, value.repr());
        }
    }
    if !proto.names.is_empty() {
        let _ = writeln!(out, "names:");
        for (index, name) in proto.names.iter().enumerate() {
            let _ = writeln!(out, "  n{} = \"{}\"", index, name);
        }
    }

    let _ = writeln!(out, "code:");
    let mut iter = proto.decode();
    while let Some(item) = {
        let ip = iter.ip();
        let next = iter.next();
        if let Some(Err(error)) = &next {
            let _ = writeln!(out, "  {ip:>4}: !! decode error: {error}");
        }
        next
    } {
        let Ok(inst) = item else {
            break;
        };
        let line = proto.line_for(inst.start as usize);
        let operands = format_operands(proto, &inst);
        let start = inst.start as usize;
        let end = (inst.start + inst.word_count) as usize;
        let raw = proto
            .code
            .get(start..end.min(proto.code.len()))
            .unwrap_or(&[])
            .iter()
            .map(|word| format!("{word:08X}"))
            .collect::<Vec<_>>()
            .join(" ");
        let wide = if inst.wides.is_empty() {
            String::new()
        } else {
            let parts = inst
                .wides
                .iter()
                .map(|wide| {
                    let slot = match wide.slot {
                        WIDE_SLOT_A => "A",
                        WIDE_SLOT_B => "B",
                        WIDE_SLOT_C => "C",
                        WIDE_SLOT_JUMP => "J",
                        _ => "?",
                    };
                    format!("{slot}={}", wide.value)
                })
                .collect::<Vec<_>>()
                .join(",");
            format!(" ; wide=[{parts}]")
        };
        let _ = writeln!(
            out,
            "  {:>4}: {:<20} {:<44} ; line {:<4} [words: {}]{}",
            inst.start,
            inst.op.name(),
            operands,
            line,
            raw,
            wide
        );
    }

    let _ = writeln!(out, "descriptors:");
    let mut any_descriptor = false;
    macro_rules! print_table {
        ($field:ident, $label:literal, $type:ident) => {
            if !proto.$field.is_empty() {
                any_descriptor = true;
                let _ = writeln!(out, "  {} ({}):", $label, proto.$field.len());
                for (index, desc) in proto.$field.iter().enumerate() {
                    let _ = writeln!(out, "    [{}] {:?}", index, desc);
                }
            }
        };
    }
    print_table!(list_descs, "list_descs", CoreListDesc);
    print_table!(map_descs, "map_descs", CoreMapDesc);
    print_table!(attr_descs, "attr_descs", CoreAttrDesc);
    print_table!(index_descs, "index_descs", CoreIndexDesc);
    print_table!(slice_descs, "slice_descs", CoreSliceDesc);
    print_table!(format_descs, "format_descs", CoreFormatDesc);
    print_table!(calls, "calls", CoreCallDesc);
    print_table!(methods, "methods", CoreMethodDesc);
    print_table!(assigns, "assigns", CoreAssignDesc);
    print_table!(patterns, "patterns", CorePattern);
    print_table!(constructs, "constructs", CoreConstructDesc);
    print_table!(variant_heads, "variant_heads", CoreVariantHeadDesc);
    print_table!(raises, "raises", CoreRaiseDesc);
    print_table!(binding_targets, "binding_targets", CoreBindingTarget);
    print_table!(for_descs, "for_descs", CoreForDesc);
    print_table!(finally_descs, "finally_descs", CoreFinallyDesc);
    if !any_descriptor {
        let _ = writeln!(out, "  (none)");
    }

    let _ = writeln!(out, "metadata:");
    if proto.cleanups.is_empty() {
        let _ = writeln!(out, "  cleanups: (none)");
    } else {
        let _ = writeln!(out, "  cleanups ({}):", proto.cleanups.len());
        for (index, cleanup) in proto.cleanups.iter().enumerate() {
            let _ = writeln!(
                out,
                "    [{}] line={} base={} end={}",
                index, cleanup.line, cleanup.base, cleanup.end
            );
        }
    }
    if proto.exception_table.is_empty() {
        let _ = writeln!(out, "  exception_table: (none)");
    } else {
        let _ = writeln!(out, "  exception_table ({}):", proto.exception_table.len());
        for (index, handler) in proto.exception_table.iter().enumerate() {
            let _ = writeln!(
                out,
                "    [{}] {:?} words {}..{} -> @{} try={} waterline={}",
                index,
                handler.action,
                handler.start,
                handler.end,
                handler.target,
                handler.try_id,
                handler.waterline
            );
        }
    }
    if proto.try_states.is_empty() {
        let _ = writeln!(out, "  try_states: (none)");
    } else {
        let _ = writeln!(out, "  try_states ({}):", proto.try_states.len());
        for (index, state) in proto.try_states.iter().enumerate() {
            let _ = writeln!(
                out,
                "    [{}] id={} handler=@{} landing=@{} catch_register=r{} waterline={}",
                index,
                state.id,
                state.handler,
                state.landing,
                state.catch_register,
                state.waterline
            );
        }
    }
    if proto.awaits.is_empty() {
        let _ = writeln!(out, "  awaits: (none)");
    } else {
        let _ = writeln!(out, "  awaits ({}):", proto.awaits.len());
        for (index, meta) in proto.awaits.iter().enumerate() {
            let _ = writeln!(
                out,
                "    [{}] await=@{} resume=@{} result=r{} task=r{} error_handler={:?} error_try={:?} line={} spilled={:?}",
                index,
                meta.await_ip,
                meta.resume_ip,
                meta.result_register,
                meta.task_register,
                meta.error_handler,
                meta.error_try_id,
                meta.line,
                meta.spilled_slots
            );
        }
    }
    if proto.inline_ranges.is_empty() {
        let _ = writeln!(out, "  inline_ranges: (none)");
    } else {
        let _ = writeln!(out, "  inline_ranges ({}):", proto.inline_ranges.len());
        for (index, range) in proto.inline_ranges.iter().enumerate() {
            let _ = writeln!(
                out,
                "    [{}] words {}..{} clear={}..{} result={:?} cleanup={:?}",
                index,
                range.start,
                range.end,
                range.clear.base,
                range.clear.end,
                range.result_register,
                range.cleanup
            );
        }
    }

    let totals = opcode_totals(proto);
    let _ = writeln!(out, "opcode totals:");
    if totals.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for (op, count) in totals {
            let _ = writeln!(out, "  {}: {}", op.name(), count);
        }
    }
    out
}

/// Alias for [`disassemble_proto`].
pub fn disassemble(proto: &CoreProto) -> String {
    disassemble_proto(proto)
}

/// Disassemble multiple protos with separators and a deterministic program
/// opcode total at the end.
pub fn disassemble_program(protos: &[CoreProto]) -> String {
    let mut out = String::new();
    for (index, proto) in protos.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let _ = writeln!(out, "--- proto {} ---", index);
        out.push_str(&disassemble_proto(proto));
    }
    let mut totals = [0usize; CORE_OPCODE_COUNT];
    for proto in protos {
        for item in proto.decode() {
            if let Ok(inst) = item {
                totals[inst.op.opcode() as usize] += 1;
            }
        }
    }
    let _ = writeln!(out, "=== program opcode totals ===");
    let mut any = false;
    for op in CoreOp::ALL {
        if op == CoreOp::Wide {
            continue;
        }
        let count = totals[op.opcode() as usize];
        if count > 0 {
            any = true;
            let _ = writeln!(out, "  {}: {}", op.name(), count);
        }
    }
    if !any {
        let _ = writeln!(out, "  (none)");
    }
    out
}

fn format_operands(proto: &CoreProto, inst: &DecodedInst) -> String {
    let mut parts = Vec::new();
    let slots = [
        (OperandSlot::A, inst.a, "a"),
        (OperandSlot::B, inst.b, "b"),
        (OperandSlot::C, inst.c, "c"),
    ];
    for (slot, value, slot_name) in slots {
        if let Some(kind) = operand_kind(inst.op, slot) {
            parts.push(format!(
                "{}={}",
                slot_name,
                format_operand_value(proto, kind, value)
            ));
        }
    }
    if let Some(jump) = &inst.jump {
        match jump.encoding {
            JumpEncoding::Relative24 => {
                parts.push(format!(
                    "target=@{} (rel24 {:+})",
                    jump.target,
                    jump.delta.unwrap_or(0)
                ));
            }
            JumpEncoding::Relative16 => {
                parts.push(format!(
                    "target=@{} (rel16 {:+})",
                    jump.target,
                    jump.delta.unwrap_or(0)
                ));
            }
            JumpEncoding::WideAbsolute => {
                parts.push(format!("target=@{} (abs)", jump.target));
            }
        }
    }
    parts.join(" ")
}

fn format_operand_value(proto: &CoreProto, kind: OperandKind, value: u32) -> String {
    match kind {
        OperandKind::Register => format!("r{value}"),
        OperandKind::RegisterOrConst => {
            if operand_is_const(value) {
                format!("k{}", operand_const_index(value))
            } else {
                format!("r{value}")
            }
        }
        OperandKind::RegisterBase => format!("r{value}"),
        OperandKind::RegisterEnd => {
            if value == 0 {
                "frame".to_string()
            } else {
                format!("r{value}")
            }
        }
        OperandKind::LocalSlot => format!("l{value}"),
        OperandKind::GlobalSlot => format!("g{value}"),
        OperandKind::CaptureIndex => format!("c{value}"),
        OperandKind::ImportSlot => {
            if value == u16::MAX as u32 {
                "none".to_string()
            } else {
                format!("import{value}")
            }
        }
        OperandKind::NameIndex => match proto.names.get(value as usize) {
            Some(name) => format!("n{value}(\"{name}\")"),
            None => format!("n{value}"),
        },
        OperandKind::ConstIndex => format!("k{value}"),
        OperandKind::ProtoIndex => format!("proto{value}"),
        OperandKind::ParamIndex => format!("param{value}"),
        OperandKind::TryId => format!("try{value}"),
        OperandKind::FlowKind => format!("flow{value}"),
        OperandKind::ListDesc => format!("list[{value}]"),
        OperandKind::MapDesc => format!("map[{value}]"),
        OperandKind::AttrDesc => format!("attr[{value}]"),
        OperandKind::IndexDesc => format!("index[{value}]"),
        OperandKind::SliceDesc => format!("slice[{value}]"),
        OperandKind::FormatDesc => format!("format[{value}]"),
        OperandKind::CallDesc => format!("call[{value}]"),
        OperandKind::MethodDesc => format!("method[{value}]"),
        OperandKind::AssignDesc => format!("assign[{value}]"),
        OperandKind::PatternDesc => format!("pattern[{value}]"),
        OperandKind::ConstructDesc => format!("construct[{value}]"),
        OperandKind::VariantHeadDesc => format!("variant[{value}]"),
        OperandKind::FinallyDesc => format!("finally[{value}]"),
        OperandKind::ForDesc => format!("for[{value}]"),
        OperandKind::RaiseDesc => format!("raise[{value}]"),
        OperandKind::BindingTargetDesc => format!("binding[{value}]"),
        OperandKind::JumpTarget => format!("jump{value}"),
    }
}
