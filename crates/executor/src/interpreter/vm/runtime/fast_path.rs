//! Fused fast-path execution engine for the register VM: direct
//! numeric/comparison/index/argument operations and `try_fast_step`, which
//! attempts one fused superinstruction before falling back to `vm_step`.
//!
//! This is a distinct execution strategy over bytecode + core values; it
//! owns no interpreter state and must preserve the slow path's exact error
//! behavior by falling back on any unsupported/erroring case.

use crate::interpreter::loader::ModuleEnv;
use crate::interpreter::vm::*;
use crate::interpreter::vm::bytecode::*;
use levitas_core::Number;
use levitas_core::fast_hash::FastHashMap;
use levitas_core::value::{contains_nan, Captures, ModuleVal, Value};
use levitas_core::ops::{bytes_find_arg, resolve_index, BinaryOp, MethodId};
use levitas_stdlib::{call_builtin_id_pure_borrowed, BuiltinId};
use std::rc::Rc;

use super::{loop_snapshot_next, sign_extend16, sign_extend24};

/// Borrowed module import tables for fast-path import resolution.
/// Dense slots are validated against their binding name (matching
/// `ModuleEnv::import_get_slot_named`) so reset/rebind and missing-import
/// fallback diagnostics stay exact.
#[derive(Clone, Copy)]
pub(in crate::interpreter) struct FastImports<'a> {
    pub slots: &'a [Option<Value>],
    pub names: &'a [String],
}

impl<'a> FastImports<'a> {
    pub(in crate::interpreter) const EMPTY: FastImports<'static> = FastImports {
        slots: &[],
        names: &[],
    };
}

/// Borrowed frozen export tables for fast module-export attribute reads.
/// The active frame's module is split out (its global slots are mutably
/// borrowed by the same dispatch) so lookups by module id serve every
/// module without cloning export tables or hashing on the dense-slot path.
#[derive(Clone, Copy)]
pub(in crate::interpreter) struct FastExportEnv<'a> {
    pub identity: &'a str,
    pub export_slots: &'a [Value],
    pub export_slot_names: &'a [String],
    pub export_index: &'a FastHashMap<String, u16>,
}

impl<'a> FastExportEnv<'a> {
    #[inline(always)]
    pub(in crate::interpreter) fn from_fields(
        identity: &'a str,
        export_slots: &'a [Value],
        export_slot_names: &'a [String],
        export_index: &'a FastHashMap<String, u16>,
    ) -> Self {
        Self { identity, export_slots, export_slot_names, export_index }
    }

    #[inline(always)]
    fn get_slot_named(&self, slot: usize, name: &str) -> Option<&'a Value> {
        if self.export_slot_names.get(slot).map(|n| n == name) != Some(true) {
            return None;
        }
        self.export_slots.get(slot)
    }

    #[inline(always)]
    fn get(&self, name: &str) -> Option<&'a Value> {
        let slot = *self.export_index.get(name)? as usize;
        self.export_slots.get(slot)
    }
}

#[derive(Clone, Copy)]
pub(in crate::interpreter) struct FastExports<'a> {
    pub before: &'a [ModuleEnv],
    pub current_id: usize,
    pub current: Option<FastExportEnv<'a>>,
    pub after: &'a [ModuleEnv],
}

impl FastExports<'_> {
    pub(in crate::interpreter) const EMPTY: FastExports<'static> = FastExports {
        before: &[],
        current_id: 0,
        current: None,
        after: &[],
    };
}

impl<'a> FastExports<'a> {
    #[inline(always)]
    fn get(&self, id: usize) -> Option<FastExportEnv<'a>> {
        if id == self.current_id {
            return self.current;
        }
        let env = if id < self.current_id {
            let before: &'a [ModuleEnv] = self.before;
            before.get(id)?
        } else {
            let offset = id.checked_sub(self.current_id)?.checked_sub(1)?;
            let after: &'a [ModuleEnv] = self.after;
            after.get(offset)?
        };
        Some(FastExportEnv::from_fields(
            env.identity.as_ref(),
            &env.export_slots,
            &env.export_slot_names,
            &env.export_index,
        ))
    }
}

/// Validate interpreter ownership and module identity before returning a
/// borrowed export environment. Any mismatch returns None so the caller
/// delegates to the slow path for exact cross-interpreter diagnostics.
#[inline(always)]
fn fast_module_export_env<'a>(
    exports: FastExports<'a>,
    mv: &ModuleVal,
    interp_id: u64,
) -> Option<FastExportEnv<'a>> {
    if mv.interpreter_id != interp_id {
        return None;
    }
    let env = exports.get(mv.id)?;
    if env.identity != mv.identity.as_str() {
        return None;
    }
    Some(env)
}

#[inline(always)]
fn fast_module_export_slot(
    exports: FastExports<'_>,
    mv: &ModuleVal,
    slot: u16,
    name: &str,
    interp_id: u64,
) -> Option<Value> {
    let env = fast_module_export_env(exports, mv, interp_id)?;
    env.get_slot_named(slot as usize, name).cloned()
}

#[inline(always)]
fn fast_module_export_name(
    exports: FastExports<'_>,
    mv: &ModuleVal,
    name: &str,
    interp_id: u64,
) -> Option<Value> {
    let env = fast_module_export_env(exports, mv, interp_id)?;
    env.get(name).cloned()
}

/// Success-only attribute read for record fields, map string keys, module
/// exports, and error message/kind. Unsupported shapes and missing
/// fields/keys return None so the slow path raises the exact diagnostic.
#[inline(always)]
fn fast_attr_value(
    base: &Value,
    name: &str,
    exports: FastExports<'_>,
    interp_id: u64,
) -> Option<Value> {
    match base {
        Value::Record(rec) => {
            let pos = rec.typ.field_position(name)?;
            rec.fields.get(pos).cloned()
        }
        Value::Map(_) => base.map_get_str(name).cloned(),
        Value::Module(mv) => fast_module_export_name(exports, mv, name, interp_id),
        Value::Error(payload) if name == "message" => Some(payload.message_value()),
        Value::Error(payload) if name == "kind" => Some(payload.kind_value()),
        _ => None,
    }
}

/// Borrow an import binding from its dense slot only when the slot still
/// names `proto.names[name]`. Any sentinel/missing/stale slot returns
/// None so the caller delegates to the exact name-fallback diagnostics.
#[inline(always)]
fn fast_import_ref<'a>(
    imports: FastImports<'a>,
    proto: &Proto,
    slot: Option<u16>,
    name: u32,
) -> Option<&'a Value> {
    let slot = slot? as usize;
    let expected = proto.names.get(name as usize)?;
    if imports.names.get(slot).map(|n| n == expected) != Some(true) {
        return None;
    }
    imports.slots.get(slot).and_then(|v| v.as_ref())
}

/// Direct numeric fast path for the grouped arithmetic/comparison
/// opcodes, keyed on the opcode byte itself (register and *_CONST
/// forms share the normalized operation). Mirrors the success cases
/// of apply_binary in crates/core/src/ops.rs exactly; returns None
/// for everything else so the caller delegates with the original line.
#[inline(always)]
pub(in crate::interpreter) fn fast_binary_value(op: u8, l: &Value, r: &Value) -> Option<Value> {
    let op = if (OP_ADD_CONST..=OP_IN_CONST).contains(&op) { op - 63 } else { op };
    match op {
        OP_EQ => Some(Value::Bool(l == r)),
        OP_NOT_EQ => Some(Value::Bool(l != r)),
        OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_REM | OP_POW | OP_BITAND | OP_BITOR | OP_BITXOR | OP_SHL | OP_SHR
        | OP_LT | OP_LT_EQ | OP_GT | OP_GT_EQ => {
            let (Value::Number(x), Value::Number(y)) = (l, r) else {
                return None;
            };
            match (*x, *y) {
                (Number::Int(a), Number::Int(b)) => match op {
                    OP_ADD => a.checked_add(b).map(Value::int),
                    OP_SUB => a.checked_sub(b).map(Value::int),
                    OP_MUL => a.checked_mul(b).map(Value::int),
                    OP_DIV => {
                        if b == 0 { None } else { Some(Value::float(a as f64 / b as f64)) }
                    }
                    OP_REM => {
                        if b == 0 { None }
                        else if a == i64::MIN && b == -1 { Some(Value::int(0)) }
                        else { Some(Value::int(a % b)) }
                    }
                    OP_POW => {
                        if b >= 0 && b <= u32::MAX as i64 { a.checked_pow(b as u32).map(Value::int) } else { None }
                    }
                    OP_BITAND => Some(Value::int(a & b)),
                    OP_BITOR => Some(Value::int(a | b)),
                    OP_BITXOR => Some(Value::int(a ^ b)),
                    OP_SHL => {
                        if (0..64).contains(&b) { Some(Value::int(a.wrapping_shl(b as u32))) } else { None }
                    }
                    OP_SHR => {
                        if (0..64).contains(&b) { Some(Value::int(a.wrapping_shr(b as u32))) } else { None }
                    }
                    OP_LT => Some(Value::Bool(a < b)),
                    OP_LT_EQ => Some(Value::Bool(a <= b)),
                    OP_GT => Some(Value::Bool(a > b)),
                    _ => Some(Value::Bool(a >= b)),
                },
                _ => match op {
                    OP_ADD => Some(Value::float(x.as_f64() + y.as_f64())),
                    OP_SUB => Some(Value::float(x.as_f64() - y.as_f64())),
                    OP_MUL => Some(Value::float(x.as_f64() * y.as_f64())),
                    OP_DIV => {
                        let d = y.as_f64();
                        if d == 0.0 { None } else { Some(Value::float(x.as_f64() / d)) }
                    }
                    OP_REM => {
                        let d = y.as_f64();
                        if d == 0.0 { None } else { Some(Value::float(x.as_f64() % d)) }
                    }
                    _ => None,
                },
            }
        }
        _ => None,
    }
}

/// Opcode byte for a meta-carried BinaryOp (compound-global,
/// comparison, and computed-index metas), for the opcode-keyed
/// fast_binary_value.
/// And/Or are short-circuit forms and never reach these metas.
#[inline(always)]
pub(in crate::interpreter) fn binary_opcode_of(op: BinaryOp) -> Option<u8> {
    Some(match op {
        BinaryOp::Add => OP_ADD,
        BinaryOp::Sub => OP_SUB,
        BinaryOp::Mul => OP_MUL,
        BinaryOp::Div => OP_DIV,
        BinaryOp::Rem => OP_REM,
        BinaryOp::Pow => OP_POW,
        BinaryOp::BitAnd => OP_BITAND,
        BinaryOp::BitOr => OP_BITOR,
        BinaryOp::BitXor => OP_BITXOR,
        BinaryOp::Shl => OP_SHL,
        BinaryOp::Shr => OP_SHR,
        BinaryOp::Eq => OP_EQ,
        BinaryOp::NotEq => OP_NOT_EQ,
        BinaryOp::Lt => OP_LT,
        BinaryOp::LtEq => OP_LT_EQ,
        BinaryOp::Gt => OP_GT,
        BinaryOp::GtEq => OP_GT_EQ,
        BinaryOp::In => OP_IN,
        BinaryOp::And | BinaryOp::Or => return None,
    })
}

/// Direct numeric fast path for the grouped unary opcodes; None
/// delegates to apply_unary with the original line.
#[inline(always)]
pub(in crate::interpreter) fn fast_unary_value(op: u8, v: &Value) -> Option<Value> {
    match op {
        OP_UNARY_NEG => match v {
            Value::Number(Number::Int(i)) => i.checked_neg().map(Value::int),
            Value::Number(Number::Float(f)) => Some(Value::float(-f)),
            _ => None,
        },
        OP_UNARY_NOT => Some(Value::Bool(!v.truthy())),
        OP_UNARY_BITNOT => match v {
            Value::Number(n) => n.to_i64().map(|i| Value::int(!i)),
            _ => None,
        },
        _ => None,
    }
}

