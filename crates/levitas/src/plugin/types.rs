//! Static type metadata for plugin exports and host types (SPEC 10.3, 10.6, 10.8).
//!
//! Declarations stay untyped (any) unless a type is supplied here.

use super::abi::*;

/// Static Levitas type used in plugin declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    None,
    Bool,
    Int,
    Float,
    String,
    Bytes,
    Error,
    Never,
    Any,
    List(Box<Type>),
    Map(Box<Type>, Box<Type>),
    Task(Box<Type>),
    Channel(Box<Type>),
    Cell(Box<Type>),
    Iterator(Box<Type>),
    Optional(Box<Type>),
    /// Host type declared by this plugin module.
    Host(String),
    Function(Box<FnType>),
}

impl Type {
    pub fn list(item: Type) -> Type {
        Type::List(Box::new(item))
    }
    pub fn map(key: Type, value: Type) -> Type {
        Type::Map(Box::new(key), Box::new(value))
    }
    pub fn task(item: Type) -> Type {
        Type::Task(Box::new(item))
    }
    pub fn channel(item: Type) -> Type {
        Type::Channel(Box::new(item))
    }
    pub fn cell(item: Type) -> Type {
        Type::Cell(Box::new(item))
    }
    pub fn iterator(item: Type) -> Type {
        Type::Iterator(Box::new(item))
    }
    pub fn optional(item: Type) -> Type {
        Type::Optional(Box::new(item))
    }
    pub fn host(name: impl Into<String>) -> Type {
        Type::Host(name.into())
    }
    pub fn function(params: Vec<FnParam>, ret: Type) -> Type {
        Type::Function(Box::new(FnType {
            params,
            ret,
            is_async: false,
            variadic: None,
            allow_keywords: true,
        }))
    }
    pub fn async_function(params: Vec<FnParam>, ret: Type) -> Type {
        Type::Function(Box::new(FnType {
            params,
            ret,
            is_async: true,
            variadic: None,
            allow_keywords: true,
        }))
    }
}

/// Convenience type constructors and constants.
pub mod ty {
    use super::{FnParam, Type};

    pub const NONE: Type = Type::None;
    pub const BOOL: Type = Type::Bool;
    pub const INT: Type = Type::Int;
    pub const FLOAT: Type = Type::Float;
    pub const STRING: Type = Type::String;
    pub const BYTES: Type = Type::Bytes;
    pub const ERROR: Type = Type::Error;
    pub const NEVER: Type = Type::Never;
    pub const ANY: Type = Type::Any;

