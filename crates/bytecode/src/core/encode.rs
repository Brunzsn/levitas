//! LIR-to-core-bytecode encoder with operand widening and jump relaxation.

use std::fmt;

use super::*;
use crate::core_isa::{CoreOp, OperandKind, OperandSlot};
use levitas_lir::{
    self as lir, verify_lir_function, LFunction, LirHandlerAction, LirInst, LirOperand, LirVerifyError,
};
use levitas_ir::{CaptureSource, PatternHeadRoot, TypeTestDesc};

/// Failure while encoding verified LIR into a `CoreProto`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    /// The input `LFunction` did not pass the committed LIR verifier.
    LirVerificationFailed(Vec<LirVerifyError>),
    /// `WIDE` is an encoding prefix and cannot appear as a LIR instruction.
    WideOpcode { index: usize },
    /// A control-flow instruction has no symbolic target label.
    MissingTarget { index: usize, op: CoreOp },
    /// A non-control-flow instruction unexpectedly carries a target label.
    UnexpectedTarget { index: usize, op: CoreOp },
    /// An operand variant or `None` does not match the core op schema.
    InvalidOperand {
        index: usize,
        op: CoreOp,
        slot: &'static str,
        reason: &'static str,
    },
    /// A label id is outside `LFunction::labels`.
    UnresolvedLabel { label: lir::LabelId },
    /// A label targets an instruction index outside `LFunction::insts`.
    LabelTargetOutOfRange {
        label: lir::LabelId,
        target: u32,
        inst_count: usize,
    },
    /// Encoded word offsets or instruction counts exceeded the `u32` space.
    WordOffsetOverflow,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LirVerificationFailed(errors) => {
                write!(f, "LIR verification failed with {} error(s)", errors.len())
            }
            Self::WideOpcode { index } => {
                write!(f, "WIDE at LIR instruction {index} is an encoding prefix, not an instruction")
            }
            Self::MissingTarget { index, op } => {
                write!(f, "{op:?} at LIR instruction {index} is missing its target label")
            }
            Self::UnexpectedTarget { index, op } => {
                write!(f, "{op:?} at LIR instruction {index} has an unexpected target label")
            }
            Self::InvalidOperand {
                index,
                op,
                slot,
                reason,
            } => write!(
                f,
                "invalid {slot} operand for {op:?} at LIR instruction {index}: {reason}"
            ),
            Self::UnresolvedLabel { label } => {
                write!(f, "label {:?} is not present in the LIR label table", label)
            }
            Self::LabelTargetOutOfRange {
                label,
                target,
                inst_count,
            } => write!(
                f,
                "label {:?} targets instruction {target}, but the function has {inst_count} instructions",
                label
            ),
            Self::WordOffsetOverflow => write!(f, "encoded word offset overflowed u32"),
        }
    }
}

impl std::error::Error for EncodeError {}

/// Encode one verified LIR function into an immutable `CoreProto`.
///
/// LIR symbolic labels are relaxed into compact relative jump encodings when
/// the delta fits the instruction's field (signed 24-bit for `JUMP`/`LOOP_JUMP`,
/// signed 16-bit for `JUMP_IF_FALSE`/`JUMP_IF_BOUND`), or into a `WIDE` slot-3
/// absolute target word otherwise. All other operands wider than 8 bits get a
/// `WIDE` prefix and raw 32-bit word in canonical A/B/C order.
pub fn encode_lir(function: &LFunction) -> Result<CoreProto, EncodeError> {
    if let Err(errors) = verify_lir_function(function) {
        return Err(EncodeError::LirVerificationFailed(errors));
    }
    Encoder::new(function)?.encode()
}

/// Alias for [`encode_lir`].
pub fn encode_function(function: &LFunction) -> Result<CoreProto, EncodeError> {
    encode_lir(function)
}

/// Encode a sequence of lowered LIR functions in order.
pub fn encode_lir_functions(functions: &[LFunction]) -> Result<Vec<CoreProto>, EncodeError> {
    functions.iter().map(encode_lir).collect()
}

struct InstSpec {
    op: CoreOp,
    values: [u32; 3],
    wide: [bool; 3],
    target_inst: Option<u32>,
    is_jump: bool,
}

impl InstSpec {
    fn wide_count(&self) -> usize {
        self.wide.iter().filter(|&&wide| wide).count()
    }
}

struct Encoder<'a> {
    function: &'a LFunction,
    specs: Vec<InstSpec>,
    /// Implicit `PrepareIter` descriptor index used when a LIR `FOR_PREPARE`
    /// carries no explicit loop descriptor (permitted by LIR verifier/schema).
    implicit_prepare_iter: Option<u32>,
}

