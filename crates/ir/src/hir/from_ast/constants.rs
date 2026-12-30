//! Constant interning, classification, and static path helpers for HIR lowering.

use super::*;

// ---------------------------------------------------------------------------
// Constant pool helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum ConstKey {
    None,
    Bool(bool),
    Int(i64),
    Float(u64),
    Str(String),
    Bytes(Vec<u8>),
    Builtin(String),
    List(Vec<ConstKey>),
    Map(Vec<(ConstKey, ConstKey)>),
    Ptr(&'static str, usize),
}

pub(super) fn const_key(value: &Value) -> ConstKey {
    match value {
        Value::None => ConstKey::None,
        Value::Bool(value) => ConstKey::Bool(*value),
        Value::Number(Number::Int(value)) => ConstKey::Int(*value),
        Value::Number(Number::Float(value)) => ConstKey::Float(value.to_bits()),
        Value::Str(value) => ConstKey::Str(value.as_str().to_string()),
        Value::Bytes(value) => ConstKey::Bytes(value.as_ref().clone()),
        Value::Builtin(name) => ConstKey::Builtin(name.clone()),
        Value::BuiltinRef(name) => ConstKey::Builtin((*name).to_string()),
        Value::List(items) => ConstKey::List(items.iter().map(const_key).collect()),
        Value::Map(map) => ConstKey::Map(
            map.pairs()
                .iter()
                .map(|(key, value)| (const_key(key), const_key(value)))
                .collect(),
        ),
        Value::VmFunction(value) => ConstKey::Ptr("vm_function", Rc::as_ptr(value) as usize),
        Value::NativeFunction(value) => {
            ConstKey::Ptr("native_function", Rc::as_ptr(value) as usize)
        }
        Value::Host(value) => ConstKey::Ptr("host", Rc::as_ptr(value) as usize),
        Value::EnumType(value) => ConstKey::Ptr("enum_type", Rc::as_ptr(value) as usize),
        Value::RecordType(value) => ConstKey::Ptr("record_type", Rc::as_ptr(value) as usize),
        Value::HostType(value) => ConstKey::Ptr("host_type", Rc::as_ptr(value) as usize),
        Value::Record(value) => ConstKey::Ptr("record", Rc::as_ptr(value) as usize),
        Value::EnumValue(value) => ConstKey::Ptr("enum_value", Rc::as_ptr(value) as usize),
        Value::Module(value) => ConstKey::Ptr("module", Rc::as_ptr(value) as usize),
        Value::Error(value) => ConstKey::Ptr("error", Rc::as_ptr(value) as usize),
        Value::Cell(value) => ConstKey::Ptr("cell", Rc::as_ptr(value) as usize),
        Value::Task(value) => ConstKey::Ptr("task", Rc::as_ptr(value) as usize),
        Value::Channel(value) => ConstKey::Ptr("channel", Rc::as_ptr(value) as usize),
    }
}

pub(super) fn same_constant(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(Number::Int(a)), Value::Number(Number::Int(b))) => a == b,
        (Value::Number(Number::Float(a)), Value::Number(Number::Float(b))) => {
            a.to_bits() == b.to_bits()
        }
        (Value::Number(_), Value::Number(_)) => false,
        (Value::List(a), Value::List(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| same_constant(a, b))
        }
        (Value::Map(a), Value::Map(b)) => {
            a.len() == b.len()
                && a.pairs()
                    .iter()
                    .zip(b.pairs().iter())
                    .all(|((ak, av), (bk, bv))| same_constant(ak, bk) && same_constant(av, bv))
        }
        (Value::Builtin(a), Value::Builtin(b)) => a == b,
        (Value::BuiltinRef(a), Value::BuiltinRef(b)) => a == b,
        (Value::Builtin(a), Value::BuiltinRef(b)) | (Value::BuiltinRef(b), Value::Builtin(a)) => {
            a.as_str() == *b
        }
        _ => left == right,
    }
}

