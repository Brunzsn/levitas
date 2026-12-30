//! Deterministic textual dump for lowered LIR functions.
//!
//! HIR and SSA dumpers live in `levitas_ir::dump` and are re-exported here
//! for compatibility with existing diagnostics callers.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use crate::{
    AwaitMeta, ConstructDesc, ConstructHeadDesc, FinallyDesc, FinallyOuterDesc, ForDesc,
    FormatPartDesc, InlineCleanupRange, LFunction, LabelId, LirBindingTarget, LirBlockSpan,
    LirExceptionHandler, LirHandlerAction, LirOperand, LirSlotRef, LirTryId, LirValue,
    MethodReceiverDesc, PatternDesc, PlaceDesc, PlaceSegmentDesc, Register, TryStateMeta,
    Watermark,
};
use crate::core_isa::{CoreOp, Effects as CoreEffects, OwnershipClass, ResultOwnership};
use levitas_ir::dump::{
    fmt_flow_kind, fmt_line, fmt_method_flags, fmt_optional_binary_op,
    fmt_watermark, indent, write_capture_table, write_cleanups,
    write_constants, write_indexed_table, write_locals, write_names, write_params, Tables,
};
use levitas_ir::*;

pub use levitas_ir::dump::{dump_c_function, dump_hir, dump_hir_function, dump_ssa_function};

/// Render one LIR function as a stable text dump.
pub fn dump_lir_function(function: &LFunction) -> String {
    let mut out = String::new();
    write_lir_function(&mut out, function);
    out
}

/// Render a lowered LIR program (the ordered `LFunction` list produced by
/// `lir::lower_functions`) as a stable text dump.
pub fn dump_lir_program(functions: &[LFunction]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "== LIR program: {} function(s) ==", functions.len());
    for (index, function) in functions.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let _ = writeln!(out, "--- function #{} ---", index);
        write_lir_function(&mut out, function);
    }
    out
}

fn fmt_core_effects(effects: CoreEffects) -> String {
    if effects.is_pure() {
        return "pure".to_string();
    }
    if effects.is_empty() {
        return "none".to_string();
    }
    let flags = [
        (CoreEffects::PURE, "pure"),
        (CoreEffects::CAN_ERROR, "can_error"),
        (CoreEffects::READS_ENV, "reads_env"),
        (CoreEffects::WRITES_ENV, "writes_env"),
        (CoreEffects::CALLS, "calls"),
        (CoreEffects::ALLOCATES, "allocates"),
        (CoreEffects::SAFEPOINT, "safepoint"),
        (CoreEffects::SUSPENDS, "suspends"),
    ];
    let mut names = Vec::new();
    for (flag, name) in flags {
        if effects.contains(flag) {
            names.push(name);
        }
    }
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join("|")
    }
}

fn fmt_optional_watermark(watermark: Option<Watermark>) -> String {
    match watermark {
        Some(w) => fmt_watermark(w.base, w.end),
        None => "none".to_string(),
    }
}

fn fmt_ownership_class(class: OwnershipClass) -> &'static str {
    class.name()
}

fn fmt_result_ownership(ownership: ResultOwnership) -> &'static str {
    match ownership {
        ResultOwnership::None => "none",
        ResultOwnership::Scalar => "scalar",
        ResultOwnership::Owned => "owned",
        ResultOwnership::SharedHandle => "shared_handle",
        ResultOwnership::Dynamic => "dynamic",
    }
}

fn fmt_handler_action(action: LirHandlerAction) -> &'static str {
    match action {
        LirHandlerAction::Catch => "catch",
        LirHandlerAction::Finally => "finally",
    }
}

// ---- LIR -------------------------------------------------------------------

struct LirCtx<'a> {
    function: &'a LFunction,
    tables: Tables<'a>,
}

impl<'a> LirCtx<'a> {
    fn new(function: &'a LFunction) -> Self {
        Self {
            function,
            tables: Tables {
                constants: &function.constants,
                names: &function.names,
            },
        }
    }

    fn fmt_lir_value(&self, value: LirValue) -> String {
        match value {
            LirValue::Reg(register) => format!("r{register}"),
            LirValue::Const(id) => self.tables.const_ref(id),
        }
    }

    fn fmt_optional_lir_value(&self, value: Option<LirValue>) -> String {
        match value {
            Some(value) => self.fmt_lir_value(value),
            None => "none".to_string(),
        }
    }