impl<'a> Encoder<'a> {
    fn new(function: &'a LFunction) -> Result<Self, EncodeError> {
        let implicit_prepare_iter = function
            .insts
            .iter()
            .any(|inst| {
                inst.op == CoreOp::ForPrepare && matches!(inst.b, LirOperand::None)
            })
            .then(|| {
                u32::try_from(function.for_descs.len())
                    .map_err(|_| EncodeError::WordOffsetOverflow)
            })
            .transpose()?;

        let mut encoder = Self {
            function,
            specs: Vec::with_capacity(function.insts.len()),
            implicit_prepare_iter,
        };
        let inst_count = function.insts.len();
        for (index, inst) in function.insts.iter().enumerate() {
            let spec = encoder.build_spec(index, inst, inst_count)?;
            encoder.specs.push(spec);
        }
        Ok(encoder)
    }

    fn build_spec(
        &self,
        index: usize,
        inst: &LirInst,
        inst_count: usize,
    ) -> Result<InstSpec, EncodeError> {
        let op = inst.op;
        if op == CoreOp::Wide {
            return Err(EncodeError::WideOpcode { index });
        }
        let is_jump = is_jump_op(op);
        let target_inst = if is_jump {
            let label = inst
                .target
                .ok_or(EncodeError::MissingTarget { index, op })?;
            let entry = self
                .function
                .labels
                .get(label.index())
                .ok_or(EncodeError::UnresolvedLabel { label })?;
            if entry.target as usize >= inst_count {
                return Err(EncodeError::LabelTargetOutOfRange {
                    label,
                    target: entry.target,
                    inst_count,
                });
            }
            Some(entry.target)
        } else {
            if inst.target.is_some() {
                return Err(EncodeError::UnexpectedTarget { index, op });
            }
            None
        };

        let mut values = [0u32; 3];
        let mut wide = [false; 3];
        let slot_operands = [
            (OperandSlot::A, inst.a, "a"),
            (OperandSlot::B, inst.b, "b"),
            (OperandSlot::C, inst.c, "c"),
        ];
        for (slot_index, (slot, operand, slot_name)) in slot_operands.into_iter().enumerate() {
            let Some(kind) = operand_kind(op, slot) else {
                if operand != LirOperand::None {
                    return Err(EncodeError::InvalidOperand {
                        index,
                        op,
                        slot: slot_name,
                        reason: "operand slot is not used by this operation",
                    });
                }
                continue;
            };
            let raw = if op == CoreOp::ForPrepare && slot == OperandSlot::B {
                match operand {
                    LirOperand::ForDesc(desc) => desc,
                    LirOperand::None => self.implicit_prepare_iter.ok_or(
                        EncodeError::InvalidOperand {
                            index,
                            op,
                            slot: slot_name,
                            reason: "missing FOR_PREPARE descriptor",
                        },
                    )?,
                    _ => {
                        return Err(EncodeError::InvalidOperand {
                            index,
                            op,
                            slot: slot_name,
                            reason: "expected loop descriptor",
                        })
                    }
                }
            } else if operand == LirOperand::None {
                if slot == OperandSlot::A
                    && matches!(op, CoreOp::Construct | CoreOp::ForPrepare)
                {
                    0
                } else {
                    return Err(EncodeError::InvalidOperand {
                        index,
                        op,
                        slot: slot_name,
                        reason: "operand is required",
                    });
                }
            } else {
                operand_to_raw(index, op, slot_name, kind, operand)?
            };
            values[slot_index] = raw;
            wide[slot_index] = if kind == OperandKind::RegisterOrConst {
                match operand {
                    LirOperand::Const(id) => id.0 > COMPACT_RK_REGISTER_MAX,
                    LirOperand::Register(reg) => reg as u32 > COMPACT_RK_REGISTER_MAX,
                    _ => raw > MAX_COMPACT_OPERAND,
                }
            } else {
                raw > MAX_COMPACT_OPERAND
            };
        }

        Ok(InstSpec {
            op,
            values,
            wide,
            target_inst,
            is_jump,
        })
    }