/// Try to execute one non-wide instruction directly on the current
/// frame's register slice. Returns true only when the instruction
/// completed exactly as the corresponding vm_step arm would, with
/// ip advanced; on false nothing was mutated (registers and ip
/// are unchanged) and the caller runs the slow vm_step arm.
/// Only pure operations qualify: calls, returns, awaits, throws,
/// dynamic name loads, safepoint-bearing loop jumps (unless
/// safepoint_inactive, where the safepoint is a proven no-op),
/// statement-boundary temp clears (cycle-collector safepoint),
/// and meta-driven ops without a fast arm delegate to vm_step.
/// Module-global slots ride along as a disjoint slice so
/// global loads/stores, fused global arithmetic, binary sources,
/// and global loop targets stay on this path without touching the
/// frame registers of another module.
#[inline(always)]
pub(in crate::interpreter) fn fast_clear_temps(regs: &mut [Option<Value>], base: usize, end: usize) {
    let end = if end == 0 { regs.len() } else { end.min(regs.len()) };
    if base < end {
        for slot in &mut regs[base..end] {
            if slot.is_some() {
                *slot = None;
            }
        }
    }
}

/// Fast integer indexing for the dominant list/ASCII-string/bytes
/// shapes. Returns None for any error/fallback shape so callers
/// delegate to index_value for exact diagnostics.
#[inline(always)]
pub(in crate::interpreter) fn fast_index_const_value(base: &Value, i: i64) -> Option<Value> {
    match base {
        Value::List(items) => {
            let len = items.len() as i64;
            let idx = if i < 0 { i + len } else { i };
            if idx < 0 || idx as usize >= items.len() {
                return None;
            }
            Some(items[idx as usize].clone())
        }
        Value::Str(s) if s.is_ascii() => {
            let len = s.byte_len() as i64;
            let idx = if i < 0 { i + len } else { i };
            if idx < 0 || idx as usize >= len as usize {
                return None;
            }
            Some(Value::char_str(s.as_bytes()[idx as usize] as char))
        }
        Value::Bytes(data) => {
            let len = data.len() as i64;
            let idx = if i < 0 { i + len } else { i };
            if idx < 0 || idx as usize >= data.len() {
                return None;
            }
            Some(Value::int(i64::from(data[idx as usize])))
        }
        _ => None,
    }
}

/// Borrowed fast resolver for direct (non-computed) metadata sources.
/// This is the hot path for ordinary register/constant/capture/global
/// operands; computed sources (`Index`/`Length`) fall through to the
/// cold helper below.
#[inline(always)]
pub(in crate::interpreter) fn fast_source_ref<'a>(
    regs: &'a [Option<Value>],
    captures: &'a Captures,
    global_slots: &'a [Option<Value>],
    proto: &'a Proto,
    imports: FastImports<'a>,
    src: &ValueSource,
) -> Option<&'a Value> {
    match src {
        ValueSource::Reg(r) => regs.get(*r as usize).and_then(|s| s.as_ref()),
        ValueSource::Const(k) => proto.constants.get(*k as usize),
        ValueSource::Capture { idx, .. } => {
            captures.get(*idx as usize).and_then(|s| s.as_ref())
        }
        ValueSource::Global { slot, .. } => {
            global_slots.get(*slot as usize).and_then(|s| s.as_ref())
        }
        ValueSource::ImportSlot { slot, name, .. } => {
            fast_import_ref(imports, proto, *slot, *name)
        }
        _ => None,
    }
}

/// Borrowed resolver for a collection/construction operand source.
/// Dense import slots resolve directly after name validation; sentinel or
/// stale slots return None so callers delegate to vm_step for exact
/// diagnostics.
#[inline(always)]
pub(in crate::interpreter) fn fast_operand_ref<'a>(
    regs: &'a [Option<Value>],
    captures: &'a Captures,
    global_slots: &'a [Option<Value>],
    proto: &'a Proto,
    imports: FastImports<'a>,
    src: &OperandSource,
) -> Option<&'a Value> {
    match src {
        OperandSource::Reg(r) => regs.get(*r as usize).and_then(|s| s.as_ref()),
        OperandSource::Const(k) => proto.constants.get(*k as usize),
        OperandSource::Local { slot, .. } => {
            regs.get(*slot as usize).and_then(|s| s.as_ref())
        }
        OperandSource::Capture { idx, .. } => {
            captures.get(*idx as usize).and_then(|s| s.as_ref())
        }
        OperandSource::Global { slot, .. } => {
            global_slots.get(*slot as usize).and_then(|s| s.as_ref())
        }
        OperandSource::ImportSlot { slot, name, .. } => {
            fast_import_ref(imports, proto, *slot, *name)
        }
    }
}

/// Borrowed-or-owned result of resolving a metadata value source on the
/// cold computed-source path.
pub(in crate::interpreter) enum FastValue<'a> {
    Borrowed(&'a Value),
    Owned(Value),
}

impl FastValue<'_> {
    #[inline(always)]
    fn as_value(&self) -> &Value {
        match self {
            FastValue::Borrowed(v) => v,
            FastValue::Owned(v) => v,
        }
    }
}

/// Borrowed resolver for a simple ArgSource. Returns None for unset
/// registers/captures and sentinel/stale import slots so callers delegate
/// to the slow path for exact diagnostics.
#[inline(always)]
pub(in crate::interpreter) fn fast_arg_ref<'a>(
    regs: &'a [Option<Value>],
    captures: &'a Captures,
    global_slots: &'a [Option<Value>],
    proto: &'a Proto,
    imports: FastImports<'a>,
    src: &ArgSource,
) -> Option<&'a Value> {
    match src {
        ArgSource::Reg(r) => regs.get(*r as usize).and_then(|s| s.as_ref()),
        ArgSource::Const(k) => proto.constants.get(*k as usize),
        ArgSource::Local { slot, .. } => {
            regs.get(*slot as usize).and_then(|s| s.as_ref())
        }
        ArgSource::Capture { idx, .. } => {
            captures.get(*idx as usize).and_then(|s| s.as_ref())
        }
        ArgSource::Global { slot, .. } => {
            global_slots.get(*slot as usize).and_then(|s| s.as_ref())
        }
        ArgSource::ImportSlot { slot, name, .. } => {
            fast_import_ref(imports, proto, *slot, *name)
        }
    }
}

/// Stack-backed borrowed argument list for static builtin calls: zero to
/// eight arguments need no heap allocation, matching `SmallArgs` while
/// holding references instead of cloned Values.
pub(in crate::interpreter) enum SmallArgRefs<'a> {
    Empty,
    One([&'a Value; 1]),
    Two([&'a Value; 2]),
    Three([&'a Value; 3]),
    Four([&'a Value; 4]),
    Five([&'a Value; 5]),
    Six([&'a Value; 6]),
    Seven([&'a Value; 7]),
    Eight([&'a Value; 8]),
    Many(Vec<&'a Value>),
}

impl<'a> SmallArgRefs<'a> {
    pub(in crate::interpreter) fn as_slice(&self) -> &[&'a Value] {
        match self {
            SmallArgRefs::Empty => &[],
            SmallArgRefs::One(values) => values,
            SmallArgRefs::Two(values) => values,
            SmallArgRefs::Three(values) => values,
            SmallArgRefs::Four(values) => values,
            SmallArgRefs::Five(values) => values,
            SmallArgRefs::Six(values) => values,
            SmallArgRefs::Seven(values) => values,
            SmallArgRefs::Eight(values) => values,
            SmallArgRefs::Many(values) => values.as_slice(),
        }
    }
}

/// Resolve all call argument sources left-to-right to borrowed references.
/// Returns None on the first unset register/capture so the caller delegates
/// to the slow path with the exact error kind/message/line.
#[inline]
pub(in crate::interpreter) fn fast_arg_refs<'a>(
    regs: &'a [Option<Value>],
    captures: &'a Captures,
    global_slots: &'a [Option<Value>],
    proto: &'a Proto,
    imports: FastImports<'a>,
    args: &[ArgSource],
) -> Option<SmallArgRefs<'a>> {
    match args.len() {
        0 => Some(SmallArgRefs::Empty),
        1 => Some(SmallArgRefs::One([fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?])),
        2 => {
            let a0 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            let a1 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[1])?;
            Some(SmallArgRefs::Two([a0, a1]))
        }
        3 => {
            let a0 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            let a1 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[1])?;
            let a2 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[2])?;
            Some(SmallArgRefs::Three([a0, a1, a2]))
        }
        4 => {
            let a0 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            let a1 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[1])?;
            let a2 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[2])?;
            let a3 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[3])?;
            Some(SmallArgRefs::Four([a0, a1, a2, a3]))
        }
        5 => {
            let a0 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            let a1 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[1])?;
            let a2 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[2])?;
            let a3 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[3])?;
            let a4 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[4])?;
            Some(SmallArgRefs::Five([a0, a1, a2, a3, a4]))
        }
        6 => {
            let a0 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            let a1 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[1])?;
            let a2 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[2])?;
            let a3 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[3])?;
            let a4 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[4])?;
            let a5 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[5])?;
            Some(SmallArgRefs::Six([a0, a1, a2, a3, a4, a5]))
        }
        7 => {
            let a0 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            let a1 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[1])?;
            let a2 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[2])?;
            let a3 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[3])?;
            let a4 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[4])?;
            let a5 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[5])?;
            let a6 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[6])?;
            Some(SmallArgRefs::Seven([a0, a1, a2, a3, a4, a5, a6]))
        }
        8 => {
            let a0 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            let a1 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[1])?;
            let a2 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[2])?;
            let a3 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[3])?;
            let a4 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[4])?;
            let a5 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[5])?;
            let a6 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[6])?;
            let a7 = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[7])?;
            Some(SmallArgRefs::Eight([a0, a1, a2, a3, a4, a5, a6, a7]))
        }
        _ => {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(fast_arg_ref(regs, captures, global_slots, proto, imports, arg)?);
            }
            Some(SmallArgRefs::Many(values))
        }
    }
}

/// Compute an unshadowed `length(arg)` value without materializing the
/// argument; unset args and non-container values return None so callers
/// delegate to the slow path for the exact error/line.
#[inline(always)]
fn fast_length_value(
    regs: &[Option<Value>],
    captures: &Captures,
    global_slots: &[Option<Value>],
    proto: &Proto,
    imports: FastImports<'_>,
    arg: &ArgSource,
) -> Option<Value> {
    let value = fast_arg_ref(regs, captures, global_slots, proto, imports, arg)?;
    let n = match value {
        Value::List(items) => items.len(),
        Value::Str(s) => s.char_len(),
        Value::Bytes(data) => data.len(),
        Value::Map(pairs) => pairs.len(),
        _ => return None,
    };
    Some(Value::int(n as i64))
}

/// Cold computed-index resolution for a value source (only entered by
/// generic resolvers after the direct-source lookup missed).
#[inline(never)]
fn fast_index_source_value(
    regs: &[Option<Value>],
    captures: &Captures,
    global_slots: &[Option<Value>],
    proto: &Proto,
    imports: FastImports<'_>,
    idx: u32,
) -> Option<Value> {
    let path = proto.index_paths.get(idx as usize)?;
    fast_index_path(regs, captures, global_slots, proto, imports, path)
}