    fn fmt_lir_values(&self, values: &[LirValue]) -> String {
        let rendered: Vec<String> = values
            .iter()
            .map(|value| self.fmt_lir_value(*value))
            .collect();
        format!("[{}]", rendered.join(", "))
    }

    fn fmt_lir_kwargs(&self, kwargs: &[(NameId, LirValue)]) -> String {
        let rendered: Vec<String> = kwargs
            .iter()
            .map(|(name, value)| {
                format!(
                    "{}: {}",
                    self.tables.name_ref(*name),
                    self.fmt_lir_value(*value)
                )
            })
            .collect();
        format!("[{}]", rendered.join(", "))
    }

    fn fmt_optional_register(&self, register: Option<Register>) -> String {
        match register {
            Some(register) => format!("r{register}"),
            None => "none".to_string(),
        }
    }

    fn fmt_optional_label(&self, label: Option<LabelId>) -> String {
        match label {
            Some(label) => format!("L{}", label.0),
            None => "none".to_string(),
        }
    }

    fn fmt_optional_try(&self, try_id: Option<LirTryId>) -> String {
        match try_id {
            Some(try_id) => format!("try{}", try_id.0),
            None => "none".to_string(),
        }
    }

    fn fmt_slot_ref(&self, slot: LirSlotRef) -> String {
        match slot {
            LirSlotRef::Local(local) => format!("local(l{})", local.0),
            LirSlotRef::Capture(capture) => format!("capture(c{})", capture.0),
            LirSlotRef::Global(global) => format!("global(g{})", global.0),
            LirSlotRef::Import { slot, name } => {
                format!(
                    "import(slot={}, name={})",
                    slot.0,
                    self.tables.name_ref(name)
                )
            }
            LirSlotRef::Name(name) => format!("name({})", self.tables.name_ref(name)),
        }
    }

    fn fmt_binding_target(&self, target: LirBindingTarget) -> String {
        match target {
            LirBindingTarget::Register(register) => format!("register(r{register})"),
            LirBindingTarget::Global(global) => format!("global(g{})", global.0),
            LirBindingTarget::Import { slot, name } => {
                format!(
                    "import(slot={}, name={})",
                    slot.0,
                    self.tables.name_ref(name)
                )
            }
        }
    }

    fn fmt_place_desc(&self, place: &PlaceDesc) -> String {
        let mut text = self.fmt_slot_ref(place.root);
        for segment in &place.segments {
            match segment {
                PlaceSegmentDesc::Attr(name) => {
                    let _ = write!(text, ".attr({})", self.tables.name_ref(*name));
                }
                PlaceSegmentDesc::Index(value) => {
                    let _ = write!(text, "[{}]", self.fmt_lir_value(*value));
                }
            }
        }
        text
    }

    fn fmt_type_test_desc(&self, desc: &TypeTestDesc) -> String {
        match desc {
            TypeTestDesc::Any => "any".to_string(),
            TypeTestDesc::Never => "never".to_string(),
            TypeTestDesc::None => "none".to_string(),
            TypeTestDesc::Bool => "bool".to_string(),
            TypeTestDesc::Int => "int".to_string(),
            TypeTestDesc::Float => "float".to_string(),
            TypeTestDesc::String => "string".to_string(),
            TypeTestDesc::Bytes => "bytes".to_string(),
            TypeTestDesc::Error => "error".to_string(),
            TypeTestDesc::Function { is_async } => {
                if *is_async { "async function".to_string() } else { "function".to_string() }
            }
            TypeTestDesc::List(t) => format!("list<{}>", self.fmt_type_test_desc(t)),
            TypeTestDesc::Map(k, v) => format!(
                "map<{}, {}>",
                self.fmt_type_test_desc(k),
                self.fmt_type_test_desc(v)
            ),
            TypeTestDesc::Task(t) => format!("task<{}>", self.fmt_type_test_desc(t)),
            TypeTestDesc::Channel(t) => format!("channel<{}>", self.fmt_type_test_desc(t)),
            TypeTestDesc::Cell(t) => format!("cell<{}>", self.fmt_type_test_desc(t)),
            TypeTestDesc::Iterator(t) => format!("iterator<{}>", self.fmt_type_test_desc(t)),
            TypeTestDesc::Optional(t) => format!("{}?", self.fmt_type_test_desc(t)),
            TypeTestDesc::Host(name) => self.tables.name_ref(*name).to_string(),
            TypeTestDesc::Nominal { root, head } => {
                let names: Vec<String> = head
                    .iter()
                    .map(|name| self.tables.name_ref(*name).to_string())
                    .collect();
                format!("{}:[{}]", self.tables.pattern_head_root(*root), names.join("."))
            }
        }
    }

