//! Structural verifier for lowered LIR functions.
//!
//! Checks frame-slot bounds, operand/descriptor validity against the core-ISA
//! schema, symbolic branch-target validity, exception-table/try-state/await
//! metadata consistency, cleanup watermark validity, and direct line
//! preservation (every instruction carries a line).

use super::*;
use crate::core_isa::CoreOp;
use std::collections::BTreeSet;
use std::fmt;

/// One structural LIR verification failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LirVerifyError {
    EmptyFunction,
    FrameLayout {
        reason: &'static str,
    },
    LabelIdMismatch {
        index: usize,
    },
    LabelTargetOutOfRange {
        label: LabelId,
        target: u32,
        inst_count: usize,
    },
    InvalidEntryLabel {
        entry: LabelId,
    },
    EntryNotFirstInstruction {
        target: u32,
    },
    InvalidBlockSpan {
        block: BlockId,
        reason: &'static str,
    },
    InvalidRegister {
        context: &'static str,
        register: u16,
        max_registers: u16,
    },
    InvalidLocalSlot {
        context: &'static str,
        local: LocalId,
        local_count: u16,
    },
    InvalidCapture {
        context: &'static str,
        capture: CaptureIdx,
        captures: usize,
    },
    InvalidConstant {
        context: &'static str,
        constant: ConstId,
        constants: usize,
    },
    InvalidName {
        context: &'static str,
        name: NameId,
        names: usize,
    },
    InvalidPatternId {
        context: &'static str,
        pattern: PatternId,
        patterns: usize,
    },
    InvalidParamIndex {
        index: usize,
        param: u16,
        params: usize,
    },
    InvalidTryState {
        context: &'static str,
        try_id: LirTryId,
        try_states: usize,
    },
    InvalidFlowKind {
        index: usize,
        flow: u8,
    },
    InvalidLabel {
        context: &'static str,
        label: LabelId,
    },
    InvalidOperand {
        index: usize,
        op: CoreOp,
        reason: &'static str,
    },
    InvalidDescriptor {
        index: usize,
        table: &'static str,
        reason: &'static str,
    },
    InvalidExceptionRange {
        index: usize,
        start: u32,
        end: u32,
        inst_count: usize,
    },
    InvalidExceptionHandler {
        index: usize,
        reason: &'static str,
    },
    InvalidWatermark {
        context: &'static str,
        base: u32,
        end: u32,
    },
    UnsortedExceptionTable {
        index: usize,
    },
    InvalidWaterline {
        context: &'static str,
        waterline: u16,
        max_registers: u16,
    },
    InvalidClearTemps {
        index: usize,
        base: u16,
        end: u16,
    },
    InvalidTryStateRecord {
        index: usize,
        reason: &'static str,
    },
    InvalidAwaitMeta {
        index: usize,
        reason: &'static str,
    },
    InvalidInlineRange {
        index: usize,
        reason: &'static str,
    },
    InvalidFinallyDesc {
        index: usize,
        reason: &'static str,
    },
    InvalidFinallyReference {
        index: usize,
    },
    MissingAwaitMeta {
        index: usize,
    },
    InvalidCleanupPoint {
        index: usize,
        reason: &'static str,
    },
}

impl fmt::Display for LirVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for LirVerifyError {}

/// Verify one lowered LIR function.
pub fn verify_function(function: &LFunction) -> Result<(), Vec<LirVerifyError>> {
    let mut checker = Checker {
        function,
        errors: Vec::new(),
    };
    checker.run();
    if checker.errors.is_empty() {
        Ok(())
    } else {
        Err(checker.errors)
    }
}

struct Checker<'a> {
    function: &'a LFunction,
    errors: Vec<LirVerifyError>,
}

impl<'a> Checker<'a> {
    fn push(&mut self, error: LirVerifyError) {
        if !self.errors.contains(&error) {
            self.errors.push(error);
        }
    }

    fn run(&mut self) {
        self.check_layout();
        self.check_labels();
        self.check_cleanups();
        self.check_descriptor_tables();
        self.check_instructions();
        self.check_exception_table();
        self.check_try_states();
        self.check_awaits();
        self.check_inline_ranges();
    }

    // ---- layout -----------------------------------------------------------

    fn check_layout(&mut self) {
        let function = self.function;
        if function.insts.is_empty() {
            self.push(LirVerifyError::EmptyFunction);
        }
        if function.local_count != function.temp_base {
            self.push(LirVerifyError::FrameLayout {
                reason: "temp_base must equal local_count",
            });
        }
        if function.local_count as usize != function.locals.len() {
            self.push(LirVerifyError::FrameLayout {
                reason: "local_count must equal locals.len()",
            });
        }
        if function.max_registers < function.local_count || function.max_registers == 0 {
            self.push(LirVerifyError::FrameLayout {
                reason: "max_registers must be >= local_count and >= 1",
            });
        }
        if let Some(scratch) = function.copy_scratch_local {
            if scratch.index() >= function.local_count as usize {
                self.push(LirVerifyError::InvalidLocalSlot {
                    context: "copy_scratch_local",
                    local: scratch,
                    local_count: function.local_count,
                });
            }
        }
        if let Some(self_slot) = function.self_slot {
            if self_slot.index() >= function.local_count as usize {
                self.push(LirVerifyError::InvalidLocalSlot {
                    context: "self_slot",
                    local: self_slot,
                    local_count: function.local_count,
                });
            }
        }
        for param in &function.params {
            if param.local.index() >= function.local_count as usize {
                self.push(LirVerifyError::InvalidLocalSlot {
                    context: "param_decl",
                    local: param.local,
                    local_count: function.local_count,
                });
            }
            if let Some(default) = &param.default {
                let _ = default;
                // Default regions are already lowered and cleared by HIR
                // normalization; their presence is metadata only here.
            }
        }
        if function.captures_len_mismatch() {
            self.push(LirVerifyError::FrameLayout {
                reason: "capture_sources and capture_names must have equal length",
            });
        }
        for (&value, &register) in &function.value_registers {
            if register >= function.max_registers {
                self.push(LirVerifyError::InvalidRegister {
                    context: "value_registers provenance slot",
                    register,
                    max_registers: function.max_registers,
                });
            }
            let _ = value;
        }
        // CaptureSource ids refer to the parent frame/capture table, so they
        // are intentionally not bounds-checked against this function's own
        // locals/captures here. Only the parallel names/sources lengths are
        // checked above.
    }

