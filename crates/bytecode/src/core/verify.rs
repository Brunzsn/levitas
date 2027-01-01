//! Structural verifier for encoded core protos.
//!
//! Checks the core-opcode allowlist (via decoding), canonical `WIDE` layout,
//! operand bounds, direct line table length/presence, jump target alignment,
//! exception range validity, descriptor side-table references, and
//! await/try-state/finally/inline-cleanup metadata consistency.

use std::collections::BTreeSet;
use std::fmt;

use super::decode::{decode_all, DecodeError, DecodedInst};
use super::*;
use crate::core_isa::{CoreOp, OperandKind, OperandSlot};

/// One structural core-proto verification failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    EmptyCode,
    EntryNotFirst { entry: u32 },
    FrameLayout { reason: &'static str },
    ParamSlotOutOfRange { index: usize, slot: u16 },
    SelfSlotOutOfRange { slot: u16 },
    CopyScratchOutOfRange { slot: u16 },
    CaptureTableMismatch { names: usize, sources: usize },
    LineTableLength { code_words: usize, line_words: usize },
    LineMismatch { ip: u32, line: u32, expected: u32 },
    MalformedCode(DecodeError),
    NonCanonicalWideOrder {
        ip: u32,
        previous_slot: u8,
        slot: u8,
    },
    WideSlotNotOperand { ip: u32, op: CoreOp, slot: u8 },
    RedundantWide {
        ip: u32,
        op: CoreOp,
        slot: u8,
        value: u32,
    },
    WideCompactNonZero { ip: u32, op: CoreOp, slot: u8 },
    UnusedOperandNonZero { ip: u32, op: CoreOp, slot: &'static str },
    OperandOutOfRange {
        ip: u32,
        op: CoreOp,
        slot: &'static str,
        value: u32,
        reason: &'static str,
    },
    InvalidOperand {
        ip: u32,
        op: CoreOp,
        slot: &'static str,
        reason: &'static str,
    },
    InvalidFlowKind { ip: u32, op: CoreOp, value: u32 },
    InvalidJumpTarget { ip: u32, op: CoreOp, target: u32 },
    JumpReservedBitsNonZero { ip: u32, op: CoreOp },
    InvalidDescriptorRef {
        ip: u32,
        op: CoreOp,
        slot: &'static str,
        table: &'static str,
        index: u32,
    },
    InvalidDescriptor {
        table: &'static str,
        index: usize,
        reason: &'static str,
    },
    InvalidFinallyDesc { index: usize, reason: &'static str },
    InvalidExceptionRange { index: usize, reason: &'static str },
    InvalidExceptionHandler { index: usize, reason: &'static str },
    InvalidTryState { index: usize, reason: &'static str },
    InvalidAwait { index: usize, reason: &'static str },
    MissingAwaitMeta { ip: u32 },
    InvalidInlineRange { index: usize, reason: &'static str },
    InvalidCleanupPoint { index: usize, reason: &'static str },
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for VerifyError {}

/// Verify one encoded core proto.
pub fn verify_proto(proto: &CoreProto) -> Result<(), Vec<VerifyError>> {
    let mut checker = Checker {
        proto,
        errors: Vec::new(),
    };
    checker.run();
    if checker.errors.is_empty() {
        Ok(())
    } else {
        Err(checker.errors)
    }
}

/// Word-offset to decoded-instruction index lookup. Dense and allocation-light
/// (one Vec sized to the code length) instead of a node-based map.
struct Starts {
    entries: Vec<Option<usize>>,
}

impl Starts {
    fn new(code_len: usize) -> Self {
        Self {
            entries: vec![None; code_len],
        }
    }

    fn insert(&mut self, start: u32, index: usize) {
        if let Some(slot) = self.entries.get_mut(start as usize) {
            *slot = Some(index);
        }
    }

    fn contains_key(&self, start: &u32) -> bool {
        self.entries
            .get(*start as usize)
            .is_some_and(Option::is_some)
    }

    fn get(&self, start: &u32) -> Option<&usize> {
        self.entries.get(*start as usize).and_then(Option::as_ref)
    }
}

struct Checker<'a> {
    proto: &'a CoreProto,
    errors: Vec<VerifyError>,
}

impl<'a> Checker<'a> {
    fn push(&mut self, error: VerifyError) {
        if !self.errors.contains(&error) {
            self.errors.push(error);
        }
    }

    fn run(&mut self) {
        let proto = self.proto;
        self.check_frame();
        if proto.code.is_empty() {
            return;
        }
        let decoded = match decode_all(&proto.code) {
            Ok(decoded) => decoded,
            Err(error) => {
                self.push(VerifyError::MalformedCode(error));
                return;
            }
        };
        let mut starts = Starts::new(proto.code.len());
        for (index, inst) in decoded.iter().enumerate() {
            starts.insert(inst.start, index);
        }
        self.check_instructions(&decoded, &starts);
        self.check_descriptor_tables(&starts);
        self.check_metadata(&decoded, &starts);
    }

    // ---- frame/layout ----------------------------------------------------

    fn check_frame(&mut self) {
        let proto = self.proto;
        if proto.code.is_empty() {
            self.push(VerifyError::EmptyCode);
        }
        if proto.code.len() != proto.lines.len() {
            self.push(VerifyError::LineTableLength {
                code_words: proto.code.len(),
                line_words: proto.lines.len(),
            });
        }
        if proto.entry != 0 {
            self.push(VerifyError::EntryNotFirst {
                entry: proto.entry,
            });
        }
        if proto.local_count as usize != proto.local_names.len() {
            self.push(VerifyError::FrameLayout {
                reason: "local_count must equal local_names.len()",
            });
        }
        if proto.temp_base != proto.local_count {
            self.push(VerifyError::FrameLayout {
                reason: "temp_base must equal local_count",
            });
        }
        if proto.max_registers == 0 || proto.max_registers < proto.local_count {
            self.push(VerifyError::FrameLayout {
                reason: "max_registers must be >= local_count and >= 1",
            });
        }
        for (index, param) in proto.params.iter().enumerate() {
            if param.slot >= proto.local_count {
                self.push(VerifyError::ParamSlotOutOfRange {
                    index,
                    slot: param.slot,
                });
            }
        }
        if let Some(slot) = proto.self_slot {
            if slot >= proto.local_count {
                self.push(VerifyError::SelfSlotOutOfRange { slot });
            }
        }
        if let Some(slot) = proto.copy_scratch_local {
            if slot >= proto.local_count {
                self.push(VerifyError::CopyScratchOutOfRange { slot });
            }
        }
        if proto.capture_names.len() != proto.capture_sources.len() {
            self.push(VerifyError::CaptureTableMismatch {
                names: proto.capture_names.len(),
                sources: proto.capture_sources.len(),
            });
        }
    }

    // ---- instructions ----------------------------------------------------

    fn check_instructions(
        &mut self,
        decoded: &[DecodedInst],
        starts: &Starts,
    ) {
        for inst in decoded {
            self.check_instruction(inst, starts);
        }
    }

    fn check_instruction(&mut self, inst: &DecodedInst, starts: &Starts) {
        let proto = self.proto;
        let op = inst.op;
        let ip = inst.opcode_word;
        let line = proto.line_for(inst.start as usize);
        let end = inst.start + inst.word_count;
        if proto.lines.len() == proto.code.len() && end as usize <= proto.code.len() {
            for word in inst.start..end {
                let word_line = proto.lines[word as usize];
                if word_line != line {
                    self.push(VerifyError::LineMismatch {
                        ip: word,
                        line: word_line,
                        expected: line,
                    });
                }
            }
        }

        // Canonical WIDE prefix order and prefix-specific checks.
        let mut previous_slot: Option<u8> = None;
        for wide in &inst.wides {
            if let Some(previous) = previous_slot {
                if wide.slot <= previous {
                    self.push(VerifyError::NonCanonicalWideOrder {
                        ip: wide.prefix_ip,
                        previous_slot: previous,
                        slot: wide.slot,
                    });
                }
            }
            previous_slot = Some(wide.slot);
            if wide.slot == WIDE_SLOT_JUMP {
                if !is_jump_op(op) {
                    self.push(VerifyError::WideSlotNotOperand {
                        ip: wide.prefix_ip,
                        op,
                        slot: wide.slot,
                    });
                }
            } else {
                let slot = match wide.slot {
                    WIDE_SLOT_A => OperandSlot::A,
                    WIDE_SLOT_B => OperandSlot::B,
                    _ => OperandSlot::C,
                };
                if !has_operand(op, slot) {
                    self.push(VerifyError::WideSlotNotOperand {
                        ip: wide.prefix_ip,
                        op,
                        slot: wide.slot,
                    });
                } else {
                    let compact_limit = match operand_kind(op, slot) {
                        Some(OperandKind::RegisterOrConst) => COMPACT_RK_REGISTER_MAX,
                        _ => MAX_COMPACT_OPERAND,
                    };
                    let redundant = if operand_is_const(wide.value) {
                        operand_const_index(wide.value) <= compact_limit
                    } else {
                        wide.value <= compact_limit
                    };
                    if redundant {
                        self.push(VerifyError::RedundantWide {
                            ip: wide.prefix_ip,
                            op,
                            slot: wide.slot,
                            value: wide.value,
                        });
                    }
                    if inst.compact[wide.slot as usize] != 0 {
                        self.push(VerifyError::WideCompactNonZero {
                            ip,
                            op,
                            slot: wide.slot,
                        });
                    }
                }
            }
        }

        let unconditional_jump = matches!(op, CoreOp::Jump | CoreOp::LoopJump);
        let conditional_jump = is_conditional_jump_op(op);
        let operand_slots = [
            (OperandSlot::A, inst.a, "a"),
            (OperandSlot::B, inst.b, "b"),
            (OperandSlot::C, inst.c, "c"),
        ];
        for (slot_index, (slot, value, slot_name)) in operand_slots.into_iter().enumerate() {
            if let Some(kind) = operand_kind(op, slot) {
                self.check_operand_value(inst, slot_name, kind, value);
                continue;
            }
            // Compact A/B/C bits are the relative jump delta field on jump
            // operations, not unused operand slots.
            let is_jump_bits = if unconditional_jump {
                true
            } else if conditional_jump {
                slot_index > 0
            } else {
                false
            };
            if !is_jump_bits && inst.compact[slot_index] != 0 {
                self.push(VerifyError::UnusedOperandNonZero {
                    ip,
                    op,
                    slot: slot_name,
                });
            }
        }

        if let Some(jump) = &inst.jump {
            if jump.encoding == JumpEncoding::WideAbsolute {
                let raw = inst.raw_word(&proto.code);
                let reserved = if unconditional_jump {
                    raw & 0xFFFF_FF00
                } else {
                    raw & 0xFFFF_0000
                };
                if reserved != 0 {
                    self.push(VerifyError::JumpReservedBitsNonZero { ip, op });
                }
            }
            if !starts.contains_key(&jump.target) {
                self.push(VerifyError::InvalidJumpTarget {
                    ip: inst.start,
                    op,
                    target: jump.target,
                });
            }
        }

        match op {
            CoreOp::ClearTemps => {
                let base = inst.a;
                let end = inst.b;
                let max = proto.max_registers as u32;
                if base > max || (end != 0 && (end < base || end > max)) {
                    self.push(VerifyError::InvalidOperand {
                        ip,
                        op,
                        slot: "a/b",
                        reason: "CLEAR_TEMPS range is outside max_registers",
                    });
                }
            }
            CoreOp::ForPrepare => {
                let desc_index = inst.b as usize;
                if let Some(desc) = proto.for_descs.get(desc_index) {
                    match desc {
                        CoreForDesc::PrepareIter | CoreForDesc::PrepareRange { .. } => {
                            if inst.a as u64 + 4 > proto.max_registers as u64 {
                                self.push(VerifyError::InvalidOperand {
                                    ip,
                                    op,
                                    slot: "a",
                                    reason: "loop block exceeds max_registers",
                                });
                            }
                        }
                        CoreForDesc::ValidateEnumerate { .. } => {}
                        _ => self.push(VerifyError::InvalidDescriptor {
                            table: "for_descs",
                            index: desc_index,
                            reason: "descriptor mode is not valid for FOR_PREPARE",
                        }),
                    }
                }
            }
            CoreOp::ForNext => {
                if inst.a as u64 + 4 > proto.max_registers as u64 {
                    self.push(VerifyError::InvalidOperand {
                        ip,
                        op,
                        slot: "a",
                        reason: "loop block exceeds max_registers",
                    });
                }
                let desc_index = inst.b as usize;
                if let Some(desc) = proto.for_descs.get(desc_index) {
                    if !matches!(desc, CoreForDesc::IterNext { .. } | CoreForDesc::RangeNext { .. })
                    {
                        self.push(VerifyError::InvalidDescriptor {
                            table: "for_descs",
                            index: desc_index,
                            reason: "descriptor mode is not valid for FOR_NEXT",
                        });
                    }
                }
            }
            CoreOp::Construct => {
                let desc_index = inst.b as usize;
                if let Some(desc) = proto.constructs.get(desc_index) {
                    match desc {
                        CoreConstructDesc::CheckHead { .. } => {
                            if inst.a != 0 {
                                self.push(VerifyError::InvalidOperand {
                                    ip,
                                    op,
                                    slot: "a",
                                    reason: "CheckHead must not have a destination register (a must be 0)",
                                });
                            }
                        }
                        CoreConstructDesc::PrepareHead { .. }
                        | CoreConstructDesc::Construct { .. } => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn check_operand_value(
        &mut self,
        inst: &DecodedInst,
        slot: &'static str,
        kind: OperandKind,
        value: u32,
    ) {
        let proto = self.proto;
        let op = inst.op;
        let ip = inst.opcode_word;
        let out_of_range = |checker: &mut Self, reason: &'static str| {
            checker.push(VerifyError::OperandOutOfRange {
                ip,
                op,
                slot,
                value,
                reason,
            });
        };
        match kind {
            OperandKind::Register => {
                if value >= proto.max_registers as u32 {
                    out_of_range(self, "register index must be < max_registers");
                }
            }
            OperandKind::RegisterOrConst => {
                if operand_is_const(value) {
                    if operand_const_index(value) >= proto.constants.len() as u32 {
                        out_of_range(self, "constant index must be < constants.len()");
                    }
                } else if value >= proto.max_registers as u32 {
                    out_of_range(self, "register index must be < max_registers");
                }
            }
            OperandKind::RegisterBase => {
                if value > proto.max_registers as u32 {
                    out_of_range(self, "register base must be <= max_registers");
                }
            }
            OperandKind::RegisterEnd => {
                if value != 0 && value > proto.max_registers as u32 {
                    out_of_range(self, "register end must be 0 or <= max_registers");
                }
            }
            OperandKind::LocalSlot => {
                if value >= proto.local_count as u32 {
                    out_of_range(self, "local slot must be < local_count");
                }
            }
            // Global and import slots use the full 32-bit operand space
            // (including IMPORT_SLOT_NONE); module-slot bounds are enforced
            // by the loader/compiler that builds the slot maps.
            OperandKind::GlobalSlot => {}
            OperandKind::CaptureIndex => {
                if value >= proto.capture_names.len() as u32 {
                    out_of_range(self, "capture index must be < capture count");
                }
            }
            OperandKind::ImportSlot => {}
            OperandKind::NameIndex => {
                if value >= proto.names.len() as u32 {
                    out_of_range(self, "name index must be < names.len()");
                }
            }
            OperandKind::ConstIndex => {
                if value >= proto.constants.len() as u32 {
                    out_of_range(self, "constant index must be < constants.len()");
                }
            }
            OperandKind::ProtoIndex => {}
            OperandKind::ParamIndex => {
                if value >= proto.params.len() as u32 {
                    out_of_range(self, "parameter index must be < params.len()");
                }
            }
            OperandKind::TryId => {
                if value >= proto.try_states.len() as u32 {
                    out_of_range(self, "try-state id must be < try_states.len()");
                }
            }
            OperandKind::FlowKind => {
                if !(1..=3).contains(&value) {
                    self.push(VerifyError::InvalidFlowKind { ip, op, value });
                }
            }
            OperandKind::ListDesc
            | OperandKind::MapDesc
            | OperandKind::AttrDesc
            | OperandKind::IndexDesc
            | OperandKind::SliceDesc
            | OperandKind::FormatDesc
            | OperandKind::CallDesc
            | OperandKind::MethodDesc
            | OperandKind::AssignDesc
            | OperandKind::PatternDesc
            | OperandKind::ConstructDesc
            | OperandKind::VariantHeadDesc
            | OperandKind::FinallyDesc
            | OperandKind::ForDesc
            | OperandKind::RaiseDesc
            | OperandKind::BindingTargetDesc => {
                let (table, len) = descriptor_table(proto, kind);
                if value as usize >= len {
                    self.push(VerifyError::InvalidDescriptorRef {
                        ip,
                        op,
                        slot,
                        table,
                        index: value,
                    });
                }
            }
            OperandKind::JumpTarget => {}
        }
    }

    // ---- descriptor side tables -----------------------------------------

    fn check_value(&mut self, table: &'static str, index: usize, value: CoreValue) {
        let proto = self.proto;
        match value {
            CoreValue::Register(register) => {
                if register >= proto.max_registers {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "register operand is out of range",
                    });
                }
            }
            CoreValue::Const(constant) => {
                if constant as usize >= proto.constants.len() {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "constant operand is out of range",
                    });
                }
            }
        }
    }

    fn check_slot_ref(&mut self, table: &'static str, index: usize, slot: CoreSlotRef) {
        let proto = self.proto;
        match slot {
            CoreSlotRef::Local(local) => {
                if local >= proto.local_count {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "local slot reference is out of range",
                    });
                }
            }
            CoreSlotRef::Capture(capture) => {
                if capture as usize >= proto.capture_names.len() {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "capture reference is out of range",
                    });
                }
            }
            CoreSlotRef::Global(_) => {}
            CoreSlotRef::Import { name, .. } | CoreSlotRef::Name(name) => {
                if name as usize >= proto.names.len() {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "name reference is out of range",
                    });
                }
            }
        }
    }

    fn check_binding_target(&mut self, table: &'static str, index: usize, target: CoreBindingTarget) {
        let proto = self.proto;
        match target {
            CoreBindingTarget::Register(register) => {
                if register >= proto.max_registers {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "binding-target register is out of range",
                    });
                }
            }
            CoreBindingTarget::Global(_) => {}
            CoreBindingTarget::Import { name, .. } => {
                if name as usize >= proto.names.len() {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "binding-target import name is out of range",
                    });
                }
            }
        }
    }

    fn check_watermark(&mut self, table: &'static str, index: usize, watermark: CoreWatermark) {
        let max = self.proto.max_registers as u32;
        if watermark.base > max {
            self.push(VerifyError::InvalidDescriptor {
                table,
                index,
                reason: "watermark base exceeds max_registers",
            });
        }
        if watermark.end != 0 && (watermark.end < watermark.base || watermark.end > max) {
            self.push(VerifyError::InvalidDescriptor {
                table,
                index,
                reason: "watermark end is below base or exceeds max_registers",
            });
        }
    }

    fn check_place(&mut self, table: &'static str, index: usize, place: &CorePlace) {
        let proto = self.proto;
        let root = place.root;
        let segments = place.segments.clone();
        self.check_slot_ref(table, index, root);
        for segment in segments {
            match segment {
                CorePlaceSegment::Index(value) => self.check_value(table, index, value),
                CorePlaceSegment::Attr(name) => {
                    if name as usize >= proto.names.len() {
                        self.push(VerifyError::InvalidDescriptor {
                            table,
                            index,
                            reason: "place attribute name is out of range",
                        });
                    }
                }
            }
        }
    }

    fn check_type_test_desc(
        &mut self,
        table: &'static str,
        index: usize,
        desc: &CoreTypeTestDesc,
    ) {
        let proto = self.proto;
        match desc {
            CoreTypeTestDesc::Any
            | CoreTypeTestDesc::Never
            | CoreTypeTestDesc::None
            | CoreTypeTestDesc::Bool
            | CoreTypeTestDesc::Int
            | CoreTypeTestDesc::Float
            | CoreTypeTestDesc::String
            | CoreTypeTestDesc::Bytes
            | CoreTypeTestDesc::Error
            | CoreTypeTestDesc::Function { .. } => {}
            CoreTypeTestDesc::List(inner)
            | CoreTypeTestDesc::Task(inner)
            | CoreTypeTestDesc::Channel(inner)
            | CoreTypeTestDesc::Cell(inner)
            | CoreTypeTestDesc::Iterator(inner)
            | CoreTypeTestDesc::Optional(inner) => {
                self.check_type_test_desc(table, index, inner)
            }
            CoreTypeTestDesc::Map(k, v) => {
                self.check_type_test_desc(table, index, k);
                self.check_type_test_desc(table, index, v);
            }
            CoreTypeTestDesc::Host(name) => {
                if *name as usize >= proto.names.len() {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "type-test host name is out of range",
                    });
                }
            }
            CoreTypeTestDesc::Nominal { root, head } => {
                match *root {
                    CorePatternHeadRoot::Slot(slot) => self.check_slot_ref(table, index, slot),
                    CorePatternHeadRoot::Const(constant) => {
                        if constant as usize >= proto.constants.len() {
                            self.push(VerifyError::InvalidDescriptor {
                                table,
                                index,
                                reason: "type-test head constant is out of range",
                            });
                        }
                    }
                    CorePatternHeadRoot::Undefined(name) => {
                        if name as usize >= proto.names.len() {
                            self.push(VerifyError::InvalidDescriptor {
                                table,
                                index,
                                reason: "type-test head undefined name is out of range",
                            });
                        }
                    }
                }
                for name in head {
                    if *name as usize >= proto.names.len() {
                        self.push(VerifyError::InvalidDescriptor {
                            table,
                            index,
                            reason: "type-test head name is out of range",
                        });
                    }
                }
            }
        }
    }

    fn check_pattern(&mut self, table: &'static str, index: usize, pattern: &CorePattern) {
        let proto = self.proto;
        match pattern {
            CorePattern::Wildcard => {}
            CorePattern::Bind(target) => self.check_binding_target(table, index, *target),
            CorePattern::TypedBind { target, ty } => {
                self.check_binding_target(table, index, *target);
                self.check_type_test_desc(table, index, ty);
            }
            CorePattern::TypeTest(ty) => self.check_type_test_desc(table, index, ty),
            CorePattern::Literal(constant) => {
                if *constant as usize >= proto.constants.len() {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "pattern literal constant is out of range",
                    });
                }
            }
            CorePattern::List(items) => {
                for item in items {
                    self.check_pattern(table, index, item);
                }
            }
            CorePattern::Variant {
                root,
                head,
                variant,
                fields,
                resolved_head,
            } => {
                match *root {
                    CorePatternHeadRoot::Slot(slot) => self.check_slot_ref(table, index, slot),
                    CorePatternHeadRoot::Const(constant) => {
                        if constant as usize >= proto.constants.len() {
                            self.push(VerifyError::InvalidDescriptor {
                                table,
                                index,
                                reason: "pattern head constant is out of range",
                            });
                        }
                    }
                    CorePatternHeadRoot::Undefined(name) => {
                        if name as usize >= proto.names.len() {
                            self.push(VerifyError::InvalidDescriptor {
                                table,
                                index,
                                reason: "pattern head undefined name is out of range",
                            });
                        }
                    }
                }
                for name in head {
                    if *name as usize >= proto.names.len() {
                        self.push(VerifyError::InvalidDescriptor {
                            table,
                            index,
                            reason: "pattern head name is out of range",
                        });
                    }
                }
                if *variant as usize >= proto.names.len() {
                    self.push(VerifyError::InvalidDescriptor {
                        table,
                        index,
                        reason: "pattern variant name is out of range",
                    });
                }
                if let Some(value) = resolved_head {
                    self.check_value(table, index, *value);
                }
                for (name, field) in fields {
                    if *name as usize >= proto.names.len() {
                        self.push(VerifyError::InvalidDescriptor {
                            table,
                            index,
                            reason: "pattern field name is out of range",
                        });
                    }
                    self.check_pattern(table, index, field);
                }
            }
        }
    }

    fn check_descriptor_tables(&mut self, starts: &Starts) {
        let proto = self.proto;
        let names_len = proto.names.len();

        for index in 0..proto.list_descs.len() {
            for &item in &proto.list_descs[index].items {
                self.check_value("list_descs", index, item);
            }
        }
        for index in 0..proto.map_descs.len() {
            for &(key, value) in &proto.map_descs[index].entries {
                self.check_value("map_descs", index, key);
                self.check_value("map_descs", index, value);
            }
        }
        for index in 0..proto.attr_descs.len() {
            let name = proto.attr_descs[index].name;
            if name as usize >= names_len {
                self.push(VerifyError::InvalidDescriptor {
                    table: "attr_descs",
                    index,
                    reason: "attribute name is out of range",
                });
            }
        }
        for index in 0..proto.index_descs.len() {
            let key = proto.index_descs[index].key;
            self.check_value("index_descs", index, key);
        }
        for index in 0..proto.slice_descs.len() {
            let desc = proto.slice_descs[index];
            if let Some(start) = desc.start {
                self.check_value("slice_descs", index, start);
            }
            if let Some(stop) = desc.stop {
                self.check_value("slice_descs", index, stop);
            }
            if let Some(step) = desc.step {
                self.check_value("slice_descs", index, step);
            }
        }
        for index in 0..proto.format_descs.len() {
            for part in &proto.format_descs[index].parts {
                if let CoreFormatPart::Value(value) = part {
                    self.check_value("format_descs", index, *value);
                }
            }
        }
        for index in 0..proto.calls.len() {
            let desc = &proto.calls[index];
            let callee = desc.callee;
            self.check_value("calls", index, callee);
            for &arg in &desc.args {
                self.check_value("calls", index, arg);
            }
            for &(name, value) in &desc.kwargs {
                if name as usize >= names_len {
                    self.push(VerifyError::InvalidDescriptor {
                        table: "calls",
                        index,
                        reason: "keyword name is out of range",
                    });
                }
                self.check_value("calls", index, value);
            }
        }
        for index in 0..proto.methods.len() {
            let desc = &proto.methods[index];
            if desc.method as usize >= names_len {
                self.push(VerifyError::InvalidDescriptor {
                    table: "methods",
                    index,
                    reason: "method name is out of range",
                });
            }
            match &desc.receiver {
                CoreMethodReceiver::Value(value) => self.check_value("methods", index, *value),
                CoreMethodReceiver::Place(place) => self.check_place("methods", index, place),
            }
            for &arg in &desc.args {
                self.check_value("methods", index, arg);
            }
            for &(name, value) in &desc.kwargs {
                if name as usize >= names_len {
                    self.push(VerifyError::InvalidDescriptor {
                        table: "methods",
                        index,
                        reason: "keyword name is out of range",
                    });
                }
                self.check_value("methods", index, value);
            }
        }
        for index in 0..proto.assigns.len() {
            let desc = &proto.assigns[index];
            self.check_place("assigns", index, &desc.place);
            self.check_value("assigns", index, desc.value);
        }
        for index in 0..proto.patterns.len() {
            let pattern = proto.patterns[index].clone();
            self.check_pattern("patterns", index, &pattern);
        }
        if let Some(desc) = proto.return_type_test.clone() {
            self.check_type_test_desc("return_type_test", 0, &desc);
        }
        for index in 0..proto.constructs.len() {
            match proto.constructs[index].clone() {
                CoreConstructDesc::CheckHead { head } => self.check_value("constructs", index, head),
                CoreConstructDesc::PrepareHead {
                    head,
                    name,
                    variant_selected,
                } => {
                    self.check_value("constructs", index, head);
                    if name as usize >= names_len {
                        self.push(VerifyError::InvalidDescriptor {
                            table: "constructs",
                            index,
                            reason: "PrepareHead name is out of range",
                        });
                    }
                    if variant_selected >= proto.max_registers {
                        self.push(VerifyError::InvalidDescriptor {
                            table: "constructs",
                            index,
                            reason: "PrepareHead variant_selected register is out of range",
                        });
                    }
                }
                CoreConstructDesc::Construct { head, fields } => {
                    match head {
                        CoreConstructHead::Value(value) => {
                            self.check_value("constructs", index, value)
                        }
                        CoreConstructHead::Dotted {
                            head,
                            variant_selected,
                            variant,
                        } => {
                            self.check_value("constructs", index, head);
                            self.check_value("constructs", index, variant_selected);
                            if variant as usize >= names_len {
                                self.push(VerifyError::InvalidDescriptor {
                                    table: "constructs",
                                    index,
                                    reason: "Construct variant name is out of range",
                                });
                            }
                        }
                    }
                    for (name, value) in fields {
                        if name as usize >= names_len {
                            self.push(VerifyError::InvalidDescriptor {
                                table: "constructs",
                                index,
                                reason: "Construct field name is out of range",
                            });
                        }
                        self.check_value("constructs", index, value);
                    }
                }
            }
        }
        for index in 0..proto.variant_heads.len() {
            let desc = &proto.variant_heads[index];
            if desc.variant as usize >= names_len {
                self.push(VerifyError::InvalidDescriptor {
                    table: "variant_heads",
                    index,
                    reason: "variant name is out of range",
                });
            }
            for &name in &desc.fields {
                if name as usize >= names_len {
                    self.push(VerifyError::InvalidDescriptor {
                        table: "variant_heads",
                        index,
                        reason: "variant field name is out of range",
                    });
                }
            }
        }
        for index in 0..proto.raises.len() {
            let desc = proto.raises[index];
            if desc.kind as usize >= names_len || desc.message as usize >= names_len {
                self.push(VerifyError::InvalidDescriptor {
                    table: "raises",
                    index,
                    reason: "raise kind/message name is out of range",
                });
            }
        }
        for index in 0..proto.binding_targets.len() {
            let target = proto.binding_targets[index];
            self.check_binding_target("binding_targets", index, target);
        }
        for index in 0..proto.for_descs.len() {
            match proto.for_descs[index].clone() {
                CoreForDesc::PrepareIter => {}
                CoreForDesc::PrepareRange { start, stop, step } => {
                    self.check_value("for_descs", index, start);
                    self.check_value("for_descs", index, stop);
                    if let Some(step) = step {
                        self.check_value("for_descs", index, step);
                    }
                }
                CoreForDesc::ValidateEnumerate { source } => {
                    self.check_value("for_descs", index, source)
                }
                CoreForDesc::IterNext {
                    item,
                    done,
                    clear,
                    ..
                } => {
                    if item >= proto.max_registers {
                        self.push(VerifyError::InvalidDescriptor {
                            table: "for_descs",
                            index,
                            reason: "ForDesc item register is out of range",
                        });
                    }
                    if !starts.contains_key(&done) {
                        self.push(VerifyError::InvalidDescriptor {
                            table: "for_descs",
                            index,
                            reason: "ForDesc done target is not an instruction start",
                        });
                    }
                    if let Some(clear) = clear {
                        self.check_watermark("for_descs", index, clear);
                    }
                }
                CoreForDesc::RangeNext {
                    item,
                    next_state,
                    done,
                    clear,
                    ..
                } => {
                    if item >= proto.max_registers || next_state >= proto.max_registers {
                        self.push(VerifyError::InvalidDescriptor {
                            table: "for_descs",
                            index,
                            reason: "RangeNext register is out of range",
                        });
                    }
                    if !starts.contains_key(&done) {
                        self.push(VerifyError::InvalidDescriptor {
                            table: "for_descs",
                            index,
                            reason: "ForDesc done target is not an instruction start",
                        });
                    }
                    if let Some(clear) = clear {
                        self.check_watermark("for_descs", index, clear);
                    }
                }
            }
        }
        for index in 0..proto.cleanups.len() {
            let cleanup = proto.cleanups[index];
            let max = proto.max_registers as u32;
            if cleanup.base > max {
                self.push(VerifyError::InvalidCleanupPoint {
                    index,
                    reason: "cleanup base exceeds max_registers",
                });
            }
            if cleanup.end != 0 && (cleanup.end < cleanup.base || cleanup.end > max) {
                self.push(VerifyError::InvalidCleanupPoint {
                    index,
                    reason: "cleanup end is below base or exceeds max_registers",
                });
            }
        }
        for index in 0..proto.finally_descs.len() {
            let desc = proto.finally_descs[index].clone();
            let mut reason = None;
            if desc.try_id as usize >= proto.try_states.len() {
                reason = Some("finally try_id out of range");
            }
            if reason.is_none() && !starts.contains_key(&desc.after) {
                reason = Some("finally after target is not an instruction start");
            }
            if reason.is_none() {
                if let Some(outer) = desc.outer {
                    if outer.try_id as usize >= proto.try_states.len()
                        || !starts.contains_key(&outer.finally)
                    {
                        reason = Some("finally outer reference is invalid");
                    }
                }
            }
            if reason.is_none() {
                if let Some(outer) = desc.outer_jump {
                    if outer.try_id as usize >= proto.try_states.len()
                        || !starts.contains_key(&outer.finally)
                    {
                        reason = Some("finally outer_jump reference is invalid");
                    }
                }
            }
            if reason.is_none()
                && (desc
                    .break_target
                    .is_some_and(|target| !starts.contains_key(&target))
                    || desc
                        .continue_target
                        .is_some_and(|target| !starts.contains_key(&target)))
            {
                reason = Some("finally break/continue target is not an instruction start");
            }
            if let Some(reason) = reason {
                self.push(VerifyError::InvalidFinallyDesc { index, reason });
            }
        }
    }

    // ---- exception/try/await/inline metadata ----------------------------

    fn check_metadata(&mut self, decoded: &[DecodedInst], starts: &Starts) {
        let proto = self.proto;
        let max = proto.max_registers as u32;
        let code_end = proto.code.len() as u32;

        let mut previous_end = 0u32;
        for index in 0..proto.exception_table.len() {
            let handler = proto.exception_table[index];
            if handler.start >= handler.end || handler.end > code_end {
                self.push(VerifyError::InvalidExceptionRange {
                    index,
                    reason: "exception range is empty or exceeds code length",
                });
            } else {
                if !starts.contains_key(&handler.start) {
                    self.push(VerifyError::InvalidExceptionRange {
                        index,
                        reason: "exception range start is not an instruction start",
                    });
                }
                if handler.end != code_end && !starts.contains_key(&handler.end) {
                    self.push(VerifyError::InvalidExceptionRange {
                        index,
                        reason: "exception range end is not an instruction start",
                    });
                }
            }
            if index > 0 && handler.start < previous_end {
                self.push(VerifyError::InvalidExceptionRange {
                    index,
                    reason: "exception table must be sorted and non-overlapping",
                });
            }
            previous_end = handler.end;
            if !starts.contains_key(&handler.target) {
                self.push(VerifyError::InvalidExceptionHandler {
                    index,
                    reason: "handler target is not an instruction start",
                });
            }
            if handler.waterline > proto.max_registers {
                self.push(VerifyError::InvalidExceptionHandler {
                    index,
                    reason: "handler waterline exceeds max_registers",
                });
            }
            if handler.try_id as usize >= proto.try_states.len() {
                self.push(VerifyError::InvalidExceptionHandler {
                    index,
                    reason: "handler try_id is out of range",
                });
            } else {
                let state = proto.try_states[handler.try_id as usize];
                if state.id != handler.try_id {
                    self.push(VerifyError::InvalidExceptionHandler {
                        index,
                        reason: "handler try_id does not match try-state id",
                    });
                } else if state.handler != handler.target {
                    self.push(VerifyError::InvalidExceptionHandler {
                        index,
                        reason: "handler target does not match try-state handler",
                    });
                } else if state.waterline != handler.waterline {
                    self.push(VerifyError::InvalidExceptionHandler {
                        index,
                        reason: "handler waterline does not match try-state waterline",
                    });
                }
            }
        }

        for index in 0..proto.try_states.len() {
            let state = proto.try_states[index];
            if state.id as usize != index {
                self.push(VerifyError::InvalidTryState {
                    index,
                    reason: "try state id must equal its table index",
                });
            }
            match starts.get(&state.handler) {
                Some(&inst_index) if decoded[inst_index].op == CoreOp::BindCaught => {}
                _ => self.push(VerifyError::InvalidTryState {
                    index,
                    reason: "try state handler must point at a BIND_CAUGHT instruction start",
                }),
            }
            if !starts.contains_key(&state.landing) {
                self.push(VerifyError::InvalidTryState {
                    index,
                    reason: "try state landing is not an instruction start",
                });
            }
            if state.catch_register >= proto.max_registers {
                self.push(VerifyError::InvalidTryState {
                    index,
                    reason: "try state catch_register is out of range",
                });
            }
            if state.waterline > proto.max_registers {
                self.push(VerifyError::InvalidTryState {
                    index,
                    reason: "try state waterline exceeds max_registers",
                });
            }
        }

        let mut covered_awaits = BTreeSet::new();
        for index in 0..proto.awaits.len() {
            let meta = &proto.awaits[index];
            let await_inst = match starts.get(&meta.await_ip) {
                Some(&inst_index) => {
                    let inst = &decoded[inst_index];
                    if inst.op != CoreOp::Await {
                        self.push(VerifyError::InvalidAwait {
                            index,
                            reason: "await_ip does not point at an AWAIT instruction",
                        });
                        None
                    } else {
                        Some(inst)
                    }
                }
                None => {
                    self.push(VerifyError::InvalidAwait {
                        index,
                        reason: "await_ip is not an instruction start",
                    });
                    None
                }
            };
            if !covered_awaits.insert(meta.await_ip) {
                self.push(VerifyError::InvalidAwait {
                    index,
                    reason: "duplicate await metadata for AWAIT instruction",
                });
            }
            if proto.line_for(meta.await_ip as usize) != meta.line {
                self.push(VerifyError::InvalidAwait {
                    index,
                    reason: "await metadata line does not match instruction line",
                });
            }
            if meta.result_register >= proto.max_registers {
                self.push(VerifyError::InvalidAwait {
                    index,
                    reason: "await result_register is out of range",
                });
            }
            if meta.task_register >= proto.max_registers {
                self.push(VerifyError::InvalidAwait {
                    index,
                    reason: "await task_register is out of range",
                });
            }
            if let Some(inst) = await_inst {
                if inst.a != meta.result_register as u32 {
                    self.push(VerifyError::InvalidAwait {
                        index,
                        reason: "await result_register does not match AWAIT dst",
                    });
                }
                if inst.b != meta.task_register as u32 {
                    self.push(VerifyError::InvalidAwait {
                        index,
                        reason: "await task_register does not match AWAIT src",
                    });
                }
            }
            if !starts.contains_key(&meta.resume_ip) {
                self.push(VerifyError::InvalidAwait {
                    index,
                    reason: "await resume_ip is not an instruction start",
                });
            }
            if meta.error_handler.is_some() != meta.error_try_id.is_some() {
                self.push(VerifyError::InvalidAwait {
                    index,
                    reason: "await error_handler and error_try_id must be paired",
                });
            }
            if let Some(try_id) = meta.error_try_id {
                if try_id as usize >= proto.try_states.len() {
                    self.push(VerifyError::InvalidAwait {
                        index,
                        reason: "await error_try_id is out of range",
                    });
                } else if meta.error_handler != Some(proto.try_states[try_id as usize].handler) {
                    self.push(VerifyError::InvalidAwait {
                        index,
                        reason: "await error_handler does not match try-state handler",
                    });
                }
            }
            let mut previous: Option<u16> = None;
            for &slot in &meta.spilled_slots {
                if slot >= proto.max_registers {
                    self.push(VerifyError::InvalidAwait {
                        index,
                        reason: "await spilled slot is out of range",
                    });
                }
                if let Some(previous) = previous {
                    if slot <= previous {
                        self.push(VerifyError::InvalidAwait {
                            index,
                            reason: "await spilled slots must be strictly ascending and unique",
                        });
                    }
                }
                previous = Some(slot);
            }
        }
        for inst in decoded {
            if inst.op == CoreOp::Await && !covered_awaits.contains(&inst.start) {
                self.push(VerifyError::MissingAwaitMeta { ip: inst.start });
            }
        }

        for index in 0..proto.inline_ranges.len() {
            let range = proto.inline_ranges[index];
            if range.start >= range.end || range.end > code_end {
                self.push(VerifyError::InvalidInlineRange {
                    index,
                    reason: "inline range is empty or exceeds code length",
                });
            } else {
                if !starts.contains_key(&range.start) {
                    self.push(VerifyError::InvalidInlineRange {
                        index,
                        reason: "inline range start is not an instruction start",
                    });
                }
                if range.end != code_end && !starts.contains_key(&range.end) {
                    self.push(VerifyError::InvalidInlineRange {
                        index,
                        reason: "inline range end is not an instruction start",
                    });
                }
            }
            if range.clear.base > max
                || (range.clear.end != 0
                    && (range.clear.end < range.clear.base || range.clear.end > max))
            {
                self.push(VerifyError::InvalidInlineRange {
                    index,
                    reason: "inline clear watermark is out of range",
                });
            }
            if let Some(register) = range.result_register {
                if register >= proto.max_registers {
                    self.push(VerifyError::InvalidInlineRange {
                        index,
                        reason: "inline result_register is out of range",
                    });
                }
            }
            if let Some(cleanup) = range.cleanup {
                if cleanup as usize >= proto.cleanups.len() {
                    self.push(VerifyError::InvalidInlineRange {
                        index,
                        reason: "inline cleanup id is out of range",
                    });
                }
            }
        }

    }
}

