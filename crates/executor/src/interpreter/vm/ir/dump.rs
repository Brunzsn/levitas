//! Deterministic textual dumps for the three committed IR levels.
//!
//! Diagnostic tooling only: nothing in the legacy compiler, runtime, or
//! disassembler calls these printers. The output is self-contained and
//! stable: every table is printed in index order and every map- or
//! hash-backed collection (value ownership classes, value registers) is
//! sorted before printing, so the output never depends on `HashMap`
//! iteration order.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use super::hir::{
    BindTarget, EnumerateBind, HirFunction, HirInst, HirInstKind, HirMatchArm, HirStmt, Region,
};
use super::lir::{
    AwaitMeta, ConstructDesc, ConstructHeadDesc, FinallyDesc, FinallyOuterDesc, ForDesc,
    FormatPartDesc, InlineCleanupRange, LFunction, LabelId, LirBindingTarget, LirBlockSpan,
    LirExceptionHandler, LirHandlerAction, LirOperand, LirSlotRef, LirTryId, LirValue,
    MethodReceiverDesc, PatternDesc, PlaceDesc, PlaceSegmentDesc, Register, TryStateMeta,
    Watermark,
};
use super::ssa::{
    Block as SsaBlock, CFunction, FlowKind, Inst as SsaInst, InstKind as SsaInstKind, SwitchCase,
    Terminator,
};
use super::*;
use crate::interpreter::vm::bytecode::core_isa::{
    CoreOp, Effects as CoreEffects, OwnershipClass, ResultOwnership,
};
use levitas_core::ops::{BinaryOp, MethodFlags, UnaryOp};
use levitas_core::value::write_repr;

// ---- public API ------------------------------------------------------------

/// Render a HIR function tree (including children) as a stable text dump.
pub fn dump_hir(function: &HirFunction) -> String {
    let mut out = String::new();
    write_hir_function(&mut out, function, 0);
    out
}

/// Alias for [`dump_hir`].
pub fn dump_hir_function(function: &HirFunction) -> String {
    dump_hir(function)
}

/// Render one SSA CFG function as a stable text dump.
pub fn dump_c_function(function: &CFunction) -> String {
    let mut out = String::new();
    write_ssa_function(&mut out, function, 0);
    out
}

/// Alias for [`dump_c_function`].
pub fn dump_ssa_function(function: &CFunction) -> String {
    dump_c_function(function)
}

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

// ---- shared formatting helpers ---------------------------------------------

fn indent(depth: usize) -> String {
    "  ".repeat(depth)
}

fn render_value(value: &Constant) -> String {
    let mut out = String::new();
    let _ = write_repr(value, &mut out);
    out
}

fn fmt_line(line: Line) -> String {
    if line.is_internal() {
        "internal".to_string()
    } else {
        line.get().to_string()
    }
}

/// Watermark convention: `end == 0` means frame end.
fn fmt_watermark(base: u32, end: u32) -> String {
    if end == 0 {
        format!("{base}..frame_end")
    } else {
        format!("{base}..{end}")
    }
}

fn fmt_optional_watermark(watermark: Option<Watermark>) -> String {
    match watermark {
        Some(w) => fmt_watermark(w.base, w.end),
        None => "none".to_string(),
    }
}

fn fmt_ir_effects(effects: Effects) -> String {
    if effects.is_pure() {
        return "pure".to_string();
    }
    let flags = [
        (Effects::CAN_ERROR, "can_error"),
        (Effects::READS_ENV, "reads_env"),
        (Effects::WRITES_ENV, "writes_env"),
        (Effects::CALLS, "calls"),
        (Effects::ALLOCATES, "allocates"),
        (Effects::SAFEPOINT, "safepoint"),
        (Effects::SUSPENDS, "suspends"),
    ];
    let mut names = Vec::new();
    for (flag, name) in flags {
        if effects.intersects(flag) {
            names.push(name);
        }
    }
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join("|")
    }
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

fn fmt_value_class(class: ValueClass) -> &'static str {
    match class {
        ValueClass::Scalar => "scalar",
        ValueClass::Owned => "owned",
        ValueClass::Unknown => "unknown",
        ValueClass::SharedHandle => "shared_handle",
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

fn fmt_classed_value(value: ValueId, classes: &HashMap<ValueId, ValueClass>) -> String {
    match classes.get(&value) {
        Some(class) => format!("v{}:{}", value.0, fmt_value_class(*class)),
        None => format!("v{}:?", value.0),
    }
}

fn fmt_classed_results(results: &[ValueId], classes: &HashMap<ValueId, ValueClass>) -> String {
    let rendered: Vec<String> = results
        .iter()
        .map(|value| fmt_classed_value(*value, classes))
        .collect();
    if rendered.len() == 1 {
        rendered[0].clone()
    } else {
        format!("({})", rendered.join(", "))
    }
}

fn fmt_binary_op(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "add",
        BinaryOp::Sub => "sub",
        BinaryOp::Mul => "mul",
        BinaryOp::Div => "div",
        BinaryOp::Rem => "rem",
        BinaryOp::Pow => "pow",
        BinaryOp::BitAnd => "bitand",
        BinaryOp::BitOr => "bitor",
        BinaryOp::BitXor => "bitxor",
        BinaryOp::Shl => "shl",
        BinaryOp::Shr => "shr",
        BinaryOp::Eq => "eq",
        BinaryOp::NotEq => "not_eq",
        BinaryOp::Lt => "lt",
        BinaryOp::LtEq => "lt_eq",
        BinaryOp::Gt => "gt",
        BinaryOp::GtEq => "gt_eq",
        BinaryOp::In => "in",
        BinaryOp::And => "and",
        BinaryOp::Or => "or",
    }
}

fn fmt_unary_op(op: UnaryOp) -> &'static str {
    match op {
        UnaryOp::Neg => "neg",
        UnaryOp::Not => "not",
        UnaryOp::BitNot => "bitnot",
        UnaryOp::Await => "await",
    }
}

fn fmt_optional_binary_op(op: Option<BinaryOp>) -> String {
    match op {
        Some(op) => fmt_binary_op(op).to_string(),
        None => "none".to_string(),
    }
}

fn fmt_method_flags(flags: MethodFlags) -> String {
    let entries = [
        (MethodFlags::COPY, "copy"),
        (MethodFlags::SORT, "sort"),
        (MethodFlags::MUTATING_NAME, "mutating_name"),
        (MethodFlags::READ_ONLY, "read_only"),
        (MethodFlags::CHANNEL, "channel"),
    ];
    let mut names = Vec::new();
    for (flag, name) in entries {
        if flags.contains(flag) {
            names.push(name);
        }
    }
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join("|")
    }
}

fn fmt_flow_kind(kind: u8) -> String {
    match kind {
        1 => "break".to_string(),
        2 => "continue".to_string(),
        3 => "continue_finally".to_string(),
        other => format!("flow#{other}"),
    }
}

fn fmt_capture_source(source: CaptureSource) -> String {
    match source {
        CaptureSource::ParentLocal(local) => format!("parent.local(l{})", local.0),
        CaptureSource::ParentCapture(capture) => format!("parent.capture(c{})", capture.0),
    }
}

fn fmt_handler_action(action: LirHandlerAction) -> &'static str {
    match action {
        LirHandlerAction::Catch => "catch",
        LirHandlerAction::Finally => "finally",
    }
}

// ---- shared table lookups --------------------------------------------------

struct Tables<'a> {
    constants: &'a [Constant],
    names: &'a [String],
}

impl<'a> Tables<'a> {
    fn const_ref(&self, id: ConstId) -> String {
        match self.constants.get(id.index()) {
            Some(value) => format!("k{}({})", id.0, render_value(value)),
            None => format!("k{}(?)", id.0),
        }
    }

    fn name_ref(&self, id: NameId) -> String {
        match self.names.get(id.index()) {
            Some(name) => format!("n{}({:?})", id.0, name),
            None => format!("n{}(?)", id.0),
        }
    }

    fn operand(&self, operand: Operand) -> String {
        match operand {
            Operand::Value(value) => format!("v{}", value.0),
            Operand::Const(id) => self.const_ref(id),
        }
    }

    fn optional_operand(&self, operand: Option<Operand>) -> String {
        match operand {
            Some(operand) => self.operand(operand),
            None => "none".to_string(),
        }
    }

    fn operand_args(&self, operands: &[Operand]) -> String {
        operands
            .iter()
            .map(|operand| self.operand(*operand))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn operand_list(&self, operands: &[Operand]) -> String {
        format!("[{}]", self.operand_args(operands))
    }

    fn kwargs(&self, kwargs: &[(NameId, Operand)]) -> String {
        let rendered: Vec<String> = kwargs
            .iter()
            .map(|(name, operand)| format!("{}: {}", self.name_ref(*name), self.operand(*operand)))
            .collect();
        format!("[{}]", rendered.join(", "))
    }

    fn export(&self, export: Option<ExportSlot>) -> String {
        match export {
            Some(slot) => format!("e{}", slot.0),
            None => "none".to_string(),
        }
    }

    fn slot_ref(&self, slot: SlotRef) -> String {
        match slot {
            SlotRef::Local(local) => format!("local(l{})", local.0),
            SlotRef::Capture(capture) => format!("capture(c{})", capture.0),
            SlotRef::Global(global) => format!("global(g{})", global.0),
            SlotRef::Import { slot, name } => {
                format!("import(slot={}, name={})", slot.0, self.name_ref(name))
            }
            SlotRef::Name(name) => format!("name({})", self.name_ref(name)),
        }
    }

    fn value_target(&self, target: ValueTarget) -> String {
        match target {
            ValueTarget::Local(local) => format!("local(l{})", local.0),
            ValueTarget::Global(global) => format!("global(g{})", global.0),
            ValueTarget::Import { slot, name } => {
                format!("import(slot={}, name={})", slot.0, self.name_ref(name))
            }
        }
    }

    fn place(&self, place: &Place) -> String {
        let mut text = self.slot_ref(place.root);
        for segment in &place.segments {
            match segment {
                PlaceSegment::Attr(name) => {
                    let _ = write!(text, ".attr({})", self.name_ref(*name));
                }
                PlaceSegment::Index(operand) => {
                    let _ = write!(text, "[{}]", self.operand(*operand));
                }
            }
        }
        text
    }

    fn receiver(&self, receiver: &MethodReceiver) -> String {
        match receiver {
            MethodReceiver::Value(operand) => format!("value({})", self.operand(*operand)),
            MethodReceiver::Place(place) => format!("place({})", self.place(place)),
        }
    }

    fn slice_bounds(&self, bounds: &SliceBounds) -> String {
        format!(
            "start={} stop={} step={}",
            self.optional_operand(bounds.start),
            self.optional_operand(bounds.stop),
            self.optional_operand(bounds.step)
        )
    }

    fn format_parts(&self, parts: &[FormatPart]) -> String {
        let rendered: Vec<String> = parts
            .iter()
            .map(|part| match part {
                FormatPart::Text(text) => format!("text {:?}", text),
                FormatPart::Value(operand) => format!("value {}", self.operand(*operand)),
            })
            .collect();
        format!("[{}]", rendered.join(", "))
    }

    fn construct_head(&self, head: &ConstructHead) -> String {
        match head {
            ConstructHead::Value(operand) => format!("value({})", self.operand(*operand)),
            ConstructHead::Dotted {
                head,
                variant_selected,
                variant,
            } => format!(
                "dotted(head={}, variant_selected={}, variant={})",
                self.operand(*head),
                self.operand(*variant_selected),
                self.name_ref(*variant)
            ),
        }
    }

    fn pattern_head_root(&self, root: PatternHeadRoot) -> String {
        match root {
            PatternHeadRoot::Slot(slot) => format!("slot({})", self.slot_ref(slot)),
            PatternHeadRoot::Const(id) => format!("const {}", self.const_ref(id)),
            PatternHeadRoot::Undefined(name) => format!("undefined {}", self.name_ref(name)),
        }
    }

    fn pattern(&self, pattern: &Pattern) -> String {
        match pattern {
            Pattern::Wildcard => "_".to_string(),
            Pattern::Bind(target) => format!("bind({})", self.value_target(*target)),
            Pattern::Literal(id) => format!("lit {}", self.const_ref(*id)),
            Pattern::List(items) => {
                let rendered: Vec<String> = items.iter().map(|item| self.pattern(item)).collect();
                format!("list[{}]", rendered.join(", "))
            }
            Pattern::Variant {
                root,
                head,
                variant,
                fields,
                resolved_head,
            } => {
                let head_names: Vec<String> =
                    head.iter().map(|name| self.name_ref(*name)).collect();
                let field_text: Vec<String> = fields
                    .iter()
                    .map(|(name, pattern)| {
                        format!("{}: {}", self.name_ref(*name), self.pattern(pattern))
                    })
                    .collect();
                format!(
                    "variant root={} head=[{}] variant={} fields=[{}] resolved_head={}",
                    self.pattern_head_root(*root),
                    head_names.join(", "),
                    self.name_ref(*variant),
                    field_text.join(", "),
                    self.optional_operand(*resolved_head)
                )
            }
        }
    }
}

// ---- shared header/table printing ------------------------------------------

fn write_capture_table(
    out: &mut String,
    depth: usize,
    sources: &[CaptureSource],
    names: &[String],
) {
    let pad = indent(depth);
    let count = sources.len().max(names.len());
    if count == 0 {
        let _ = writeln!(out, "{pad}captures: (none)");
        return;
    }
    let _ = writeln!(out, "{pad}captures:");
    for index in 0..count {
        let source = sources
            .get(index)
            .map(|source| fmt_capture_source(*source))
            .unwrap_or_else(|| "?".to_string());
        let name = names
            .get(index)
            .map(|name| format!("{name:?}"))
            .unwrap_or_else(|| "?".to_string());
        let _ = writeln!(
            out,
            "{}c{} name={} source={}",
            indent(depth + 1),
            index,
            name,
            source
        );
    }
}

fn write_locals(out: &mut String, depth: usize, locals: &[LocalDecl]) {
    if locals.is_empty() {
        let _ = writeln!(out, "{}locals: (none)", indent(depth));
        return;
    }
    let _ = writeln!(out, "{}locals:", indent(depth));
    for (index, local) in locals.iter().enumerate() {
        let _ = writeln!(out, "{}l{} name={:?}", indent(depth + 1), index, local.name);
    }
}

fn write_constants(out: &mut String, depth: usize, constants: &[Constant]) {
    if constants.is_empty() {
        let _ = writeln!(out, "{}constants: (none)", indent(depth));
        return;
    }
    let _ = writeln!(out, "{}constants:", indent(depth));
    for (index, value) in constants.iter().enumerate() {
        let _ = writeln!(
            out,
            "{}k{} = {}",
            indent(depth + 1),
            index,
            render_value(value)
        );
    }
}

fn write_names(out: &mut String, depth: usize, names: &[String]) {
    if names.is_empty() {
        let _ = writeln!(out, "{}names: (none)", indent(depth));
        return;
    }
    let _ = writeln!(out, "{}names:", indent(depth));
    for (index, name) in names.iter().enumerate() {
        let _ = writeln!(out, "{}n{} = {:?}", indent(depth + 1), index, name);
    }
}

fn write_patterns(out: &mut String, depth: usize, tables: &Tables<'_>, patterns: &[Pattern]) {
    if patterns.is_empty() {
        let _ = writeln!(out, "{}patterns: (none)", indent(depth));
        return;
    }
    let _ = writeln!(out, "{}patterns:", indent(depth));
    for (index, pattern) in patterns.iter().enumerate() {
        let _ = writeln!(
            out,
            "{}p{} = {}",
            indent(depth + 1),
            index,
            tables.pattern(pattern)
        );
    }
}

fn write_cleanups(out: &mut String, depth: usize, cleanups: &[CleanupPoint]) {
    if cleanups.is_empty() {
        let _ = writeln!(out, "{}cleanups: (none)", indent(depth));
        return;
    }
    let _ = writeln!(out, "{}cleanups:", indent(depth));
    for (index, cleanup) in cleanups.iter().enumerate() {
        let _ = writeln!(
            out,
            "{}u{} line={} range={}",
            indent(depth + 1),
            index,
            fmt_line(cleanup.line),
            fmt_watermark(cleanup.base, cleanup.end)
        );
    }
}

fn write_ownership(out: &mut String, depth: usize, classes: &HashMap<ValueId, ValueClass>) {
    if classes.is_empty() {
        let _ = writeln!(out, "{}ownership: (none)", indent(depth));
        return;
    }
    let mut entries: Vec<(&ValueId, &ValueClass)> = classes.iter().collect();
    entries.sort_by(|left, right| left.0.cmp(right.0));
    let _ = writeln!(out, "{}ownership:", indent(depth));
    for (value, class) in entries {
        let _ = writeln!(
            out,
            "{}v{} = {}",
            indent(depth + 1),
            value.0,
            fmt_value_class(*class)
        );
    }
}

fn write_params(
    out: &mut String,
    depth: usize,
    label: &str,
    params: &[ParamDecl],
    tables: &Tables<'_>,
    region_ctx: Option<&HirCtx<'_>>,
) {
    let pad = indent(depth);
    if params.is_empty() {
        let _ = writeln!(out, "{pad}{label}: (none)");
        return;
    }
    let _ = writeln!(out, "{pad}{label}:");
    for (index, param) in params.iter().enumerate() {
        let default_text = match &param.default {
            Some(default) => format!(
                "some(line={} value={})",
                fmt_line(default.line),
                tables.operand(default.value)
            ),
            None if param.has_default => "unlowered".to_string(),
            None => "none".to_string(),
        };
        let _ = writeln!(
            out,
            "{}p{} name={:?} local=l{} has_default={} default={}",
            indent(depth + 1),
            index,
            param.name,
            param.local.0,
            param.has_default,
            default_text
        );
        if let (Some(default), Some(ctx)) = (&param.default, region_ctx) {
            let _ = writeln!(out, "{}default region:", indent(depth + 2));
            ctx.write_region(out, &default.region, depth + 3);
        }
    }
}

fn write_indexed_table<T>(
    out: &mut String,
    depth: usize,
    header: &str,
    prefix: &str,
    items: &[T],
    render: impl Fn(&T) -> String,
) {
    let pad = indent(depth);
    if items.is_empty() {
        let _ = writeln!(out, "{pad}{header}: (none)");
        return;
    }
    let _ = writeln!(out, "{pad}{header}:");
    for (index, item) in items.iter().enumerate() {
        let _ = writeln!(
            out,
            "{}{}#{}: {}",
            indent(depth + 1),
            prefix,
            index,
            render(item)
        );
    }
}

// ---- HIR -------------------------------------------------------------------

struct HirCtx<'a> {
    tables: Tables<'a>,
    cleanups: &'a [CleanupPoint],
    value_classes: &'a HashMap<ValueId, ValueClass>,
}

