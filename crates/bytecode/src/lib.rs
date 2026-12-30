//! Immutable core bytecode objects, schema, codec, verifier, and disassembler
//! (SPEC §13.4, IR.md). Every executable instruction word belongs to the
//! 73-op core ISA (72 semantic operations plus the `WIDE` encoding escape).

pub mod compile;
pub mod core;
pub mod disasm;

pub use levitas_lir::core_isa;

pub use levitas_core::ops::{MethodFlags, MethodId};

/// Sentinel import slot used when a compile-time slot map is absent; the
/// runtime resolves the binding by its name descriptor instead.
pub const IMPORT_SLOT_NONE: u16 = u16::MAX;

/// Send mirror of one compiled core proto constant (SPEC 10.7 program
/// sharing): compiled constants are simple literals, recursively all-literal
/// list/map containers, builtin references, and record/enum type declarations,
/// so a child isolate can rebuild its own local Rc-based Value constants from
/// this plain data on its thread, preserving proto ids and per-constant type
/// identity. Lists keep element order and maps keep pair order (insertion
/// order and first-key subtype are observable).
#[derive(Debug, Clone)]
pub enum SharedConstant {
    None,
    Bool(bool),
    Number(levitas_core::Number),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<SharedConstant>),
    Map(Vec<(SharedConstant, SharedConstant)>),
    BuiltinRef(&'static str),
    Builtin(String),
    RecordType { decl_id: String, name: String, fields: Vec<String> },
    EnumType { decl_id: String, name: String, variants: Vec<levitas_core::value::EnumVariantVal> },
}

impl SharedConstant {
    pub fn from_value(value: &levitas_core::value::Value) -> Self {
        use levitas_core::value::{EnumVariantVal, Value};
        match value {
            Value::None => SharedConstant::None,
            Value::Bool(b) => SharedConstant::Bool(*b),
            Value::Number(n) => SharedConstant::Number(*n),
            Value::Str(s) => SharedConstant::Str((**s).to_owned()),
            Value::Bytes(b) => SharedConstant::Bytes((**b).clone()),
            Value::List(items) => {
                SharedConstant::List(items.iter().map(Self::from_value).collect())
            }
            Value::Map(map) => SharedConstant::Map(
                map.pairs()
                    .iter()
                    .map(|(k, v)| (Self::from_value(k), Self::from_value(v)))
                    .collect(),
            ),
            Value::BuiltinRef(s) => SharedConstant::BuiltinRef(s),
            Value::Builtin(s) => SharedConstant::Builtin(s.clone()),
            Value::RecordType(t) => SharedConstant::RecordType {
                decl_id: t.decl_id().to_string(),
                name: t.name().to_string(),
                fields: t.fields().to_vec(),
            },
            Value::EnumType(t) => SharedConstant::EnumType {
                decl_id: t.decl_id().to_string(),
                name: t.name().to_string(),
                variants: t
                    .variants()
                    .iter()
                    .map(|v| EnumVariantVal::new(v.name(), v.fields().to_vec()))
                    .collect(),
            },
            other => panic!("unsupported constant in compiled prototype: {}", other.repr()),
        }
    }

    pub fn to_value(&self) -> levitas_core::value::Value {
        use levitas_core::value::{EnumVariantVal, MapVal, Value};
        use std::rc::Rc;
        match self {
            SharedConstant::None => Value::None,
            SharedConstant::Bool(b) => Value::Bool(*b),
            SharedConstant::Number(n) => Value::Number(*n),
            SharedConstant::Str(s) => Value::str(s),
            SharedConstant::Bytes(b) => Value::Bytes(Rc::new(b.clone())),
            SharedConstant::List(items) => Value::list(items.iter().map(Self::to_value).collect()),
            SharedConstant::Map(pairs) => Value::Map(Rc::new(MapVal::new(
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_value(), v.to_value()))
                    .collect(),
            ))),
            SharedConstant::BuiltinRef(s) => Value::BuiltinRef(s),
            SharedConstant::Builtin(s) => Value::Builtin(s.clone()),
            SharedConstant::RecordType { decl_id, name, fields } => Value::RecordType(
                levitas_core::value::canonical_record_type_with_id(decl_id, name, fields),
            ),
            SharedConstant::EnumType { decl_id, name, variants } => Value::EnumType(
                levitas_core::value::canonical_enum_type_with_id(
                    decl_id,
                    name,
                    &variants
                        .iter()
                        .map(|v| EnumVariantVal::new(v.name(), v.fields().to_vec()))
                        .collect::<Vec<_>>(),
                ),
            ),
        }
    }
}