    fn fmt_pattern_desc(&self, pattern: &PatternDesc) -> String {
        match pattern {
            PatternDesc::Wildcard => "_".to_string(),
            PatternDesc::Bind(target) => format!("bind({})", self.fmt_binding_target(*target)),
            PatternDesc::TypedBind { target, ty } => format!(
                "typed_bind({}, {})",
                self.fmt_binding_target(*target),
                self.fmt_type_test_desc(ty)
            ),
            PatternDesc::TypeTest(ty) => format!("type_test({})", self.fmt_type_test_desc(ty)),
            PatternDesc::Literal(id) => format!("lit {}", self.tables.const_ref(*id)),
            PatternDesc::List(items) => {
                let rendered: Vec<String> = items
                    .iter()
                    .map(|item| self.fmt_pattern_desc(item))
                    .collect();
                format!("list[{}]", rendered.join(", "))
            }
            PatternDesc::Variant {
                root,
                head,
                variant,
                fields,
                resolved_head,
            } => {
                let head_names: Vec<String> = head
                    .iter()
                    .map(|name| self.tables.name_ref(*name))
                    .collect();
                let field_text: Vec<String> = fields
                    .iter()
                    .map(|(name, pattern)| {
                        format!(
                            "{}: {}",
                            self.tables.name_ref(*name),
                            self.fmt_pattern_desc(pattern)
                        )
                    })
                    .collect();
                format!(
                    "variant root={} head=[{}] variant={} fields=[{}] resolved_head={}",
                    self.tables.pattern_head_root(*root),
                    head_names.join(", "),
                    self.tables.name_ref(*variant),
                    field_text.join(", "),
                    self.fmt_optional_lir_value(*resolved_head)
                )
            }
        }
    }

    fn fmt_construct_head_desc(&self, head: &ConstructHeadDesc) -> String {
        match head {
            ConstructHeadDesc::Value(value) => {
                format!("value({})", self.fmt_lir_value(*value))
            }
            ConstructHeadDesc::Dotted {
                head,
                variant_selected,
                variant,
            } => format!(
                "dotted(head={}, variant_selected={}, variant={})",
                self.fmt_lir_value(*head),
                self.fmt_lir_value(*variant_selected),
                self.tables.name_ref(*variant)
            ),
        }
    }

    fn fmt_construct_desc(&self, desc: &ConstructDesc) -> String {
        match desc {
            ConstructDesc::CheckHead { head } => {
                format!("check_head(head={})", self.fmt_lir_value(*head))
            }
            ConstructDesc::PrepareHead {
                head,
                name,
                variant_selected,
            } => format!(
                "prepare_head(head={}, name={}, variant_selected=r{})",
                self.fmt_lir_value(*head),
                self.tables.name_ref(*name),
                variant_selected
            ),
            ConstructDesc::Construct { head, fields } => {
                let rendered: Vec<String> = fields
                    .iter()
                    .map(|(name, value)| {
                        format!(
                            "{}: {}",
                            self.tables.name_ref(*name),
                            self.fmt_lir_value(*value)
                        )
                    })
                    .collect();
                format!(
                    "construct(head={}, fields=[{}])",
                    self.fmt_construct_head_desc(head),
                    rendered.join(", ")
                )
            }
        }
    }

    fn fmt_for_desc(&self, desc: &ForDesc) -> String {
        match desc {
            ForDesc::PrepareIter => "prepare_iter".to_string(),
            ForDesc::PrepareRange { start, stop, step } => format!(
                "prepare_range(start={}, stop={}, step={})",
                self.fmt_lir_value(*start),
                self.fmt_lir_value(*stop),
                self.fmt_optional_lir_value(*step)
            ),
            ForDesc::ValidateEnumerate { source } => {
                format!("validate_enumerate(source={})", self.fmt_lir_value(*source))
            }
            ForDesc::IterNext {
                item,
                done,
                backedge_safepoint,
                clear,
            } => format!(
                "iter_next(item=r{}, done=L{}, backedge_safepoint={}, clear={})",
                item,
                done.0,
                backedge_safepoint,
                fmt_optional_watermark(*clear)
            ),
            ForDesc::RangeNext {
                item,
                next_state,
                done,
                backedge_safepoint,
                clear,
            } => format!(
                "range_next(item=r{}, next_state=r{}, done=L{}, backedge_safepoint={}, clear={})",
                item,
                next_state,
                done.0,
                backedge_safepoint,
                fmt_optional_watermark(*clear)
            ),
        }
    }