    fn check_labels(&mut self) {
        let function = self.function;
        for (index, label) in function.labels.iter().enumerate() {
            if label.id != LabelId(index as u32) {
                self.push(LirVerifyError::LabelIdMismatch { index });
            }
            if label.target as usize >= function.insts.len() {
                self.push(LirVerifyError::LabelTargetOutOfRange {
                    label: label.id,
                    target: label.target,
                    inst_count: function.insts.len(),
                });
            }
        }
        if function.entry.index() >= function.labels.len() {
            self.push(LirVerifyError::InvalidEntryLabel {
                entry: function.entry,
            });
        } else if function.labels[function.entry.index()].target != 0 {
            self.push(LirVerifyError::EntryNotFirstInstruction {
                target: function.labels[function.entry.index()].target,
            });
        }
        for span in &function.block_spans {
            if span.label.index() >= function.labels.len() {
                self.push(LirVerifyError::InvalidBlockSpan {
                    block: span.block,
                    reason: "span label out of range",
                });
                continue;
            }
            if span.start >= span.end
                || span.end as usize > function.insts.len()
                || span.start as usize >= function.insts.len()
            {
                self.push(LirVerifyError::InvalidBlockSpan {
                    block: span.block,
                    reason: "span range is empty or out of bounds",
                });
                continue;
            }
            if function.labels[span.label.index()].target != span.start {
                self.push(LirVerifyError::InvalidBlockSpan {
                    block: span.block,
                    reason: "span start does not match label target",
                });
            }
        }
    }

    fn check_cleanups(&mut self) {
        for (index, cleanup) in self.function.cleanups.iter().enumerate() {
            if cleanup.base > self.function.max_registers as u32 {
                self.push(LirVerifyError::InvalidCleanupPoint {
                    index,
                    reason: "cleanup base exceeds max_registers",
                });
            }
            if cleanup.end != 0 {
                if cleanup.end < cleanup.base || cleanup.end > self.function.max_registers as u32 {
                    self.push(LirVerifyError::InvalidCleanupPoint {
                        index,
                        reason: "cleanup end is below base or exceeds max_registers",
                    });
                }
            }
        }
    }

    // ---- bound helpers ----------------------------------------------------

    fn check_reg(&mut self, context: &'static str, register: u16) {
        if register >= self.function.max_registers {
            self.push(LirVerifyError::InvalidRegister {
                context,
                register,
                max_registers: self.function.max_registers,
            });
        }
    }

    fn check_local(&mut self, context: &'static str, local: LocalId) {
        if local.index() >= self.function.local_count as usize {
            self.push(LirVerifyError::InvalidLocalSlot {
                context,
                local,
                local_count: self.function.local_count,
            });
        }
    }

    fn check_capture(&mut self, context: &'static str, capture: CaptureIdx) {
        if capture.index() >= self.function.capture_sources.len() {
            self.push(LirVerifyError::InvalidCapture {
                context,
                capture,
                captures: self.function.capture_sources.len(),
            });
        }
    }

    fn check_const(&mut self, context: &'static str, constant: ConstId) {
        if constant.index() >= self.function.constants.len() {
            self.push(LirVerifyError::InvalidConstant {
                context,
                constant,
                constants: self.function.constants.len(),
            });
        }
    }

    fn check_name(&mut self, context: &'static str, name: NameId) {
        if name.index() >= self.function.names.len() {
            self.push(LirVerifyError::InvalidName {
                context,
                name,
                names: self.function.names.len(),
            });
        }
    }

    fn check_label(&mut self, context: &'static str, label: LabelId) {
        if label.index() >= self.function.labels.len() {
            self.push(LirVerifyError::InvalidLabel { context, label });
        }
    }

    fn check_try_id(&mut self, context: &'static str, try_id: LirTryId) {
        if try_id.index() >= self.function.try_states.len() {
            self.push(LirVerifyError::InvalidTryState {
                context,
                try_id,
                try_states: self.function.try_states.len(),
            });
        }
    }

    fn check_value(&mut self, context: &'static str, value: LirValue) {
        match value {
            LirValue::Reg(reg) => self.check_reg(context, reg),
            LirValue::Const(id) => self.check_const(context, id),
        }
    }

    fn check_slot_ref(&mut self, context: &'static str, slot: LirSlotRef) {
        match slot {
            LirSlotRef::Local(local) => self.check_local(context, local),
            LirSlotRef::Capture(idx) => self.check_capture(context, idx),
            LirSlotRef::Global(_) => {}
            LirSlotRef::Import { name, .. } | LirSlotRef::Name(name) => {
                self.check_name(context, name)
            }
        }
    }

    fn check_binding_target(&mut self, context: &'static str, target: LirBindingTarget) {
        match target {
            LirBindingTarget::Register(reg) => self.check_reg(context, reg),
            LirBindingTarget::Global(_) => {}
            LirBindingTarget::Import { name, .. } => self.check_name(context, name),
        }
    }

    fn check_place(&mut self, context: &'static str, place: &PlaceDesc) {
        self.check_slot_ref(context, place.root);
        for segment in &place.segments {
            match segment {
                PlaceSegmentDesc::Index(value) => self.check_value(context, *value),
                PlaceSegmentDesc::Attr(name) => self.check_name(context, *name),
            }
        }
    }