/// Finish resolving a value source after the caller has already tried
/// `fast_source_ref` for the same source. Direct operands (register,
/// constant, capture, global, validated import slot) stay borrowed and
/// `length(...)` computes inline; index paths fall back to the cold walk.
#[inline(always)]
fn fast_resolve_from_direct<'a>(
    regs: &'a [Option<Value>],
    captures: &'a Captures,
    global_slots: &'a [Option<Value>],
    proto: &'a Proto,
    imports: FastImports<'a>,
    direct: Option<&'a Value>,
    src: &ValueSource,
) -> Option<FastValue<'a>> {
    if let Some(v) = direct {
        return Some(FastValue::Borrowed(v));
    }
    match src {
        ValueSource::Length { arg, .. } => {
            fast_length_value(regs, captures, global_slots, proto, imports, arg)
                .map(FastValue::Owned)
        }
        ValueSource::Index(idx) => {
            fast_index_source_value(regs, captures, global_slots, proto, imports, *idx)
                .map(FastValue::Owned)
        }
        _ => None,
    }
}

/// Resolve a metadata value source, preferring direct borrowed reads.
/// Returns None for unsupported/unset sources so callers delegate to the
/// slow path for exact diagnostics and evaluation order.
#[inline]
pub(in crate::interpreter) fn fast_resolve_value<'a>(
    regs: &'a [Option<Value>],
    captures: &'a Captures,
    global_slots: &'a [Option<Value>],
    proto: &'a Proto,
    imports: FastImports<'a>,
    src: &ValueSource,
) -> Option<FastValue<'a>> {
    let direct = fast_source_ref(regs, captures, global_slots, proto, imports, src);
    fast_resolve_from_direct(
        regs,
        captures,
        global_slots,
        proto,
        imports,
        direct,
        src,
    )
}

/// Direct integer/float comparison fast path used by fused chains.
#[inline(always)]
pub(in crate::interpreter) fn fast_compare_truthy(op: BinaryOp, l: &Value, r: &Value) -> Option<bool> {
    if let (Value::Number(Number::Int(a)), Value::Number(Number::Int(b))) = (l, r) {
        return Some(match op {
            BinaryOp::Eq => *a == *b,
            BinaryOp::NotEq => *a != *b,
            BinaryOp::Lt => *a < *b,
            BinaryOp::LtEq => *a <= *b,
            BinaryOp::Gt => *a > *b,
            BinaryOp::GtEq => *a >= *b,
            _ => return None,
        });
    }
    let opc = binary_opcode_of(op)?;
    fast_binary_value(opc, l, r).map(|v| v.truthy())
}

/// One intermediate indexing step requiring a borrowed container so
/// nested rows are never cloned (copy-on-write list Rc bump avoided).
#[inline(always)]
pub(in crate::interpreter) fn fast_index_step_int_ref<'a>(base: &'a Value, i: i64) -> Option<&'a Value> {
    let Value::List(items) = base else {
        return None;
    };
    let len = items.len() as i64;
    let idx = if i < 0 { i + len } else { i };
    if idx < 0 || idx as usize >= items.len() {
        return None;
    }
    items.get(idx as usize)
}

/// Borrowed-only index path walk for direct sources, specialized for the
/// common one/two-step cases and generalized to arbitrary depth without
/// intermediate row clones.
#[inline(always)]
pub(in crate::interpreter) fn fast_index_path_borrowed(
    base: &Value,
    steps: &[IndexStep],
    regs: &[Option<Value>],
    captures: &Captures,
    global_slots: &[Option<Value>],
    proto: &Proto,
    imports: FastImports<'_>,
) -> Option<Value> {
    let len = steps.len();
    if len == 0 {
        return None;
    }
    if len == 1 {
        let key = fast_source_ref(regs, captures, global_slots, proto, imports, &steps[0].key)?;
        let Value::Number(Number::Int(i)) = key else {
            return None;
        };
        return fast_index_const_value(base, *i);
    }
    if len == 2 {
        let k1 = fast_source_ref(regs, captures, global_slots, proto, imports, &steps[0].key)?;
        let Value::Number(Number::Int(i1)) = k1 else {
            return None;
        };
        let row = fast_index_step_int_ref(base, *i1)?;
        let k2 = fast_source_ref(regs, captures, global_slots, proto, imports, &steps[1].key)?;
        let Value::Number(Number::Int(i2)) = k2 else {
            return None;
        };
        return fast_index_const_value(row, *i2);
    }
    let (last, rest) = steps.split_last()?;
    let mut current = base;
    for step in rest {
        let key = fast_source_ref(regs, captures, global_slots, proto, imports, &step.key)?;
        let Value::Number(Number::Int(i)) = key else {
            return None;
        };
        current = fast_index_step_int_ref(current, *i)?;
    }
    let key = fast_source_ref(regs, captures, global_slots, proto, imports, &last.key)?;
    let Value::Number(Number::Int(i)) = key else {
        return None;
    };
    fast_index_const_value(current, *i)
}

/// Cold fallback for index paths whose base/key is itself computed.
#[inline(never)]
pub(in crate::interpreter) fn fast_index_path_computed(
    regs: &[Option<Value>],
    captures: &Captures,
    global_slots: &[Option<Value>],
    proto: &Proto,
    imports: FastImports<'_>,
    path: &IndexPathMeta,
) -> Option<Value> {
    let (last, rest) = path.steps.split_last()?;
    let base_val = fast_resolve_value(regs, captures, global_slots, proto, imports, &path.base)?;
    let mut current: &Value = base_val.as_value();
    for step in rest {
        let key = fast_resolve_value(regs, captures, global_slots, proto, imports, &step.key)?;
        let Value::Number(Number::Int(i)) = key.as_value() else {
            return None;
        };
        current = fast_index_step_int_ref(current, *i)?;
    }
    let key = fast_resolve_value(regs, captures, global_slots, proto, imports, &last.key)?;
    let Value::Number(Number::Int(i)) = key.as_value() else {
        return None;
    };
    fast_index_const_value(current, *i)
}

/// Fast generalized chained index read `base[k0][k1]...`: direct
/// sources use the tight borrowed walk; computed sources fall back to
/// the cold recursive resolver.
#[inline]
pub(in crate::interpreter) fn fast_index_path(
    regs: &[Option<Value>],
    captures: &Captures,
    global_slots: &[Option<Value>],
    proto: &Proto,
    imports: FastImports<'_>,
    path: &IndexPathMeta,
) -> Option<Value> {
    if let Some(base) = fast_source_ref(regs, captures, global_slots, proto, imports, &path.base) {
        if let Some(out) =
            fast_index_path_borrowed(base, &path.steps, regs, captures, global_slots, proto, imports)
        {
            return Some(out);
        }
    }
    fast_index_path_computed(regs, captures, global_slots, proto, imports, path)
}

/// Fast computed-index key: the constant-int offset form (Add/Sub)
/// uses one checked_add on an integer lhs; other shapes use the
/// success-only fast_binary_value arm. Returns None for unset operands,
/// errors, overflow, or unsupported shapes so the caller delegates to
/// vm_step for exact apply_binary behavior and line attribution.
#[inline(always)]
pub(in crate::interpreter) fn fast_index_computed_key(
    regs: &[Option<Value>],
    proto: &Proto,
    meta: &IndexComputedMeta,
) -> Option<Value> {
    let l = regs.get(meta.lhs as usize).and_then(|s| s.as_ref())?;
    if let Some(delta) = meta.offset {
        if let Value::Number(Number::Int(x)) = l {
            return x.checked_add(delta).map(Value::int);
        }
    }
    let opc = binary_opcode_of(meta.op)?;
    let r = proto.constants.get(meta.k as usize)?;
    fast_binary_value(opc, l, r)
}

/// Evaluate a fused short-circuit comparison chain without mutating state.
/// Returns None if any term needs a slow-path fallback.
#[inline]
pub(in crate::interpreter) fn fast_cmp_chain_eval(
    regs: &[Option<Value>],
    captures: &Captures,
    global_slots: &[Option<Value>],
    proto: &Proto,
    imports: FastImports<'_>,
    meta: &CmpChainMeta,
) -> Option<bool> {
    let mut out = meta.all;
    for term in &meta.terms {
        let truthy = if let (Some(l), Some(r)) = (
            fast_source_ref(regs, captures, global_slots, proto, imports, &term.lhs),
            fast_source_ref(regs, captures, global_slots, proto, imports, &term.rhs),
        ) {
            fast_compare_truthy(term.op, l, r)?
        } else {
            let l = fast_resolve_value(regs, captures, global_slots, proto, imports, &term.lhs)?;
            let r = fast_resolve_value(regs, captures, global_slots, proto, imports, &term.rhs)?;
            fast_compare_truthy(term.op, l.as_value(), r.as_value())?
        };
        if meta.all {
            if !truthy {
                out = false;
                break;
            }
        } else if truthy {
            out = true;
            break;
        }
    }
    Some(out)
}

/// Resolve a binary-source operand pair in the metadata's evaluation
/// order. Direct/import/constant operands stay borrowed; a computed
/// `length(...)` side is evaluated inline, and index paths use the cold
/// resolver. Direct lookups are performed once per operand.
#[inline(always)]
pub(in crate::interpreter) fn fast_binary_src_eval(
    regs: &[Option<Value>],
    captures: &Captures,
    global_slots: &[Option<Value>],
    proto: &Proto,
    imports: FastImports<'_>,
    meta: &BinarySrcMeta,
) -> Option<Value> {
    let opc = meta.opcode;
    let lhs_direct = fast_source_ref(regs, captures, global_slots, proto, imports, &meta.lhs);
    let rhs_direct = fast_source_ref(regs, captures, global_slots, proto, imports, &meta.rhs);
    if let (Some(l), Some(r)) = (lhs_direct, rhs_direct) {
        return fast_binary_value(opc, l, r);
    }
    if !meta.rhs_first {
        let lhs = fast_resolve_from_direct(
            regs,
            captures,
            global_slots,
            proto,
            imports,
            lhs_direct,
            &meta.lhs,
        )?;
        let rhs = fast_resolve_from_direct(
            regs,
            captures,
            global_slots,
            proto,
            imports,
            rhs_direct,
            &meta.rhs,
        )?;
        fast_binary_value(opc, lhs.as_value(), rhs.as_value())
    } else {
        let rhs = fast_resolve_from_direct(
            regs,
            captures,
            global_slots,
            proto,
            imports,
            rhs_direct,
            &meta.rhs,
        )?;
        let lhs = fast_resolve_from_direct(
            regs,
            captures,
            global_slots,
            proto,
            imports,
            lhs_direct,
            &meta.lhs,
        )?;
        fast_binary_value(opc, lhs.as_value(), rhs.as_value())
    }
}

/// Resolve a simple ArgSource (owned) without error construction.
/// Returns None for unset registers/captures/imports so callers delegate
/// to the slow path for exact diagnostics.
#[inline(always)]
pub(in crate::interpreter) fn fast_arg_source(
    regs: &[Option<Value>],
    captures: &Captures,
    global_slots: &[Option<Value>],
    proto: &Proto,
    imports: FastImports<'_>,
    src: &ArgSource,
) -> Option<Value> {
    fast_arg_ref(regs, captures, global_slots, proto, imports, src).cloned()
}