    fn fmt_finally_outer(&self, outer: &FinallyOuterDesc) -> String {
        format!("(try=try{}, finally=L{})", outer.try_id.0, outer.finally.0)
    }

    fn fmt_finally_desc(&self, desc: &FinallyDesc) -> String {
        let outer = match &desc.outer {
            Some(outer) => self.fmt_finally_outer(outer),
            None => "none".to_string(),
        };
        let outer_jump = match &desc.outer_jump {
            Some(outer) => self.fmt_finally_outer(outer),
            None => "none".to_string(),
        };
        format!(
            "try=try{} after=L{} outer={} outer_jump={} break_target={} continue_target={}",
            desc.try_id.0,
            desc.after.0,
            outer,
            outer_jump,
            self.fmt_optional_label(desc.break_target),
            self.fmt_optional_label(desc.continue_target)
        )
    }

    fn fmt_operand(&self, operand: LirOperand) -> String {
        match operand {
            LirOperand::None => "-".to_string(),
            LirOperand::Register(register) => format!("r{register}"),
            LirOperand::Local(local) => format!("l{}", local.0),
            LirOperand::Global(global) => format!("g{}", global.0),
            LirOperand::Capture(capture) => format!("c{}", capture.0),
            LirOperand::ImportSlot(slot) => format!("import{}", slot.0),
            LirOperand::Const(id) => self.tables.const_ref(id),
            LirOperand::Name(name) => self.tables.name_ref(name),
            LirOperand::Proto(function) => format!("proto{}", function.0),
            LirOperand::Param(param) => format!("param{param}"),
            LirOperand::TryState(try_id) => format!("try{}", try_id.0),
            LirOperand::FlowKind(kind) => fmt_flow_kind(kind),
            LirOperand::Label(label) => format!("L{}", label.0),
            LirOperand::ListDesc(index) => format!("list#{index}"),
            LirOperand::MapDesc(index) => format!("map#{index}"),
            LirOperand::AttrDesc(index) => format!("attr#{index}"),
            LirOperand::IndexDesc(index) => format!("index#{index}"),
            LirOperand::SliceDesc(index) => format!("slice#{index}"),
            LirOperand::FormatDesc(index) => format!("format#{index}"),
            LirOperand::CallDesc(index) => format!("call#{index}"),
            LirOperand::MethodDesc(index) => format!("method#{index}"),
            LirOperand::AssignDesc(index) => format!("assign#{index}"),
            LirOperand::PatternDesc(index) => format!("pattern#{index}"),
            LirOperand::ConstructDesc(index) => format!("construct#{index}"),
            LirOperand::VariantHeadDesc(index) => format!("variant_head#{index}"),
            LirOperand::FinallyDesc(index) => format!("finally#{index}"),
            LirOperand::ForDesc(index) => format!("for#{index}"),
            LirOperand::RaiseDesc(index) => format!("raise#{index}"),
            LirOperand::BindingTargetDesc(index) => format!("binding#{index}"),
        }
    }

    fn fmt_inst(&self, index: usize, inst: &crate::LirInst) -> String {
        let mut operands = Vec::new();
        for (slot, operand) in [("a", inst.a), ("b", inst.b), ("c", inst.c)] {
            if operand != LirOperand::None {
                operands.push(format!("{}={}", slot, self.fmt_operand(operand)));
            }
        }
        if let Some(target) = inst.target {
            operands.push(format!("target=L{}", target.0));
        }
        let operand_text = if operands.is_empty() {
            "-".to_string()
        } else {
            operands.join(" ")
        };
        let mut text = format!(
            "@{:<4} {:<21} {} ; line={} effects={} own={}",
            index,
            inst.op.name(),
            operand_text,
            fmt_line(inst.line),
            fmt_core_effects(inst.effects()),
            fmt_result_ownership(inst.op.meta().result_ownership)
        );
        if inst.op == CoreOp::ClearTemps {
            if let (LirOperand::Register(base), LirOperand::Register(end)) = (inst.a, inst.b) {
                let _ = write!(text, " clear={}", fmt_watermark(base as u32, end as u32));
            }
        }
        text
    }
}