    fn encode(self) -> Result<CoreProto, EncodeError> {
        let function = self.function;
        let n = function.insts.len();
        let mut jump_wide = vec![false; n];
        let mut starts = vec![0u32; n + 1];
        let mut opcode_words = vec![0u32; n];

        // Monotone relaxation: compact jumps start 1 word; a jump that does
        // not fit adds its WIDE slot-3 prefix + raw target word (2 words),
        // which can shift later deltas and trigger further widening.
        loop {
            let mut cursor: u64 = 0;
            for (i, spec) in self.specs.iter().enumerate() {
                starts[i] =
                    u32::try_from(cursor).map_err(|_| EncodeError::WordOffsetOverflow)?;
                let jump_prefix = usize::from(spec.is_jump && jump_wide[i]);
                let prefix_words = (spec.wide_count() + jump_prefix) as u32 * 2;
                let opcode_word = starts[i]
                    .checked_add(prefix_words)
                    .ok_or(EncodeError::WordOffsetOverflow)?;
                opcode_words[i] = opcode_word;
                cursor += u64::from(prefix_words) + 1;
            }
            starts[n] = u32::try_from(cursor).map_err(|_| EncodeError::WordOffsetOverflow)?;

            let mut changed = false;
            for (i, spec) in self.specs.iter().enumerate() {
                if !spec.is_jump || jump_wide[i] {
                    continue;
                }
                let target = spec.target_inst.expect("jump spec has target") as usize;
                let delta = starts[target] as i64 - opcode_words[i] as i64;
                let fits = if is_conditional_jump_op(spec.op) {
                    (JUMP16_MIN as i64..=JUMP16_MAX as i64).contains(&delta)
                } else {
                    (JUMP24_MIN as i64..=JUMP24_MAX as i64).contains(&delta)
                };
                if !fits {
                    jump_wide[i] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let inst_count = function.insts.len();
        let mut inst_words = Vec::with_capacity(function.labels.len());
        for label in &function.labels {
            if label.target as usize >= inst_count {
                return Err(EncodeError::LabelTargetOutOfRange {
                    label: label.id,
                    target: label.target,
                    inst_count,
                });
            }
            inst_words.push(starts[label.target as usize]);
        }

        let mut code = Vec::with_capacity(starts[n] as usize);
        let mut lines = Vec::with_capacity(starts[n] as usize);
        for (i, inst) in function.insts.iter().enumerate() {
            let spec = &self.specs[i];
            let line = inst.line.get();
            for slot_index in 0..3 {
                if spec.wide[slot_index] {
                    code.push(wide_prefix_word(slot_index as u8));
                    lines.push(line);
                    code.push(spec.values[slot_index]);
                    lines.push(line);
                }
            }
            if spec.is_jump && jump_wide[i] {
                let target = spec.target_inst.expect("jump spec has target") as usize;
                code.push(wide_prefix_word(WIDE_SLOT_JUMP));
                lines.push(line);
                code.push(starts[target]);
                lines.push(line);
            }
            if code.len() != opcode_words[i] as usize {
                return Err(EncodeError::WordOffsetOverflow);
            }
            let word = if spec.is_jump {
                if spec.op == CoreOp::Jump || spec.op == CoreOp::LoopJump {
                    if jump_wide[i] {
                        spec.op.opcode() as u32
                    } else {
                        let target = spec.target_inst.expect("jump spec has target") as usize;
                        let delta = starts[target] as i64 - opcode_words[i] as i64;
                        if !(JUMP24_MIN as i64..=JUMP24_MAX as i64).contains(&delta) {
                            return Err(EncodeError::WordOffsetOverflow);
                        }
                        jump24_word(spec.op, delta as i32)
                    }
                } else {
                    let operand_a = if spec.wide[0] { 0 } else { spec.values[0] };
                    if jump_wide[i] {
                        (spec.op.opcode() as u32)
                            | ((operand_a & COMPACT_OPERAND_MASK) << OPERAND_A_SHIFT)
                    } else {
                        let target = spec.target_inst.expect("jump spec has target") as usize;
                        let delta = starts[target] as i64 - opcode_words[i] as i64;
                        if !(JUMP16_MIN as i64..=JUMP16_MAX as i64).contains(&delta) {
                            return Err(EncodeError::WordOffsetOverflow);
                        }
                        conditional_jump_word(spec.op, operand_a, delta as i32)
                    }
                }
            } else {
                let a = if spec.wide[0] { 0 } else { spec.values[0] };
                let b = if spec.wide[1] { 0 } else { spec.values[1] };
                let c = if spec.wide[2] { 0 } else { spec.values[2] };
                compact_instruction_word(spec.op, a, b, c)
            };
            code.push(word);
            lines.push(line);
        }
        if code.len() != starts[n] as usize {
            return Err(EncodeError::WordOffsetOverflow);
        }

        self.build_proto(code, lines, &starts, &inst_words)
    }

    fn build_proto(
        &self,
        code: Vec<u32>,
        lines: Vec<u32>,
        starts: &[u32],
        label_words: &[u32],
    ) -> Result<CoreProto, EncodeError> {
        let function = self.function;
        let label_word = |label: lir::LabelId| -> Result<u32, EncodeError> {
            label_words
                .get(label.index())
                .copied()
                .ok_or(EncodeError::UnresolvedLabel { label })
        };
        let range_word = |index: u32| -> Result<u32, EncodeError> {
            starts
                .get(index as usize)
                .copied()
                .ok_or(EncodeError::WordOffsetOverflow)
        };

        let params = function
            .params
            .iter()
            .map(|param| CoreParamMeta {
                name: param.name.clone(),
                slot: param.local.0,
                has_default: param.has_default,
            })
            .collect();
        let local_names = function.locals.iter().map(|local| local.name.clone()).collect();
        let capture_sources = function
            .capture_sources
            .iter()
            .map(|source| match source {
                CaptureSource::ParentLocal(local) => CoreCaptureSource::ParentLocal(local.0),
                CaptureSource::ParentCapture(index) => CoreCaptureSource::ParentCapture(index.0),
            })
            .collect();
        let cleanups = function
            .cleanups
            .iter()
            .map(|cleanup| CoreCleanupPoint {
                line: cleanup.line.get(),
                base: cleanup.base,
                end: cleanup.end,
            })
            .collect();

        let mut exception_table = Vec::with_capacity(function.exception_table.len());
        for handler in &function.exception_table {
            exception_table.push(CoreExceptionHandler {
                start: range_word(handler.start)?,
                end: range_word(handler.end)?,
                target: label_word(handler.target)?,
                action: match handler.action {
                    LirHandlerAction::Catch => CoreHandlerAction::Catch,
                    LirHandlerAction::Finally => CoreHandlerAction::Finally,
                },
                try_id: handler.try_id.0,
                waterline: handler.waterline,
            });
        }

        let try_states = function
            .try_states
            .iter()
            .map(|state| {
                Ok(CoreTryState {
                    id: state.id.0,
                    handler: label_word(state.handler)?,
                    landing: label_word(state.landing)?,
                    catch_register: state.catch_register,
                    waterline: state.waterline,
                })
            })
            .collect::<Result<Vec<_>, EncodeError>>()?;

        let awaits = function
            .awaits
            .iter()
            .map(|meta| {
                Ok(CoreAwaitMeta {
                    await_ip: label_word(meta.await_label)?,
                    resume_ip: label_word(meta.resume)?,
                    result_register: meta.result_register,
                    task_register: meta.task_register,
                    error_handler: meta
                        .error_handler
                        .map(label_word)
                        .transpose()?,
                    error_try_id: meta.error_try_id.map(|id| id.0),
                    line: meta.line.get(),
                    spilled_slots: meta.spilled_slots.clone(),
                })
            })
            .collect::<Result<Vec<_>, EncodeError>>()?;

        let inline_ranges = function
            .inline_ranges
            .iter()
            .map(|range| {
                Ok(CoreInlineCleanupRange {
                    start: range_word(range.start)?,
                    end: range_word(range.end)?,
                    clear: map_watermark(range.clear),
                    result_register: range.result_register,
                    cleanup: range.cleanup.map(|id| id.0),
                })
            })
            .collect::<Result<Vec<_>, EncodeError>>()?;

        let list_descs = function
            .list_descs
            .iter()
            .map(|desc| CoreListDesc {
                items: desc.items.iter().copied().map(map_value).collect(),
            })
            .collect();
        let map_descs = function
            .map_descs
            .iter()
            .map(|desc| CoreMapDesc {
                entries: desc
                    .entries
                    .iter()
                    .map(|(key, value)| (map_value(*key), map_value(*value)))
                    .collect(),
            })
            .collect();
        let attr_descs = function
            .attr_descs
            .iter()
            .map(|desc| CoreAttrDesc {
                name: desc.name.0,
                export: desc.export.map(|slot| slot.0),
                consume_base: desc.consume_base,
            })
            .collect();
        let index_descs = function
            .index_descs
            .iter()
            .map(|desc| CoreIndexDesc {
                key: map_value(desc.key),
                consume_base: desc.consume_base,
            })
            .collect();
        let slice_descs = function
            .slice_descs
            .iter()
            .map(|desc| CoreSliceDesc {
                start: desc.start.map(map_value),
                stop: desc.stop.map(map_value),
                step: desc.step.map(map_value),
            })
            .collect();
        let format_descs = function
            .format_descs
            .iter()
            .map(|desc| CoreFormatDesc {
                parts: desc
                    .parts
                    .iter()
                    .map(|part| match part {
                        lir::FormatPartDesc::Text(text) => CoreFormatPart::Text(text.clone()),
                        lir::FormatPartDesc::Value(value) => CoreFormatPart::Value(map_value(*value)),
                    })
                    .collect(),
                consume: desc.consume.clone(),
            })
            .collect();
        let calls = function
            .calls
            .iter()
            .map(|desc| CoreCallDesc {
                callee: map_value(desc.callee),
                args: desc.args.iter().copied().map(map_value).collect(),
                kwargs: desc
                    .kwargs
                    .iter()
                    .map(|(name, value)| (name.0, map_value(*value)))
                    .collect(),
                discard: desc.discard,
            })
            .collect();
        let methods = function
            .methods
            .iter()
            .map(|desc| CoreMethodDesc {
                method: desc.method.0,
                method_id: desc.method_id,
                method_flags: desc.method_flags,
                receiver: match &desc.receiver {
                    lir::MethodReceiverDesc::Value(value) => {
                        CoreMethodReceiver::Value(map_value(*value))
                    }
                    lir::MethodReceiverDesc::Place(place) => {
                        CoreMethodReceiver::Place(map_place(place))
                    }
                },
                args: desc.args.iter().copied().map(map_value).collect(),
                kwargs: desc
                    .kwargs
                    .iter()
                    .map(|(name, value)| (name.0, map_value(*value)))
                    .collect(),
                export: desc.export.map(|slot| slot.0),
                discard: desc.discard,
            })
            .collect();
        let assigns = function
            .assigns
            .iter()
            .map(|desc| CoreAssignDesc {
                place: map_place(&desc.place),
                value: map_value(desc.value),
                op: desc.op,
            })
            .collect();
        let patterns = function.patterns.iter().map(map_pattern).collect();
        let constructs = function.constructs.iter().map(map_construct_desc).collect();
        let variant_heads = function
            .variant_heads
            .iter()
            .map(|desc| CoreVariantHeadDesc {
                variant: desc.variant.0,
                fields: desc.fields.iter().map(|name| name.0).collect(),
            })
            .collect();
        let raises = function
            .raises
            .iter()
            .map(|desc| CoreRaiseDesc {
                kind: desc.kind.0,
                message: desc.message.0,
            })
            .collect();
        let binding_targets = function
            .binding_targets
            .iter()
            .copied()
            .map(map_binding_target)
            .collect();
        let mut for_descs = function
            .for_descs
            .iter()
            .map(|desc| map_for_desc(desc, label_words))
            .collect::<Result<Vec<_>, EncodeError>>()?;
        if self.implicit_prepare_iter.is_some() {
            debug_assert_eq!(for_descs.len(), self.implicit_prepare_iter.unwrap() as usize);
            for_descs.push(CoreForDesc::PrepareIter);
        }
        let finally_descs = function
            .finally_descs
            .iter()
            .map(|desc| map_finally_desc(desc, label_words))
            .collect::<Result<Vec<_>, EncodeError>>()?;
        let mut consume_masks = Vec::new();
        for (index, inst) in function.insts.iter().enumerate() {
            if inst.consume == 0 {
                continue;
            }
            let word = starts
                .get(index)
                .copied()
                .ok_or(EncodeError::WordOffsetOverflow)? as usize;
            if word >= code.len() {
                return Err(EncodeError::WordOffsetOverflow);
            }
            if consume_masks.is_empty() {
                consume_masks.resize(code.len(), 0);
            }
            consume_masks[word] = inst.consume;
        }

        Ok(CoreProto {
            name: function.name.clone(),
            is_function: function.is_function,
            is_async: function.is_async,
            return_type_test: function
                .return_type_test
                .as_ref()
                .map(map_type_test_desc),
            flow_line_zero: function.flow_line_zero,
            repl_result: function.repl_result,
            entry: label_word(function.entry)?,
            code,
            lines,
            consume_masks,
            constants: function.constants.clone(),
            names: function.names.clone(),
            local_names,
            local_count: function.local_count,
            temp_base: function.temp_base,
            max_registers: function.max_registers,
            copy_scratch_local: function.copy_scratch_local.map(|local| local.0),
            self_slot: function.self_slot.map(|local| local.0),
            params,
            capture_names: function.capture_names.clone(),
            capture_sources,
            cleanups,
            exception_table,
            try_states,
            awaits,
            inline_ranges,
            list_descs,
            map_descs,
            attr_descs,
            index_descs,
            slice_descs,
            format_descs,
            calls,
            methods,
            assigns,
            patterns,
            constructs,
            variant_heads,
            raises,
            binding_targets,
            for_descs,
            finally_descs,
        })
    }
}

fn operand_to_raw(
    index: usize,
    op: CoreOp,
    slot: &'static str,
    kind: OperandKind,
    operand: LirOperand,
) -> Result<u32, EncodeError> {
    use LirOperand as O;
    let mismatch = || EncodeError::InvalidOperand {
        index,
        op,
        slot,
        reason: "operand variant does not match core op schema",
    };
    match kind {
        OperandKind::Register | OperandKind::RegisterBase | OperandKind::RegisterEnd => match operand {
            O::Register(register) => Ok(register as u32),
            _ => Err(mismatch()),
        },
        OperandKind::RegisterOrConst => match operand {
            O::Register(register) => Ok(register as u32),
            O::Const(constant) => {
                if constant.0 <= COMPACT_RK_REGISTER_MAX {
                    Ok(COMPACT_CONST_FLAG | constant.0)
                } else {
                    Ok(CONST_OPERAND_FLAG | constant.0)
                }
            }
            _ => Err(mismatch()),
        },
        OperandKind::LocalSlot => match operand {
            O::Local(local) => Ok(local.0 as u32),
            _ => Err(mismatch()),
        },
        OperandKind::GlobalSlot => match operand {
            O::Global(global) => Ok(global.0),
            _ => Err(mismatch()),
        },
        OperandKind::CaptureIndex => match operand {
            O::Capture(capture) => Ok(capture.0 as u32),
            _ => Err(mismatch()),
        },
        OperandKind::ImportSlot => match operand {
            O::ImportSlot(slot) => Ok(slot.0),
            _ => Err(mismatch()),
        },
        OperandKind::NameIndex => match operand {
            O::Name(name) => Ok(name.0),
            _ => Err(mismatch()),
        },
        OperandKind::ConstIndex => match operand {
            O::Const(constant) => Ok(constant.0),
            _ => Err(mismatch()),
        },
        OperandKind::ProtoIndex => match operand {
            O::Proto(proto) => Ok(proto.0),
            _ => Err(mismatch()),
        },
        OperandKind::ParamIndex => match operand {
            O::Param(param) => Ok(param as u32),
            _ => Err(mismatch()),
        },
        OperandKind::TryId => match operand {
            O::TryState(try_state) => Ok(try_state.0 as u32),
            _ => Err(mismatch()),
        },
        OperandKind::FlowKind => match operand {
            O::FlowKind(kind) => Ok(kind as u32),
            _ => Err(mismatch()),
        },
        OperandKind::ListDesc => match operand {
            O::ListDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::MapDesc => match operand {
            O::MapDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::AttrDesc => match operand {
            O::AttrDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::IndexDesc => match operand {
            O::IndexDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::SliceDesc => match operand {
            O::SliceDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::FormatDesc => match operand {
            O::FormatDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::CallDesc => match operand {
            O::CallDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::MethodDesc => match operand {
            O::MethodDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::AssignDesc => match operand {
            O::AssignDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::PatternDesc => match operand {
            O::PatternDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::ConstructDesc => match operand {
            O::ConstructDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::VariantHeadDesc => match operand {
            O::VariantHeadDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::FinallyDesc => match operand {
            O::FinallyDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::ForDesc => match operand {
            O::ForDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::RaiseDesc => match operand {
            O::RaiseDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::BindingTargetDesc => match operand {
            O::BindingTargetDesc(desc) => Ok(desc),
            _ => Err(mismatch()),
        },
        OperandKind::JumpTarget => Err(mismatch()),
    }
}

fn map_watermark(watermark: lir::Watermark) -> CoreWatermark {
    CoreWatermark::new(watermark.base, watermark.end)
}

fn map_value(value: lir::LirValue) -> CoreValue {
    match value {
        lir::LirValue::Reg(register) => CoreValue::Register(register),
        lir::LirValue::Const(constant) => CoreValue::Const(constant.0),
    }
}

fn map_slot_ref(slot: lir::LirSlotRef) -> CoreSlotRef {
    match slot {
        lir::LirSlotRef::Local(local) => CoreSlotRef::Local(local.0),
        lir::LirSlotRef::Capture(capture) => CoreSlotRef::Capture(capture.0),
        lir::LirSlotRef::Global(global) => CoreSlotRef::Global(global.0),
        lir::LirSlotRef::Import { slot, name } => CoreSlotRef::Import {
            slot: slot.0,
            name: name.0,
        },
        lir::LirSlotRef::Name(name) => CoreSlotRef::Name(name.0),
    }
}

fn map_binding_target(target: lir::LirBindingTarget) -> CoreBindingTarget {
    match target {
        lir::LirBindingTarget::Register(register) => CoreBindingTarget::Register(register),
        lir::LirBindingTarget::Global(global) => CoreBindingTarget::Global(global.0),
        lir::LirBindingTarget::Import { slot, name } => CoreBindingTarget::Import {
            slot: slot.0,
            name: name.0,
        },
    }
}

fn map_place(place: &lir::PlaceDesc) -> CorePlace {
    CorePlace {
        root: map_slot_ref(place.root),
        segments: place
            .segments
            .iter()
            .map(|segment| match segment {
                lir::PlaceSegmentDesc::Index(value) => CorePlaceSegment::Index(map_value(*value)),
                lir::PlaceSegmentDesc::Attr(name) => CorePlaceSegment::Attr(name.0),
            })
            .collect(),
    }
}

fn map_pattern_root(root: &PatternHeadRoot) -> CorePatternHeadRoot {
    match root {
        PatternHeadRoot::Slot(slot) => {
            CorePatternHeadRoot::Slot(map_slot_ref(lir::LirSlotRef::from(*slot)))
        }
        PatternHeadRoot::Const(constant) => CorePatternHeadRoot::Const(constant.0),
        PatternHeadRoot::Undefined(name) => CorePatternHeadRoot::Undefined(name.0),
    }
}

fn map_type_test_desc(desc: &TypeTestDesc) -> CoreTypeTestDesc {
    match desc {
        TypeTestDesc::Any => CoreTypeTestDesc::Any,
        TypeTestDesc::Never => CoreTypeTestDesc::Never,
        TypeTestDesc::None => CoreTypeTestDesc::None,
        TypeTestDesc::Bool => CoreTypeTestDesc::Bool,
        TypeTestDesc::Int => CoreTypeTestDesc::Int,
        TypeTestDesc::Float => CoreTypeTestDesc::Float,
        TypeTestDesc::String => CoreTypeTestDesc::String,
        TypeTestDesc::Bytes => CoreTypeTestDesc::Bytes,
        TypeTestDesc::Error => CoreTypeTestDesc::Error,
        TypeTestDesc::Function { is_async } => {
            CoreTypeTestDesc::Function { is_async: *is_async }
        }
        TypeTestDesc::List(t) => CoreTypeTestDesc::List(Box::new(map_type_test_desc(t))),
        TypeTestDesc::Map(k, v) => CoreTypeTestDesc::Map(
            Box::new(map_type_test_desc(k)),
            Box::new(map_type_test_desc(v)),
        ),
        TypeTestDesc::Task(t) => CoreTypeTestDesc::Task(Box::new(map_type_test_desc(t))),
        TypeTestDesc::Channel(t) => {
            CoreTypeTestDesc::Channel(Box::new(map_type_test_desc(t)))
        }
        TypeTestDesc::Cell(t) => CoreTypeTestDesc::Cell(Box::new(map_type_test_desc(t))),
        TypeTestDesc::Iterator(t) => {
            CoreTypeTestDesc::Iterator(Box::new(map_type_test_desc(t)))
        }
        TypeTestDesc::Optional(t) => {
            CoreTypeTestDesc::Optional(Box::new(map_type_test_desc(t)))
        }
        TypeTestDesc::Host(name) => CoreTypeTestDesc::Host(name.0),
        TypeTestDesc::Nominal { root, head } => CoreTypeTestDesc::Nominal {
            root: map_pattern_root(root),
            head: head.iter().map(|name| name.0).collect(),
        },
    }
}

fn map_pattern(pattern: &lir::PatternDesc) -> CorePattern {
    match pattern {
        lir::PatternDesc::Wildcard => CorePattern::Wildcard,
        lir::PatternDesc::Bind(target) => CorePattern::Bind(map_binding_target(*target)),
        lir::PatternDesc::TypedBind { target, ty } => CorePattern::TypedBind {
            target: map_binding_target(*target),
            ty: map_type_test_desc(ty),
        },
        lir::PatternDesc::TypeTest(ty) => CorePattern::TypeTest(map_type_test_desc(ty)),
        lir::PatternDesc::Literal(constant) => CorePattern::Literal(constant.0),
        lir::PatternDesc::List(items) => {
            CorePattern::List(items.iter().map(map_pattern).collect())
        }
        lir::PatternDesc::Variant {
            root,
            head,
            variant,
            fields,
            resolved_head,
        } => CorePattern::Variant {
            root: map_pattern_root(root),
            head: head.iter().map(|name| name.0).collect(),
            variant: variant.0,
            fields: fields
                .iter()
                .map(|(name, field)| (name.0, map_pattern(field)))
                .collect(),
            resolved_head: resolved_head.map(map_value),
        },
    }
}

fn map_construct_desc(desc: &lir::ConstructDesc) -> CoreConstructDesc {
    match desc {
        lir::ConstructDesc::CheckHead { head } => CoreConstructDesc::CheckHead {
            head: map_value(*head),
        },
        lir::ConstructDesc::PrepareHead {
            head,
            name,
            variant_selected,
        } => CoreConstructDesc::PrepareHead {
            head: map_value(*head),
            name: name.0,
            variant_selected: *variant_selected,
        },
        lir::ConstructDesc::Construct { head, fields } => CoreConstructDesc::Construct {
            head: match head {
                lir::ConstructHeadDesc::Value(value) => {
                    CoreConstructHead::Value(map_value(*value))
                }
                lir::ConstructHeadDesc::Dotted {
                    head,
                    variant_selected,
                    variant,
                } => CoreConstructHead::Dotted {
                    head: map_value(*head),
                    variant_selected: map_value(*variant_selected),
                    variant: variant.0,
                },
            },
            fields: fields
                .iter()
                .map(|(name, value)| (name.0, map_value(*value)))
                .collect(),
        },
    }
}

fn map_for_desc(desc: &lir::ForDesc, label_words: &[u32]) -> Result<CoreForDesc, EncodeError> {
    let label_word = |label: lir::LabelId| -> Result<u32, EncodeError> {
        label_words
            .get(label.index())
            .copied()
            .ok_or(EncodeError::UnresolvedLabel { label })
    };
    Ok(match desc {
        lir::ForDesc::PrepareIter => CoreForDesc::PrepareIter,
        lir::ForDesc::PrepareRange { start, stop, step } => CoreForDesc::PrepareRange {
            start: map_value(*start),
            stop: map_value(*stop),
            step: step.map(map_value),
        },
        lir::ForDesc::ValidateEnumerate { source } => CoreForDesc::ValidateEnumerate {
            source: map_value(*source),
        },
        lir::ForDesc::IterNext {
            item,
            done,
            backedge_safepoint,
            clear,
        } => CoreForDesc::IterNext {
            item: *item,
            done: label_word(*done)?,
            backedge_safepoint: *backedge_safepoint,
            clear: clear.map(map_watermark),
        },
        lir::ForDesc::RangeNext {
            item,
            next_state,
            done,
            backedge_safepoint,
            clear,
        } => CoreForDesc::RangeNext {
            item: *item,
            next_state: *next_state,
            done: label_word(*done)?,
            backedge_safepoint: *backedge_safepoint,
            clear: clear.map(map_watermark),
        },
    })
}

fn map_finally_outer(
    outer: Option<&lir::FinallyOuterDesc>,
    label_words: &[u32],
) -> Result<Option<CoreFinallyOuter>, EncodeError> {
    outer
        .map(|outer| {
            let finally = label_words
                .get(outer.finally.index())
                .copied()
                .ok_or(EncodeError::UnresolvedLabel {
                    label: outer.finally,
                })?;
            Ok(CoreFinallyOuter {
                try_id: outer.try_id.0,
                finally,
            })
        })
        .transpose()
}

fn map_finally_desc(
    desc: &lir::FinallyDesc,
    label_words: &[u32],
) -> Result<CoreFinallyDesc, EncodeError> {
    let label_word = |label: lir::LabelId| -> Result<u32, EncodeError> {
        label_words
            .get(label.index())
            .copied()
            .ok_or(EncodeError::UnresolvedLabel { label })
    };
    Ok(CoreFinallyDesc {
        try_id: desc.try_id.0,
        after: label_word(desc.after)?,
        outer: map_finally_outer(desc.outer.as_ref(), label_words)?,
        outer_jump: map_finally_outer(desc.outer_jump.as_ref(), label_words)?,
        break_target: desc.break_target.map(label_word).transpose()?,
        continue_target: desc.continue_target.map(label_word).transpose()?,
    })
}