/// Pure read-only method call on a bare local receiver: length() on
/// list/map/bytes/string, map get()/has()/contains(), string/bytes
/// search methods, and map/string contains. Returns None for unsupported
/// methods, wrong receiver/argument kinds, missing operands, or invalid
/// keys/indices so the caller delegates to the slow path for exact
/// diagnostics and source-order evaluation.
#[inline]
fn fast_readonly_method_value(
    regs: &[Option<Value>],
    captures: &Captures,
    global_slots: &[Option<Value>],
    proto: &Proto,
    imports: FastImports<'_>,
    meta: &MethodMeta,
) -> Option<Value> {
    let MethodReceiver::Place(place) = &meta.receiver else {
        return None;
    };
    if !place.segments.is_empty() {
        return None;
    }
    let RootRef::Local(slot) = place.root else {
        return None;
    };
    let receiver = regs.get(slot as usize)?.as_ref()?;
    let args = &meta.args;
    match meta.id {
        MethodId::Length => {
            if !args.is_empty() {
                return None;
            }
            let len = match receiver {
                Value::List(items) => items.len(),
                Value::Map(pairs) => pairs.len(),
                Value::Bytes(data) => data.len(),
                Value::Str(s) => s.char_len(),
                _ => return None,
            };
            Some(Value::int(len as i64))
        }
        MethodId::Copy => {
            // Shared-handle cell receivers take the slow path, which keeps
            // the cell-registration hook on that dispatch shape.
            if !args.is_empty() || matches!(receiver, Value::Cell(_)) {
                return None;
            }
            Some(receiver.clone())
        }
        MethodId::Get => {
            if args.is_empty() || args.len() > 2 {
                return None;
            }
            let key = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            match receiver {
                Value::Map(_) => {
                    if contains_nan(key) {
                        return None;
                    }
                    // Resolve a supplied default before the lookup so deferred
                    // argument reads keep left-to-right error ordering.
                    let fallback = if args.len() == 2 {
                        Some(fast_arg_ref(regs, captures, global_slots, proto, imports, &args[1])?)
                    } else {
                        None
                    };
                    match receiver.map_get(key) {
                        Some(value) => Some(value.clone()),
                        None => Some(match fallback {
                            Some(value) => value.clone(),
                            None => Value::None,
                        }),
                    }
                }
                Value::List(items) if args.len() == 1 => {
                    let pos = resolve_index(key, items.len(), 0).ok()?;
                    Some(items[pos].clone())
                }
                Value::Bytes(data) if args.len() == 1 => {
                    let pos = resolve_index(key, data.len(), 0).ok()?;
                    Some(Value::int(i64::from(data[pos])))
                }
                _ => None,
            }
        }
        MethodId::Index | MethodId::Count => {
            if args.len() != 1 {
                return None;
            }
            let Value::List(items) = receiver else {
                return None;
            };
            let key = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            if meta.id == MethodId::Index {
                items.iter().position(|v| v == key).map(|pos| Value::int(pos as i64))
            } else {
                let count = items.iter().filter(|v| *v == key).count();
                Some(Value::int(count as i64))
            }
        }
        MethodId::Contains | MethodId::Has => {
            if args.len() != 1 {
                return None;
            }
            let arg = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            match receiver {
                Value::Map(_) => {
                    if contains_nan(arg) {
                        return None;
                    }
                    Some(Value::Bool(receiver.map_get(arg).is_some()))
                }
                Value::Str(text) if meta.id == MethodId::Contains => {
                    let Value::Str(needle) = arg else {
                        return None;
                    };
                    Some(Value::Bool(text.as_str().contains(needle.as_str())))
                }
                Value::Bytes(data) if meta.id == MethodId::Contains => {
                    let found = bytes_find_arg(data, arg, 0, || String::new()).ok()?;
                    Some(Value::Bool(found.is_some()))
                }
                _ => None,
            }
        }
        MethodId::Find => {
            if args.len() != 1 {
                return None;
            }
            let arg = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            match receiver {
                Value::Str(s) => {
                    let Value::Str(needle) = arg else {
                        return None;
                    };
                    let text = s.as_str();
                    let index = match text.find(needle.as_str()) {
                        Some(byte) => {
                            if s.is_ascii() {
                                byte as i64
                            } else {
                                text[..byte].chars().count() as i64
                            }
                        }
                        None => -1,
                    };
                    Some(Value::int(index))
                }
                Value::Bytes(data) => {
                    let found = bytes_find_arg(data, arg, 0, || String::new()).ok()?;
                    Some(Value::int(found.map(|i| i as i64).unwrap_or(-1)))
                }
                _ => None,
            }
        }
        MethodId::StartsWith | MethodId::EndsWith => {
            if args.len() != 1 {
                return None;
            }
            let Value::Str(text) = receiver else {
                return None;
            };
            let arg = fast_arg_ref(regs, captures, global_slots, proto, imports, &args[0])?;
            let Value::Str(needle) = arg else {
                return None;
            };
            let matched = if meta.id == MethodId::StartsWith {
                text.as_str().starts_with(needle.as_str())
            } else {
                text.as_str().ends_with(needle.as_str())
            };
            Some(Value::Bool(matched))
        }
        _ => None,
    }
}