fn write_lir_function(out: &mut String, function: &LFunction) {
    let ctx = LirCtx::new(function);
    let kind = if function.is_function {
        "function"
    } else {
        "module"
    };
    let _ = writeln!(
        out,
        "lir fn {:?} kind={} async={} flow_line_zero={} repl_result={}",
        function.name, kind, function.is_async, function.flow_line_zero, function.repl_result
    );
    let copy_scratch = match function.copy_scratch_local {
        Some(local) => format!("l{}", local.0),
        None => "none".to_string(),
    };
    let _ = writeln!(
        out,
        "  frame: local_count={} temp_base={} max_registers={} copy_scratch_local={}",
        function.local_count, function.temp_base, function.max_registers, copy_scratch
    );
    let _ = writeln!(out, "  entry: L{}", function.entry.0);
    write_params(out, 1, "params", &function.params, &ctx.tables, None);
    match function.self_slot {
        Some(slot) => {
            let _ = writeln!(out, "  self: l{}", slot.0);
        }
        None => {
            let _ = writeln!(out, "  self: none");
        }
    }
    write_locals(out, 1, &function.locals);
    write_capture_table(out, 1, &function.capture_sources, &function.capture_names);
    write_cleanups(out, 1, &function.cleanups);
    write_constants(out, 1, &function.constants);
    write_names(out, 1, &function.names);
    write_value_registers(out, 1, &function.value_registers);
    if function.labels.is_empty() {
        let _ = writeln!(out, "  labels: (none)");
    } else {
        let _ = writeln!(out, "  labels:");
        for label in &function.labels {
            let entry = if label.id == function.entry {
                " (entry)"
            } else {
                ""
            };
            let _ = writeln!(out, "    L{} -> @{}{}", label.id.0, label.target, entry);
        }
    }
    write_lir_blocks(out, 1, &function.block_spans);
    write_lir_instructions(out, &ctx, function);
    write_lir_clear_ranges(out, &ctx, function);
    write_lir_descriptors(out, &ctx, function, 1);
    write_lir_metadata(out, &ctx, function, 1);
}

fn write_value_registers(out: &mut String, depth: usize, registers: &HashMap<ValueId, Register>) {
    if registers.is_empty() {
        let _ = writeln!(out, "{}value_registers: (none)", indent(depth));
        return;
    }
    let mut entries: Vec<(&ValueId, &Register)> = registers.iter().collect();
    entries.sort_by(|left, right| left.0.cmp(right.0));
    let _ = writeln!(out, "{}value_registers:", indent(depth));
    for (value, register) in entries {
        let _ = writeln!(out, "{}v{} -> r{}", indent(depth + 1), value.0, register);
    }
}

fn write_lir_blocks(out: &mut String, depth: usize, blocks: &[LirBlockSpan]) {
    if blocks.is_empty() {
        let _ = writeln!(out, "{}blocks: (none)", indent(depth));
        return;
    }
    let _ = writeln!(out, "{}blocks:", indent(depth));
    for span in blocks {
        let _ = writeln!(
            out,
            "{}b{}: label=L{} range={}..{}",
            indent(depth + 1),
            span.block.0,
            span.label.0,
            span.start,
            span.end
        );
    }
}

fn write_lir_instructions(out: &mut String, ctx: &LirCtx<'_>, function: &LFunction) {
    if function.insts.is_empty() {
        let _ = writeln!(out, "  instructions: (none)");
        return;
    }
    let mut labels_at: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for label in &function.labels {
        labels_at.entry(label.target).or_default().push(label.id.0);
    }
    for labels in labels_at.values_mut() {
        labels.sort_unstable();
    }
    let _ = writeln!(out, "  instructions:");
    for (index, inst) in function.insts.iter().enumerate() {
        let line = ctx.fmt_inst(index, inst);
        let prefix = match labels_at.get(&(index as u32)) {
            Some(labels) => {
                let names: Vec<String> = labels.iter().map(|id| format!("L{id}")).collect();
                format!("[{}] ", names.join(","))
            }
            None => String::new(),
        };
        let _ = writeln!(out, "    {prefix}{line}");
    }
}

