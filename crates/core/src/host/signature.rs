//! Static type metadata for native and dynamic-plugin declarations
//! (SPEC 10.3, 10.6, 10.8).
//!
//! Runtime values stay dynamic (Value); these descriptors only describe the
//! checked interface a native module, host type, or plugin exports to the
//! compile gate. Untyped declarations omit the metadata and surface as any.

use super::{Arity, MAX_ARITY};

/// True when `name` is one of the built-in host value types exposed
/// unqualified by the language (`file`, `process`, `process_input`,
/// `process_output`; SPEC §10.3, §10.5). Nominal host types declared by
/// native modules and dynamic plugins may not reuse these names: a moduleless
/// [`NativeType::Host`] reference would otherwise be ambiguous between the
/// declaring module's host type and the built-in host type.
pub fn is_builtin_host_type_name(name: &str) -> bool {
    matches!(name, "file" | "process" | "process_input" | "process_output")
}

/// Static type of a native/plugin export, host method parameter/result,
/// property, iterator item, or callback parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeType {
    None,
    Bool,
    Int,
    Float,
    String,
    Bytes,
    Error,
    Never,
    Any,
    List(Box<NativeType>),
    Map(Box<NativeType>, Box<NativeType>),
    Task(Box<NativeType>),
    Channel(Box<NativeType>),
    Cell(Box<NativeType>),
    Iterator(Box<NativeType>),
    Optional(Box<NativeType>),
    /// Nominal host value type. A missing module resolves to the declaring
    /// module's host type when present, otherwise to a built-in host type.
    Host {
        module: Option<String>,
        name: String,
    },
    Function(Box<NativeFunctionType>),
}

impl NativeType {
    pub fn list(inner: NativeType) -> Self {
        NativeType::List(Box::new(inner))
    }
    pub fn map(key: NativeType, value: NativeType) -> Self {
        NativeType::Map(Box::new(key), Box::new(value))
    }
    pub fn task(inner: NativeType) -> Self {
        NativeType::Task(Box::new(inner))
    }
    pub fn channel(inner: NativeType) -> Self {
        NativeType::Channel(Box::new(inner))
    }
    pub fn cell(inner: NativeType) -> Self {
        NativeType::Cell(Box::new(inner))
    }
    pub fn iterator(inner: NativeType) -> Self {
        NativeType::Iterator(Box::new(inner))
    }
    pub fn optional(inner: NativeType) -> Self {
        NativeType::Optional(Box::new(inner))
    }
    pub fn host(name: impl Into<String>) -> Self {
        NativeType::Host { module: None, name: name.into() }
    }
    pub fn host_in_module(module: impl Into<String>, name: impl Into<String>) -> Self {
        NativeType::Host { module: Some(module.into()), name: name.into() }
    }
    pub fn function(sig: NativeFunctionType) -> Self {
        NativeType::Function(Box::new(sig))
    }

    pub fn validate(&self) -> Result<(), String> {
        self.validate_depth(0)
    }

    fn validate_depth(&self, depth: usize) -> Result<(), String> {
        if depth > 64 {
            return Err("native type nesting is too deep".to_string());
        }
        match self {
            NativeType::Host { module, name } => {
                if name.is_empty() {
                    return Err("host type reference has an empty name".to_string());
                }
                if let Some(module) = module {
                    if module.is_empty() {
                        return Err(format!("host type '{}' has an empty defining module", name));
                    }
                }
                Ok(())
            }
            NativeType::List(t)
            | NativeType::Task(t)
            | NativeType::Channel(t)
            | NativeType::Cell(t)
            | NativeType::Iterator(t)
            | NativeType::Optional(t) => t.validate_depth(depth + 1),
            NativeType::Map(k, v) => {
                k.validate_depth(depth + 1)?;
                v.validate_depth(depth + 1)
            }
            NativeType::Function(sig) => sig.validate_depth(depth + 1),
            _ => Ok(()),
        }
    }
}

/// One parameter of a function type used as a callback value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeParam {
    pub name: Option<String>,
    pub ty: NativeType,
    pub optional: bool,
}

impl NativeParam {
    pub fn new(ty: NativeType) -> Self {
        NativeParam { name: None, ty, optional: false }
    }
    pub fn optional(ty: NativeType) -> Self {
        NativeParam { name: None, ty, optional: true }
    }
    pub fn named(name: impl Into<String>, ty: NativeType) -> Self {
        NativeParam { name: Some(name.into()), ty, optional: false }
    }
}