    fn check_type_test_desc(&mut self, context: &'static str, desc: &TypeTestDesc) {
        match desc {
            TypeTestDesc::Any
            | TypeTestDesc::Never
            | TypeTestDesc::None
            | TypeTestDesc::Bool
            | TypeTestDesc::Int
            | TypeTestDesc::Float
            | TypeTestDesc::String
            | TypeTestDesc::Bytes
            | TypeTestDesc::Error
            | TypeTestDesc::Function { .. } => {}
            TypeTestDesc::List(inner)
            | TypeTestDesc::Task(inner)
            | TypeTestDesc::Channel(inner)
            | TypeTestDesc::Cell(inner)
            | TypeTestDesc::Iterator(inner)
            | TypeTestDesc::Optional(inner) => self.check_type_test_desc(context, inner),
            TypeTestDesc::Map(k, v) => {
                self.check_type_test_desc(context, k);
                self.check_type_test_desc(context, v);
            }
            TypeTestDesc::Host(name) => self.check_name(context, *name),
            TypeTestDesc::Nominal { root, head } => {
                match root {
                    PatternHeadRoot::Slot(slot) => {
                        let slot = LirSlotRef::from(*slot);
                        self.check_slot_ref(context, slot);
                    }
                    PatternHeadRoot::Const(id) => self.check_const(context, *id),
                    PatternHeadRoot::Undefined(name) => self.check_name(context, *name),
                }
                for name in head {
                    self.check_name(context, *name);
                }
            }
        }
    }

    fn check_pattern(&mut self, context: &'static str, pattern: &PatternDesc) {
        match pattern {
            PatternDesc::Wildcard => {}
            PatternDesc::Bind(target) => {
                let target = *target;
                self.check_binding_target(context, target)
            }
            PatternDesc::TypedBind { target, ty } => {
                let target = *target;
                self.check_binding_target(context, target);
                self.check_type_test_desc(context, ty);
            }
            PatternDesc::TypeTest(ty) => self.check_type_test_desc(context, ty),
            PatternDesc::Literal(id) => self.check_const(context, *id),
            PatternDesc::List(items) => {
                for item in items {
                    self.check_pattern(context, item);
                }
            }
            PatternDesc::Variant {
                root,
                head,
                variant,
                fields,
                resolved_head,
            } => {
                match root {
                    PatternHeadRoot::Slot(slot) => {
                        let slot = LirSlotRef::from(*slot);
                        self.check_slot_ref(context, slot);
                    }
                    PatternHeadRoot::Const(id) => self.check_const(context, *id),
                    PatternHeadRoot::Undefined(name) => self.check_name(context, *name),
                }
                for name in head {
                    self.check_name(context, *name);
                }
                self.check_name(context, *variant);
                if let Some(value) = resolved_head {
                    self.check_value(context, *value);
                }
                for (name, field) in fields {
                    self.check_name(context, *name);
                    self.check_pattern(context, field);
                }
            }
        }
    }

    fn check_watermark(&mut self, context: &'static str, watermark: Watermark) {
        if watermark.base > self.function.max_registers as u32 {
            self.push(LirVerifyError::InvalidRegister {
                context,
                register: u16::try_from(watermark.base).unwrap_or(u16::MAX),
                max_registers: self.function.max_registers,
            });
        }
        if watermark.end != 0 {
            if watermark.end < watermark.base || watermark.end > self.function.max_registers as u32
            {
                self.push(LirVerifyError::InvalidWatermark {
                    context,
                    base: watermark.base,
                    end: watermark.end,
                });
            }
        }
    }

    // ---- descriptor tables ------------------------------------------------

    fn check_descriptor_tables(&mut self) {
        let function = self.function;
        for desc in &function.attr_descs {
            self.check_name("AttrDesc.name", desc.name);
        }
        for desc in &function.index_descs {
            self.check_value("IndexDesc.key", desc.key);
        }
        for desc in &function.slice_descs {
            if let Some(start) = desc.start {
                self.check_value("SliceDesc.start", start);
            }
            if let Some(stop) = desc.stop {
                self.check_value("SliceDesc.stop", stop);
            }
            if let Some(step) = desc.step {
                self.check_value("SliceDesc.step", step);
            }
        }
        for desc in &function.format_descs {
            for part in &desc.parts {
                if let FormatPartDesc::Value(value) = part {
                    self.check_value("FormatDesc.value", *value);
                }
            }
        }
        for desc in &function.list_descs {
            for item in &desc.items {
                self.check_value("ListDesc.item", *item);
            }
        }
        for desc in &function.map_descs {
            for (key, value) in &desc.entries {
                self.check_value("MapDesc.key", *key);
                self.check_value("MapDesc.value", *value);
            }
        }
        for desc in &function.calls {
            self.check_value("CallDesc.callee", desc.callee);
            for arg in &desc.args {
                self.check_value("CallDesc.arg", *arg);
            }
            for (name, value) in &desc.kwargs {
                self.check_name("CallDesc.kwarg", *name);
                self.check_value("CallDesc.kwarg", *value);
            }
        }
        for desc in &function.methods {
            self.check_name("MethodDesc.method", desc.method);
            match &desc.receiver {
                MethodReceiverDesc::Value(value) => self.check_value("MethodDesc.receiver", *value),
                MethodReceiverDesc::Place(place) => self.check_place("MethodDesc.receiver", place),
            }
            for arg in &desc.args {
                self.check_value("MethodDesc.arg", *arg);
            }
            for (name, value) in &desc.kwargs {
                self.check_name("MethodDesc.kwarg", *name);
                self.check_value("MethodDesc.kwarg", *value);
            }
        }
        for desc in &function.assigns {
            self.check_place("AssignDesc.place", &desc.place);
            self.check_value("AssignDesc.value", desc.value);
        }
        for pattern in &function.patterns {
            self.check_pattern("PatternDesc", pattern);
        }
        if let Some(desc) = &function.return_type_test {
            self.check_type_test_desc("LFunction.return_type_test", desc);
        }
        for desc in &function.constructs {
            match desc {
                ConstructDesc::CheckHead { head } => self.check_value("CheckHead", *head),
                ConstructDesc::PrepareHead {
                    head,
                    name,
                    variant_selected,
                } => {
                    self.check_value("PrepareHead.head", *head);
                    self.check_name("PrepareHead.name", *name);
                    self.check_reg("PrepareHead.variant_selected", *variant_selected);
                }
                ConstructDesc::Construct { head, fields } => {
                    match head {
                        ConstructHeadDesc::Value(value) => {
                            self.check_value("ConstructHead.value", *value)
                        }
                        ConstructHeadDesc::Dotted {
                            head,
                            variant_selected,
                            variant,
                        } => {
                            self.check_value("ConstructHead.head", *head);
                            self.check_value("ConstructHead.variant_selected", *variant_selected);
                            self.check_name("ConstructHead.variant", *variant);
                        }
                    }
                    for (name, value) in fields {
                        self.check_name("ConstructDesc.field", *name);
                        self.check_value("ConstructDesc.field", *value);
                    }
                }
            }
        }
        for desc in &function.variant_heads {
            self.check_name("VariantHead.variant", desc.variant);
            for name in &desc.fields {
                self.check_name("VariantHead.field", *name);
            }
        }
        for desc in &function.raises {
            self.check_name("RaiseDesc.kind", desc.kind);
            self.check_name("RaiseDesc.message", desc.message);
        }
        for target in &function.binding_targets {
            let target = *target;
            self.check_binding_target("BindingTarget", target);
        }
        for desc in &function.for_descs {
            match desc {
                ForDesc::PrepareIter => {}
                ForDesc::PrepareRange { start, stop, step } => {
                    self.check_value("ForDesc.start", *start);
                    self.check_value("ForDesc.stop", *stop);
                    if let Some(step) = step {
                        self.check_value("ForDesc.step", *step);
                    }
                }
                ForDesc::ValidateEnumerate { source } => {
                    self.check_value("ForDesc.source", *source)
                }
                ForDesc::IterNext {
                    item,
                    done,
                    backedge_safepoint,
                    clear,
                } => {
                    self.check_reg("ForDesc.item", *item);
                    self.check_label("ForDesc.done", *done);
                    let _ = backedge_safepoint;
                    if let Some(clear) = clear {
                        self.check_watermark("ForDesc.clear", *clear);
                    }
                }
                ForDesc::RangeNext {
                    item,
                    next_state,
                    done,
                    backedge_safepoint,
                    clear,
                } => {
                    self.check_reg("ForDesc.item", *item);
                    self.check_reg("ForDesc.next_state", *next_state);
                    self.check_label("ForDesc.done", *done);
                    let _ = backedge_safepoint;
                    if let Some(clear) = clear {
                        self.check_watermark("ForDesc.clear", *clear);
                    }
                }
            }
        }
        for (index, desc) in function.finally_descs.iter().enumerate() {
            if let Some(error) = self.validate_finally_desc(desc) {
                self.push(LirVerifyError::InvalidFinallyDesc {
                    index,
                    reason: error,
                });
            }
        }
    }