impl<'a> HirCtx<'a> {
    fn new(
        constants: &'a [Constant],
        names: &'a [String],
        cleanups: &'a [CleanupPoint],
        value_classes: &'a HashMap<ValueId, ValueClass>,
    ) -> Self {
        Self {
            tables: Tables { constants, names },
            cleanups,
            value_classes,
        }
    }

    fn for_hir(function: &'a HirFunction) -> Self {
        Self::new(
            &function.constants,
            &function.names,
            &function.cleanups,
            &function.value_classes,
        )
    }

    fn for_ssa(function: &'a CFunction) -> Self {
        Self::new(
            &function.constants,
            &function.names,
            &function.cleanups,
            &function.value_classes,
        )
    }

    fn fmt_cleanup_ref(&self, id: CleanupId) -> String {
        match self.cleanups.get(id.index()) {
            Some(cleanup) => format!(
                "u{}(line={}, range={})",
                id.0,
                fmt_line(cleanup.line),
                fmt_watermark(cleanup.base, cleanup.end)
            ),
            None => format!("u{}(?)", id.0),
        }
    }

    fn fmt_bind_target(&self, target: &BindTarget) -> String {
        match target {
            BindTarget::Slot(target) => self.tables.value_target(*target),
            BindTarget::Pattern(id) => format!("pattern p{}", id.0),
        }
    }

    fn fmt_inst(&self, inst: &HirInst) -> String {
        let mut text = String::new();
        if !inst.results.is_empty() {
            let _ = write!(
                text,
                "{} = ",
                fmt_classed_results(&inst.results, self.value_classes)
            );
        }
        text.push_str(&self.fmt_inst_kind(&inst.kind));
        let _ = write!(
            text,
            " ; line={} effects={}",
            fmt_line(inst.line),
            fmt_ir_effects(inst.effects())
        );
        text
    }

    fn fmt_inst_kind(&self, kind: &HirInstKind) -> String {
        let t = &self.tables;
        match kind {
            HirInstKind::Const(id) => format!("const {}", t.const_ref(*id)),
            HirInstKind::List(items) => format!("list {}", t.operand_list(items)),
            HirInstKind::Map(pairs) => {
                let rendered: Vec<String> = pairs
                    .iter()
                    .map(|(key, value)| format!("{}: {}", t.operand(*key), t.operand(*value)))
                    .collect();
                format!("map {{{}}}", rendered.join(", "))
            }
            HirInstKind::MakeClosure(function) => format!("make_closure fn#{}", function.0),
            HirInstKind::LoadLocal(local) => format!("load_local l{}", local.0),
            HirInstKind::StoreLocal { local, value } => {
                format!("store_local l{} = {}", local.0, t.operand(*value))
            }
            HirInstKind::LoadCapture(capture) => format!("load_capture c{}", capture.0),
            HirInstKind::LoadGlobal(global) => format!("load_global g{}", global.0),
            HirInstKind::StoreGlobal { global, value } => {
                format!("store_global g{} = {}", global.0, t.operand(*value))
            }
            HirInstKind::LoadImport { slot, name } => {
                format!("load_import slot={} name={}", slot.0, t.name_ref(*name))
            }
            HirInstKind::LoadName(name) => format!("load_name {}", t.name_ref(*name)),
            HirInstKind::LoadUndefined(name) => format!("load_undefined {}", t.name_ref(*name)),
            HirInstKind::ParamBound(index) => format!("param_bound {index}"),
            HirInstKind::Unary { op, value } => {
                format!("unary {} {}", fmt_unary_op(*op), t.operand(*value))
            }
            HirInstKind::Binary { op, lhs, rhs } => format!(
                "binary {} {}, {}",
                fmt_binary_op(*op),
                t.operand(*lhs),
                t.operand(*rhs)
            ),
            HirInstKind::Truthy(value) => format!("truthy {}", t.operand(*value)),
            HirInstKind::Index { base, key } => {
                format!("index base={} key={}", t.operand(*base), t.operand(*key))
            }
            HirInstKind::GetAttr { base, attr, export } => format!(
                "get_attr base={} attr={} export={}",
                t.operand(*base),
                t.name_ref(*attr),
                t.export(*export)
            ),
            HirInstKind::Slice { base, bounds } => {
                format!("slice base={} {}", t.operand(*base), t.slice_bounds(bounds))
            }
            HirInstKind::Format(parts) => format!("format {}", t.format_parts(parts)),
            HirInstKind::CheckConstructHead(head) => {
                format!("check_construct_head {}", t.operand(*head))
            }
            HirInstKind::PrepareConstructHead { head, name } => format!(
                "prepare_construct_head head={} name={}",
                t.operand(*head),
                t.name_ref(*name)
            ),
            HirInstKind::Construct { head, fields } => {
                let rendered: Vec<String> = fields
                    .iter()
                    .map(|(name, operand)| {
                        format!("{}: {}", t.name_ref(*name), t.operand(*operand))
                    })
                    .collect();
                format!(
                    "construct head={} fields=[{}]",
                    t.construct_head(head),
                    rendered.join(", ")
                )
            }
            HirInstKind::Call {
                callee,
                args,
                kwargs,
            } => format!(
                "call callee={} args={} kwargs={}",
                t.operand(*callee),
                t.operand_list(args),
                t.kwargs(kwargs)
            ),
            HirInstKind::MethodCall {
                receiver,
                method,
                method_id,
                method_flags,
                args,
                kwargs,
                export,
            } => format!(
                "method_call receiver={} method={} id={:?} flags={} args={} kwargs={} export={}",
                t.receiver(receiver),
                t.name_ref(*method),
                method_id,
                fmt_method_flags(*method_flags),
                t.operand_list(args),
                t.kwargs(kwargs),
                t.export(*export)
            ),
            HirInstKind::Await(task) => format!("await {}", t.operand(*task)),
            HirInstKind::AssignPlace { place, value, op } => format!(
                "assign_place place={} value={} op={}",
                t.place(place),
                t.operand(*value),
                fmt_optional_binary_op(*op)
            ),
            HirInstKind::ReadPlace(place) => format!("read_place place={}", t.place(place)),
            HirInstKind::TestPattern { pattern, value } => {
                format!("test_pattern p{} value={}", pattern.0, t.operand(*value))
            }
            HirInstKind::BindPattern { pattern, value } => {
                format!("bind_pattern p{} value={}", pattern.0, t.operand(*value))
            }
            HirInstKind::ResolveVariantHead {
                head,
                variant,
                fields,
            } => {
                let rendered: Vec<String> = fields.iter().map(|name| t.name_ref(*name)).collect();
                format!(
                    "resolve_variant_head head={} variant={} fields=[{}]",
                    t.operand(*head),
                    t.name_ref(*variant),
                    rendered.join(", ")
                )
            }
            HirInstKind::NoMatch(value) => format!("no_match {}", t.operand(*value)),
            HirInstKind::ValidateMapKey(value) => {
                format!("validate_map_key {}", t.operand(*value))
            }
            HirInstKind::ValidateEnumerate(value) => {
                format!("validate_enumerate {}", t.operand(*value))
            }
            HirInstKind::RangePrepare { start, stop, step } => format!(
                "range_prepare start={} stop={} step={}",
                t.operand(*start),
                t.operand(*stop),
                t.optional_operand(*step)
            ),
            HirInstKind::RangeNext { state } => format!("range_next state={}", t.operand(*state)),
            HirInstKind::Raise { kind, message } => format!(
                "raise kind={} message={}",
                t.name_ref(*kind),
                t.name_ref(*message)
            ),
            HirInstKind::Throw(value) => format!("throw {}", t.operand(*value)),
        }
    }

    fn write_region(&self, out: &mut String, region: &Region, depth: usize) {
        if region.stmts.is_empty() {
            let _ = writeln!(out, "{}(empty)", indent(depth));
            return;
        }
        for stmt in &region.stmts {
            self.write_stmt(out, stmt, depth);
        }
    }