/// Variadic tail of a function type used as a callback value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeVariadic {
    pub name: Option<String>,
    pub ty: NativeType,
    pub min: usize,
}

impl NativeVariadic {
    pub fn new(ty: NativeType) -> Self {
        NativeVariadic { name: None, ty, min: 0 }
    }
    pub fn with_min(ty: NativeType, min: usize) -> Self {
        NativeVariadic { name: None, ty, min }
    }
}

/// Full callable type (used for callback values passed across the host/plugin
/// boundary). Module exports and host methods use the lighter
/// NativeCallableSig plus their existing arity metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFunctionType {
    pub params: Vec<NativeParam>,
    pub ret: NativeType,
    pub is_async: bool,
    pub variadic: Option<NativeVariadic>,
    pub allow_keywords: bool,
}

impl NativeFunctionType {
    pub fn new(params: Vec<NativeParam>, ret: NativeType) -> Self {
        NativeFunctionType {
            params,
            ret,
            is_async: false,
            variadic: None,
            allow_keywords: true,
        }
    }
    pub fn positional(params: Vec<NativeParam>, ret: NativeType) -> Self {
        let mut sig = Self::new(params, ret);
        sig.allow_keywords = false;
        sig
    }
    pub fn with_async(mut self, is_async: bool) -> Self {
        self.is_async = is_async;
        self
    }
    pub fn with_variadic(mut self, variadic: NativeVariadic) -> Self {
        self.variadic = Some(variadic);
        self
    }
    pub fn validate(&self) -> Result<(), String> {
        self.validate_depth(0)
    }
    fn validate_depth(&self, depth: usize) -> Result<(), String> {
        if depth > 64 {
            return Err("native type nesting is too deep".to_string());
        }
        for param in &self.params {
            param.ty.validate_depth(depth + 1)?;
        }
        if let Some(variadic) = &self.variadic {
            if variadic.min > MAX_ARITY {
                return Err(format!(
                    "variadic minimum {} exceeds maximum supported arity {}",
                    variadic.min, MAX_ARITY
                ));
            }
            variadic.ty.validate_depth(depth + 1)?;
        }
        self.ret.validate_depth(depth + 1)
    }
}

/// Checked positional signature for a native export or host method. Arity
/// metadata on the export/method remains authoritative for required/optional
/// counts and variadic bounds; validate_for_arity checks the two agree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCallableSig {
    /// Fixed parameter types in positional order (for bounded arities this
    /// matches the arity maximum / declared parameter-name count).
    pub params: Vec<NativeType>,
    /// Variadic element type for unbounded arities (Range(min, None) / Any).
    pub variadic: Option<NativeType>,
    /// Result type (for async callables this is the awaited value type; the
    /// call itself yields task<ret>).
    pub ret: NativeType,
}

impl NativeCallableSig {
    pub fn new(params: impl IntoIterator<Item = NativeType>, ret: NativeType) -> Self {
        NativeCallableSig {
            params: params.into_iter().collect(),
            variadic: None,
            ret,
        }
    }
    pub fn variadic(variadic: NativeType, ret: NativeType) -> Self {
        NativeCallableSig {
            params: Vec::new(),
            variadic: Some(variadic),
            ret,
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.variadic.is_some() && !self.params.is_empty() {
            return Err(
                "typed signature cannot declare both fixed parameter types and a variadic type"
                    .to_string(),
            );
        }
        for param in &self.params {
            param.validate()?;
        }
        if let Some(variadic) = &self.variadic {
            variadic.validate()?;
        }
        self.ret.validate()
    }
    /// Check that arity is valid and the signature shape matches it.
    pub fn validate_for_arity(&self, arity: Arity) -> Result<(), String> {
        arity.validate().map_err(|e| e.message().to_string())?;
        self.validate()?;
        match arity {
            Arity::Exact(n) => {
                if self.variadic.is_some() || self.params.len() != n {
                    return Err(format!(
                        "typed signature must declare {} parameter type(s) for arity {}",
                        n,
                        arity.describe()
                    ));
                }
            }
            Arity::Range(_, Some(max)) => {
                if self.variadic.is_some() || self.params.len() != max {
                    return Err(format!(
                        "typed signature must declare {} parameter type(s) for arity {}",
                        max,
                        arity.describe()
                    ));
                }
            }
            Arity::Range(_, None) | Arity::Any => {
                if self.variadic.is_none() || !self.params.is_empty() {
                    return Err(format!(
                        "typed signature must declare a variadic type for arity {}",
                        arity.describe()
                    ));
                }
            }
        }
        Ok(())
    }
}
