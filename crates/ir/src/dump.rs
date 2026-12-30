//! Deterministic textual dumps for HIR and block-parameter SSA functions.
//!
//! Diagnostic tooling only. Output is self-contained and stable: tables are
//! printed in index order and hash-backed collections (ownership classes) are
//! sorted before printing so output never depends on `HashMap` order.
//!
//! Shared text formatting helpers for core IR metadata are public so the
//! LIR crate can render lowered functions with the same conventions.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::hir::{
    BindTarget, EnumerateBind, HirFunction, HirInst, HirInstKind, HirMatchArm, HirStmt, Region,
};
use crate::ssa::{
    Block as SsaBlock, CFunction, FlowKind, Inst as SsaInst, InstKind as SsaInstKind, SwitchCase,
    Terminator,
};
use crate::*;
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

// ---- shared formatting helpers ---------------------------------------------

pub fn indent(depth: usize) -> String {
    "  ".repeat(depth)
}

fn render_value(value: &Constant) -> String {
    let mut out = String::new();
    let _ = write_repr(value, &mut out);
    out
}

pub fn fmt_line(line: Line) -> String {
    if line.is_internal() {
        "internal".to_string()
    } else {
        line.get().to_string()
    }
}

/// Watermark convention: `end == 0` means frame end.
pub fn fmt_watermark(base: u32, end: u32) -> String {
    if end == 0 {
        format!("{base}..frame_end")
    } else {
        format!("{base}..{end}")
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
fn fmt_value_class(class: ValueClass) -> &'static str {
    match class {
        ValueClass::Scalar => "scalar",
        ValueClass::Owned => "owned",
        ValueClass::Unknown => "unknown",
        ValueClass::SharedHandle => "shared_handle",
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

pub fn fmt_optional_binary_op(op: Option<BinaryOp>) -> String {
    match op {
        Some(op) => fmt_binary_op(op).to_string(),
        None => "none".to_string(),
    }
}

pub fn fmt_method_flags(flags: MethodFlags) -> String {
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

pub fn fmt_flow_kind(kind: u8) -> String {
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
// ---- shared table lookups --------------------------------------------------

pub struct Tables<'a> {
    pub constants: &'a [Constant],
    pub names: &'a [String],
}

impl<'a> Tables<'a> {
    pub fn const_ref(&self, id: ConstId) -> String {
        match self.constants.get(id.index()) {
            Some(value) => format!("k{}({})", id.0, render_value(value)),
            None => format!("k{}(?)", id.0),
        }
    }

    pub fn name_ref(&self, id: NameId) -> String {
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

    pub fn export(&self, export: Option<ExportSlot>) -> String {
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

    pub fn pattern_head_root(&self, root: PatternHeadRoot) -> String {
        match root {
            PatternHeadRoot::Slot(slot) => format!("slot({})", self.slot_ref(slot)),
            PatternHeadRoot::Const(id) => format!("const {}", self.const_ref(id)),
            PatternHeadRoot::Undefined(name) => format!("undefined {}", self.name_ref(name)),
        }
    }

    fn type_test_desc(&self, desc: &TypeTestDesc) -> String {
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
            TypeTestDesc::List(t) => format!("list<{}>", self.type_test_desc(t)),
            TypeTestDesc::Map(k, v) => {
                format!("map<{}, {}>", self.type_test_desc(k), self.type_test_desc(v))
            }
            TypeTestDesc::Task(t) => format!("task<{}>", self.type_test_desc(t)),
            TypeTestDesc::Channel(t) => format!("channel<{}>", self.type_test_desc(t)),
            TypeTestDesc::Cell(t) => format!("cell<{}>", self.type_test_desc(t)),
            TypeTestDesc::Iterator(t) => format!("iterator<{}>", self.type_test_desc(t)),
            TypeTestDesc::Optional(t) => format!("{}?", self.type_test_desc(t)),
            TypeTestDesc::Host(name) => self.name_ref(*name).to_string(),
            TypeTestDesc::Nominal { root, head } => {
                let names: Vec<String> = head
                    .iter()
                    .map(|name| self.name_ref(*name).to_string())
                    .collect();
                format!("{}:[{}]", self.pattern_head_root(*root), names.join("."))
            }
        }
    }

    fn pattern(&self, pattern: &Pattern) -> String {
        match pattern {
            Pattern::Wildcard => "_".to_string(),
            Pattern::Bind(target) => format!("bind({})", self.value_target(*target)),
            Pattern::TypedBind { target, ty } => format!(
                "typed_bind({}, {})",
                self.value_target(*target),
                self.type_test_desc(ty)
            ),
            Pattern::TypeTest(ty) => format!("type_test({})", self.type_test_desc(ty)),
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

pub fn write_capture_table(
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

pub fn write_locals(out: &mut String, depth: usize, locals: &[LocalDecl]) {
    if locals.is_empty() {
        let _ = writeln!(out, "{}locals: (none)", indent(depth));
        return;
    }
    let _ = writeln!(out, "{}locals:", indent(depth));
    for (index, local) in locals.iter().enumerate() {
        let _ = writeln!(out, "{}l{} name={:?}", indent(depth + 1), index, local.name);
    }
}

pub fn write_constants(out: &mut String, depth: usize, constants: &[Constant]) {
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

pub fn write_names(out: &mut String, depth: usize, names: &[String]) {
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

pub fn write_cleanups(out: &mut String, depth: usize, cleanups: &[CleanupPoint]) {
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

pub fn write_params(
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

pub fn write_indexed_table<T>(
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

#[doc(hidden)]
pub struct HirCtx<'a> {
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

#[cfg(test)]
mod tests;