    pub fn none() -> Type { Type::None }
    pub fn bool() -> Type { Type::Bool }
    pub fn int() -> Type { Type::Int }
    pub fn float() -> Type { Type::Float }
    pub fn string() -> Type { Type::String }
    pub fn bytes() -> Type { Type::Bytes }
    pub fn error() -> Type { Type::Error }
    pub fn never() -> Type { Type::Never }
    pub fn any() -> Type { Type::Any }
    pub fn list(item: Type) -> Type { Type::list(item) }
    pub fn map(key: Type, value: Type) -> Type { Type::map(key, value) }
    pub fn task(item: Type) -> Type { Type::task(item) }
    pub fn channel(item: Type) -> Type { Type::channel(item) }
    pub fn cell(item: Type) -> Type { Type::cell(item) }
    pub fn iterator(item: Type) -> Type { Type::iterator(item) }
    pub fn optional(item: Type) -> Type { Type::optional(item) }
    pub fn host(name: impl Into<String>) -> Type { Type::host(name) }
    pub fn function(params: Vec<FnParam>, ret: Type) -> Type { Type::function(params, ret) }
    pub fn async_function(params: Vec<FnParam>, ret: Type) -> Type {
        Type::async_function(params, ret)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnParam {
    pub ty: Type,
    pub optional: bool,
}

impl FnParam {
    pub fn required(ty: Type) -> Self {
        FnParam { ty, optional: false }
    }
    pub fn optional(ty: Type) -> Self {
        FnParam { ty, optional: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnType {
    pub params: Vec<FnParam>,
    pub ret: Type,
    pub is_async: bool,
    pub variadic: Option<Type>,
    pub allow_keywords: bool,
}

/// Checked positional signature for a plugin export or host method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallableSig {
    pub params: Vec<Type>,
    pub variadic: Option<Type>,
    pub ret: Type,
}

impl CallableSig {
    pub fn new(params: impl IntoIterator<Item = Type>, ret: Type) -> Self {
        CallableSig {
            params: params.into_iter().collect(),
            variadic: None,
            ret,
        }
    }
    pub fn variadic(variadic: Type, ret: Type) -> Self {
        CallableSig {
            params: Vec::new(),
            variadic: Some(variadic),
            ret,
        }
    }
}

/// Build a fixed-arity callable signature.
pub fn sig(params: impl IntoIterator<Item = Type>, ret: Type) -> CallableSig {
    CallableSig::new(params, ret)
}

/// Build a variadic callable signature.
pub fn variadic_sig(variadic: Type, ret: Type) -> CallableSig {
    CallableSig::variadic(variadic, ret)
}

fn leak(desc: LvTypeDesc) -> *const LvTypeDesc {
    Box::leak(Box::new(desc)) as *const LvTypeDesc
}

fn encode_type_desc(ty: &Type) -> LvTypeDesc {
    match ty {
        Type::None => LvTypeDesc::leaf(LV_TYPE_NONE),
        Type::Bool => LvTypeDesc::leaf(LV_TYPE_BOOL),
        Type::Int => LvTypeDesc::leaf(LV_TYPE_INT),
        Type::Float => LvTypeDesc::leaf(LV_TYPE_FLOAT),
        Type::String => LvTypeDesc::leaf(LV_TYPE_STRING),
        Type::Bytes => LvTypeDesc::leaf(LV_TYPE_BYTES),
        Type::Error => LvTypeDesc::leaf(LV_TYPE_ERROR),
        Type::Never => LvTypeDesc::leaf(LV_TYPE_NEVER),
        Type::Any => LvTypeDesc::leaf(LV_TYPE_ANY),
        Type::List(inner) => {
            let mut desc = LvTypeDesc::leaf(LV_TYPE_LIST);
            desc.elem = encode_type(inner);
            desc
        }
        Type::Map(key, value) => {
            let mut desc = LvTypeDesc::leaf(LV_TYPE_MAP);
            desc.key = encode_type(key);
            desc.value = encode_type(value);
            desc
        }
        Type::Task(inner) => {
            let mut desc = LvTypeDesc::leaf(LV_TYPE_TASK);
            desc.elem = encode_type(inner);
            desc
        }
        Type::Channel(inner) => {
            let mut desc = LvTypeDesc::leaf(LV_TYPE_CHANNEL);
            desc.elem = encode_type(inner);
            desc
        }
        Type::Cell(inner) => {
            let mut desc = LvTypeDesc::leaf(LV_TYPE_CELL);
            desc.elem = encode_type(inner);
            desc
        }
        Type::Iterator(inner) => {
            let mut desc = LvTypeDesc::leaf(LV_TYPE_ITERATOR);
            desc.elem = encode_type(inner);
            desc
        }
        Type::Optional(inner) => {
            let mut desc = LvTypeDesc::leaf(LV_TYPE_OPTIONAL);
            desc.elem = encode_type(inner);
            desc
        }
        Type::Host(name) => {
            let mut desc = LvTypeDesc::leaf(LV_TYPE_HOST);
            if !name.is_empty() {
                let bytes = Box::leak(name.clone().into_bytes().into_boxed_slice());
                desc.name_ptr = bytes.as_ptr();
                desc.name_len = bytes.len();
            }
            desc
        }
        Type::Function(f) => {
            let mut desc = LvTypeDesc::leaf(LV_TYPE_FUNCTION);
            let mut flags = 0u32;
            if f.is_async {
                flags |= LV_TYPE_FLAG_ASYNC;
            }
            if f.allow_keywords {
                flags |= LV_TYPE_FLAG_ALLOW_KEYWORDS;
            }
            desc.flags = flags;
            if !f.params.is_empty() {
                let encoded: Vec<LvTypeDesc> = f
                    .params
                    .iter()
                    .map(|p| encode_type_desc(&p.ty))
                    .collect();
                let required = f.params.iter().take_while(|p| !p.optional).count();
                let leaked = Box::leak(encoded.into_boxed_slice());
                desc.params = leaked.as_ptr();
                desc.params_len = leaked.len();
                desc.required = required;
            }
            if let Some(variadic) = &f.variadic {
                desc.variadic = encode_type(variadic);
            }
            desc.ret = encode_type(&f.ret);
            desc
        }
    }
}

fn encode_type(ty: &Type) -> *const LvTypeDesc {
    leak(encode_type_desc(ty))
}

fn encode_callable(sig: &CallableSig) -> *const LvTypeDesc {
    let mut desc = LvTypeDesc::leaf(LV_TYPE_FUNCTION);
    if !sig.params.is_empty() {
        let encoded: Vec<LvTypeDesc> = sig.params.iter().map(encode_type_desc).collect();
        let required = encoded.len();
        let leaked = Box::leak(encoded.into_boxed_slice());
        desc.params = leaked.as_ptr();
        desc.params_len = leaked.len();
        desc.required = required;
    }
    if let Some(variadic) = &sig.variadic {
        desc.variadic = encode_type(variadic);
    }
    desc.ret = encode_type(&sig.ret);
    leak(desc)
}

pub(crate) fn encode_callable_ptr(sig: &CallableSig) -> *const LvTypeDesc {
    encode_callable(sig)
}

pub(crate) fn encode_type_ptr(ty: &Type) -> *const LvTypeDesc {
    encode_type(ty)
}

/// Hidden helper used by export_module! for function signatures.
#[doc(hidden)]
pub fn __encode_callable_opt(sig: Option<CallableSig>) -> *const LvTypeDesc {
    match sig {
        Some(sig) => encode_callable(&sig),
        None => std::ptr::null(),
    }
}

/// Hidden helper used by export_module! for constant types.
#[doc(hidden)]
pub fn __encode_type_opt(ty: Option<Type>) -> *const LvTypeDesc {
    match ty {
        Some(ty) => encode_type(&ty),
        None => std::ptr::null(),
    }
}