fn write_lir_clear_ranges(out: &mut String, ctx: &LirCtx<'_>, function: &LFunction) {
    let clear_indices: Vec<usize> = function
        .insts
        .iter()
        .enumerate()
        .filter(|(_, inst)| inst.op == CoreOp::ClearTemps)
        .map(|(index, _)| index)
        .collect();
    if clear_indices.is_empty() {
        let _ = writeln!(out, "  clear_ranges: (none)");
        return;
    }
    let _ = writeln!(out, "  clear_ranges:");
    for index in clear_indices {
        let inst = &function.insts[index];
        let watermark = match (inst.a, inst.b) {
            (LirOperand::Register(base), LirOperand::Register(end)) => {
                fmt_watermark(base as u32, end as u32)
            }
            _ => format!("{}..{}", ctx.fmt_operand(inst.a), ctx.fmt_operand(inst.b)),
        };
        let _ = writeln!(
            out,
            "    @{} clear={} line={}",
            index,
            watermark,
            fmt_line(inst.line)
        );
    }
}

fn write_lir_descriptors(out: &mut String, ctx: &LirCtx<'_>, function: &LFunction, depth: usize) {
    let _ = writeln!(out, "{}descriptors:", indent(depth));
    let item_depth = depth + 1;
    write_indexed_table(
        out,
        item_depth,
        "list_descs",
        "list",
        &function.list_descs,
        |desc| format!("items={}", ctx.fmt_lir_values(&desc.items)),
    );
    write_indexed_table(
        out,
        item_depth,
        "map_descs",
        "map",
        &function.map_descs,
        |desc| {
            let rendered: Vec<String> = desc
                .entries
                .iter()
                .map(|(key, value)| {
                    format!("{}: {}", ctx.fmt_lir_value(*key), ctx.fmt_lir_value(*value))
                })
                .collect();
            format!("entries={{{}}}", rendered.join(", "))
        },
    );
    write_indexed_table(
        out,
        item_depth,
        "attr_descs",
        "attr",
        &function.attr_descs,
        |desc| {
            format!(
                "name={} export={}",
                ctx.tables.name_ref(desc.name),
                ctx.tables.export(desc.export)
            )
        },
    );
    write_indexed_table(
        out,
        item_depth,
        "index_descs",
        "index",
        &function.index_descs,
        |desc| format!("key={}", ctx.fmt_lir_value(desc.key)),
    );
    write_indexed_table(
        out,
        item_depth,
        "slice_descs",
        "slice",
        &function.slice_descs,
        |desc| {
            format!(
                "start={} stop={} step={}",
                ctx.fmt_optional_lir_value(desc.start),
                ctx.fmt_optional_lir_value(desc.stop),
                ctx.fmt_optional_lir_value(desc.step)
            )
        },
    );
    write_indexed_table(
        out,
        item_depth,
        "format_descs",
        "format",
        &function.format_descs,
        |desc| {
            let rendered: Vec<String> = desc
                .parts
                .iter()
                .map(|part| match part {
                    FormatPartDesc::Text(text) => format!("text {:?}", text),
                    FormatPartDesc::Value(value) => {
                        format!("value {}", ctx.fmt_lir_value(*value))
                    }
                })
                .collect();
            format!("parts=[{}]", rendered.join(", "))
        },
    );
    write_indexed_table(out, item_depth, "calls", "call", &function.calls, |desc| {
        let mut rendered = format!(
            "callee={} args={} kwargs={}",
            ctx.fmt_lir_value(desc.callee),
            ctx.fmt_lir_values(&desc.args),
            ctx.fmt_lir_kwargs(&desc.kwargs)
        );
        if desc.discard {
            rendered.push_str(" discard=true");
        }
        rendered
    });
    write_indexed_table(
        out,
        item_depth,
        "methods",
        "method",
        &function.methods,
        |desc| {
            let receiver = match &desc.receiver {
                MethodReceiverDesc::Value(value) => {
                    format!("value({})", ctx.fmt_lir_value(*value))
                }
                MethodReceiverDesc::Place(place) => {
                    format!("place({})", ctx.fmt_place_desc(place))
                }
            };
            format!(
                "method={} id={:?} flags={} receiver={} args={} kwargs={} export={}",
                ctx.tables.name_ref(desc.method),
                desc.method_id,
                fmt_method_flags(desc.method_flags),
                receiver,
                ctx.fmt_lir_values(&desc.args),
                ctx.fmt_lir_kwargs(&desc.kwargs),
                ctx.tables.export(desc.export)
            )
        },
    );
    write_indexed_table(
        out,
        item_depth,
        "assigns",
        "assign",
        &function.assigns,
        |desc| {
            format!(
                "place={} value={} op={}",
                ctx.fmt_place_desc(&desc.place),
                ctx.fmt_lir_value(desc.value),
                fmt_optional_binary_op(desc.op)
            )
        },
    );
    write_indexed_table(
        out,
        item_depth,
        "patterns",
        "pattern",
        &function.patterns,
        |desc| ctx.fmt_pattern_desc(desc),
    );
    write_indexed_table(
        out,
        item_depth,
        "constructs",
        "construct",
        &function.constructs,
        |desc| ctx.fmt_construct_desc(desc),
    );
    write_indexed_table(
        out,
        item_depth,
        "variant_heads",
        "variant_head",
        &function.variant_heads,
        |desc| {
            let fields: Vec<String> = desc
                .fields
                .iter()
                .map(|name| ctx.tables.name_ref(*name))
                .collect();
            format!(
                "variant={} fields=[{}]",
                ctx.tables.name_ref(desc.variant),
                fields.join(", ")
            )
        },
    );
    write_indexed_table(
        out,
        item_depth,
        "raises",
        "raise",
        &function.raises,
        |desc| {
            format!(
                "kind={} message={}",
                ctx.tables.name_ref(desc.kind),
                ctx.tables.name_ref(desc.message)
            )
        },
    );
    write_indexed_table(
        out,
        item_depth,
        "binding_targets",
        "binding",
        &function.binding_targets,
        |target| ctx.fmt_binding_target(*target),
    );
    write_indexed_table(
        out,
        item_depth,
        "for_descs",
        "for",
        &function.for_descs,
        |desc| ctx.fmt_for_desc(desc),
    );
    write_indexed_table(
        out,
        item_depth,
        "finally_descs",
        "finally",
        &function.finally_descs,
        |desc| ctx.fmt_finally_desc(desc),
    );
}