#[inline]
pub(in crate::interpreter) fn try_fast_step(
    regs: &mut [Option<Value>],
    captures: &Captures,
    loop_states: &mut Vec<Option<LoopState>>,
    bound_params: &[bool],
    proto: &Proto,
    word: u32,
    start_ip: usize,
    ip: &mut usize,
    safepoint_inactive: bool,
    sweep_armed: bool,
    global_slots: &mut [Option<Value>],
    imports: FastImports<'_>,
    exports: FastExports<'_>,
    interp_id: u64,
) -> bool {
    let op = (word & 0xFF) as u8;
    let a = ((word >> 8) & 0xFF) as usize;
    let b = ((word >> 16) & 0xFF) as usize;
    let c = ((word >> 24) & 0xFF) as usize;
    let next = start_ip + 1;
    match op {
        OP_LOAD_CONST => {
            let Some(value) = proto.constants.get(b).cloned() else { return false };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_LOAD_NONE | OP_LOAD_TRUE | OP_LOAD_FALSE => {
            let value = match op {
                OP_LOAD_NONE => Value::None,
                OP_LOAD_TRUE => Value::Bool(true),
                _ => Value::Bool(false),
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_LOAD_LOCAL => {
            let Some(value) = regs.get(b).and_then(|s| s.clone()) else { return false };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_STORE_LOCAL => {
            let Some(value) = regs.get(b).and_then(|s| s.clone()) else { return false };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_MOVE_REG => {
            let Some(value) = regs.get_mut(b).and_then(|s| s.take()) else { return false };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_INLINE_GUARD_GLOBAL => {
            let Some(meta) = proto.inline_guards.get(a) else { return false };
            let ok = matches!(
                global_slots.get(meta.global_slot as usize).and_then(|s| s.as_ref()),
                Some(Value::VmFunction(f))
                    if f.proto_id == meta.expected_proto as usize
                        && (f.interpreter_id == 0 || f.interpreter_id == interp_id)
            );
            *ip = if ok { next } else { meta.fallback_ip as usize };
            true
        }
        OP_LOAD_CAPTURE => {
            let Some(value) = captures.get(b).and_then(|s| s.clone()) else { return false };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_LOAD_GLOBAL => {
            // Undefined/out-of-range slots delegate: vm_step raises
            // the undefined-variable error with the stored name/line.
            let Some(value) = global_slots.get(b).and_then(|s| s.clone()) else { return false };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_LOAD_IMPORT => {
            // Dense slot hits validate the binding name like
            // ModuleEnv::import_get_slot_named; sentinel/stale/missing
            // slots delegate to vm_import_value's exact diagnostics.
            let value = match fast_import_ref(imports, proto, Some(b as u16), c as u32) {
                Some(value) => value.clone(),
                None => return false,
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_GET_ATTR => {
            let Some(name) = proto.names.get(c) else { return false };
            let out = {
                let Some(base) = regs.get(b).and_then(|s| s.as_ref()) else { return false };
                match fast_attr_value(base, name, exports, interp_id) {
                    Some(value) => value,
                    None => return false,
                }
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(out);
            *ip = next;
            true
        }
        OP_GET_ATTR_EXPORT => {
            let Some(meta) = proto.attr_exports.get(c) else { return false };
            let Some(name) = proto.names.get(meta.name as usize) else { return false };
            let out = {
                let Some(base) = regs.get(b).and_then(|s| s.as_ref()) else { return false };
                match base {
                    Value::Module(mv) => {
                        match fast_module_export_slot(exports, mv, meta.slot, name, interp_id) {
                            Some(value) => value,
                            None => return false,
                        }
                    }
                    _ => match fast_attr_value(base, name, exports, interp_id) {
                        Some(value) => value,
                        None => return false,
                    },
                }
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(out);
            *ip = next;
            true
        }
        OP_GET_ATTR_PATH => {
            let Some(meta) = proto.attr_paths.get(c) else { return false };
            let Some(first) = meta.steps.first() else { return false };
            let out = {
                let Some(base) = regs.get(b).and_then(|s| s.as_ref()) else { return false };
                let mut value = if let Some(export_slot) = first.export_slot {
                    match base {
                        Value::Module(mv) => {
                            match fast_module_export_slot(
                                exports,
                                mv,
                                export_slot,
                                &first.name,
                                interp_id,
                            ) {
                                Some(value) => value,
                                None => return false,
                            }
                        }
                        _ => match fast_attr_value(base, &first.name, exports, interp_id) {
                            Some(value) => value,
                            None => return false,
                        },
                    }
                } else {
                    match fast_attr_value(base, &first.name, exports, interp_id) {
                        Some(value) => value,
                        None => return false,
                    }
                };
                for step in &meta.steps[1..] {
                    match fast_attr_value(&value, &step.name, exports, interp_id) {
                        Some(next_value) => value = next_value,
                        None => return false,
                    }
                }
                value
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(out);
            *ip = next;
            true
        }
        OP_STORE_GLOBAL => {
            // Bounds are prechecked before the take so an out-of-range
            // slot delegates with the source register intact (vm_step
            // takes the value, then raises the internal slot error).
            if a >= global_slots.len() {
                return false;
            }
            let Some(src) = regs.get_mut(b) else { return false };
            let value = src.take();
            global_slots[a] = value;
            *ip = next;
            true
        }
        OP_UNARY_NEG | OP_UNARY_NOT | OP_UNARY_BITNOT => {
            let out = {
                let Some(v) = regs.get(b).and_then(|s| s.as_ref()) else { return false };
                match fast_unary_value(op, v) {
                    Some(out) => out,
                    None => return false,
                }
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(out);
            *ip = next;
            true
        }
        OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_REM | OP_POW | OP_BITAND | OP_BITOR | OP_BITXOR | OP_SHL | OP_SHR
        | OP_EQ | OP_NOT_EQ | OP_LT | OP_LT_EQ | OP_GT | OP_GT_EQ => {
            let out = {
                let (Some(l), Some(r)) = (
                    regs.get(b).and_then(|s| s.as_ref()),
                    regs.get(c).and_then(|s| s.as_ref()),
                ) else {
                    return false;
                };
                match fast_binary_value(op, l, r) {
                    Some(out) => out,
                    None => return false,
                }
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(out);
            *ip = next;
            true
        }
        OP_ADD_CONST | OP_SUB_CONST | OP_MUL_CONST | OP_DIV_CONST | OP_REM_CONST | OP_POW_CONST | OP_BITAND_CONST
        | OP_BITOR_CONST | OP_BITXOR_CONST | OP_SHL_CONST | OP_SHR_CONST | OP_EQ_CONST | OP_NOT_EQ_CONST
        | OP_LT_CONST | OP_LT_EQ_CONST | OP_GT_CONST | OP_GT_EQ_CONST => {
            let out = {
                let (Some(l), Some(r)) = (
                    regs.get(b).and_then(|s| s.as_ref()),
                    proto.constants.get(c),
                ) else {
                    return false;
                };
                match fast_binary_value(op, l, r) {
                    Some(out) => out,
                    None => return false,
                }
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(out);
            *ip = next;
            true
        }
        OP_TRUTHY => {
            let out = match regs.get(b).and_then(|s| s.as_ref()) {
                Some(v) => v.truthy(),
                None => return false,
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(Value::Bool(out));
            *ip = next;
            true
        }
        OP_JUMP | OP_LOOP_JUMP => {
            if op == OP_LOOP_JUMP && !safepoint_inactive {
                return false;
            }
            let delta = sign_extend24(word >> 8) as isize;
            let target = start_ip as isize + delta;
            if target < 0 || target as usize > proto.code.len() {
                return false;
            }
            *ip = target as usize;
            true
        }
        OP_JUMP_IF_FALSE => {
            let truthy = match regs.get(a).and_then(|s| s.as_ref()) {
                Some(v) => v.truthy(),
                None => return false,
            };
            if truthy {
                *ip = next;
            } else {
                let delta = sign_extend16(word >> 16) as isize;
                *ip = (start_ip as isize + delta) as usize;
            }
            true
        }
        OP_JUMP_IF_FALSE_ABS => {
            let truthy = match regs.get(a).and_then(|s| s.as_ref()) {
                Some(v) => v.truthy(),
                None => return false,
            };
            if truthy {
                *ip = start_ip + 2;
            } else {
                let Some(&target) = proto.code.get(start_ip + 1) else { return false };
                *ip = target as usize;
            }
            true
        }
        OP_JUMP_IF_BOUND => {
            if bound_params.get(a).copied().unwrap_or(false) {
                let delta = sign_extend16(word >> 16) as isize;
                let target = start_ip as isize + delta;
                if target < 0 || target as usize > proto.code.len() {
                    return false;
                }
                *ip = target as usize;
            } else {
                *ip = next;
            }
            true
        }
        OP_JUMP_IF_BOUND_ABS => {
            if bound_params.get(a).copied().unwrap_or(false) {
                let Some(&target) = proto.code.get(start_ip + 1) else { return false };
                *ip = target as usize;
            } else {
                *ip = start_ip + 2;
            }
            true
        }
        OP_DEFAULT_CONST => {
            // Default parameter prologue: already-bound params skip the
            // default constant, omitted ones copy it into their slot.
            if bound_params.get(a).copied().unwrap_or(false) {
                *ip = next;
                return true;
            }
            let Some(param) = proto.params.get(a) else { return false };
            let Some(value) = proto.constants.get(b).cloned() else { return false };
            let Some(slot) = regs.get_mut(param.slot as usize) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_COMPOUND_GLOBAL => {
            // Fused module-global self-arithmetic: succeeds
            // only when both operands resolve and the numeric fast
            // path covers the op; any missing operand or uncovered
            // op delegates untouched so vm_step raises the first
            // error in the meta's encoded order (rhs_first for
            // compound assignments, lhs-first for plain ones).
            let Some(meta) = proto.compound_globals.get(a) else { return false };
            let slot = meta.slot as usize;
            let out = {
                let Some(old) = global_slots.get(slot).and_then(|s| s.as_ref()) else {
                    return false;
                };
                let rhs = match meta.rhs {
                    GlobalRhs::Const(idx) => match proto.constants.get(idx as usize) {
                        Some(v) => v,
                        None => return false,
                    },
                    GlobalRhs::Reg(r) | GlobalRhs::DirectReg { reg: r, .. } => {
                        match regs.get(r as usize).and_then(|s| s.as_ref()) {
                            Some(v) => v,
                            None => return false,
                        }
                    }
                    GlobalRhs::Global { slot: g, .. } => {
                        match global_slots.get(g as usize).and_then(|s| s.as_ref()) {
                            Some(v) => v,
                            None => return false,
                        }
                    }
                    GlobalRhs::ImportSlot { .. } => return false,
                    GlobalRhs::Capture { idx, .. } => {
                        match captures.get(idx as usize).and_then(|s| s.as_ref()) {
                            Some(v) => v,
                            None => return false,
                        }
                    }
                };
                let Some(opc) = binary_opcode_of(meta.op) else { return false };
                match fast_binary_value(opc, old, rhs) {
                    Some(out) => out,
                    None => return false,
                }
            };
            let Some(dst) = global_slots.get_mut(slot) else { return false };
            *dst = Some(out);
            *ip = next;
            true
        }
        OP_BINARY_SRC => {
            // Borrowed-operand fast path: direct sources stay borrowed,
            // computed index/length sources resolve without mutating.
            let Some(meta) = proto.binary_srcs.get(b) else { return false };
            let Some(out) = fast_binary_src_eval(&*regs, captures, &*global_slots, proto, imports, meta) else {
                return false;
            };
            let Some(dst) = regs.get_mut(a) else { return false };
            *dst = Some(out);
            *ip = next;
            true
        }
        OP_JUMP_IF_CMP => {
            let Some(meta) = proto.cmp_branches.get(a) else { return false };
            let out = if let (Some(l), Some(r)) = (
                fast_source_ref(&*regs, captures, &*global_slots, proto, imports, &meta.lhs),
                fast_source_ref(&*regs, captures, &*global_slots, proto, imports, &meta.rhs),
            ) {
                let Some(opc) = binary_opcode_of(meta.op) else { return false };
                match fast_binary_value(opc, l, r) {
                    Some(out) => out,
                    None => return false,
                }
            } else {
                let Some(l) = fast_resolve_value(&*regs, captures, &*global_slots, proto, imports, &meta.lhs) else {
                    return false;
                };
                let Some(r) = fast_resolve_value(&*regs, captures, &*global_slots, proto, imports, &meta.rhs) else {
                    return false;
                };
                let Some(opc) = binary_opcode_of(meta.op) else { return false };
                match fast_binary_value(opc, l.as_value(), r.as_value()) {
                    Some(out) => out,
                    None => return false,
                }
            };
            if out.truthy() == meta.jump_if_true {
                *ip = meta.target_ip as usize;
            } else {
                *ip = next;
            }
            true
        }
        OP_JUMP_IF_CMP_CHAIN => {
            let Some(meta) = proto.cmp_chains.get(a) else { return false };
            let Some(out) = fast_cmp_chain_eval(&*regs, captures, &*global_slots, proto, imports, meta) else {
                return false;
            };
            if out == meta.jump_if_true {
                *ip = meta.target_ip as usize;
            } else {
                *ip = next;
            }
            true
        }
        OP_BINARY_PAIR_BRANCH => {
            let Some(meta) = proto.pair_branches.get(a) else { return false };
            let Some(first) = proto.binary_srcs.get(meta.first_src as usize) else { return false };
            let Some(second) = proto.binary_srcs.get(meta.second_src as usize) else { return false };
            let Some(chain) = proto.cmp_chains.get(meta.chain as usize) else { return false };
            let d1 = meta.first_dest as usize;
            let d2 = meta.second_dest as usize;
            if d1 >= regs.len() || d2 >= regs.len() || d1 == d2 {
                return false;
            }
            let Some(v1) = fast_binary_src_eval(&*regs, captures, &*global_slots, proto, imports, first) else {
                return false;
            };
            let old1 = std::mem::replace(&mut regs[d1], Some(v1));
            let v2 = match fast_binary_src_eval(&*regs, captures, &*global_slots, proto, imports, second) {
                Some(v) => v,
                None => {
                    regs[d1] = old1;
                    return false;
                }
            };
            let old2 = std::mem::replace(&mut regs[d2], Some(v2));
            let Some(out) = fast_cmp_chain_eval(&*regs, captures, &*global_slots, proto, imports, chain) else {
                regs[d1] = old1;
                regs[d2] = old2;
                return false;
            };
            if out == chain.jump_if_true {
                *ip = chain.target_ip as usize;
            } else {
                *ip = next;
            }
            true
        }
        OP_FOR_RANGE_NEXT => {
            // Mirrors the vm_step arm on the raw loop state:
            // counters live in loop_states[base] (prepare always
            // precedes next; a missing/non-Range/exhausted state is
            // loop exhaustion), the produced value goes through the
            // same local target write, and the advance uses
            // wrapping_add exactly as the slow arm.
            let Some(meta) = proto.for_metas.get(b) else { return false };
            // A back-edge safepoint delegates while cancellation could
            // deliver: when safepoint_inactive holds, vm_check_safepoint
            // is a proven no-op, so the bottom-of-loop step runs inline
            // like the entry step. A fused clear runs inline only when
            // the cycle-collector safepoint is not armed; an armed sweep
            // delegates so the collector runs at the exact boundary.
            if meta.backedge_safepoint && !safepoint_inactive {
                return false;
            }
            if let Some(clear_base) = meta.clear_base {
                if sweep_armed {
                    return false;
                }
                fast_clear_temps(regs, clear_base as usize, meta.clear_end as usize);
            }
            let base = a;
            let (cur, step, remaining) =
                match loop_states.get(base).copied().flatten() {
                    Some(LoopState::Range { cur, step, remaining }) => (cur, step, remaining),
                    _ => {
                        *ip = meta.done_ip as usize;
                        return true;
                    }
                };
            if remaining == 0 {
                *ip = meta.done_ip as usize;
                return true;
            }
            if let Some(gslot) = meta.target_global {
                if gslot as usize >= global_slots.len() {
                    return false;
                }
            } else {
                let target = meta.target_slot.map(|s| s as usize).unwrap_or(base + 3);
                if target >= regs.len() {
                    return false;
                }
            }
            let Some(state_slot) = loop_states.get_mut(base) else { return false };
            if let Some(gslot) = meta.target_global {
                global_slots[gslot as usize] = Some(Value::int(cur));
            } else {
                let target = meta.target_slot.map(|s| s as usize).unwrap_or(base + 3);
                regs[target] = Some(Value::int(cur));
            }
            let next_remaining = remaining - 1;
            *state_slot = Some(LoopState::Range {
                cur: if next_remaining > 0 { cur.wrapping_add(step) } else { cur },
                step,
                remaining: next_remaining,
            });
            *ip = match meta.loop_ip {
                Some(loop_ip) => loop_ip as usize,
                None => next,
            };
            true
        }
        OP_CLEAR_TEMPS => {
            // Statement-boundary temp clear. When the cycle-collector
            // safepoint is not armed, vm_clear_temps_range only clears
            // the register range; do that inline and skip vm_step's
            // decode/line/dispatch work. Armed sweeps delegate so the
            // collector safepoint still runs at the exact boundary.
            if sweep_armed {
                return false;
            }
            fast_clear_temps(regs, a, b);
            *ip = next;
            true
        }
        OP_CLEAR_INLINE_TEMPS => {
            fast_clear_temps(regs, a, b);
            *ip = next;
            true
        }
        OP_GET_INDEX | OP_GET_INDEX_CONST => {
            // Fast path for the dominant container+integer index shapes.
            // Only succeed when the result is byte-identical to
            // index_value and no error can occur; any other base/key,
            // negative/out-of-range index, or unset register delegates
            // to vm_step so the exact error kind/message/line is kept.
            let base = match regs.get(b).and_then(|s| s.as_ref()) {
                Some(v) => v,
                None => return false,
            };
            let key = if op == OP_GET_INDEX {
                match regs.get(c).and_then(|s| s.as_ref()) {
                    Some(v) => v,
                    None => return false,
                }
            } else {
                match proto.constants.get(c) {
                    Some(v) => v,
                    None => return false,
                }
            };
            let Value::Number(Number::Int(i)) = key else { return false };
            let Some(out) = fast_index_const_value(base, *i) else {
                return false;
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(out);
            *ip = next;
            true
        }
        OP_GET_INDEX_COMPUTED => {
            // Compute the key first (inner errors/lines win), then index
            // the borrowed base like OP_GET_INDEX/OP_GET_INDEX_CONST. Only
            // complete when the result is identical to index_value and no
            // error can occur; unset operands, overflow, non-integer keys,
            // maps, non-ASCII strings, and out-of-range indices delegate
            // to vm_step for exact diagnostics.
            let Some(meta) = proto.index_computed.get(c) else { return false };
            let out = {
                let Some(key) = fast_index_computed_key(&*regs, proto, meta) else {
                    return false;
                };
                let Value::Number(Number::Int(i)) = key else { return false };
                let Some(base) = regs.get(b).and_then(|s| s.as_ref()) else {
                    return false;
                };
                let Some(out) = fast_index_const_value(base, i) else {
                    return false;
                };
                out
            };
            let Some(slot) = regs.get_mut(a) else { return false; };
            *slot = Some(out);
            *ip = next;
            true
        }
        OP_GET_INDEX_PATH => {
            let Some(meta) = proto.index_paths.get(b) else { return false };
            let Some(out) = fast_index_path(&*regs, captures, &*global_slots, proto, imports, meta) else {
                return false;
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(out);
            *ip = next;
            true
        }
        OP_JUMP_IF_VALUE => {
            let Some(meta) = proto.value_branches.get(a) else { return false };
            let Some(value) = fast_resolve_value(&*regs, captures, &*global_slots, proto, imports, &meta.value) else {
                return false;
            };
            if value.as_value().truthy() == meta.jump_if_true {
                *ip = meta.target_ip as usize;
            } else {
                *ip = next;
            }
            true
        }
        OP_MAKE_LIST => {
            let base = b;
            let count = c;
            let Some(end) = base.checked_add(count) else { return false };
            if end > regs.len() {
                return false;
            }
            let mut items = Vec::with_capacity(count);
            for i in 0..count {
                let Some(value) = regs.get(base + i).and_then(|s| s.as_ref()) else {
                    return false;
                };
                items.push(value.clone());
            }
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(Value::list(items));
            *ip = next;
            true
        }
        OP_MAKE_LIST_SRC => {
            let Some(meta) = proto.list_srcs.get(b) else { return false };
            let mut items = Vec::with_capacity(meta.items.len());
            for src in &meta.items {
                let Some(value) =
                    fast_operand_ref(&*regs, captures, &*global_slots, proto, imports, src)
                else {
                    return false;
                };
                items.push(value.clone());
            }
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(Value::list(items));
            *ip = next;
            true
        }
        OP_MAKE_MAP_SRC => {
            let Some(meta) = proto.map_srcs.get(b) else { return false };
            let mut pairs = Vec::with_capacity(meta.entries.len());
            for entry in &meta.entries {
                let Some(key) =
                    fast_operand_ref(&*regs, captures, &*global_slots, proto, imports, &entry.key)
                else {
                    return false;
                };
                // Delegate NaN/error-key cases to vm_step so the exact
                // validation line and first-error order are preserved.
                if contains_nan(key) {
                    return false;
                }
                let Some(value) =
                    fast_operand_ref(&*regs, captures, &*global_slots, proto, imports, &entry.value)
                else {
                    return false;
                };
                pairs.push((key.clone(), value.clone()));
            }
            let Ok(map) = Value::map(pairs) else {
                return false;
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(map);
            *ip = next;
            true
        }
        OP_VALIDATE_MAP_KEY => {
            let Some(key) = regs.get(a).and_then(|s| s.as_ref()) else {
                return false;
            };
            if contains_nan(key) {
                return false;
            }
            *ip = next;
            true
        }
        OP_FOR_PREPARE => {
            let base = a;
            if base + 4 > regs.len() {
                return false;
            }
            let Some(iter_val) = regs.get(base).and_then(|s| s.clone()) else {
                return false;
            };
            let kind = match &iter_val {
                Value::List(_) => LoopIterKind::List,
                Value::Map(_) => LoopIterKind::Map,
                Value::Bytes(_) => LoopIterKind::Bytes,
                Value::Str(_) => LoopIterKind::Str,
                _ => return false,
            };
            regs[base] = Some(Value::None);
            regs[base + 1] = Some(iter_val);
            regs[base + 2] = Some(Value::None);
            regs[base + 3] = Some(Value::None);
            if base >= loop_states.len() {
                loop_states.resize(base + 1, None);
            }
            loop_states[base] = Some(LoopState::Iter { kind, idx: 0 });
            *ip = next;
            true
        }
        OP_FOR_ENUMERATE_PREPARE => {
            let base = a;
            if base + 4 > regs.len() {
                return false;
            }
            let Some(source) = regs.get(base).and_then(|s| s.clone()) else {
                return false;
            };
            let kind = match &source {
                Value::List(_) => LoopIterKind::List,
                Value::Map(_) => LoopIterKind::Map,
                Value::Bytes(_) => LoopIterKind::Bytes,
                Value::Str(_) => LoopIterKind::Str,
                _ => return false,
            };
            regs[base] = Some(Value::None);
            regs[base + 1] = Some(source);
            regs[base + 2] = Some(Value::None);
            regs[base + 3] = Some(Value::None);
            if base >= loop_states.len() {
                loop_states.resize(base + 1, None);
            }
            loop_states[base] = Some(LoopState::Enumerate {
                kind,
                pos: 0,
                index: 0,
            });
            *ip = next;
            true
        }
        OP_CALL => {
            // Dynamic call of a first-class builtin value: a pure builtin id
            // is evaluated directly on borrowed operand registers; every
            // non-builtin callee, keyword call, unset operand, and error case
            // delegates so evaluation order and diagnostics stay exact.
            let Some(meta) = proto.calls.get(c) else { return false; };
            if !meta.keywords.is_empty() {
                return false;
            }
            let Some(callee) = regs.get(a).and_then(|s| s.as_ref()) else { return false; };
            let name = match callee {
                Value::BuiltinRef(name) => *name,
                Value::Builtin(name) => name.as_str(),
                _ => return false,
            };
            let Some(id) = BuiltinId::from_name(name) else { return false; };
            if !id.is_pure() {
                return false;
            }
            let Some(args) = fast_arg_refs(&*regs, captures, &*global_slots, proto, imports, &meta.args) else {
                return false;
            };
            let Ok(value) = call_builtin_id_pure_borrowed(id, args.as_slice(), 0) else {
                return false;
            };
            let Some(slot) = regs.get_mut(b) else { return false; };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_CALL_STATIC => {
            // Static builtin calls carry their compile-time BuiltinId.
            // Pure builtins run directly on borrowed argument references
            // (no Value clones, no name-string match); error/keyword/stdio
            // cases delegate untouched to vm_step so exact diagnostics and
            // evaluation order are preserved.
            let Some(meta) = proto.calls.get(b) else { return false };
            if !meta.keywords.is_empty() {
                return false;
            }
            let Some(StaticCallee::Builtin(id)) = meta.callee.as_ref() else {
                return false;
            };
            let id = *id;
            // Dedicated success arms for the hottest fixed-arity pure
            // builtins, resolved directly on the borrowed operand without
            // entering the error formatter (the length type-error message
            // renders arg.repr(), which for Host values invokes a host
            // display callback that must not run twice when delegating).
            match id {
                BuiltinId::Length => {
                    if meta.args.len() != 1 {
                        return false;
                    }
                    let Some(arg) = fast_arg_ref(&*regs, captures, &*global_slots, proto, imports, &meta.args[0]) else {
                        return false;
                    };
                    let len = match arg {
                        Value::List(items) => items.len(),
                        Value::Str(s) => s.char_len(),
                        Value::Bytes(data) => data.len(),
                        Value::Map(pairs) => pairs.len(),
                        _ => return false,
                    };
                    let Some(slot) = regs.get_mut(a) else { return false };
                    *slot = Some(Value::int(len as i64));
                    *ip = next;
                    return true;
                }
                BuiltinId::Type | BuiltinId::Boolean | BuiltinId::Abs => {
                    if meta.args.len() != 1 {
                        return false;
                    }
                    let Some(arg) = fast_arg_ref(&*regs, captures, &*global_slots, proto, imports, &meta.args[0]) else {
                        return false;
                    };
                    let value = match id {
                        BuiltinId::Type => arg.type_name_value(),
                        BuiltinId::Boolean => Value::Bool(arg.truthy()),
                        BuiltinId::Abs => match arg {
                            Value::Number(Number::Int(i)) => match i.checked_abs() {
                                Some(v) => Value::int(v),
                                None => return false,
                            },
                            Value::Number(Number::Float(f)) => Value::float(f.abs()),
                            _ => return false,
                        },
                        _ => unreachable!(),
                    };
                    let Some(slot) = regs.get_mut(a) else { return false };
                    *slot = Some(value);
                    *ip = next;
                    return true;
                }
                _ => {
                    if !id.is_pure() {
                        return false;
                    }
                    if a >= regs.len() {
                        return false;
                    }
                }
            }
            let Some(args) = fast_arg_refs(&*regs, captures, &*global_slots, proto, imports, &meta.args) else {
                return false;
            };
            let line = proto.line_for(start_ip);
            let Ok(value) = call_builtin_id_pure_borrowed(id, args.as_slice(), line) else {
                // Error arms delegate so vm_step builds the identical
                // kind/message/line without mutating any state here.
                return false;
            };
            let Some(slot) = regs.get_mut(a) else { return false };
            *slot = Some(value);
            *ip = next;
            true
        }
        OP_METHOD_CALL => {
            let Some(meta) = proto.methods.get(b) else { return false };
            if !meta.keywords.is_empty() {
                return false;
            }
            if let Some(out) = fast_readonly_method_value(
                &*regs,
                captures,
                &*global_slots,
                proto,
                imports,
                meta,
            ) {
                let Some(slot) = regs.get_mut(a) else { return false };
                *slot = Some(out);
                *ip = next;
                return true;
            }
            if meta.args.len() > 1 {
                return false;
            }
            let id = meta.id;
            if !matches!(id, MethodId::Append | MethodId::Push | MethodId::Pop) {
                return false;
            }
            let MethodReceiver::Place(place) = &meta.receiver else {
                return false;
            };
            if !place.segments.is_empty() {
                return false;
            }
            let RootRef::Local(slot) = place.root else {
                return false;
            };
            let arg = if meta.args.len() == 1 {
                let value = match &meta.args[0] {
                    ArgSource::Reg(r) => {
                        regs.get(*r as usize).and_then(|s| s.as_ref()).cloned()
                    }
                    ArgSource::Const(k) => proto.constants.get(*k as usize).cloned(),
                    ArgSource::Local { slot, .. } => {
                        regs.get(*slot as usize).and_then(|s| s.as_ref()).cloned()
                    }
                    ArgSource::Capture { idx, .. } => {
                        captures.get(*idx as usize).and_then(|s| s.as_ref()).cloned()
                    }
                    ArgSource::Global { slot, .. } => {
                        global_slots.get(*slot as usize).and_then(|s| s.as_ref()).cloned()
                    }
                    ArgSource::ImportSlot { .. } => return false,
                };
                let Some(value) = value else { return false };
                Some(value)
            } else {
                None
            };
            let result = {
                let Some(receiver) = regs.get_mut(slot as usize).and_then(|s| s.as_mut()) else {
                    return false;
                };
                let Value::List(rc) = receiver else {
                    return false;
                };
                // Shared receivers delegate to the slow path so COW
                // cloning keeps its exact spare-capacity policy; unique
                // receivers mutate in place without the helper call.
                if Rc::strong_count(rc) != 1 || Rc::weak_count(rc) != 0 {
                    return false;
                }
                match id {
                    MethodId::Append | MethodId::Push => {
                        if arg.is_none() {
                            return false;
                        }
                        let items = Rc::get_mut(rc).expect("checked unique receiver");
                        items.push(arg.expect("checked above"));
                        Value::None
                    }
                    MethodId::Pop => {
                        // Validate before mutation so a delegated error
                        // path never COW-clones a shared receiver.
                        let idx = if arg.is_none() {
                            if meta.args.len() != 0 || rc.is_empty() {
                                return false;
                            }
                            None
                        } else {
                            let Some(Value::Number(Number::Int(i))) = arg.as_ref() else {
                                return false;
                            };
                            let len = rc.len() as i64;
                            let idx = if *i < 0 { *i + len } else { *i };
                            if idx < 0 || idx as usize >= len as usize {
                                return false;
                            }
                            Some(idx as usize)
                        };
                        let items = Rc::get_mut(rc).expect("checked unique receiver");
                        match idx {
                            Some(idx) => items.remove(idx),
                            None => items.pop().expect("checked non-empty"),
                        }
                    }
                    _ => return false,
                }
            };
            let Some(dest_slot) = regs.get_mut(a) else { return false };
            *dest_slot = Some(result);
            *ip = next;
            true
        }
        OP_ASSIGN_PLACE => {
            let Some(meta) = proto.assigns.get(a) else { return false };
            if meta.op.is_some() {
                return false;
            }
            let RootRef::Local(slot) = meta.place.root else {
                return false;
            };
            let segs = &meta.place.segments;
            if segs.is_empty() || segs.len() > 2 {
                return false;
            }
            let slot_idx = slot as usize;
            // Resolve the RHS first (source order). A direct source is
            // cloned once; a fallback temporary is only checked here and
            // taken after validation succeeds so a failed fast attempt
            // never consumes a register before delegating to the slow path.
            let mut rhs_owned = match &meta.rhs {
                ArgSource::Reg(reg)
                    if (*reg as usize) >= proto.local_count as usize =>
                {
                    if *reg as usize == slot_idx {
                        return false;
                    }
                    if fast_arg_ref(regs, captures, global_slots, proto, imports, &meta.rhs).is_none() {
                        return false;
                    }
                    None
                }
                _ => match fast_arg_source(regs, captures, global_slots, proto, imports, &meta.rhs) {
                    Some(value) => Some(value),
                    None => return false,
                },
            };
            // Record/map single-key place writes stay on the fast path
            // when the local root is the target container and the record
            // field exists. Any missing field/shape delegates before the
            // RHS temporary is consumed, preserving exact diagnostics and
            // COW behavior through the same Value mutators.
            if segs.len() == 1 {
                if let SegmentDesc::Key(name) = &segs[0] {
                    let record_pos = {
                        let Some(root) = regs.get(slot_idx).and_then(|s| s.as_ref()) else {
                            return false;
                        };
                        match root {
                            Value::Record(rec) => match rec.typ.field_position(name) {
                                Some(pos) => Some(pos),
                                None => return false,
                            },
                            Value::Map(_) => None,
                            _ => return false,
                        }
                    };
                    let rhs = match rhs_owned.take() {
                        Some(value) => value,
                        None => match &meta.rhs {
                            ArgSource::Reg(reg)
                                if (*reg as usize) >= proto.local_count as usize =>
                            {
                                let Some(value) = regs
                                    .get_mut(*reg as usize)
                                    .and_then(|s| s.take())
                                else {
                                    return false;
                                };
                                value
                            }
                            _ => return false,
                        },
                    };
                    let Some(root_slot) = regs.get_mut(slot_idx) else { return false };
                    match record_pos {
                        Some(pos) => {
                            let Some(Value::Record(rc)) = root_slot.as_mut() else {
                                return false;
                            };
                            let rec = Rc::make_mut(rc);
                            rec.fields[pos] = rhs;
                        }
                        None => {
                            let Some(root_value) = root_slot.as_mut() else { return false };
                            let Value::Map(_) = root_value else { return false };
                            if root_value.map_insert_str(name, rhs).is_err() {
                                return false;
                            }
                        }
                    }
                    *ip = next;
                    return true;
                }
            }
            let mut raw_keys = [0i64; 2];
            let mut seg_count = 0usize;
            for seg in segs {
                match seg {
                    SegmentDesc::Index(reg) => {
                        let Some(Value::Number(Number::Int(i))) =
                            regs.get(*reg as usize).and_then(|s| s.as_ref())
                        else {
                            return false;
                        };
                        raw_keys[seg_count] = *i;
                    }
                    SegmentDesc::IndexArg(src) => {
                        let Some(Value::Number(Number::Int(i))) =
                            fast_arg_ref(regs, captures, global_slots, proto, imports, src)
                        else {
                            return false;
                        };
                        raw_keys[seg_count] = *i;
                    }
                    SegmentDesc::IndexComputed { op, lhs, k, .. } => {
                        let Some(opc) = binary_opcode_of(*op) else { return false };
                        let Some(lhs_value) = fast_arg_ref(regs, captures, global_slots, proto, imports, lhs)
                        else {
                            return false;
                        };
                        let Some(rhs_value) = proto.constants.get(*k as usize) else {
                            return false;
                        };
                        let Some(Value::Number(Number::Int(i))) =
                            fast_binary_value(opc, lhs_value, rhs_value)
                        else {
                            return false;
                        };
                        raw_keys[seg_count] = i;
                    }
                    SegmentDesc::Key(_) => return false,
                }
                seg_count += 1;
            }
            // Validate the whole path (including COW uniqueness) before
            // taking/mutating the root so any error case delegates cleanly
            // with no side effects.
            let (idx1, idx2) = {
                let Some(root) = regs.get(slot_idx).and_then(|s| s.as_ref()) else {
                    return false;
                };
                let Value::List(rc) = root else { return false };
                if Rc::strong_count(rc) != 1 || Rc::weak_count(rc) != 0 {
                    return false;
                }
                let items: &Vec<Value> = rc;
                let len = items.len() as i64;
                let i1 = if raw_keys[0] < 0 { raw_keys[0] + len } else { raw_keys[0] };
                if i1 < 0 || i1 as usize >= items.len() {
                    return false;
                }
                if seg_count == 1 {
                    (i1 as usize, 0usize)
                } else {
                    let Some(Value::List(row_rc)) = items.get(i1 as usize) else {
                        return false;
                    };
                    if Rc::strong_count(row_rc) != 1 || Rc::weak_count(row_rc) != 0 {
                        return false;
                    }
                    let row: &Vec<Value> = row_rc;
                    let rlen = row.len() as i64;
                    let i2 = if raw_keys[1] < 0 { raw_keys[1] + rlen } else { raw_keys[1] };
                    if i2 < 0 || i2 as usize >= row.len() {
                        return false;
                    }
                    (i1 as usize, i2 as usize)
                }
            };
            let rhs = match rhs_owned.take() {
                Some(value) => value,
                None => match &meta.rhs {
                    ArgSource::Reg(reg)
                        if (*reg as usize) >= proto.local_count as usize =>
                    {
                        let Some(value) = regs
                            .get_mut(*reg as usize)
                            .and_then(|s| s.take())
                        else {
                            return false;
                        };
                        value
                    }
                    _ => return false,
                },
            };
            let Some(root_slot) = regs.get_mut(slot_idx) else { return false };
            let Some(root) = root_slot.as_mut() else { return false };
            let Value::List(rc) = root else { return false };
            let items = Rc::get_mut(rc).expect("checked unique root");
            if seg_count == 1 {
                items[idx1] = rhs;
            } else {
                let Some(Value::List(row_rc)) = items.get_mut(idx1) else {
                    return false;
                };
                let row_items = Rc::get_mut(row_rc).expect("checked unique row");
                row_items[idx2] = rhs;
            }
            *ip = next;
            true
        }
        OP_FOR_NEXT => {
            // Snapshot-iteration step: mirrors the
            // vm_step arm for the prepare-cached non-host kinds.
            // Host iterators, snapshot mismatches, and exhaustion
            // delegate untouched; a fused clear runs inline only when
            // the cycle-collector safepoint is not armed, and a
            // back-edge safepoint delegates only while cancellation
            // could deliver.
            let Some(meta) = proto.for_metas.get(b) else { return false };
            if meta.backedge_safepoint && !safepoint_inactive {
                return false;
            }
            if let Some(clear_base) = meta.clear_base {
                if sweep_armed {
                    return false;
                }
                fast_clear_temps(regs, clear_base as usize, meta.clear_end as usize);
            }
            let base = a;
            let (kind, idx) = match loop_states.get(base).copied().flatten() {
                Some(LoopState::Iter { kind, idx }) => (kind, idx),
                _ => {
                    *ip = meta.done_ip as usize;
                    return true;
                }
            };
            if matches!(kind, LoopIterKind::Host) {
                return false;
            }
            let next_item: Option<(Value, usize)> = {
                let snapshot = regs.get(base + 1).and_then(|s| s.as_ref());
                match (kind, snapshot) {
                    (LoopIterKind::List, Some(Value::List(items))) => {
                        items.get(idx).cloned().map(|v| (v, idx + 1))
                    }
                    (LoopIterKind::Map, Some(Value::Map(pairs))) => {
                        pairs.get(idx).map(|(k, _)| (k.clone(), idx + 1))
                    }
                    (LoopIterKind::Bytes, Some(Value::Bytes(data))) => {
                        data.get(idx).map(|byte| (Value::int(i64::from(*byte)), idx + 1))
                    }
                    (LoopIterKind::Str, Some(Value::Str(s))) => s
                        .get(idx..)
                        .and_then(|rest| rest.chars().next())
                        .map(|ch| (Value::char_str(ch), idx + ch.len_utf8())),
                    _ => None,
                }
            };
            let Some((item, next_idx)) = next_item else { return false };
            if let Some(gslot) = meta.target_global {
                if gslot as usize >= global_slots.len() {
                    return false;
                }
            } else {
                let target = meta.target_slot.map(|s| s as usize).unwrap_or(base + 3);
                if target >= regs.len() {
                    return false;
                }
            }
            let Some(state_slot) = loop_states.get_mut(base) else { return false };
            if let Some(gslot) = meta.target_global {
                global_slots[gslot as usize] = Some(item);
            } else {
                let target = meta.target_slot.map(|s| s as usize).unwrap_or(base + 3);
                regs[target] = Some(item);
            }
            *state_slot = Some(LoopState::Iter { kind, idx: next_idx });
            *ip = match meta.loop_ip {
                Some(loop_ip) => loop_ip as usize,
                None => next,
            };
            true
        }
        OP_FOR_ENUMERATE_NEXT => {
            // Direct enumerate bindings skip pair-list construction;
            // the fresh-pair fallback delegates to the slow arm. Clear and
            // safepoint gating match OP_FOR_NEXT above.
            let Some(meta) = proto.for_metas.get(b) else { return false; };
            let Some(EnumerateBinding::Direct {
                index: index_target,
                value: value_target,
            }) = meta.enumerate
            else {
                return false;
            };
            if meta.backedge_safepoint && !safepoint_inactive {
                return false;
            }
            if let Some(clear_base) = meta.clear_base {
                if sweep_armed {
                    return false;
                }
                fast_clear_temps(regs, clear_base as usize, meta.clear_end as usize);
            }
            let base = a;
            let (kind, pos, index) = match loop_states.get(base).copied().flatten() {
                Some(LoopState::Enumerate { kind, pos, index }) => (kind, pos, index),
                _ => {
                    *ip = meta.done_ip as usize;
                    return true;
                }
            };
            let next_item = {
                let snapshot = regs.get(base + 1).and_then(|s| s.as_ref());
                loop_snapshot_next(snapshot, kind, pos)
            };
            let Some((item, next_pos)) = next_item else { return false; };
            match index_target {
                LoopBindingTarget::Local(slot) if (slot as usize) < regs.len() => {}
                LoopBindingTarget::Global(slot) if (slot as usize) < global_slots.len() => {}
                _ => return false,
            }
            match value_target {
                Some(LoopBindingTarget::Local(slot)) if (slot as usize) < regs.len() => {}
                Some(LoopBindingTarget::Global(slot)) if (slot as usize) < global_slots.len() => {}
                None if base + 3 < regs.len() => {}
                _ => return false,
            }
            let Some(state_slot) = loop_states.get_mut(base) else { return false; };
            match index_target {
                LoopBindingTarget::Local(slot) => {
                    regs[slot as usize] = Some(Value::int(index as i64));
                }
                LoopBindingTarget::Global(slot) => {
                    global_slots[slot as usize] = Some(Value::int(index as i64));
                }
            }
            match value_target {
                Some(LoopBindingTarget::Local(slot)) => {
                    regs[slot as usize] = Some(item);
                }
                Some(LoopBindingTarget::Global(slot)) => {
                    global_slots[slot as usize] = Some(item);
                }
                None => regs[base + 3] = Some(item),
            }
            *state_slot = Some(LoopState::Enumerate {
                kind,
                pos: next_pos,
                index: index + 1,
            });
            *ip = match meta.loop_ip {
                Some(loop_ip) => loop_ip as usize,
                None => next,
            };
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile_protos(src: &str) -> Vec<Rc<Proto>> {
        let stmts = levitas_syntax::parse_source(src).expect("parse");
        let (protos, _) =
            crate::interpreter::vm::disasm::compile_for_disassembly(&stmts).expect("compile");
        protos
    }

    #[test]
    fn imported_constant_binary_src_fast_path_validates_slot_names() {
        let protos = compile_protos(
            "from std.math import pi, e\nfunction math_sum() { return pi + e }\n",
        );
        let (proto, meta) = protos
            .iter()
            .find_map(|proto| {
                proto
                    .binary_srcs
                    .iter()
                    .find(|meta| {
                        matches!(meta.lhs, ValueSource::ImportSlot { .. })
                            && matches!(meta.rhs, ValueSource::ImportSlot { .. })
                    })
                    .map(|meta| (proto.as_ref(), meta))
            })
            .expect("imported constant BINARY_SRC meta");
        let names = vec!["e".to_string(), "pi".to_string()];
        let slots = vec![
            Some(Value::float(std::f64::consts::E)),
            Some(Value::float(std::f64::consts::PI)),
        ];
        let regs: Vec<Option<Value>> = vec![None; proto.max_registers as usize];
        let imports = FastImports {
            slots: &slots,
            names: &names,
        };
        let out = fast_binary_src_eval(
            &regs,
            &Captures::Empty,
            &[],
            proto,
            imports,
            meta,
        )
        .expect("validated import slots must resolve on the fast path");
        let resolve = |src: &ValueSource| match src {
            ValueSource::ImportSlot { slot: Some(slot), .. } => {
                slots[*slot as usize].as_ref().expect("bound import")
            }
            other => panic!("expected import source, got {other:?}"),
        };
        let expected = fast_binary_value(
            meta.opcode,
            resolve(&meta.lhs),
            resolve(&meta.rhs),
        )
        .expect("numeric result");
        assert_eq!(out, expected);

        // A reset/reused slot with a different binding name must miss so
        // the slow path can produce the exact name-based diagnostic.
        let stale_names = vec!["other".to_string(), "pi".to_string()];
        let stale = FastImports {
            slots: &slots,
            names: &stale_names,
        };
        assert!(
            fast_binary_src_eval(&regs, &Captures::Empty, &[], proto, stale, meta).is_none(),
            "stale import slot must not resolve on the fast path"
        );
    }

    #[test]
    fn length_operand_binary_src_fast_path_matches_container_shapes() {
        let protos = compile_protos(
            "function len_sum(xs) { s = 0\ns += length(xs)\nreturn s }\n",
        );
        let (proto, meta) = protos
            .iter()
            .find_map(|proto| {
                proto
                    .binary_srcs
                    .iter()
                    .find(|meta| {
                        matches!(meta.lhs, ValueSource::Length { .. })
                            || matches!(meta.rhs, ValueSource::Length { .. })
                    })
                    .map(|meta| (proto.as_ref(), meta))
            })
            .expect("length BINARY_SRC meta");
        let xs_slot = proto
            .local_names
            .iter()
            .position(|name| name == "xs")
            .expect("xs local");
        let s_slot = proto
            .local_names
            .iter()
            .position(|name| name == "s")
            .expect("s local");
        let mut regs: Vec<Option<Value>> = vec![None; proto.max_registers as usize];
        regs[s_slot] = Some(Value::int(0));
        let shapes = [
            (Value::list(vec![Value::int(1); 64]), 64),
            (Value::bytes(vec![0; 7]), 7),
            (
                Value::map(vec![
                    (Value::str("a"), Value::int(1)),
                    (Value::str("b"), Value::int(2)),
                    (Value::str("c"), Value::int(3)),
                ])
                .expect("map"),
                3,
            ),
            (Value::str("héllo"), 5),
        ];
        for (value, expected) in shapes {
            regs[xs_slot] = Some(value);
            let out = fast_binary_src_eval(
                &regs,
                &Captures::Empty,
                &[],
                proto,
                FastImports::EMPTY,
                meta,
            );
            assert_eq!(out, Some(Value::int(expected)), "length result");
        }
        // Unsupported argument types return None so vm_step raises the exact
        // length() type error with its call line.
        regs[xs_slot] = Some(Value::int(9));
        assert!(
            fast_binary_src_eval(
                &regs,
                &Captures::Empty,
                &[],
                proto,
                FastImports::EMPTY,
                meta
            )
            .is_none()
        );
    }

    #[test]
    fn length_of_imported_binding_resolves_and_validates_slot_name() {
        let protos = compile_protos(
            "from a import xs\nfunction f() { return length(xs) + 1 }\n",
        );
        let (proto, meta) = protos
            .iter()
            .find_map(|proto| {
                proto
                    .binary_srcs
                    .iter()
                    .find(|meta| {
                        matches!(meta.lhs, ValueSource::Length { .. })
                            || matches!(meta.rhs, ValueSource::Length { .. })
                    })
                    .map(|meta| (proto.as_ref(), meta))
            })
            .expect("length(import) BINARY_SRC meta");
        let names = vec!["xs".to_string()];
        let slots = vec![Some(Value::list(vec![
            Value::int(1),
            Value::int(2),
            Value::int(3),
        ]))];
        let regs: Vec<Option<Value>> = vec![None; proto.max_registers as usize];
        let imports = FastImports {
            slots: &slots,
            names: &names,
        };
        assert_eq!(
            fast_binary_src_eval(&regs, &Captures::Empty, &[], proto, imports, meta),
            Some(Value::int(4)),
            "length of imported binding resolves on the fast path"
        );
        let stale_names = vec!["other".to_string()];
        let stale = FastImports {
            slots: &slots,
            names: &stale_names,
        };
        assert!(
            fast_binary_src_eval(&regs, &Captures::Empty, &[], proto, stale, meta).is_none(),
            "stale imported length argument must delegate to the slow path"
        );
    }

    #[test]
    fn local_readonly_method_fast_path_handles_shapes_and_delegates() {
        let protos = compile_protos(
            "function use_get(m, k) { return m.get(k) }\n             function use_find(s) { return s.find(\"l\") }\n             function use_len(xs) { return xs.length() }\n",
        );
        let find = |method: &str| {
            protos
                .iter()
                .find_map(|proto| {
                    proto
                        .methods
                        .iter()
                        .find(|meta| meta.method == method)
                        .map(|meta| (proto.as_ref(), meta))
                })
                .expect("method meta")
        };

        // Map get resolves deferred local keys; a missing operand or NaN key
        // delegates to the slow path for exact source-order diagnostics.
        let (proto, meta) = find("get");
        let m_slot = proto.local_names.iter().position(|name| name == "m").expect("m");
        let k_slot = proto.local_names.iter().position(|name| name == "k").expect("k");
        let mut regs: Vec<Option<Value>> = vec![None; proto.max_registers as usize];
        regs[m_slot] = Some(
            Value::map(vec![
                (Value::str("a"), Value::int(1)),
                (Value::str("b"), Value::int(2)),
            ])
            .expect("map"),
        );
        regs[k_slot] = Some(Value::str("a"));
        assert_eq!(
            fast_readonly_method_value(&regs, &Captures::Empty, &[], proto, FastImports::EMPTY, meta),
            Some(Value::int(1))
        );
        regs[k_slot] = Some(Value::str("missing"));
        assert_eq!(
            fast_readonly_method_value(&regs, &Captures::Empty, &[], proto, FastImports::EMPTY, meta),
            Some(Value::None)
        );
        regs[k_slot] = Some(Value::float(f64::NAN));
        assert_eq!(
            fast_readonly_method_value(&regs, &Captures::Empty, &[], proto, FastImports::EMPTY, meta),
            None
        );
        regs[k_slot] = None;
        assert_eq!(
            fast_readonly_method_value(&regs, &Captures::Empty, &[], proto, FastImports::EMPTY, meta),
            None
        );

        // String find uses scalar offsets for non-ASCII receivers and
        // delegates for non-string receivers.
        let (proto, meta) = find("find");
        let s_slot = proto.local_names.iter().position(|name| name == "s").expect("s");
        let mut regs: Vec<Option<Value>> = vec![None; proto.max_registers as usize];
        regs[s_slot] = Some(Value::str("héllo"));
        assert_eq!(
            fast_readonly_method_value(&regs, &Captures::Empty, &[], proto, FastImports::EMPTY, meta),
            Some(Value::int(2))
        );
        regs[s_slot] = Some(Value::int(1));
        assert_eq!(
            fast_readonly_method_value(&regs, &Captures::Empty, &[], proto, FastImports::EMPTY, meta),
            None
        );

        // Length covers list/bytes/map/string and delegates for other kinds.
        let (proto, meta) = find("length");
        let xs_slot = proto.local_names.iter().position(|name| name == "xs").expect("xs");
        let mut regs: Vec<Option<Value>> = vec![None; proto.max_registers as usize];
        let shapes = [
            (Value::list(vec![Value::int(1); 4]), 4),
            (Value::bytes(vec![0; 7]), 7),
            (
                Value::map(vec![
                    (Value::str("a"), Value::int(1)),
                    (Value::str("b"), Value::int(2)),
                ])
                .expect("map"),
                2,
            ),
            (Value::str("héllo"), 5),
        ];
        for (value, expected) in shapes {
            regs[xs_slot] = Some(value);
            assert_eq!(
                fast_readonly_method_value(&regs, &Captures::Empty, &[], proto, FastImports::EMPTY, meta),
                Some(Value::int(expected))
            );
        }
        regs[xs_slot] = Some(Value::int(9));
        assert_eq!(
            fast_readonly_method_value(&regs, &Captures::Empty, &[], proto, FastImports::EMPTY, meta),
            None
        );
        regs[xs_slot] = None;
        assert_eq!(
            fast_readonly_method_value(&regs, &Captures::Empty, &[], proto, FastImports::EMPTY, meta),
            None
        );
    }
}