    fn write_stmt(&self, out: &mut String, stmt: &HirStmt, depth: usize) {
        let pad = indent(depth);
        match stmt {
            HirStmt::Inst(inst) => {
                let _ = writeln!(out, "{pad}{}", self.fmt_inst(inst));
            }
            HirStmt::Bind {
                line,
                target,
                value_insts,
            } => {
                let _ = writeln!(
                    out,
                    "{pad}bind {} ; line={}",
                    self.fmt_bind_target(target),
                    fmt_line(*line)
                );
                if value_insts.is_empty() {
                    let _ = writeln!(out, "{}  (no value insts)", pad);
                }
                for inst in value_insts {
                    let _ = writeln!(out, "{}  {}", pad, self.fmt_inst(inst));
                }
            }
            HirStmt::If {
                line,
                cond,
                then_region,
                else_region,
            } => {
                let _ = writeln!(
                    out,
                    "{pad}if {} ; line={}",
                    self.tables.operand(*cond),
                    fmt_line(*line)
                );
                let _ = writeln!(out, "{pad}  then:");
                self.write_region(out, then_region, depth + 2);
                let _ = writeln!(out, "{pad}  else:");
                self.write_region(out, else_region, depth + 2);
            }
            HirStmt::While { line, cond, body } => {
                let _ = writeln!(
                    out,
                    "{pad}while {} ; line={}",
                    self.tables.operand(*cond),
                    fmt_line(*line)
                );
                let _ = writeln!(out, "{pad}  body:");
                self.write_region(out, body, depth + 2);
            }
            HirStmt::For {
                line,
                pattern,
                iter,
                body,
            } => {
                let _ = writeln!(
                    out,
                    "{pad}for pattern=p{} iter={} ; line={}",
                    pattern.0,
                    self.tables.operand(*iter),
                    fmt_line(*line)
                );
                let _ = writeln!(out, "{pad}  body:");
                self.write_region(out, body, depth + 2);
            }
            HirStmt::ForRange {
                line,
                iter_line,
                target,
                start,
                stop,
                step,
                body,
            } => {
                let _ = writeln!(
                    out,
                    "{pad}for_range target={} start={} stop={} step={} ; line={} iter_line={}",
                    self.fmt_bind_target(target),
                    self.tables.operand(*start),
                    self.tables.operand(*stop),
                    self.tables.optional_operand(*step),
                    fmt_line(*line),
                    fmt_line(*iter_line)
                );
                let _ = writeln!(out, "{pad}  body:");
                self.write_region(out, body, depth + 2);
            }
            HirStmt::ForEnumerate {
                line,
                iter_line,
                bind,
                iter,
                body,
            } => {
                let bind_text = match bind {
                    EnumerateBind::Pair(target) => {
                        format!("pair({})", self.fmt_bind_target(target))
                    }
                    EnumerateBind::Direct { index, value } => format!(
                        "direct(index={}, value={})",
                        self.fmt_bind_target(index),
                        self.fmt_bind_target(value)
                    ),
                };
                let _ = writeln!(
                    out,
                    "{pad}for_enumerate bind={} iter={} ; line={} iter_line={}",
                    bind_text,
                    self.tables.operand(*iter),
                    fmt_line(*line),
                    fmt_line(*iter_line)
                );
                let _ = writeln!(out, "{pad}  body:");
                self.write_region(out, body, depth + 2);
            }
            HirStmt::Match {
                line,
                scrutinee,
                arms,
                result,
            } => {
                let result_text = match result {
                    Some(target) => self.fmt_bind_target(target),
                    None => "none".to_string(),
                };
                let _ = writeln!(
                    out,
                    "{pad}match {} ; line={} result={}",
                    self.tables.operand(*scrutinee),
                    fmt_line(*line),
                    result_text
                );
                if arms.is_empty() {
                    let _ = writeln!(out, "{pad}  (no arms)");
                }
                for (index, arm) in arms.iter().enumerate() {
                    self.write_arm(out, index, arm, depth + 1);
                }
            }
            HirStmt::Try {
                line,
                try_region,
                catch_binding,
                catch_region,
                finally_region,
            } => {
                let _ = writeln!(out, "{pad}try ; line={}", fmt_line(*line));
                let _ = writeln!(out, "{pad}  try:");
                self.write_region(out, try_region, depth + 2);
                if catch_region.is_some() || catch_binding.is_some() {
                    let binding = catch_binding
                        .as_ref()
                        .map(|target| self.fmt_bind_target(target))
                        .unwrap_or_else(|| "none".to_string());
                    let _ = writeln!(out, "{pad}  catch binding={}:", binding);
                    match catch_region {
                        Some(region) => self.write_region(out, region, depth + 2),
                        None => {
                            let _ = writeln!(out, "{pad}    (none)");
                        }
                    }
                }
                if let Some(region) = finally_region {
                    let _ = writeln!(out, "{pad}  finally:");
                    self.write_region(out, region, depth + 2);
                }
            }
            HirStmt::Return { value, line } => {
                let _ = writeln!(
                    out,
                    "{pad}return {} ; line={}",
                    self.tables.optional_operand(*value),
                    fmt_line(*line)
                );
            }
            HirStmt::ReplResult { value, line } => {
                let _ = writeln!(
                    out,
                    "{pad}repl_result {} ; line={}",
                    self.tables.operand(*value),
                    fmt_line(*line)
                );
            }
            HirStmt::Break { line } => {
                let _ = writeln!(out, "{pad}break ; line={}", fmt_line(*line));
            }
            HirStmt::Continue { line } => {
                let _ = writeln!(out, "{pad}continue ; line={}", fmt_line(*line));
            }
            HirStmt::Throw { value, line } => {
                let _ = writeln!(
                    out,
                    "{pad}throw {} ; line={}",
                    self.tables.operand(*value),
                    fmt_line(*line)
                );
            }
            HirStmt::Cleanup(id) => {
                let _ = writeln!(out, "{pad}cleanup {}", self.fmt_cleanup_ref(*id));
            }
            HirStmt::InlineRegion {
                callee,
                body,
                cleanup,
            } => {
                let _ = writeln!(
                    out,
                    "{pad}inline callee={} cleanup={}",
                    self.tables.name_ref(*callee),
                    self.fmt_cleanup_ref(*cleanup)
                );
                let _ = writeln!(out, "{pad}  body:");
                self.write_region(out, body, depth + 2);
            }
        }
    }

    fn write_arm(&self, out: &mut String, index: usize, arm: &HirMatchArm, depth: usize) {
        let pad = indent(depth);
        let _ = writeln!(out, "{pad}arm {} pattern=p{}:", index, arm.pattern.0);
        if let Some(guard) = &arm.guard {
            let _ = writeln!(
                out,
                "{}guard line={} value={}:",
                indent(depth + 1),
                fmt_line(guard.line),
                self.tables.operand(guard.value)
            );
            self.write_region(out, &guard.region, depth + 2);
        }
        let _ = writeln!(out, "{}body:", indent(depth + 1));
        self.write_region(out, &arm.body, depth + 2);
        let result = self.tables.optional_operand(arm.result);
        let _ = writeln!(
            out,
            "{}result={} ; line={}",
            indent(depth + 1),
            result,
            fmt_line(arm.result_line)
        );
    }
}

fn write_hir_function(out: &mut String, function: &HirFunction, depth: usize) {
    let ctx = HirCtx::for_hir(function);
    let pad = indent(depth);
    let kind = if function.is_function {
        "function"
    } else {
        "module"
    };
    let _ = writeln!(
        out,
        "{pad}hir fn {:?} kind={} async={} flow_line_zero={} repl_result={}",
        function.name, kind, function.is_async, function.flow_line_zero, function.repl_result
    );
    write_params(
        out,
        depth + 1,
        "params",
        &function.params,
        &ctx.tables,
        Some(&ctx),
    );
    match function.self_slot {
        Some(slot) => {
            let _ = writeln!(out, "{}self: l{}", indent(depth + 1), slot.0);
        }
        None => {
            let _ = writeln!(out, "{}self: none", indent(depth + 1));
        }
    }
    write_capture_table(
        out,
        depth + 1,
        &function.capture_sources,
        &function.capture_names,
    );
    write_locals(out, depth + 1, &function.local_decls);
    let _ = writeln!(
        out,
        "{}children: {}",
        indent(depth + 1),
        function.children.len()
    );
    write_constants(out, depth + 1, &function.constants);
    write_names(out, depth + 1, &function.names);
    write_patterns(out, depth + 1, &ctx.tables, &function.patterns);
    write_cleanups(out, depth + 1, &function.cleanups);
    write_ownership(out, depth + 1, &function.value_classes);
    let _ = writeln!(out, "{}body:", indent(depth + 1));
    ctx.write_region(out, &function.body, depth + 2);
    if !function.children.is_empty() {
        let _ = writeln!(out, "{}child functions:", indent(depth + 1));
        for (index, child) in function.children.iter().enumerate() {
            let _ = writeln!(out, "{}child[{}]:", indent(depth + 2), index);
            write_hir_function(out, child, depth + 3);
        }
    }
}

// ---- SSA CFunction ---------------------------------------------------------

struct SsaCtx<'a> {
    function: &'a CFunction,
    tables: Tables<'a>,
}

impl<'a> SsaCtx<'a> {
    fn new(function: &'a CFunction) -> Self {
        Self {
            function,
            tables: Tables {
                constants: &function.constants,
                names: &function.names,
            },
        }
    }

    fn fmt_cleanup_ref(&self, id: CleanupId) -> String {
        match self.function.cleanups.get(id.index()) {
            Some(cleanup) => format!(
                "u{}(line={}, range={})",
                id.0,
                fmt_line(cleanup.line),
                fmt_watermark(cleanup.base, cleanup.end)
            ),
            None => format!("u{}(?)", id.0),
        }
    }

    fn fmt_inst(&self, inst: &SsaInst) -> String {
        let mut text = String::new();
        if !inst.results.is_empty() {
            let _ = write!(
                text,
                "{} = ",
                fmt_classed_results(&inst.results, &self.function.value_classes)
            );
        }
        text.push_str(&self.fmt_inst_kind(&inst.kind));
        let _ = write!(
            text,
            " ; line={} effects={}",
            fmt_line(inst.line),
            fmt_ir_effects(inst.effects())
        );
        if let Some(edge) = inst.error_edge {
            let _ = write!(text, " error_edge=b{}", edge.0);
        }
        text
    }

    fn fmt_inst_kind(&self, kind: &SsaInstKind) -> String {
        let t = &self.tables;
        match kind {
            SsaInstKind::Const(id) => format!("const {}", t.const_ref(*id)),
            SsaInstKind::Clone(operand) => format!("clone {}", t.operand(*operand)),
            SsaInstKind::Drop(operand) => format!("drop {}", t.operand(*operand)),
            SsaInstKind::ParamBound(index) => format!("param_bound {index}"),
            SsaInstKind::LoadSlot(slot) => format!("load_slot {}", t.slot_ref(*slot)),
            SsaInstKind::StoreSlot { slot, value } => {
                format!("store_slot {} = {}", t.slot_ref(*slot), t.operand(*value))
            }
            SsaInstKind::Unary { op, value } => {
                format!("unary {} {}", fmt_unary_op(*op), t.operand(*value))
            }
            SsaInstKind::Binary { op, lhs, rhs } => format!(
                "binary {} {}, {}",
                fmt_binary_op(*op),
                t.operand(*lhs),
                t.operand(*rhs)
            ),
            SsaInstKind::Truthy(value) => format!("truthy {}", t.operand(*value)),
            SsaInstKind::Index { base, key } => {
                format!("index base={} key={}", t.operand(*base), t.operand(*key))
            }
            SsaInstKind::GetAttr { base, attr, export } => format!(
                "get_attr base={} attr={} export={}",
                t.operand(*base),
                t.name_ref(*attr),
                t.export(*export)
            ),
            SsaInstKind::Slice { base, bounds } => {
                format!("slice base={} {}", t.operand(*base), t.slice_bounds(bounds))
            }
            SsaInstKind::Format(parts) => format!("format {}", t.format_parts(parts)),
            SsaInstKind::MakeList(items) => format!("make_list {}", t.operand_list(items)),
            SsaInstKind::MakeMap(pairs) => {
                let rendered: Vec<String> = pairs
                    .iter()
                    .map(|(key, value)| format!("{}: {}", t.operand(*key), t.operand(*value)))
                    .collect();
                format!("make_map {{{}}}", rendered.join(", "))
            }
            SsaInstKind::CheckConstructHead(head) => {
                format!("check_construct_head {}", t.operand(*head))
            }
            SsaInstKind::PrepareConstructHead { head, name } => format!(
                "prepare_construct_head head={} name={}",
                t.operand(*head),
                t.name_ref(*name)
            ),
            SsaInstKind::Construct { head, fields } => {
                let rendered: Vec<String> = fields
                    .iter()
                    .map(|(name, operand)| {
                        format!("{}: {}", t.name_ref(*name), t.operand(*operand))
                    })
                    .collect();
                format!(
                    "construct head={} fields=[{}]",
                    t.construct_head(head),
                    rendered.join(", ")
                )
            }
            SsaInstKind::MakeClosure(function) => format!("make_closure fn#{}", function.0),
            SsaInstKind::Call {
                callee,
                args,
                kwargs,
            } => format!(
                "call callee={} args={} kwargs={}",
                t.operand(*callee),
                t.operand_list(args),
                t.kwargs(kwargs)
            ),
            SsaInstKind::MethodCall {
                receiver,
                method,
                method_id,
                method_flags,
                args,
                kwargs,
                export,
            } => format!(
                "method_call receiver={} method={} id={:?} flags={} args={} kwargs={} export={}",
                t.receiver(receiver),
                t.name_ref(*method),
                method_id,
                fmt_method_flags(*method_flags),
                t.operand_list(args),
                t.kwargs(kwargs),
                t.export(*export)
            ),
            SsaInstKind::AssignPlace { place, value, op } => format!(
                "assign_place place={} value={} op={}",
                t.place(place),
                t.operand(*value),
                fmt_optional_binary_op(*op)
            ),
            SsaInstKind::TestPattern { pattern, value } => {
                format!("test_pattern p{} value={}", pattern.0, t.operand(*value))
            }
            SsaInstKind::BindPattern { pattern, value } => {
                format!("bind_pattern p{} value={}", pattern.0, t.operand(*value))
            }
            SsaInstKind::ResolveVariantHead {
                head,
                variant,
                fields,
            } => {
                let rendered: Vec<String> = fields.iter().map(|name| t.name_ref(*name)).collect();
                format!(
                    "resolve_variant_head head={} variant={} fields=[{}]",
                    t.operand(*head),
                    t.name_ref(*variant),
                    rendered.join(", ")
                )
            }
            SsaInstKind::NoMatch(value) => format!("no_match {}", t.operand(*value)),
            SsaInstKind::ValidateMapKey(value) => {
                format!("validate_map_key {}", t.operand(*value))
            }
            SsaInstKind::ValidateEnumerate(value) => {
                format!("validate_enumerate {}", t.operand(*value))
            }
            SsaInstKind::RangePrepare { start, stop, step } => format!(
                "range_prepare start={} stop={} step={}",
                t.operand(*start),
                t.operand(*stop),
                t.optional_operand(*step)
            ),
            SsaInstKind::RangeNext { state } => {
                format!("range_next state={}", t.operand(*state))
            }
            SsaInstKind::IterPrepare { iter, slot } => {
                format!("iter_prepare iter={} slot=l{}", t.operand(*iter), slot.0)
            }
            SsaInstKind::IterNext { slot } => format!("iter_next slot=l{}", slot.0),
            SsaInstKind::Raise { kind, message } => format!(
                "raise kind={} message={}",
                t.name_ref(*kind),
                t.name_ref(*message)
            ),
            SsaInstKind::LoadUndefined(name) => format!("load_undefined {}", t.name_ref(*name)),
            SsaInstKind::Throw(value) => format!("throw {}", t.operand(*value)),
            SsaInstKind::Guard(condition) => format!("guard {}", t.operand(*condition)),
            SsaInstKind::Safepoint => "safepoint".to_string(),
            SsaInstKind::SafepointWaived => "safepoint_waived".to_string(),
            SsaInstKind::CleanupPoint(id) => {
                format!("cleanup_point {}", self.fmt_cleanup_ref(*id))
            }
            SsaInstKind::ClearRange { base, end } => {
                format!("clear_range {}", fmt_watermark(*base, *end))
            }
        }
    }