fn write_lir_metadata(out: &mut String, ctx: &LirCtx<'_>, function: &LFunction, depth: usize) {
    write_indexed_table(
        out,
        depth,
        "exception_table",
        "handler",
        &function.exception_table,
        |handler: &LirExceptionHandler| {
            format!(
                "range={}..{} target=L{} action={} try=try{} waterline=r{}",
                handler.start,
                handler.end,
                handler.target.0,
                fmt_handler_action(handler.action),
                handler.try_id.0,
                handler.waterline
            )
        },
    );
    write_indexed_table(
        out,
        depth,
        "try_states",
        "try",
        &function.try_states,
        |state: &TryStateMeta| {
            format!(
                "handler=L{} landing=L{} catch_register=r{} waterline=r{}",
                state.handler.0, state.landing.0, state.catch_register, state.waterline
            )
        },
    );
    write_indexed_table(
        out,
        depth,
        "awaits",
        "await",
        &function.awaits,
        |await_meta: &AwaitMeta| {
            let spilled: Vec<String> = await_meta
                .spilled_slots
                .iter()
                .map(|slot| format!("r{slot}"))
                .collect();
            format!(
                "label=L{} resume=L{} task=r{} result=r{} error_handler={} error_try={} line={} spilled=[{}]",
                await_meta.await_label.0,
                await_meta.resume.0,
                await_meta.task_register,
                await_meta.result_register,
                ctx.fmt_optional_label(await_meta.error_handler),
                ctx.fmt_optional_try(await_meta.error_try_id),
                fmt_line(await_meta.line),
                spilled.join(", ")
            )
        },
    );
    write_indexed_table(
        out,
        depth,
        "inline_ranges",
        "inline",
        &function.inline_ranges,
        |range: &InlineCleanupRange| {
            let cleanup = match range.cleanup {
                Some(id) => format!("u{}", id.0),
                None => "none".to_string(),
            };
            format!(
                "range={}..{} clear={} result_register={} cleanup={}",
                range.start,
                range.end,
                fmt_watermark(range.clear.base, range.clear.end),
                ctx.fmt_optional_register(range.result_register),
                cleanup
            )
        },
    );
}

#[cfg(test)]

#[cfg(test)]
mod tests;