pub(super) fn constant_class(value: &Value) -> ValueClass {
    match value {
        Value::None
        | Value::Bool(_)
        | Value::Number(_)
        | Value::Builtin(_)
        | Value::BuiltinRef(_)
        | Value::EnumType(_)
        | Value::RecordType(_)
        | Value::HostType(_) => ValueClass::Scalar,
        Value::Cell(_) | Value::Task(_) | Value::Channel(_) | Value::Host(_) => {
            ValueClass::SharedHandle
        }
        Value::Str(_)
        | Value::Bytes(_)
        | Value::List(_)
        | Value::Map(_)
        | Value::VmFunction(_)
        | Value::NativeFunction(_)
        | Value::EnumValue(_)
        | Value::Module(_)
        | Value::Record(_)
        | Value::Error(_) => ValueClass::Owned,
    }
}

pub(super) fn join_class(left: ValueClass, right: ValueClass) -> ValueClass {
    if left == ValueClass::SharedHandle || right == ValueClass::SharedHandle {
        ValueClass::SharedHandle
    } else if left == ValueClass::Unknown || right == ValueClass::Unknown {
        ValueClass::Unknown
    } else if left == ValueClass::Owned || right == ValueClass::Owned {
        ValueClass::Owned
    } else {
        ValueClass::Scalar
    }
}

pub(super) fn strip_parens(mut expr: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &expr.kind {
        expr = inner;
    }
    expr
}

pub(super) enum RawSeg<'a> {
    Index(&'a Expr),
    Key(&'a str),
}

pub(super) fn collect_dotted_path<'a>(expr: &'a Expr, out: &mut Vec<&'a str>) -> bool {
    match &expr.kind {
        ExprKind::Paren(inner) => collect_dotted_path(inner, out),
        ExprKind::Var(name) => {
            out.push(name.as_str());
            true
        }
        ExprKind::Get(object, name) => {
            if !collect_dotted_path(object, out) {
                return false;
            }
            out.push(name.as_str());
            true
        }
        _ => false,
    }
}

pub(super) fn decompose_place_target(expr: &Expr) -> Option<(String, Vec<RawSeg<'_>>)> {
    let mut raw = Vec::new();
    let mut current = expr;
    let root = loop {
        match &current.kind {
            ExprKind::Var(name) => break name.clone(),
            ExprKind::Index(object, index) => {
                raw.push(RawSeg::Index(index));
                current = object;
            }
            ExprKind::Get(object, name) => {
                raw.push(RawSeg::Key(name));
                current = object;
            }
            _ => return None,
        }
    };
    raw.reverse();
    Some((root, raw))
}

pub(super) fn const_eval_scalar(expr: &Expr) -> Option<Value> {
    fn scalar_ok(value: &Value) -> bool {
        matches!(
            value,
            Value::Number(_) | Value::Bool(_) | Value::None | Value::Str(_) | Value::Bytes(_)
        )
    }
    match &expr.kind {
        ExprKind::NoneLit => Some(Value::None),
        ExprKind::BoolLit(value) => Some(Value::Bool(*value)),
        ExprKind::NumberLit(value) => Some(Value::Number(*value)),
        ExprKind::StrLit(value) => Some(Value::str(value)),
        ExprKind::BytesLit(value) => Some(Value::bytes(value.clone())),
        ExprKind::Paren(inner) => const_eval_scalar(inner),
        ExprKind::Unary(op, operand) if !matches!(op, UnaryOp::Await) => {
            let value = const_eval_scalar(operand)?;
            if !scalar_ok(&value) {
                return None;
            }
            apply_unary(*op, &value, expr.line).ok()
        }
        ExprKind::Binary(op, left, right) if !matches!(op, BinaryOp::And | BinaryOp::Or) => {
            let left = const_eval_scalar(left)?;
            let right = const_eval_scalar(right)?;
            if !scalar_ok(&left) || !scalar_ok(&right) {
                return None;
            }
            apply_binary(*op, &left, &right, expr.line).ok()
        }
        _ => None,
    }
}

pub(super) fn method_is_place_mutating(method: &str) -> bool {
    MethodId::from_name(method)
        .flags()
        .contains(MethodFlags::MUTATING_NAME)
}

// ---------------------------------------------------------------------------
// Function lowering