fn descriptor_table(proto: &CoreProto, kind: OperandKind) -> (&'static str, usize) {
    match kind {
        OperandKind::ListDesc => ("list_descs", proto.list_descs.len()),
        OperandKind::MapDesc => ("map_descs", proto.map_descs.len()),
        OperandKind::AttrDesc => ("attr_descs", proto.attr_descs.len()),
        OperandKind::IndexDesc => ("index_descs", proto.index_descs.len()),
        OperandKind::SliceDesc => ("slice_descs", proto.slice_descs.len()),
        OperandKind::FormatDesc => ("format_descs", proto.format_descs.len()),
        OperandKind::CallDesc => ("calls", proto.calls.len()),
        OperandKind::MethodDesc => ("methods", proto.methods.len()),
        OperandKind::AssignDesc => ("assigns", proto.assigns.len()),
        OperandKind::PatternDesc => ("patterns", proto.patterns.len()),
        OperandKind::ConstructDesc => ("constructs", proto.constructs.len()),
        OperandKind::VariantHeadDesc => ("variant_heads", proto.variant_heads.len()),
        OperandKind::FinallyDesc => ("finally_descs", proto.finally_descs.len()),
        OperandKind::ForDesc => ("for_descs", proto.for_descs.len()),
        OperandKind::RaiseDesc => ("raises", proto.raises.len()),
        OperandKind::BindingTargetDesc => ("binding_targets", proto.binding_targets.len()),
        _ => ("unknown", 0),
    }
}