    fn fmt_target(&self, target: BlockId, args: &[Operand]) -> String {
        format!("b{}({})", target.0, self.tables.operand_args(args))
    }

    fn fmt_terminator(&self, term: &Terminator) -> String {
        let t = &self.tables;
        match term {
            Terminator::Jump(target, args) => {
                format!("jump {}", self.fmt_target(*target, args))
            }
            Terminator::Branch {
                cond,
                then_target,
                else_target,
            } => format!(
                "branch cond={} then={} else={}",
                t.operand(*cond),
                self.fmt_target(then_target.0, &then_target.1),
                self.fmt_target(else_target.0, &else_target.1)
            ),
            Terminator::Switch {
                scrutinee,
                cases,
                default,
            } => {
                let rendered: Vec<String> = cases.iter().map(|case| self.fmt_case(case)).collect();
                format!(
                    "switch scrutinee={} cases=[{}] default={}",
                    t.operand(*scrutinee),
                    rendered.join(", "),
                    self.fmt_target(default.0, &default.1)
                )
            }
            Terminator::Return(value) => match value {
                Some(value) => format!("return {}", t.operand(*value)),
                None => "return none".to_string(),
            },
            Terminator::Flow { kind, line } => format!(
                "flow {} ; line={}",
                match kind {
                    FlowKind::Break => "break",
                    FlowKind::Continue => "continue",
                    FlowKind::Return => "return",
                },
                fmt_line(*line)
            ),
            Terminator::Throw { value, line } => {
                format!("throw {} ; line={}", t.operand(*value), fmt_line(*line))
            }
            Terminator::Await {
                task,
                resume,
                error_edge,
                line,
            } => {
                let resume_text = format!("b{}(param=v{})", resume.0.0, resume.1.0);
                let error_text = match error_edge {
                    Some(edge) => format!("b{}", edge.0),
                    None => "none".to_string(),
                };
                format!(
                    "await task={} resume={} error_edge={} ; line={} effects={}",
                    t.operand(*task),
                    resume_text,
                    error_text,
                    fmt_line(*line),
                    "can_error|suspends"
                )
            }
            Terminator::Unreachable => "unreachable".to_string(),
        }
    }

    fn fmt_case(&self, case: &SwitchCase) -> String {
        format!(
            "{} -> {}",
            self.tables.operand(case.value),
            self.fmt_target(case.target, &case.args)
        )
    }
}

fn write_ssa_function(out: &mut String, function: &CFunction, depth: usize) {
    let ctx = SsaCtx::new(function);
    let hir_ctx = HirCtx::for_ssa(function);
    let pad = indent(depth);
    let kind = if function.is_function {
        "function"
    } else {
        "module"
    };
    let _ = writeln!(
        out,
        "{pad}ssa fn {:?} kind={} async={} entry=b{}",
        function.name, kind, function.is_async, function.entry.0
    );
    if function.params.is_empty() {
        let _ = writeln!(out, "{}params: (none)", indent(depth + 1));
    } else {
        let rendered: Vec<String> = function
            .params
            .iter()
            .map(|value| fmt_classed_value(*value, &function.value_classes))
            .collect();
        let _ = writeln!(
            out,
            "{}params: [{}]",
            indent(depth + 1),
            rendered.join(", ")
        );
    }
    write_params(
        out,
        depth + 1,
        "param_decls",
        &function.param_decls,
        &ctx.tables,
        Some(&hir_ctx),
    );
    write_locals(out, depth + 1, &function.locals);
    write_capture_table(out, depth + 1, &function.captures, &function.capture_names);
    write_constants(out, depth + 1, &function.constants);
    write_names(out, depth + 1, &function.names);
    write_patterns(out, depth + 1, &ctx.tables, &function.patterns);
    write_cleanups(out, depth + 1, &function.cleanups);
    write_ownership(out, depth + 1, &function.value_classes);
    if function.blocks.is_empty() {
        let _ = writeln!(out, "{}blocks: (none)", indent(depth + 1));
        return;
    }
    let _ = writeln!(out, "{}blocks:", indent(depth + 1));
    for (index, block) in function.blocks.iter().enumerate() {
        write_ssa_block(out, &ctx, function, index, block, depth + 2);
    }
}