    fn validate_finally_desc(&mut self, desc: &FinallyDesc) -> Option<&'static str> {
        if desc.try_id.index() >= self.function.try_states.len() {
            return Some("try_id out of range");
        }
        if desc.after.index() >= self.function.labels.len() {
            return Some("after label out of range");
        }
        if let Some(outer) = &desc.outer {
            if outer.try_id.index() >= self.function.try_states.len()
                || outer.finally.index() >= self.function.labels.len()
            {
                return Some("outer reference out of range");
            }
        }
        if let Some(outer) = &desc.outer_jump {
            if outer.try_id.index() >= self.function.try_states.len()
                || outer.finally.index() >= self.function.labels.len()
            {
                return Some("outer_jump reference out of range");
            }
        }
        if desc
            .break_target
            .is_some_and(|label| label.index() >= self.function.labels.len())
            || desc
                .continue_target
                .is_some_and(|label| label.index() >= self.function.labels.len())
        {
            return Some("break/continue target label out of range");
        }
        None
    }

    // ---- instructions ----------------------------------------------------

    fn check_instructions(&mut self) {
        let count = self.function.insts.len();
        for index in 0..count {
            let inst = self.function.insts[index].clone();
            self.check_inst(index, &inst);
        }
    }

    fn invalid_op(&mut self, index: usize, op: CoreOp, reason: &'static str) {
        self.push(LirVerifyError::InvalidOperand { index, op, reason });
    }

    fn expect_rk(
        &mut self,
        index: usize,
        op: CoreOp,
        operand: LirOperand,
        context: &'static str,
    ) {
        match operand {
            LirOperand::Register(reg) => {
                self.check_reg(context, reg);
            }
            LirOperand::Const(id) => {
                self.check_const(context, id);
            }
            _ => self.invalid_op(index, op, "expected register or constant operand"),
        }
    }

    fn expect_reg(
        &mut self,
        index: usize,
        op: CoreOp,
        operand: LirOperand,
        context: &'static str,
    ) -> Option<u16> {
        match operand {
            LirOperand::Register(reg) => {
                self.check_reg(context, reg);
                Some(reg)
            }
            _ => {
                self.invalid_op(index, op, "expected register operand");
                None
            }
        }
    }

    fn expect_local(&mut self, index: usize, op: CoreOp, operand: LirOperand) -> Option<LocalId> {
        match operand {
            LirOperand::Local(local) => {
                self.check_local("LocalSlot operand", local);
                Some(local)
            }
            _ => {
                self.invalid_op(index, op, "expected local-slot operand");
                None
            }
        }
    }

    fn expect_const(&mut self, index: usize, op: CoreOp, operand: LirOperand) {
        match operand {
            LirOperand::Const(id) => self.check_const("ConstIndex operand", id),
            _ => self.invalid_op(index, op, "expected constant-index operand"),
        }
    }

    fn expect_name(&mut self, index: usize, op: CoreOp, operand: LirOperand) {
        match operand {
            LirOperand::Name(name) => self.check_name("NameIndex operand", name),
            _ => self.invalid_op(index, op, "expected name-index operand"),
        }
    }

    fn expect_none(&mut self, index: usize, op: CoreOp, operand: LirOperand, field: &'static str) {
        if operand != LirOperand::None {
            let _ = field;
            self.invalid_op(index, op, "operand must be None");
        }
    }

    fn expect_no_target(&mut self, index: usize, op: CoreOp, target: Option<LabelId>) {
        if target.is_some() {
            self.invalid_op(index, op, "branch target not valid for this operation");
        }
    }

    fn expect_target(
        &mut self,
        index: usize,
        op: CoreOp,
        target: Option<LabelId>,
    ) -> Option<LabelId> {
        match target {
            Some(label) => {
                self.check_label("branch target", label);
                Some(label)
            }
            None => {
                self.invalid_op(index, op, "missing branch target");
                None
            }
        }
    }

    fn check_clear_range(&mut self, index: usize, base: u16, end: u16) {
        let max = self.function.max_registers;
        if base > max || (end != 0 && (end < base || end > max)) {
            self.push(LirVerifyError::InvalidClearTemps { index, base, end });
        }
    }

    fn check_inst(&mut self, index: usize, inst: &LirInst) {
        let op = inst.op;
        if op == CoreOp::Wide {
            self.invalid_op(
                index,
                op,
                "WIDE is an encoding prefix, not a LIR instruction",
            );
            return;
        }
        match op {
            CoreOp::LoadConst => {
                self.expect_reg(index, op, inst.a, "LOAD_CONST.dst");
                self.expect_const(index, op, inst.b);
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::LoadNone | CoreOp::LoadTrue | CoreOp::LoadFalse => {
                self.expect_reg(index, op, inst.a, "load-immediate.dst");
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::LoadLocal => {
                self.expect_reg(index, op, inst.a, "LOAD_LOCAL.dst");
                self.expect_local(index, op, inst.b);
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::StoreLocal => {
                self.expect_local(index, op, inst.a);
                self.expect_reg(index, op, inst.b, "STORE_LOCAL.src");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::LoadCapture => {
                self.expect_reg(index, op, inst.a, "LOAD_CAPTURE.dst");
                match inst.b {
                    LirOperand::Capture(idx) => self.check_capture("LOAD_CAPTURE.idx", idx),
                    _ => self.invalid_op(index, op, "expected capture-index operand"),
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::LoadGlobal => {
                self.expect_reg(index, op, inst.a, "LOAD_GLOBAL.dst");
                if !matches!(inst.b, LirOperand::Global(_)) {
                    self.invalid_op(index, op, "expected global-slot operand");
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::StoreGlobal => {
                if !matches!(inst.a, LirOperand::Global(_)) {
                    self.invalid_op(index, op, "expected global-slot operand");
                }
                self.expect_reg(index, op, inst.b, "STORE_GLOBAL.src");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::LoadImport => {
                self.expect_reg(index, op, inst.a, "LOAD_IMPORT.dst");
                if !matches!(inst.b, LirOperand::ImportSlot(_)) {
                    self.invalid_op(index, op, "expected import-slot operand");
                }
                self.expect_name(index, op, inst.c);
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::LoadName => {
                self.expect_reg(index, op, inst.a, "LOAD_NAME.dst");
                self.expect_name(index, op, inst.b);
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::LoadUndefined => {
                self.expect_name(index, op, inst.a);
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::ClearTemps => {
                let base = match inst.a {
                    LirOperand::Register(base) => {
                        if base > self.function.max_registers {
                            self.push(LirVerifyError::InvalidRegister {
                                context: "CLEAR_TEMPS.base",
                                register: base,
                                max_registers: self.function.max_registers,
                            });
                        }
                        base
                    }
                    _ => {
                        self.invalid_op(
                            index,
                            op,
                            "expected register operand for CLEAR_TEMPS.base",
                        );
                        return;
                    }
                };
                let end = match inst.b {
                    LirOperand::Register(end) => {
                        if end != 0 && end > self.function.max_registers {
                            self.push(LirVerifyError::InvalidRegister {
                                context: "CLEAR_TEMPS.end",
                                register: end,
                                max_registers: self.function.max_registers,
                            });
                        }
                        end
                    }
                    _ => {
                        self.invalid_op(index, op, "expected register operand for CLEAR_TEMPS.end");
                        return;
                    }
                };
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
                self.check_clear_range(index, base, end);
            }
            CoreOp::MoveReg => {
                self.expect_reg(index, op, inst.a, "MOVE_REG.dst");
                self.expect_reg(index, op, inst.b, "MOVE_REG.src");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::UnaryNeg | CoreOp::UnaryNot | CoreOp::UnaryBitNot | CoreOp::Truthy => {
                self.expect_reg(index, op, inst.a, "unary.dst");
                self.expect_reg(index, op, inst.b, "unary.src");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Add
            | CoreOp::Sub
            | CoreOp::Mul
            | CoreOp::Div
            | CoreOp::Rem
            | CoreOp::Pow
            | CoreOp::BitAnd
            | CoreOp::BitOr
            | CoreOp::BitXor
            | CoreOp::Shl
            | CoreOp::Shr
            | CoreOp::Eq
            | CoreOp::NotEq
            | CoreOp::Lt
            | CoreOp::LtEq
            | CoreOp::Gt
            | CoreOp::GtEq
            | CoreOp::In => {
                self.expect_reg(index, op, inst.a, "binary.dst");
                self.expect_rk(index, op, inst.b, "binary.lhs");
                self.expect_rk(index, op, inst.c, "binary.rhs");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Jump => {
                self.expect_none(index, op, inst.a, "a");
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_target(index, op, inst.target);
            }
            CoreOp::JumpIfFalse => {
                self.expect_reg(index, op, inst.a, "JUMP_IF_FALSE.cond");
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_target(index, op, inst.target);
            }
            CoreOp::JumpIfBound => {
                match inst.a {
                    LirOperand::Param(param) => {
                        if param as usize >= self.function.params.len() {
                            self.push(LirVerifyError::InvalidParamIndex {
                                index,
                                param,
                                params: self.function.params.len(),
                            });
                        }
                    }
                    _ => self.invalid_op(index, op, "expected parameter-index operand"),
                }
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_target(index, op, inst.target);
            }
            CoreOp::LoopJump => {
                self.expect_none(index, op, inst.a, "a");
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_target(index, op, inst.target);
            }
            CoreOp::Call => {
                self.expect_reg(index, op, inst.a, "CALL.dst");
                match inst.b {
                    LirOperand::CallDesc(desc) if (desc as usize) < self.function.calls.len() => {}
                    LirOperand::CallDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "calls",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected call descriptor"),
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::MethodCall => {
                self.expect_reg(index, op, inst.a, "METHOD_CALL.dst");
                match inst.b {
                    LirOperand::MethodDesc(desc)
                        if (desc as usize) < self.function.methods.len() => {}
                    LirOperand::MethodDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "methods",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected method descriptor"),
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::MakeClosure => {
                self.expect_reg(index, op, inst.a, "MAKE_CLOSURE.dst");
                if !matches!(inst.b, LirOperand::Proto(_)) {
                    self.invalid_op(index, op, "expected proto-index operand");
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Await => {
                self.expect_reg(index, op, inst.a, "AWAIT.dst");
                self.expect_reg(index, op, inst.b, "AWAIT.task");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Return => {
                self.expect_reg(index, op, inst.a, "RETURN.value");
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::ReturnNone
            | CoreOp::ClearCaught
            | CoreOp::FlowBreak
            | CoreOp::FlowContinue
            | CoreOp::FlowReturn => {
                self.expect_none(index, op, inst.a, "a");
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::MakeList => {
                self.expect_reg(index, op, inst.a, "MAKE_LIST.dst");
                match inst.b {
                    LirOperand::ListDesc(desc)
                        if (desc as usize) < self.function.list_descs.len() => {}
                    LirOperand::ListDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "list_descs",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected list descriptor"),
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::MakeMap => {
                self.expect_reg(index, op, inst.a, "MAKE_MAP.dst");
                match inst.b {
                    LirOperand::MapDesc(desc)
                        if (desc as usize) < self.function.map_descs.len() => {}
                    LirOperand::MapDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "map_descs",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected map descriptor"),
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::ValidateMapKey => {
                self.expect_reg(index, op, inst.a, "VALIDATE_MAP_KEY.key");
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::GetAttr => {
                self.expect_reg(index, op, inst.a, "GET_ATTR.dst");
                self.expect_reg(index, op, inst.b, "GET_ATTR.obj");
                match inst.c {
                    LirOperand::AttrDesc(desc)
                        if (desc as usize) < self.function.attr_descs.len() => {}
                    LirOperand::AttrDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "attr_descs",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected attr descriptor"),
                }
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::GetIndex => {
                self.expect_reg(index, op, inst.a, "GET_INDEX.dst");
                self.expect_reg(index, op, inst.b, "GET_INDEX.obj");
                match inst.c {
                    LirOperand::IndexDesc(desc)
                        if (desc as usize) < self.function.index_descs.len() => {}
                    LirOperand::IndexDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "index_descs",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected index descriptor"),
                }
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Slice => {
                self.expect_reg(index, op, inst.a, "SLICE.dst");
                self.expect_reg(index, op, inst.b, "SLICE.obj");
                match inst.c {
                    LirOperand::SliceDesc(desc)
                        if (desc as usize) < self.function.slice_descs.len() => {}
                    LirOperand::SliceDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "slice_descs",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected slice descriptor"),
                }
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Format => {
                self.expect_reg(index, op, inst.a, "FORMAT.dst");
                match inst.b {
                    LirOperand::FormatDesc(desc)
                        if (desc as usize) < self.function.format_descs.len() => {}
                    LirOperand::FormatDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "format_descs",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected format descriptor"),
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Construct => {
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
                let desc = match inst.b {
                    LirOperand::ConstructDesc(desc)
                        if (desc as usize) < self.function.constructs.len() =>
                    {
                        desc as usize
                    }
                    LirOperand::ConstructDesc(_) => {
                        self.push(LirVerifyError::InvalidDescriptor {
                            index,
                            table: "constructs",
                            reason: "descriptor index out of range",
                        });
                        return;
                    }
                    _ => {
                        self.invalid_op(index, op, "expected construct descriptor");
                        return;
                    }
                };
                match &self.function.constructs[desc] {
                    ConstructDesc::CheckHead { .. } => {
                        if inst.a != LirOperand::None {
                            self.invalid_op(index, op, "CheckHead must not have a dst register");
                        }
                    }
                    ConstructDesc::PrepareHead { .. } | ConstructDesc::Construct { .. } => {
                        self.expect_reg(index, op, inst.a, "CONSTRUCT.dst");
                    }
                }
            }
            CoreOp::AssignPlace => {
                match inst.a {
                    LirOperand::AssignDesc(desc)
                        if (desc as usize) < self.function.assigns.len() => {}
                    LirOperand::AssignDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "assigns",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected assign descriptor"),
                }
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::BindPattern => {
                match inst.a {
                    LirOperand::PatternDesc(desc)
                        if (desc as usize) < self.function.patterns.len() => {}
                    LirOperand::PatternDesc(desc) => {
                        self.push(LirVerifyError::InvalidPatternId {
                            context: "BindPattern",
                            pattern: PatternId(desc),
                            patterns: self.function.patterns.len(),
                        });
                    }
                    _ => self.invalid_op(index, op, "expected pattern descriptor"),
                }
                self.expect_reg(index, op, inst.b, "BIND_PATTERN.value");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::TestPattern => {
                match inst.a {
                    LirOperand::PatternDesc(desc)
                        if (desc as usize) < self.function.patterns.len() => {}
                    LirOperand::PatternDesc(desc) => {
                        self.push(LirVerifyError::InvalidPatternId {
                            context: "TestPattern",
                            pattern: PatternId(desc),
                            patterns: self.function.patterns.len(),
                        });
                    }
                    _ => self.invalid_op(index, op, "expected pattern descriptor"),
                }
                self.expect_reg(index, op, inst.b, "TEST_PATTERN.value");
                self.expect_reg(index, op, inst.c, "TEST_PATTERN.dst");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::NoMatch => {
                self.expect_reg(index, op, inst.a, "NO_MATCH.value");
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::ResolveVariantHead => {
                self.expect_reg(index, op, inst.a, "RESOLVE_VARIANT_HEAD.head");
                match inst.b {
                    LirOperand::VariantHeadDesc(desc)
                        if (desc as usize) < self.function.variant_heads.len() => {}
                    LirOperand::VariantHeadDesc(_) => {
                        self.push(LirVerifyError::InvalidDescriptor {
                            index,
                            table: "variant_heads",
                            reason: "descriptor index out of range",
                        })
                    }
                    _ => self.invalid_op(index, op, "expected variant-head descriptor"),
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::SetTryNormal => {
                self.expect_try_operand(index, op, inst.a);
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::SetTryReturn => {
                self.expect_try_operand(index, op, inst.a);
                self.expect_reg(index, op, inst.b, "SET_TRY_RETURN.value");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::SetTryJump => {
                self.expect_try_operand(index, op, inst.a);
                match inst.b {
                    LirOperand::FlowKind(kind) if (1..=3).contains(&kind) => {}
                    LirOperand::FlowKind(kind) => {
                        self.push(LirVerifyError::InvalidFlowKind { index, flow: kind })
                    }
                    _ => self.invalid_op(index, op, "expected flow-kind operand"),
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::DispatchFinally => {
                match inst.a {
                    LirOperand::FinallyDesc(desc)
                        if (desc as usize) < self.function.finally_descs.len() => {}
                    LirOperand::FinallyDesc(_) => {
                        self.push(LirVerifyError::InvalidFinallyReference { index })
                    }
                    _ => self.invalid_op(index, op, "expected finally descriptor"),
                }
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::BindCaught => {
                match inst.a {
                    LirOperand::BindingTargetDesc(desc)
                        if (desc as usize) < self.function.binding_targets.len() => {}
                    LirOperand::BindingTargetDesc(_) => {
                        self.push(LirVerifyError::InvalidDescriptor {
                            index,
                            table: "binding_targets",
                            reason: "descriptor index out of range",
                        })
                    }
                    _ => self.invalid_op(index, op, "expected binding-target descriptor"),
                }
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Throw => {
                self.expect_reg(index, op, inst.a, "THROW.value");
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Raise => {
                match inst.a {
                    LirOperand::RaiseDesc(desc) if (desc as usize) < self.function.raises.len() => {
                    }
                    LirOperand::RaiseDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "raises",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected raise descriptor"),
                }
                self.expect_none(index, op, inst.b, "b");
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::ForPrepare => {
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
                match inst.b {
                    LirOperand::None => {
                        let Some(base) = self.expect_reg(index, op, inst.a, "FOR_PREPARE.base")
                        else {
                            return;
                        };
                        self.check_loop_block(index, base);
                    }
                    LirOperand::ForDesc(desc)
                        if (desc as usize) < self.function.for_descs.len() =>
                    {
                        let descriptor = self.function.for_descs[desc as usize].clone();
                        match descriptor {
                            ForDesc::PrepareIter => {
                                let Some(base) =
                                    self.expect_reg(index, op, inst.a, "FOR_PREPARE.base")
                                else {
                                    return;
                                };
                                self.check_loop_block(index, base);
                            }
                            ForDesc::PrepareRange { .. } => {
                                let Some(base) =
                                    self.expect_reg(index, op, inst.a, "FOR_PREPARE.base")
                                else {
                                    return;
                                };
                                self.check_loop_block(index, base);
                            }
                            ForDesc::ValidateEnumerate { .. } => {
                                if inst.a != LirOperand::None {
                                    if let LirOperand::Register(reg) = inst.a {
                                        self.check_reg("FOR_PREPARE.base", reg);
                                    } else {
                                        self.invalid_op(
                                            index,
                                            op,
                                            "ValidateEnumerate base must be None or register",
                                        );
                                    }
                                }
                            }
                            _ => self.push(LirVerifyError::InvalidDescriptor {
                                index,
                                table: "for_descs",
                                reason: "descriptor kind is not valid for FOR_PREPARE",
                            }),
                        }
                    }
                    LirOperand::ForDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "for_descs",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected optional loop descriptor"),
                }
            }
            CoreOp::ForNext => {
                let Some(base) = self.expect_reg(index, op, inst.a, "FOR_NEXT.base") else {
                    return;
                };
                self.check_loop_block(index, base);
                match inst.b {
                    LirOperand::ForDesc(desc)
                        if (desc as usize) < self.function.for_descs.len() =>
                    {
                        match &self.function.for_descs[desc as usize] {
                            ForDesc::IterNext { .. } | ForDesc::RangeNext { .. } => {}
                            _ => self.push(LirVerifyError::InvalidDescriptor {
                                index,
                                table: "for_descs",
                                reason: "descriptor kind is not valid for FOR_NEXT",
                            }),
                        }
                    }
                    LirOperand::ForDesc(_) => self.push(LirVerifyError::InvalidDescriptor {
                        index,
                        table: "for_descs",
                        reason: "descriptor index out of range",
                    }),
                    _ => self.invalid_op(index, op, "expected loop descriptor"),
                }
                self.expect_none(index, op, inst.c, "c");
                self.expect_no_target(index, op, inst.target);
            }
            CoreOp::Wide => unreachable!(),
        }
    }

    fn expect_try_operand(&mut self, index: usize, op: CoreOp, operand: LirOperand) {
        match operand {
            LirOperand::TryState(try_id) => self.check_try_id("TryState operand", try_id),
            _ => self.invalid_op(index, op, "expected try-state operand"),
        }
    }

    fn check_loop_block(&mut self, index: usize, base: u16) {
        let end = base as u32 + 4;
        if end > self.function.max_registers as u32 {
            self.push(LirVerifyError::InvalidRegister {
                context: "loop block base",
                register: base,
                max_registers: self.function.max_registers,
            });
            self.invalid_op(
                index,
                CoreOp::ForPrepare,
                "4-register loop block exceeds frame",
            );
        }
    }

    // ---- metadata ---------------------------------------------------------

    fn check_exception_table(&mut self) {
        let function = self.function;
        let mut previous_end: Option<u32> = None;
        for (index, handler) in function.exception_table.iter().enumerate() {
            if handler.start >= handler.end || handler.end as usize > function.insts.len() {
                self.push(LirVerifyError::InvalidExceptionRange {
                    index,
                    start: handler.start,
                    end: handler.end,
                    inst_count: function.insts.len(),
                });
            }
            if let Some(prev_end) = previous_end {
                if handler.start < prev_end {
                    self.push(LirVerifyError::UnsortedExceptionTable { index });
                }
            }
            previous_end = Some(handler.end);
            self.check_label("exception handler target", handler.target);
            if handler.try_id.index() >= function.try_states.len() {
                self.push(LirVerifyError::InvalidTryState {
                    context: "exception handler",
                    try_id: handler.try_id,
                    try_states: function.try_states.len(),
                });
            } else {
                let state = &function.try_states[handler.try_id.index()];
                if let Some(reason) = if state.id != handler.try_id {
                    Some("try state id mismatch")
                } else if state.handler != handler.target {
                    Some("handler target does not match try state handler")
                } else if state.waterline != handler.waterline {
                    Some("handler waterline does not match try state waterline")
                } else {
                    None
                } {
                    self.push(LirVerifyError::InvalidExceptionHandler { index, reason });
                }
            }
            if handler.waterline > function.max_registers {
                self.push(LirVerifyError::InvalidWaterline {
                    context: "exception handler",
                    waterline: handler.waterline,
                    max_registers: function.max_registers,
                });
            }
        }
    }

    fn check_try_states(&mut self) {
        for (index, state) in self.function.try_states.iter().enumerate() {
            let fail = |checker: &mut Self, reason: &'static str| {
                checker.push(LirVerifyError::InvalidTryStateRecord { index, reason });
            };
            if state.id != LirTryId(index as u16) {
                fail(self, "try state id must match its table index");
            }
            if state.handler.index() >= self.function.labels.len()
                || state.landing.index() >= self.function.labels.len()
            {
                fail(self, "try state label out of range");
            }
            if state.catch_register >= self.function.max_registers {
                fail(self, "try state catch register out of range");
            }
            if state.waterline > self.function.max_registers {
                fail(self, "try state waterline exceeds max_registers");
            }
        }
    }

    fn check_awaits(&mut self) {
        let function = self.function;
        let mut covered: BTreeSet<usize> = BTreeSet::new();
        for (index, meta) in function.awaits.iter().enumerate() {
            let fail = |checker: &mut Self, reason: &'static str| {
                checker.push(LirVerifyError::InvalidAwaitMeta { index, reason });
            };
            let await_inst_index = if meta.await_label.index() >= function.labels.len() {
                fail(self, "await label out of range");
                None
            } else {
                Some(function.labels[meta.await_label.index()].target as usize)
            };
            if let Some(inst_index) = await_inst_index {
                if inst_index >= function.insts.len() {
                    fail(self, "await label target out of range");
                } else {
                    let inst = &function.insts[inst_index];
                    covered.insert(inst_index);
                    if inst.op != CoreOp::Await {
                        fail(self, "await label does not point at an AWAIT instruction");
                    }
                    if inst.line != meta.line {
                        fail(self, "await metadata line does not match AWAIT instruction");
                    }
                    if inst.a != LirOperand::Register(meta.result_register) {
                        fail(self, "await result register does not match AWAIT dst");
                    }
                    if inst.b != LirOperand::Register(meta.task_register) {
                        fail(self, "await task register does not match AWAIT src");
                    }
                }
            }
            if meta.resume.index() >= function.labels.len() {
                fail(self, "resume label out of range");
            }
            if meta.result_register >= function.max_registers {
                fail(self, "result register out of range");
            }
            if meta.task_register >= function.max_registers {
                fail(self, "task register out of range");
            }
            if meta.error_handler.is_some() != meta.error_try_id.is_some() {
                fail(self, "error handler and try id must be paired");
            }
            if let Some(try_id) = meta.error_try_id {
                if try_id.index() >= function.try_states.len() {
                    fail(self, "error try id out of range");
                } else if meta.error_handler != Some(function.try_states[try_id.index()].handler) {
                    fail(self, "error handler does not match try state handler");
                }
            }
            let mut previous: Option<u16> = None;
            for slot in &meta.spilled_slots {
                if *slot >= function.max_registers {
                    fail(self, "spilled slot out of range");
                }
                if let Some(prev) = previous {
                    if *slot <= prev {
                        fail(self, "spilled slots must be strictly ascending and unique");
                    }
                }
                previous = Some(*slot);
            }
        }
        for (inst_index, inst) in function.insts.iter().enumerate() {
            if inst.op == CoreOp::Await && !covered.contains(&inst_index) {
                self.push(LirVerifyError::MissingAwaitMeta { index: inst_index });
            }
        }
    }

    fn check_inline_ranges(&mut self) {
        let function = self.function;
        for (index, range) in function.inline_ranges.iter().enumerate() {
            if range.start >= range.end || range.end as usize > function.insts.len() {
                self.push(LirVerifyError::InvalidInlineRange {
                    index,
                    reason: "inline range is empty or out of bounds",
                });
            }
            if range.clear.base > function.max_registers as u32
                || (range.clear.end != 0
                    && (range.clear.end < range.clear.base
                        || range.clear.end > function.max_registers as u32))
            {
                self.push(LirVerifyError::InvalidInlineRange {
                    index,
                    reason: "inline clear watermark out of bounds",
                });
            }
            if let Some(reg) = range.result_register {
                if reg >= function.max_registers {
                    self.push(LirVerifyError::InvalidInlineRange {
                        index,
                        reason: "inline result register out of bounds",
                    });
                }
            }
            if let Some(id) = range.cleanup {
                if id.index() >= function.cleanups.len() {
                    self.push(LirVerifyError::InvalidInlineRange {
                        index,
                        reason: "inline cleanup id out of range",
                    });
                }
            }
        }
    }
}

impl LFunction {
    fn captures_len_mismatch(&self) -> bool {
        self.capture_sources.len() != self.capture_names.len()
    }
}