fn write_ssa_block(
    out: &mut String,
    ctx: &SsaCtx<'_>,
    function: &CFunction,
    index: usize,
    block: &SsaBlock,
    depth: usize,
) {
    let pad = indent(depth);
    let id = BlockId(index as u32);
    let entry = if id == function.entry { " (entry)" } else { "" };
    let params: Vec<String> = block
        .params
        .iter()
        .map(|value| fmt_classed_value(*value, &function.value_classes))
        .collect();
    let _ = writeln!(
        out,
        "{pad}block b{}{} params=[{}]:",
        id.0,
        entry,
        params.join(", ")
    );
    let inst_pad = indent(depth + 1);
    for inst in &block.insts {
        let _ = writeln!(out, "{inst_pad}{}", ctx.fmt_inst(inst));
    }
    let _ = writeln!(out, "{inst_pad}term: {}", ctx.fmt_terminator(&block.term));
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

    fn fmt_pattern_desc(&self, pattern: &PatternDesc) -> String {
        match pattern {
            PatternDesc::Wildcard => "_".to_string(),
            PatternDesc::Bind(target) => format!("bind({})", self.fmt_binding_target(*target)),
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

    fn fmt_inst(&self, index: usize, inst: &lir::LirInst) -> String {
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
        format!(
            "callee={} args={} kwargs={}",
            ctx.fmt_lir_value(desc.callee),
            ctx.fmt_lir_values(&desc.args),
            ctx.fmt_lir_kwargs(&desc.kwargs)
        )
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
mod tests {
    use super::hir::HirMatchGuard;
    use super::*;
    use crate::interpreter::vm::compiler::{ModuleContext, RootOptions};
    use crate::interpreter::vm::ir::hir::from_ast::lower_program;
    use crate::interpreter::vm::ir::lir::{
        lower_function, lower_functions, verify_lir_function as verify_lir,
    };
    use crate::interpreter::vm::ir::passes::normalize_function;
    use crate::interpreter::vm::ir::ssa::{build_function, verify_function as verify_ssa};
    use levitas_core::ops::MethodId;
    use levitas_core::value::Value;
    use levitas_syntax::ast::Stmt;
    use levitas_syntax::parse_source;

    fn module_context(stmts: &[Stmt]) -> ModuleContext {
        let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(stmts)
            .into_iter()
            .collect();
        names.sort();
        let globals = names
            .into_iter()
            .enumerate()
            .map(|(index, name)| (name, index as u16))
            .collect();
        ModuleContext {
            globals,
            ..Default::default()
        }
    }

    fn pipeline(source: &str) -> (HirFunction, Vec<CFunction>, Vec<LFunction>) {
        let stmts = parse_source(source).expect("parse");
        let module = module_context(&stmts);
        let mut hir = lower_program(&stmts, &module, RootOptions::default()).expect("AST -> HIR");
        normalize_function(&mut hir);
        let mut ssa = Vec::new();
        fn build_tree(hir: &HirFunction, out: &mut Vec<CFunction>) {
            let function = build_function(hir)
                .unwrap_or_else(|error| panic!("HIR -> SSA failed for '{}': {error:?}", hir.name));
            verify_ssa(&function).unwrap_or_else(|errors| {
                panic!("SSA verify failed for '{}': {errors:?}", hir.name)
            });
            out.push(function);
            for child in &hir.children {
                build_tree(child, out);
            }
        }
        build_tree(&hir, &mut ssa);
        let lir = lower_functions(&ssa).expect("SSA -> LIR");
        for function in &lir {
            verify_lir(function).unwrap_or_else(|errors| {
                panic!("LIR verify failed for '{}': {errors:?}", function.name)
            });
        }
        (hir, ssa, lir)
    }

    fn named_ssa<'a>(functions: &'a [CFunction], name: &str) -> &'a CFunction {
        functions
            .iter()
            .find(|function| function.name == name)
            .unwrap_or_else(|| panic!("missing SSA function {name}"))
    }

    fn named_lir<'a>(functions: &'a [LFunction], name: &str) -> &'a LFunction {
        functions
            .iter()
            .find(|function| function.name == name)
            .unwrap_or_else(|| panic!("missing LIR function {name}"))
    }

    fn section<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
        let offset = text
            .find(start)
            .unwrap_or_else(|| panic!("missing section start {start:?}"));
        let rest = &text[offset..];
        let length = rest.find(end).unwrap_or(rest.len());
        &rest[..length]
    }

    fn assert_ordered(text: &str, needles: &[&str]) {
        let mut last = 0usize;
        for needle in needles {
            let position = text[last..]
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} after byte {last}"))
                + last;
            assert!(
                position >= last,
                "needle {needle:?} out of order in dump:\n{text}"
            );
            last = position + needle.len();
        }
    }

    const HIR_TEST_NAMES: [&str; 8] = ["x", "foo", "Shape", "Circle", "r", "type", "bad", "done"];

    fn hand_hir(order: [(ValueId, ValueClass); 4]) -> HirFunction {
        let mut function = HirFunction::new("demo");
        function.is_function = true;
        function.is_async = true;
        function.flow_line_zero = true;
        function.repl_result = true;
        function.names = HIR_TEST_NAMES
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        function.constants = vec![Value::int(7), Value::str("hi")];
        function.local_decls = vec![
            LocalDecl {
                name: "self".into(),
            },
            LocalDecl { name: "x".into() },
        ];
        function.self_slot = Some(LocalId(0));
        function.params = vec![
            ParamDecl {
                name: "x".into(),
                local: LocalId(1),
                has_default: true,
                default: Some(ParamDefault {
                    region: Region::new(vec![HirStmt::Inst(HirInst::new(
                        HirInstKind::Const(ConstId(0)),
                        vec![ValueId(30)],
                        Line::new(2),
                    ))]),
                    value: Operand::Value(ValueId(30)),
                    line: Line::new(2),
                }),
            },
            ParamDecl {
                name: "y".into(),
                local: LocalId(2),
                has_default: false,
                default: None,
            },
        ];
        function.capture_sources = vec![
            CaptureSource::ParentLocal(LocalId(1)),
            CaptureSource::ParentCapture(CaptureIdx(0)),
        ];
        function.capture_names = vec!["x".into(), "outer".into()];
        function.patterns = vec![
            Pattern::Wildcard,
            Pattern::Bind(ValueTarget::Local(LocalId(1))),
            Pattern::List(vec![
                Pattern::Literal(ConstId(0)),
                Pattern::Bind(ValueTarget::Global(GlobalSlot(2))),
            ]),
            Pattern::Variant {
                root: PatternHeadRoot::Slot(SlotRef::Local(LocalId(0))),
                head: vec![NameId(2)],
                variant: NameId(3),
                fields: vec![(NameId(4), Pattern::Wildcard)],
                resolved_head: Some(Operand::Value(ValueId(0))),
            },
            Pattern::Variant {
                root: PatternHeadRoot::Const(ConstId(0)),
                head: vec![NameId(5)],
                variant: NameId(6),
                fields: Vec::new(),
                resolved_head: None,
            },
            Pattern::Variant {
                root: PatternHeadRoot::Undefined(NameId(7)),
                head: vec![NameId(7)],
                variant: NameId(7),
                fields: Vec::new(),
                resolved_head: None,
            },
        ];
        function.cleanups = vec![
            CleanupPoint {
                line: Line::new(4),
                base: 0,
                end: 4,
            },
            CleanupPoint {
                line: Line::new(9),
                base: 2,
                end: 0,
            },
        ];
        for (value, class) in order {
            function.annotate_value(value, class);
        }

        let mut body = Vec::new();
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Const(ConstId(0)),
            vec![ValueId(0)],
            Line::new(1),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::List(vec![Operand::Value(ValueId(0)), Operand::Const(ConstId(0))]),
            vec![ValueId(3)],
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Map(vec![(
                Operand::Const(ConstId(0)),
                Operand::Value(ValueId(0)),
            )]),
            vec![ValueId(4)],
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::MakeClosure(FunctionId(0)),
            vec![ValueId(5)],
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadLocal(LocalId(1)),
            vec![ValueId(6)],
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::StoreLocal {
                local: LocalId(1),
                value: Operand::Value(ValueId(0)),
            },
            Vec::new(),
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadCapture(CaptureIdx(0)),
            vec![ValueId(7)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadGlobal(GlobalSlot(0)),
            vec![ValueId(8)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::StoreGlobal {
                global: GlobalSlot(0),
                value: Operand::Value(ValueId(0)),
            },
            Vec::new(),
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadImport {
                slot: ImportSlot(0),
                name: NameId(0),
            },
            vec![ValueId(9)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadName(NameId(0)),
            vec![ValueId(11)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadUndefined(NameId(1)),
            Vec::new(),
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ParamBound(0),
            vec![ValueId(12)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Unary {
                op: UnaryOp::Not,
                value: Operand::Value(ValueId(0)),
            },
            vec![ValueId(13)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Binary {
                op: BinaryOp::Add,
                lhs: Operand::Value(ValueId(0)),
                rhs: Operand::Const(ConstId(0)),
            },
            vec![ValueId(1)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Truthy(Operand::Value(ValueId(0))),
            vec![ValueId(10)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Index {
                base: Operand::Value(ValueId(0)),
                key: Operand::Const(ConstId(0)),
            },
            vec![ValueId(14)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::GetAttr {
                base: Operand::Value(ValueId(0)),
                attr: NameId(1),
                export: Some(ExportSlot(3)),
            },
            vec![ValueId(15)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Slice {
                base: Operand::Value(ValueId(0)),
                bounds: SliceBounds {
                    start: Some(Operand::Value(ValueId(0))),
                    stop: None,
                    step: Some(Operand::Const(ConstId(0))),
                },
            },
            vec![ValueId(16)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Format(vec![
                FormatPart::Text("val=".into()),
                FormatPart::Value(Operand::Value(ValueId(0))),
            ]),
            vec![ValueId(17)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::CheckConstructHead(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::PrepareConstructHead {
                head: Operand::Value(ValueId(0)),
                name: NameId(2),
            },
            vec![ValueId(18), ValueId(19)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Construct {
                head: ConstructHead::Dotted {
                    head: Operand::Value(ValueId(0)),
                    variant_selected: Operand::Value(ValueId(18)),
                    variant: NameId(3),
                },
                fields: vec![(NameId(4), Operand::Value(ValueId(1)))],
            },
            vec![ValueId(20)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Call {
                callee: Operand::Value(ValueId(0)),
                args: vec![Operand::Value(ValueId(1))],
                kwargs: vec![(NameId(0), Operand::Const(ConstId(1)))],
            },
            vec![ValueId(2)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::MethodCall {
                receiver: MethodReceiver::Place(Place {
                    root: SlotRef::Local(LocalId(1)),
                    segments: vec![
                        PlaceSegment::Attr(NameId(4)),
                        PlaceSegment::Index(Operand::Value(ValueId(0))),
                    ],
                }),
                method: NameId(5),
                method_id: MethodId::Append,
                method_flags: MethodFlags::MUTATING_NAME.union(MethodFlags::CHANNEL),
                args: vec![Operand::Value(ValueId(1))],
                kwargs: Vec::new(),
                export: Some(ExportSlot(2)),
            },
            vec![ValueId(21)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Await(Operand::Value(ValueId(0))),
            vec![ValueId(22)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::AssignPlace {
                place: Place {
                    root: SlotRef::Global(GlobalSlot(1)),
                    segments: vec![
                        PlaceSegment::Attr(NameId(4)),
                        PlaceSegment::Index(Operand::Value(ValueId(0))),
                    ],
                },
                value: Operand::Value(ValueId(0)),
                op: Some(BinaryOp::Add),
            },
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ReadPlace(Place {
                root: SlotRef::Capture(CaptureIdx(0)),
                segments: Vec::new(),
            }),
            vec![ValueId(23)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::TestPattern {
                pattern: PatternId(0),
                value: Operand::Value(ValueId(0)),
            },
            vec![ValueId(24)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::BindPattern {
                pattern: PatternId(1),
                value: Operand::Value(ValueId(0)),
            },
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ResolveVariantHead {
                head: Operand::Value(ValueId(0)),
                variant: NameId(3),
                fields: vec![NameId(4), NameId(5)],
            },
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::NoMatch(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ValidateMapKey(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ValidateEnumerate(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::RangePrepare {
                start: Operand::Const(ConstId(0)),
                stop: Operand::Value(ValueId(0)),
                step: Some(Operand::Const(ConstId(0))),
            },
            vec![ValueId(25)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::RangeNext {
                state: Operand::Value(ValueId(25)),
            },
            vec![ValueId(26), ValueId(27), ValueId(28)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Raise {
                kind: NameId(5),
                message: NameId(6),
            },
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Throw(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Bind {
            line: Line::new(4),
            target: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
            value_insts: vec![HirInst::new(
                HirInstKind::LoadLocal(LocalId(1)),
                vec![ValueId(29)],
                Line::new(4),
            )],
        });
        body.push(HirStmt::If {
            line: Line::new(4),
            cond: Operand::Value(ValueId(0)),
            then_region: Region::new(vec![HirStmt::Inst(HirInst::new(
                HirInstKind::Truthy(Operand::Value(ValueId(0))),
                vec![ValueId(31)],
                Line::new(4),
            ))]),
            else_region: Region::default(),
        });
        body.push(HirStmt::While {
            line: Line::new(5),
            cond: Operand::Value(ValueId(0)),
            body: Region::new(vec![
                HirStmt::Inst(HirInst::new(
                    HirInstKind::StoreLocal {
                        local: LocalId(1),
                        value: Operand::Value(ValueId(1)),
                    },
                    Vec::new(),
                    Line::new(5),
                )),
                HirStmt::Break { line: Line::new(5) },
            ]),
        });
        body.push(HirStmt::For {
            line: Line::new(6),
            pattern: PatternId(0),
            iter: Operand::Value(ValueId(0)),
            body: Region::new(vec![HirStmt::Continue { line: Line::new(6) }]),
        });
        body.push(HirStmt::ForRange {
            line: Line::new(7),
            iter_line: Line::new(7),
            target: BindTarget::Slot(ValueTarget::Global(GlobalSlot(0))),
            start: Operand::Const(ConstId(0)),
            stop: Operand::Value(ValueId(0)),
            step: Some(Operand::Const(ConstId(0))),
            body: Region::new(vec![HirStmt::Cleanup(CleanupId(0))]),
        });
        body.push(HirStmt::ForEnumerate {
            line: Line::new(8),
            iter_line: Line::new(8),
            bind: EnumerateBind::Direct {
                index: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
                value: BindTarget::Pattern(PatternId(2)),
            },
            iter: Operand::Value(ValueId(0)),
            body: Region::default(),
        });
        body.push(HirStmt::Match {
            line: Line::new(8),
            scrutinee: Operand::Value(ValueId(0)),
            arms: vec![HirMatchArm {
                pattern: PatternId(0),
                guard: Some(HirMatchGuard {
                    region: Region::new(vec![HirStmt::Inst(HirInst::new(
                        HirInstKind::Truthy(Operand::Value(ValueId(0))),
                        vec![ValueId(32)],
                        Line::new(8),
                    ))]),
                    value: Operand::Value(ValueId(0)),
                    line: Line::new(8),
                }),
                body: Region::new(vec![HirStmt::Return {
                    value: Some(Operand::Value(ValueId(0))),
                    line: Line::new(8),
                }]),
                result: Some(Operand::Value(ValueId(0))),
                result_line: Line::new(8),
            }],
            result: Some(BindTarget::Pattern(PatternId(3))),
        });
        body.push(HirStmt::Try {
            line: Line::new(9),
            try_region: Region::new(vec![HirStmt::Inst(HirInst::new(
                HirInstKind::Await(Operand::Value(ValueId(0))),
                vec![ValueId(33)],
                Line::new(9),
            ))]),
            catch_binding: Some(BindTarget::Slot(ValueTarget::Local(LocalId(1)))),
            catch_region: Some(Region::default()),
            finally_region: Some(Region::new(vec![
                HirStmt::Cleanup(CleanupId(0)),
                HirStmt::Inst(HirInst::new(
                    HirInstKind::Call {
                        callee: Operand::Value(ValueId(0)),
                        args: vec![Operand::Value(ValueId(1))],
                        kwargs: Vec::new(),
                    },
                    vec![ValueId(34)],
                    Line::new(9),
                )),
            ])),
        });
        body.push(HirStmt::Return {
            value: Some(Operand::Value(ValueId(0))),
            line: Line::new(10),
        });
        body.push(HirStmt::Throw {
            value: Operand::Value(ValueId(0)),
            line: Line::new(10),
        });
        body.push(HirStmt::Cleanup(CleanupId(1)));
        body.push(HirStmt::InlineRegion {
            callee: NameId(1),
            body: Region::new(vec![HirStmt::Inst(HirInst::new(
                HirInstKind::Truthy(Operand::Value(ValueId(0))),
                vec![ValueId(35)],
                Line::new(11),
            ))]),
            cleanup: CleanupId(1),
        });
        body.push(HirStmt::Break {
            line: Line::new(12),
        });
        body.push(HirStmt::Continue {
            line: Line::new(12),
        });
        function.body = Region::new(body);

        let mut child = HirFunction::new("child");
        child.is_function = true;
        child.body = Region::new(vec![HirStmt::Return {
            value: None,
            line: Line::new(1),
        }]);
        function.children.push(child);
        function
    }

    #[test]
    fn hand_hir_dump_formats_headers_statements_and_annotations() {
        let dump = dump_hir(&hand_hir([
            (ValueId(10), ValueClass::Unknown),
            (ValueId(2), ValueClass::SharedHandle),
            (ValueId(1), ValueClass::Owned),
            (ValueId(0), ValueClass::Scalar),
        ]));
        assert!(dump.starts_with(
            "hir fn \"demo\" kind=function async=true flow_line_zero=true repl_result=true\n"
        ));
        assert!(dump.contains(
            "    p0 name=\"x\" local=l1 has_default=true default=some(line=2 value=v30)"
        ));
        assert!(dump.contains("    p1 name=\"y\" local=l2 has_default=false default=none"));
        assert!(
            dump.contains(
                "      default region:\n        v30:? = const k0(7) ; line=2 effects=pure"
            )
        );
        assert!(dump.contains("  self: l0"));
        assert!(dump.contains(
            "  captures:\n    c0 name=\"x\" source=parent.local(l1)\n    c1 name=\"outer\" source=parent.capture(c0)"
        ));
        assert!(dump.contains("  locals:\n    l0 name=\"self\"\n    l1 name=\"x\""));
        assert!(dump.contains("  children: 1"));
        assert!(dump.contains("  constants:\n    k0 = 7\n    k1 = \"hi\""));
        assert!(dump.contains("  names:\n    n0 = \"x\""));
        assert!(dump.contains("  patterns:"));
        assert!(dump.contains("    p0 = _"));
        assert!(dump.contains("    p1 = bind(local(l1))"));
        assert!(dump.contains("    p2 = list[lit k0(7), bind(global(g2))]"));
        assert!(dump.contains(
            "    p3 = variant root=slot(local(l0)) head=[n2(\"Shape\")] variant=n3(\"Circle\") fields=[n4(\"r\"): _] resolved_head=v0"
        ));
        assert!(dump.contains(
            "    p4 = variant root=const k0(7) head=[n5(\"type\")] variant=n6(\"bad\") fields=[] resolved_head=none"
        ));
        assert!(dump.contains(
            "    p5 = variant root=undefined n7(\"done\") head=[n7(\"done\")] variant=n7(\"done\") fields=[] resolved_head=none"
        ));
        assert!(
            dump.contains(
                "  cleanups:\n    u0 line=4 range=0..4\n    u1 line=9 range=2..frame_end"
            )
        );
        assert!(dump.contains(
            "  ownership:\n    v0 = scalar\n    v1 = owned\n    v2 = shared_handle\n    v10 = unknown\n  body:"
        ));

        // Instruction results, ownership annotations, lines, effects, and op details.
        assert!(dump.contains("    v0:scalar = const k0(7) ; line=1 effects=pure"));
        assert!(dump.contains("    v1:owned = binary add v0, k0(7) ; line=4 effects=can_error"));
        assert!(dump.contains(
            "    v2:shared_handle = call callee=v0 args=[v1] kwargs=[n0(\"x\"): k1(\"hi\")] ; line=5 effects=can_error|reads_env|writes_env|calls|allocates|safepoint"
        ));
        assert!(dump.contains("    store_local l1 = v0 ; line=2 effects=writes_env"));
        assert!(
            dump.contains(
                "    v9:? = load_import slot=0 name=n0(\"x\") ; line=3 effects=reads_env"
            )
        );
        assert!(dump.contains("    load_undefined n1(\"foo\") ; line=3 effects=can_error"));
        assert!(dump.contains(
            "    v15:? = get_attr base=v0 attr=n1(\"foo\") export=e3 ; line=4 effects=can_error"
        ));
        assert!(dump.contains(
            "    v16:? = slice base=v0 start=v0 stop=none step=k0(7) ; line=4 effects=can_error|allocates"
        ));
        assert!(
            dump.contains(
                "    v17:? = format [text \"val=\", value v0] ; line=5 effects=allocates"
            )
        );
        assert!(dump.contains(
            "    (v18:?, v19:?) = prepare_construct_head head=v0 name=n2(\"Shape\") ; line=5 effects=can_error|reads_env|allocates"
        ));
        assert!(dump.contains(
            "    v20:? = construct head=dotted(head=v0, variant_selected=v18, variant=n3(\"Circle\")) fields=[n4(\"r\"): v1] ; line=5 effects=can_error|allocates"
        ));
        assert!(dump.contains(
            "    v21:? = method_call receiver=place(local(l1).attr(n4(\"r\"))[v0]) method=n5(\"type\") id=Append flags=mutating_name|channel args=[v1] kwargs=[] export=e2 ; line=5 effects=can_error|reads_env|writes_env|calls|allocates|safepoint"
        ));
        assert!(dump.contains(
            "    assign_place place=global(g1).attr(n4(\"r\"))[v0] value=v0 op=add ; line=6 effects=can_error|reads_env|writes_env|allocates"
        ));
        assert!(dump.contains("    v24:? = test_pattern p0 value=v0 ; line=6 effects=pure"));
        assert!(
            dump.contains("    bind_pattern p1 value=v0 ; line=6 effects=can_error|writes_env")
        );
        assert!(dump.contains(
            "    v25:? = range_prepare start=k0(7) stop=v0 step=k0(7) ; line=6 effects=can_error"
        ));
        assert!(
            dump.contains("    (v26:?, v27:?, v28:?) = range_next state=v25 ; line=6 effects=pure")
        );
        assert!(dump.contains(
            "    raise kind=n5(\"type\") message=n6(\"bad\") ; line=6 effects=can_error"
        ));

        // Structured statements and regions.
        assert!(dump.contains(
            "    bind local(l1) ; line=4\n      v29:? = load_local l1 ; line=4 effects=can_error|reads_env"
        ));
        assert!(dump.contains("    if v0 ; line=4\n      then:\n        v31:? = truthy v0"));
        assert!(dump.contains("      else:\n        (empty)"));
        assert!(dump.contains("    while v0 ; line=5\n      body:"));
        assert!(dump.contains("        break ; line=5"));
        assert!(dump.contains(
            "    for pattern=p0 iter=v0 ; line=6\n      body:\n        continue ; line=6"
        ));
        assert!(dump.contains(
            "    for_range target=global(g0) start=k0(7) stop=v0 step=k0(7) ; line=7 iter_line=7"
        ));
        assert!(dump.contains(
            "    for_enumerate bind=direct(index=local(l1), value=pattern p2) iter=v0 ; line=8 iter_line=8"
        ));
        assert!(dump.contains(
            "    match v0 ; line=8 result=pattern p3\n      arm 0 pattern=p0:\n        guard line=8 value=v0:\n          v32:? = truthy v0 ; line=8 effects=pure\n        body:\n          return v0 ; line=8\n        result=v0 ; line=8"
        ));
        assert!(dump.contains(
            "    try ; line=9\n      try:\n        v33:? = await v0 ; line=9 effects=can_error|suspends\n      catch binding=local(l1):\n        (empty)\n      finally:\n        cleanup u0(line=4, range=0..4)"
        ));
        assert!(dump.contains("    cleanup u1(line=9, range=2..frame_end)"));
        assert!(dump.contains(
            "    inline callee=n1(\"foo\") cleanup=u1(line=9, range=2..frame_end)\n      body:\n        v35:? = truthy v0"
        ));
        assert!(dump.contains("    throw v0 ; line=10\n"));
        assert!(dump.contains("    return v0 ; line=10"));
        assert!(dump.contains("    break ; line=12"));
        assert!(dump.contains("    continue ; line=12"));
        assert!(dump.contains(
            "  child functions:\n    child[0]:\n      hir fn \"child\" kind=function async=false"
        ));

        // HashMap insertion order must not affect the dump.
        let reversed = dump_hir(&hand_hir([
            (ValueId(0), ValueClass::Scalar),
            (ValueId(1), ValueClass::Owned),
            (ValueId(2), ValueClass::SharedHandle),
            (ValueId(10), ValueClass::Unknown),
        ]));
        assert_eq!(dump, reversed);
    }

    fn hand_ssa(order: [(ValueId, ValueClass); 4]) -> CFunction {
        let mut function = CFunction::new("ssa_demo");
        function.is_function = true;
        function.is_async = true;
        function.entry = BlockId(0);
        function.locals = vec![LocalDecl { name: "x".into() }];
        function.captures = vec![CaptureSource::ParentLocal(LocalId(0))];
        function.capture_names = vec!["x".into()];
        function.param_decls = vec![ParamDecl {
            name: "x".into(),
            local: LocalId(0),
            has_default: true,
            default: Some(ParamDefault {
                region: Region::new(vec![HirStmt::Inst(HirInst::new(
                    HirInstKind::Const(ConstId(0)),
                    vec![ValueId(0)],
                    Line::new(1),
                ))]),
                value: Operand::Value(ValueId(0)),
                line: Line::new(1),
            }),
        }];
        function.constants = vec![Value::int(1), Value::str("v")];
        function.names = vec!["x".into(), "append".into(), "type".into(), "bad".into()];
        function.patterns = vec![Pattern::Wildcard];
        function.cleanups = vec![CleanupPoint {
            line: Line::new(5),
            base: 1,
            end: 3,
        }];
        for (value, class) in order {
            function.annotate_value(value, class);
        }

        let b0_insts = vec![
            SsaInst::new(
                SsaInstKind::Const(ConstId(0)),
                vec![ValueId(0)],
                Line::new(1),
            ),
            SsaInst::new(SsaInstKind::Safepoint, Vec::new(), Line::new(1)),
            SsaInst::new(
                SsaInstKind::ClearRange { base: 1, end: 0 },
                Vec::new(),
                Line::new(2),
            ),
            SsaInst::new(
                SsaInstKind::CleanupPoint(CleanupId(0)),
                Vec::new(),
                Line::new(2),
            ),
            SsaInst::new(
                SsaInstKind::Binary {
                    op: BinaryOp::Add,
                    lhs: Operand::Value(ValueId(0)),
                    rhs: Operand::Const(ConstId(0)),
                },
                vec![ValueId(1)],
                Line::new(3),
            )
            .with_error_edge(BlockId(1)),
            SsaInst::new(
                SsaInstKind::Call {
                    callee: Operand::Value(ValueId(0)),
                    args: vec![Operand::Value(ValueId(1))],
                    kwargs: vec![(NameId(0), Operand::Const(ConstId(0)))],
                },
                vec![ValueId(2)],
                Line::new(4),
            )
            .with_error_edge(BlockId(1)),
            SsaInst::new(
                SsaInstKind::StoreSlot {
                    slot: SlotRef::Local(LocalId(0)),
                    value: Operand::Value(ValueId(1)),
                },
                Vec::new(),
                Line::new(4),
            ),
            SsaInst::new(
                SsaInstKind::LoadSlot(SlotRef::Import {
                    slot: ImportSlot(0),
                    name: NameId(2),
                }),
                vec![ValueId(3)],
                Line::new(4),
            ),
            SsaInst::new(
                SsaInstKind::StoreSlot {
                    slot: SlotRef::Global(GlobalSlot(1)),
                    value: Operand::Value(ValueId(3)),
                },
                Vec::new(),
                Line::new(4),
            ),
            SsaInst::new(
                SsaInstKind::GetAttr {
                    base: Operand::Value(ValueId(0)),
                    attr: NameId(2),
                    export: Some(ExportSlot(1)),
                },
                vec![ValueId(4)],
                Line::new(4),
            ),
            SsaInst::new(
                SsaInstKind::AssignPlace {
                    place: Place {
                        root: SlotRef::Local(LocalId(0)),
                        segments: vec![PlaceSegment::Attr(NameId(1))],
                    },
                    value: Operand::Value(ValueId(0)),
                    op: Some(BinaryOp::Add),
                },
                Vec::new(),
                Line::new(4),
            ),
        ];
        let b0 = SsaBlock::new(
            Vec::new(),
            b0_insts,
            Terminator::Branch {
                cond: Operand::Value(ValueId(0)),
                then_target: (
                    BlockId(1),
                    vec![Operand::Value(ValueId(1)), Operand::Const(ConstId(0))],
                ),
                else_target: (BlockId(2), Vec::new()),
            },
        );
        let b1 = SsaBlock::new(
            vec![ValueId(5), ValueId(6)],
            vec![
                SsaInst::new(
                    SsaInstKind::CleanupPoint(CleanupId(0)),
                    Vec::new(),
                    Line::new(5),
                ),
                SsaInst::new(
                    SsaInstKind::Drop(Operand::Value(ValueId(1))),
                    Vec::new(),
                    Line::new(5),
                ),
                SsaInst::new(
                    SsaInstKind::Clone(Operand::Value(ValueId(0))),
                    vec![ValueId(7)],
                    Line::new(5),
                ),
                SsaInst::new(
                    SsaInstKind::Guard(Operand::Value(ValueId(5))),
                    Vec::new(),
                    Line::new(5),
                ),
                SsaInst::new(
                    SsaInstKind::IterPrepare {
                        iter: Operand::Value(ValueId(5)),
                        slot: LocalId(0),
                    },
                    Vec::new(),
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::IterNext { slot: LocalId(0) },
                    vec![ValueId(8), ValueId(9)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::PrepareConstructHead {
                        head: Operand::Value(ValueId(0)),
                        name: NameId(1),
                    },
                    vec![ValueId(10), ValueId(11)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::RangeNext {
                        state: Operand::Value(ValueId(5)),
                    },
                    vec![ValueId(12), ValueId(13), ValueId(14)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::RangePrepare {
                        start: Operand::Const(ConstId(0)),
                        stop: Operand::Value(ValueId(0)),
                        step: None,
                    },
                    vec![ValueId(15)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::MakeClosure(FunctionId(0)),
                    vec![ValueId(30)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::LoadUndefined(NameId(3)),
                    vec![ValueId(16)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::Raise {
                        kind: NameId(2),
                        message: NameId(3),
                    },
                    Vec::new(),
                    Line::new(6),
                ),
            ],
            Terminator::Await {
                task: Operand::Value(ValueId(5)),
                resume: (BlockId(3), ValueId(17)),
                error_edge: Some(BlockId(4)),
                line: Line::new(7),
            },
        );
        let b2 = SsaBlock::new(
            Vec::new(),
            vec![
                SsaInst::new(
                    SsaInstKind::NoMatch(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::ValidateMapKey(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::ValidateEnumerate(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::CheckConstructHead(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::TestPattern {
                        pattern: PatternId(0),
                        value: Operand::Value(ValueId(0)),
                    },
                    vec![ValueId(18)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::BindPattern {
                        pattern: PatternId(0),
                        value: Operand::Value(ValueId(0)),
                    },
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::ResolveVariantHead {
                        head: Operand::Value(ValueId(0)),
                        variant: NameId(1),
                        fields: vec![NameId(2)],
                    },
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Unary {
                        op: UnaryOp::Not,
                        value: Operand::Value(ValueId(18)),
                    },
                    vec![ValueId(19)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Truthy(Operand::Value(ValueId(0))),
                    vec![ValueId(20)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Index {
                        base: Operand::Value(ValueId(0)),
                        key: Operand::Value(ValueId(18)),
                    },
                    vec![ValueId(21)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Slice {
                        base: Operand::Value(ValueId(0)),
                        bounds: SliceBounds {
                            start: Some(Operand::Value(ValueId(18))),
                            stop: None,
                            step: Some(Operand::Const(ConstId(0))),
                        },
                    },
                    vec![ValueId(22)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Format(vec![
                        FormatPart::Text("v=".into()),
                        FormatPart::Value(Operand::Value(ValueId(0))),
                    ]),
                    vec![ValueId(23)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::MakeList(vec![
                        Operand::Value(ValueId(0)),
                        Operand::Value(ValueId(18)),
                    ]),
                    vec![ValueId(24)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::MakeMap(vec![(
                        Operand::Value(ValueId(0)),
                        Operand::Value(ValueId(18)),
                    )]),
                    vec![ValueId(25)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Construct {
                        head: ConstructHead::Value(Operand::Value(ValueId(0))),
                        fields: vec![(NameId(2), Operand::Value(ValueId(18)))],
                    },
                    vec![ValueId(26)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::MethodCall {
                        receiver: MethodReceiver::Place(Place {
                            root: SlotRef::Local(LocalId(0)),
                            segments: Vec::new(),
                        }),
                        method: NameId(1),
                        method_id: MethodId::Append,
                        method_flags: MethodFlags::MUTATING_NAME.union(MethodFlags::CHANNEL),
                        args: vec![Operand::Value(ValueId(0))],
                        kwargs: Vec::new(),
                        export: None,
                    },
                    vec![ValueId(27)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::LoadSlot(SlotRef::Name(NameId(1))),
                    vec![ValueId(28)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Drop(Operand::Value(ValueId(2))),
                    Vec::new(),
                    Line::new(7),
                ),
            ],
            Terminator::Switch {
                scrutinee: Operand::Value(ValueId(0)),
                cases: vec![SwitchCase {
                    value: Operand::Const(ConstId(0)),
                    target: BlockId(3),
                    args: vec![Operand::Value(ValueId(0))],
                }],
                default: (BlockId(4), Vec::new()),
            },
        );
        let b3 = SsaBlock::new(
            vec![ValueId(17)],
            vec![
                SsaInst::new(SsaInstKind::ParamBound(0), vec![ValueId(29)], Line::new(8)),
                SsaInst::new(
                    SsaInstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Value(ValueId(29)),
                    },
                    Vec::new(),
                    Line::new(8),
                ),
                SsaInst::new(
                    SsaInstKind::ClearRange { base: 0, end: 3 },
                    Vec::new(),
                    Line::new(8),
                ),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(17)))),
        );
        let b4 = SsaBlock::new(
            Vec::new(),
            vec![SsaInst::new(
                SsaInstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(9),
            )],
            Terminator::Throw {
                value: Operand::Value(ValueId(0)),
                line: Line::new(9),
            },
        );
        let b5 = SsaBlock::empty(Terminator::Jump(
            BlockId(0),
            vec![Operand::Const(ConstId(0))],
        ));
        let b6 = SsaBlock::empty(Terminator::Return(None));
        let b7 = SsaBlock::empty(Terminator::Unreachable);
        function.blocks = vec![b0, b1, b2, b3, b4, b5, b6, b7];
        function
    }

    #[test]
    fn hand_ssa_dump_formats_blocks_terminators_and_markers() {
        let dump = dump_c_function(&hand_ssa([
            (ValueId(10), ValueClass::Unknown),
            (ValueId(2), ValueClass::SharedHandle),
            (ValueId(1), ValueClass::Owned),
            (ValueId(0), ValueClass::Scalar),
        ]));
        assert!(dump.starts_with("ssa fn \"ssa_demo\" kind=function async=true entry=b0\n"));
        assert!(dump.contains("  params: (none)"));
        assert!(dump.contains(
            "  param_decls:\n    p0 name=\"x\" local=l0 has_default=true default=some(line=1 value=v0)"
        ));
        assert!(dump.contains(
            "      default region:\n        v0:scalar = const k0(1) ; line=1 effects=pure"
        ));
        assert!(dump.contains("  locals:\n    l0 name=\"x\""));
        assert!(dump.contains("  captures:\n    c0 name=\"x\" source=parent.local(l0)"));
        assert!(dump.contains(
            "  ownership:\n    v0 = scalar\n    v1 = owned\n    v2 = shared_handle\n    v10 = unknown\n  blocks:"
        ));
        assert!(dump.contains("    block b0 (entry) params=[]:"));
        assert!(dump.contains("    block b1 params=[v5:?, v6:?]:"));
        assert!(dump.contains("    block b3 params=[v17:?]:"));

        assert!(dump.contains("      v0:scalar = const k0(1) ; line=1 effects=pure"));
        assert!(dump.contains("      safepoint ; line=1 effects=can_error|safepoint"));
        assert!(dump.contains("      clear_range 1..frame_end ; line=2 effects=pure"));
        assert!(dump.contains("      cleanup_point u0(line=5, range=1..3) ; line=2 effects=pure"));
        assert!(dump.contains(
            "      v1:owned = binary add v0, k0(1) ; line=3 effects=can_error error_edge=b1"
        ));
        assert!(dump.contains(
            "      v2:shared_handle = call callee=v0 args=[v1] kwargs=[n0(\"x\"): k0(1)] ; line=4 effects=can_error|reads_env|writes_env|calls|allocates|safepoint error_edge=b1"
        ));
        assert!(dump.contains("      store_slot local(l0) = v1 ; line=4 effects=writes_env"));
        assert!(dump.contains(
            "      v3:? = load_slot import(slot=0, name=n2(\"type\")) ; line=4 effects=can_error|reads_env"
        ));
        assert!(dump.contains(
            "      v4:? = get_attr base=v0 attr=n2(\"type\") export=e1 ; line=4 effects=can_error"
        ));
        assert!(dump.contains(
            "      assign_place place=local(l0).attr(n1(\"append\")) value=v0 op=add ; line=4 effects=can_error|reads_env|writes_env|allocates"
        ));
        assert!(dump.contains("      v7:? = clone v0 ; line=5 effects=pure"));
        assert!(dump.contains("      guard v5 ; line=5 effects=pure"));
        assert!(
            dump.contains(
                "      iter_prepare iter=v5 slot=l0 ; line=6 effects=can_error|allocates"
            )
        );
        assert!(dump.contains(
            "      (v8:?, v9:?) = iter_next slot=l0 ; line=6 effects=can_error|reads_env|writes_env|calls|allocates|safepoint"
        ));
        assert!(dump.contains(
            "      (v10:unknown, v11:?) = prepare_construct_head head=v0 name=n1(\"append\") ; line=6 effects=can_error|reads_env|allocates"
        ));
        assert!(
            dump.contains(
                "      (v12:?, v13:?, v14:?) = range_next state=v5 ; line=6 effects=pure"
            )
        );
        assert!(dump.contains(
            "      v15:? = range_prepare start=k0(1) stop=v0 step=none ; line=6 effects=can_error"
        ));
        assert!(
            dump.contains("      v16:? = load_undefined n3(\"bad\") ; line=6 effects=can_error")
        );
        assert!(dump.contains(
            "      raise kind=n2(\"type\") message=n3(\"bad\") ; line=6 effects=can_error"
        ));
        assert!(dump.contains("      v18:? = test_pattern p0 value=v0 ; line=7 effects=pure"));
        assert!(dump.contains("      v19:? = unary not v18 ; line=7 effects=can_error"));
        assert!(dump.contains(
            "      v22:? = slice base=v0 start=v18 stop=none step=k0(1) ; line=7 effects=can_error|allocates"
        ));
        assert!(
            dump.contains(
                "      v23:? = format [text \"v=\", value v0] ; line=7 effects=allocates"
            )
        );
        assert!(
            dump.contains("      v25:? = make_map {v0: v18} ; line=7 effects=can_error|allocates")
        );
        assert!(dump.contains(
            "      v26:? = construct head=value(v0) fields=[n2(\"type\"): v18] ; line=7 effects=can_error|allocates"
        ));
        assert!(dump.contains(
            "      v27:? = method_call receiver=place(local(l0)) method=n1(\"append\") id=Append flags=mutating_name|channel args=[v0] kwargs=[] export=none ; line=7 effects=can_error|reads_env|writes_env|calls|allocates|safepoint"
        ));
        assert!(dump.contains("      v29:? = param_bound 0 ; line=8 effects=pure"));

        assert!(dump.contains("    term: branch cond=v0 then=b1(v1, k0(1)) else=b2()"));
        assert!(dump.contains(
            "    term: await task=v5 resume=b3(param=v17) error_edge=b4 ; line=7 effects=can_error|suspends"
        ));
        assert!(
            dump.contains("    term: switch scrutinee=v0 cases=[k0(1) -> b3(v0)] default=b4()")
        );
        assert!(dump.contains("    term: return v17"));
        assert!(dump.contains("    term: throw v0 ; line=9"));
        assert!(dump.contains("    term: jump b0(k0(1))"));
        assert!(dump.contains("    term: return none"));
        assert!(dump.contains("    term: unreachable"));

        assert_ordered(
            &dump,
            &[
                "block b0 (entry)",
                "block b1 ",
                "block b2 ",
                "block b3 ",
                "block b4 ",
                "block b5 ",
                "block b6 ",
                "block b7 ",
            ],
        );

        let reversed = dump_c_function(&hand_ssa([
            (ValueId(0), ValueClass::Scalar),
            (ValueId(1), ValueClass::Owned),
            (ValueId(2), ValueClass::SharedHandle),
            (ValueId(10), ValueClass::Unknown),
        ]));
        assert_eq!(dump, reversed);
    }

    fn hand_lowerable_ssa() -> CFunction {
        let mut function = CFunction::new("hand_lir");
        function.is_function = true;
        function.entry = BlockId(0);
        function.names = vec!["append".into(), "field".into()];
        function.constants = vec![Value::int(1), Value::str("x")];
        function.locals = vec![LocalDecl { name: "a".into() }];
        function.param_decls = vec![ParamDecl {
            name: "a".into(),
            local: LocalId(0),
            has_default: false,
            default: None,
        }];
        function.cleanups = vec![CleanupPoint {
            line: Line::new(3),
            base: 0,
            end: 2,
        }];
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.annotate_value(ValueId(1), ValueClass::Scalar);
        function.annotate_value(ValueId(2), ValueClass::Unknown);
        function.blocks = vec![
            SsaBlock::new(
                Vec::new(),
                vec![
                    SsaInst::new(
                        SsaInstKind::Const(ConstId(0)),
                        vec![ValueId(0)],
                        Line::new(1),
                    ),
                    SsaInst::new(
                        SsaInstKind::CleanupPoint(CleanupId(0)),
                        Vec::new(),
                        Line::new(3),
                    ),
                    SsaInst::new(
                        SsaInstKind::ClearRange { base: 0, end: 2 },
                        Vec::new(),
                        Line::new(3),
                    ),
                ],
                Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))]),
            ),
            SsaBlock::new(
                vec![ValueId(1)],
                vec![
                    SsaInst::new(
                        SsaInstKind::Call {
                            callee: Operand::Const(ConstId(1)),
                            args: vec![Operand::Value(ValueId(1))],
                            kwargs: vec![(NameId(0), Operand::Const(ConstId(0)))],
                        },
                        vec![ValueId(2)],
                        Line::new(2),
                    ),
                    SsaInst::new(
                        SsaInstKind::Drop(Operand::Value(ValueId(2))),
                        Vec::new(),
                        Line::new(2),
                    ),
                ],
                Terminator::Return(Some(Operand::Value(ValueId(1)))),
            ),
        ];
        function
    }

    #[test]
    fn hand_lir_dump_formats_instructions_descriptors_and_metadata() {
        let ssa = hand_lowerable_ssa();
        verify_ssa(&ssa).expect("hand SSA verifies");
        let mut lir = lower_function(&ssa).expect("hand SSA lowers");
        verify_lir(&lir).expect("lowered hand LIR verifies");

        // The committed lowering does not yet emit finally-dispatch
        // descriptors or inline ranges; append synthetic records to cover
        // their stable formatting.
        lir.finally_descs.push(FinallyDesc {
            try_id: LirTryId(0),
            after: LabelId(0),
            outer: Some(FinallyOuterDesc {
                try_id: LirTryId(1),
                finally: LabelId(1),
            }),
            outer_jump: None,
            break_target: Some(LabelId(1)),
            continue_target: None,
        });
        lir.for_descs.push(ForDesc::RangeNext {
            item: 1,
            next_state: 2,
            done: LabelId(1),
            backedge_safepoint: true,
            clear: Some(Watermark::new(1, 0)),
        });
        lir.inline_ranges.push(InlineCleanupRange {
            start: 0,
            end: 1,
            clear: Watermark::new(0, 2),
            result_register: Some(1),
            cleanup: Some(CleanupId(0)),
        });
        lir.exception_table.push(LirExceptionHandler {
            start: 0,
            end: 1,
            target: LabelId(0),
            action: LirHandlerAction::Catch,
            try_id: LirTryId(0),
            waterline: 3,
        });
        lir.try_states.push(TryStateMeta {
            id: LirTryId(0),
            handler: LabelId(0),
            landing: LabelId(1),
            catch_register: 2,
            waterline: 3,
        });
        lir.awaits.push(AwaitMeta {
            await_label: LabelId(0),
            resume: LabelId(1),
            result_register: 2,
            task_register: 1,
            error_handler: Some(LabelId(0)),
            error_try_id: Some(LirTryId(0)),
            line: Line::new(9),
            spilled_slots: vec![1, 2],
        });

        let program = dump_lir_program(std::slice::from_ref(&lir));
        assert!(program.starts_with(
            "== LIR program: 1 function(s) ==\n--- function #0 ---\nlir fn \"hand_lir\" kind=function async=false flow_line_zero=false repl_result=false\n"
        ));
        assert!(program.contains("  entry: L0"));
        assert!(program.contains("    p0 name=\"a\" local=l0 has_default=false default=none"));
        assert!(program.contains("  self: none"));
        assert!(program.contains("  locals:\n    l0 name=\"a\""));
        assert!(program.contains("  cleanups:\n    u0 line=3 range=0..2"));
        assert!(program.contains("  value_registers:"));
        assert_ordered(
            &program,
            &[
                "  labels:",
                "    L0 -> @0 (entry)",
                "  blocks:",
                "  instructions:",
                "  clear_ranges:",
                "  descriptors:",
                "  exception_table:",
                "  try_states:",
                "  awaits:",
                "  inline_ranges:",
            ],
        );
        assert!(program.contains("    [L0] @0"));
        assert!(program.contains("LOAD_CONST"));
        assert!(program.contains("CALL"));
        assert!(program.contains("RETURN"));
        assert!(program.contains("; line=1 effects=pure"));
        assert!(program.contains("  clear_ranges:"));
        assert!(program.contains("@0 clear=0..2 line=3") || program.contains("clear=0..2"));
        assert!(program.contains("  descriptors:"));
        assert!(program.contains("    list_descs: (none)"));
        assert!(
            program.contains("    calls:\n      call#0: callee=")
                || program.contains("    calls: (none)")
        );
        assert!(program.contains("kwargs=[n0(\"append\"): k0(1)]"));
        assert!(program.contains("    finally_descs:\n      finally#0: try=try0 after=L0 outer=(try=try1, finally=L1) outer_jump=none break_target=L1 continue_target=none"));
        assert!(program.contains(
            "    for_descs:\n      for#0: range_next(item=r1, next_state=r2, done=L1, backedge_safepoint=true, clear=1..frame_end)"
        ));
        assert!(program.contains(
            "  exception_table:\n    handler#0: range=0..1 target=L0 action=catch try=try0 waterline=r3"
        ));
        assert!(program.contains(
            "  try_states:\n    try#0: handler=L0 landing=L1 catch_register=r2 waterline=r3"
        ));
        assert!(program.contains(
            "  awaits:\n    await#0: label=L0 resume=L1 task=r1 result=r2 error_handler=L0 error_try=try0 line=9 spilled=[r1, r2]"
        ));
        assert!(program.contains("  inline_ranges:\n    inline#"));
        assert!(program.contains("range=0..1 clear=0..2 result_register=r1 cleanup=u0"));
        assert_eq!(program, dump_lir_program(std::slice::from_ref(&lir)));
        assert_eq!(
            dump_lir_function(&lir),
            program
                .split_once("--- function #0 ---\n")
                .expect("function separator")
                .1
        );
    }

    #[test]
    fn pipeline_dump_async_try_loops_and_closures() {
        let source = "async function work(x) {\n  total = 0\n  try {\n    value = await x\n    for i in range(3) {\n      if i == 0 { continue }\n      total = total + i\n    }\n    if value < 0 { throw \"neg\" }\n    total = value\n  } catch e {\n    total = 0\n  } finally {\n    print(\"done\")\n  }\n  return total\n}\nfunction loops(xs, n) {\n  total = 0\n  for item in xs { total = total + item }\n  for i in range(n) { if i == 0 { continue } total = total + i }\n  for [idx, item] in enumerate(xs) { total = total + idx + item }\n  return total\n}\nfunction outer(a) {\n  inner = (b) => b + a\n  return inner(2)\n}\nresult = work(outer(1))\n";
        let (hir, ssa, lir) = pipeline(source);
        let (hir_again, ssa_again, lir_again) = pipeline(source);

        let hir_dump = dump_hir(&hir);
        assert_eq!(hir_dump, dump_hir_function(&hir));
        assert_eq!(hir_dump, dump_hir(&hir_again));
        assert!(hir_dump.starts_with(
            "hir fn \"<module>\" kind=module async=false flow_line_zero=false repl_result=false\n"
        ));
        assert_ordered(
            &hir_dump,
            &[
                "hir fn \"<module>\"",
                "hir fn \"work\"",
                "hir fn \"loops\"",
                "hir fn \"outer\"",
                "hir fn \"<function>\"",
            ],
        );
        assert!(hir_dump.contains("  children: 3"));
        assert!(hir_dump.contains("hir fn \"work\" kind=function async=true"));
        assert!(hir_dump.contains("hir fn \"outer\" kind=function async=false"));
        assert!(hir_dump.contains("c0 name=\"a\" source=parent.local(l1)"));
        assert!(hir_dump.contains("try ; line=3"));
        assert!(hir_dump.contains("catch binding=local(l2):"));
        assert!(hir_dump.contains("finally:"));
        assert!(hir_dump.contains("effects=can_error|suspends"));
        assert!(hir_dump.contains("; line=4 effects=can_error|suspends"));
        assert!(hir_dump.contains("binary lt"));
        assert!(hir_dump.contains("throw "));
        assert!(hir_dump.contains("; line=9 effects=can_error"));
        assert!(!hir_dump.contains("for_range"));
        // HIR normalization resolves all loops into primitive operations.
        assert!(hir_dump.contains("validate_enumerate"));
        assert!(hir_dump.contains("range_prepare"));
        assert!(hir_dump.contains("load_capture c0"));

        let work_ssa = named_ssa(&ssa, "work");
        let work_ssa_dump = dump_c_function(work_ssa);
        assert_eq!(work_ssa_dump, dump_ssa_function(work_ssa));
        assert_eq!(
            work_ssa_dump,
            dump_c_function(named_ssa(&ssa_again, "work"))
        );
        assert!(work_ssa_dump.starts_with("ssa fn \"work\" kind=function async=true entry=b0\n"));
        assert!(work_ssa_dump.contains("  ownership:"));
        assert_ordered(
            &work_ssa_dump,
            &[
                "v0 = unknown",
                "v1 = unknown",
                "v2 = unknown",
                "v3 = scalar",
                "v10 = unknown",
                "v20 = owned",
            ],
        );
        assert!(work_ssa_dump.contains("    block b0 (entry) params=["));
        assert_ordered(
            &work_ssa_dump,
            &["block b0 (entry)", "block b1 ", "block b2 "],
        );
        assert!(work_ssa_dump.contains("term: await task="));
        assert!(work_ssa_dump.contains("error_edge=b"));
        assert!(work_ssa_dump.contains("term: branch cond="));
        assert!(work_ssa_dump.contains("term: throw "));
        assert!(work_ssa_dump.contains("term: jump "));
        assert!(work_ssa_dump.contains("term: return "));
        assert!(work_ssa_dump.contains("safepoint ; line="));
        let outer_ssa_dump = dump_c_function(named_ssa(&ssa, "outer"));
        assert!(outer_ssa_dump.contains("make_closure fn#0"));
        let inner_ssa_dump = dump_c_function(named_ssa(&ssa, "<function>"));
        assert!(inner_ssa_dump.contains("load_slot capture(c0)"));
        assert!(inner_ssa_dump.contains("  captures:\n    c0 name=\"a\" source=parent.local(l1)"));

        let program = dump_lir_program(&lir);
        assert_eq!(program, dump_lir_program(&lir_again));
        assert!(program.starts_with("== LIR program: 5 function(s) ==\n--- function #0 ---\n"));
        assert_ordered(
            &program,
            &[
                "lir fn \"<module>\" kind=module async=false",
                "lir fn \"work\" kind=function async=true",
                "lir fn \"loops\" kind=function async=false",
                "lir fn \"outer\" kind=function async=false",
                "lir fn \"<function>\" kind=function async=false",
            ],
        );
        let work_lir = named_lir(&lir, "work");
        let work_lir_dump = dump_lir_function(work_lir);
        assert_eq!(
            work_lir_dump,
            dump_lir_function(named_lir(&lir_again, "work"))
        );
        assert!(work_lir_dump.starts_with(
            "lir fn \"work\" kind=function async=true flow_line_zero=false repl_result=false\n"
        ));
        assert!(work_lir_dump.contains("  frame: local_count="));
        assert!(work_lir_dump.contains("  entry: L0"));
        assert!(work_lir_dump.contains("  labels:"));
        assert!(work_lir_dump.contains("    L0 -> @0 (entry)"));
        assert_ordered(
            &work_lir_dump,
            &[
                "  labels:",
                "  blocks:",
                "  instructions:",
                "  clear_ranges:",
                "  descriptors:",
                "  exception_table:",
                "  try_states:",
                "  awaits:",
                "  inline_ranges:",
            ],
        );
        assert!(work_lir_dump.contains("    [L0] @0"));
        for op_name in [
            "STORE_LOCAL",
            "LOAD_LOCAL",
            "LOAD_CONST",
            "CALL",
            "AWAIT",
            "LOOP_JUMP",
            "RETURN",
        ] {
            assert!(
                work_lir_dump.contains(op_name),
                "work LIR dump missing {op_name}"
            );
        }
        assert!(
            work_lir_dump
                .contains("effects=can_error|reads_env|writes_env|calls|allocates|safepoint")
        );
        assert!(work_lir_dump.contains("; line=4"));
        assert!(work_lir_dump.contains("  exception_table:\n    handler#0: range="));
        assert!(work_lir_dump.contains("action=catch"));
        assert!(work_lir_dump.contains("  try_states:\n    try#0: handler="));
        assert!(work_lir_dump.contains("  awaits:\n    await#0: label=L"));
        assert!(work_lir_dump.contains("line=4 spilled=["));
        assert!(work_lir_dump.contains("  inline_ranges:"));
        let loops_lir_dump = dump_lir_function(named_lir(&lir, "loops"));
        for op_name in ["FOR_PREPARE", "FOR_NEXT", "LOOP_JUMP", "RETURN"] {
            assert!(
                loops_lir_dump.contains(op_name),
                "loops LIR dump missing {op_name}"
            );
        }
        assert!(loops_lir_dump.contains("for_descs:"));
        assert!(loops_lir_dump.contains("prepare_iter"));
        assert!(loops_lir_dump.contains("prepare_range"));
        assert!(loops_lir_dump.contains("validate_enumerate"));
        assert!(loops_lir_dump.contains("iter_next("));
        assert!(loops_lir_dump.contains("range_next("));
        assert!(program.contains("call#0:"));
        assert!(!program.contains("#call"));
    }

    #[test]
    fn pipeline_dump_match_constructs_and_descriptors() {
        let source = "record Point { x, y }\nenum Shape { Circle { r }, Point }\nfunction describe(v, n) {\n  label = match v {\n    Shape.Circle { r } if r > 0 => f\"r={r}\"\n    Shape.Point => \"point\"\n    _ => \"other\"\n  }\n  p = Point { x: n, y: 1 }\n  xs = [1, 2]\n  xs[0] = n\n  xs.append(n)\n  d = {label: xs}\n  z = xs[0]\n  s = xs[1:3]\n  print(label)\n  return [label, p, d, z, s, f\"v{n}\"]\n}\n";
        let (hir, ssa, lir) = pipeline(source);
        let (_, _, lir_again) = pipeline(source);

        let hir_dump = dump_hir(&hir);
        assert!(hir_dump.starts_with(
            "hir fn \"<module>\" kind=module async=false flow_line_zero=false repl_result=false\n"
        ));
        assert!(hir_dump.contains("n0 = \"Shape\""));
        assert!(hir_dump.contains("    k0 = <record Point>"));
        assert!(hir_dump.contains("p0 = variant root=slot(global(g1))"));
        assert!(hir_dump.contains("p1 = variant root=slot(global(g1))"));
        assert!(hir_dump.contains("p2 = _"));
        assert!(
            hir_dump.contains(
                "resolve_variant_head head=v30 variant=n1(\"Circle\") fields=[n2(\"r\")]"
            )
        );
        assert!(hir_dump.contains("test_pattern p0 value=v0"));
        assert!(hir_dump.contains("bind_pattern p0 value=v0"));
        assert!(hir_dump.contains("check_construct_head v6"));
        assert!(
            hir_dump.contains("construct head=value(v6) fields=[n4(\"x\"): v7, n5(\"y\"): k4(1)]")
        );
        assert!(hir_dump.contains("method_call receiver=place(local(l8)) method=n6(\"append\") id=Append flags=mutating_name"));
        assert!(hir_dump.contains("assign_place place=local(l8)[k0(0)] value=v10 op=none"));
        assert!(hir_dump.contains("v9:owned = const k8([1, 2]) ; line=10 effects=pure"));
        assert!(
            hir_dump
                .contains("v4:owned = format [text \"r=\", value v3] ; line=5 effects=allocates")
        );
        let describe_ssa = named_ssa(&ssa, "describe");
        let describe_ssa_dump = dump_c_function(describe_ssa);
        assert!(
            describe_ssa_dump
                .starts_with("ssa fn \"describe\" kind=function async=false entry=b0\n")
        );
        assert!(describe_ssa_dump.contains("  names:\n    n0 = \"Shape\""));
        assert!(describe_ssa_dump.contains("  patterns:"));
        assert!(describe_ssa_dump.contains("p0 = variant root=slot(global(g1))"));
        assert!(
            describe_ssa_dump.contains(
                "resolve_variant_head head=v30 variant=n1(\"Circle\") fields=[n2(\"r\")]"
            )
        );
        assert!(describe_ssa_dump.contains("test_pattern p0 value=v0"));
        assert!(describe_ssa_dump.contains("bind_pattern p0 value=v"));
        assert!(
            describe_ssa_dump.contains("assign_place place=local(l8)[k0(0)] value=v10 op=none")
        );
        assert!(describe_ssa_dump.contains("make_map {v45: v14}"));
        assert!(describe_ssa_dump.contains("slice base=v18 start=k4(1) stop=k6(3) step=none"));
        assert!(describe_ssa_dump.contains("format [text \"v\", value v27]"));
        assert!(describe_ssa_dump.contains("method_call receiver=place(local(l8)) method=n6(\"append\") id=Append flags=mutating_name"));
        assert!(describe_ssa_dump.contains("  ownership:"));
        assert_ordered(
            &describe_ssa_dump,
            &[
                "v0 = unknown",
                "v1 = unknown",
                "v2 = scalar",
                "v10 = unknown",
                "v20 = unknown",
            ],
        );

        let describe_lir = named_lir(&lir, "describe");
        let describe_lir_dump = dump_lir_function(describe_lir);
        assert!(describe_lir_dump.starts_with(
            "lir fn \"describe\" kind=function async=false flow_line_zero=false repl_result=false\n"
        ));
        assert!(describe_lir_dump.contains("  names:\n    n0 = \"Shape\""));
        assert!(describe_lir_dump.contains("  value_registers:"));
        assert_ordered(
            &describe_lir_dump,
            &["v0 -> r", "v1 -> r", "v2 -> r", "v10 -> r"],
        );
        assert_ordered(
            &describe_lir_dump,
            &[
                "  descriptors:",
                "    list_descs:",
                "    map_descs:",
                "    attr_descs:",
                "    index_descs:",
                "    slice_descs:",
                "    format_descs:",
                "    calls:",
                "    methods:",
                "    assigns:",
                "    patterns:",
                "    constructs:",
                "    variant_heads:",
                "    raises:",
                "    binding_targets:",
                "    for_descs:",
                "    finally_descs:",
            ],
        );
        let descriptors = section(&describe_lir_dump, "  descriptors:", "  exception_table:");
        assert!(!descriptors.contains("#list"));
        assert!(!descriptors.contains("#call"));
        assert!(descriptors.contains("list#0: items=["));
        assert!(descriptors.contains("map#0: entries={r56: r27}"));
        assert!(descriptors.contains("index#0: key=k0(0)"));
        assert!(descriptors.contains("slice#0: start=k4(1) stop=k6(3) step=none"));
        assert!(descriptors.contains("format#0: parts=[text \"r=\", value r16]"));
        assert!(descriptors.contains("format#1: parts=[text \"v\", value r40]"));
        assert!(descriptors.contains("call#0: callee=k7(<builtin print>) args=[r33] kwargs=[]"));
        assert!(descriptors.contains(
            "method#0: method=n6(\"append\") id=Append flags=mutating_name receiver=place(local(l8)) args=[r24] kwargs=[] export=none"
        ));
        assert!(descriptors.contains("assign#0: place=local(l8)[k0(0)] value=r23 op=none"));
        assert!(descriptors.contains(
            "pattern#0: variant root=slot(global(g1)) head=[n0(\"Shape\")] variant=n1(\"Circle\") fields=[n2(\"r\"): bind(register(r6))] resolved_head=r43"
        ));
        assert!(descriptors.contains("pattern#2: _"));
        assert!(descriptors.contains("construct#0: check_head(head=r19)"));
        assert!(descriptors.contains(
            "construct#1: construct(head=value(r55), fields=[n4(\"x\"): r20, n5(\"y\"): k4(1)])"
        ));
        assert!(descriptors.contains("variant_head#0: variant=n1(\"Circle\") fields=[n2(\"r\")]"));
        assert!(descriptors.contains("variant_head#1: variant=n3(\"Point\") fields=[]"));
        assert!(describe_lir_dump.contains("  exception_table: (none)"));
        assert!(describe_lir_dump.contains("  try_states: (none)"));
        assert!(describe_lir_dump.contains("  awaits: (none)"));
        assert!(describe_lir_dump.contains("  inline_ranges: (none)"));
        assert!(describe_lir_dump.contains("    [L0] @0"));
        assert!(describe_lir_dump.contains("RESOLVE_VARIANT_HEAD"));
        assert!(describe_lir_dump.contains("TEST_PATTERN"));
        assert!(describe_lir_dump.contains("BIND_PATTERN"));
        assert!(describe_lir_dump.contains("CONSTRUCT"));
        assert!(describe_lir_dump.contains("METHOD_CALL"));
        assert!(describe_lir_dump.contains("ASSIGN_PLACE"));
        assert!(describe_lir_dump.contains("GET_INDEX"));
        assert!(describe_lir_dump.contains("SLICE"));
        assert!(describe_lir_dump.contains("FORMAT"));
        assert!(describe_lir_dump.contains("MAKE_MAP"));
        assert!(describe_lir_dump.contains("MAKE_LIST"));

        let program = dump_lir_program(&lir);
        assert!(program.starts_with("== LIR program: 2 function(s) ==\n--- function #0 ---\n"));
        assert_eq!(program, dump_lir_program(&lir_again));
    }
}
