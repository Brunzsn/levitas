use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

/// Compiler-known generic constraints (SPEC §4.13.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Constraints(u8);

impl Constraints {
    pub const NONE: Self = Self(0);
    pub const EQ: Self = Self(1 << 0);
    pub const ORD: Self = Self(1 << 1);
    pub const KEY: Self = Self(1 << 2);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn names(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.contains(Self::EQ) {
            out.push("Eq");
        }
        if self.contains(Self::ORD) {
            out.push("Ord");
        }
        if self.contains(Self::KEY) {
            out.push("Key");
        }
        out
    }

    pub fn describe(self) -> String {
        self.names().join(" + ")
    }
}

/// One declared generic parameter (record/enum/function/overload candidate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeParamDef {
    pub id: u32,
    pub name: String,
    pub constraints: Constraints,
}

/// A declared or constructed field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    pub name: String,
    pub ty: Ty,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordDecl {
    pub id: u32,
    pub name: String,
    pub type_params: Vec<TypeParamDef>,
    pub fields: Vec<FieldDef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantDef {
    pub name: String,
    pub fields: Vec<FieldDef>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDecl {
    pub id: u32,
    pub name: String,
    pub type_params: Vec<TypeParamDef>,
    pub variants: Vec<VariantDef>,
}

/// One declared parameter in a function type. `name` is `Some` for user and
/// named native signatures; catalog higher-order callback parameters may be
/// unnamed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamSig {
    pub name: Option<String>,
    pub ty: Ty,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariadicParam {
    pub name: Option<String>,
    pub ty: Ty,
    /// Minimum number of variadic arguments that must be supplied.
    pub min: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncType {
    pub params: Vec<ParamSig>,
    pub ret: Ty,
    pub is_async: bool,
    pub variadic: Option<VariadicParam>,
    /// User/named native functions accept keyword arguments; builtins and
    /// methods are positional-only.
    pub allow_keywords: bool,
    /// Display/diagnostic name for the callable.
    pub name: Option<String>,
}

impl FuncType {
    pub fn simple(params: Vec<ParamSig>, ret: Ty) -> Self {
        FuncType {
            params,
            ret,
            is_async: false,
            variadic: None,
            allow_keywords: true,
            name: None,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn positional_only(mut self) -> Self {
        self.allow_keywords = false;
        self
    }

    pub fn async_fn(mut self) -> Self {
        self.is_async = true;
        self
    }

    pub fn required_count(&self) -> usize {
        self.params.iter().filter(|p| !p.optional).count()
    }
}

/// Compiler-known special call shapes (SPEC §6.7, §10.5, §10.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialFn {
    TaskScope,
    TaskShield,
    IsolateSpawn,
    Builtin(BuiltinKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinKind {
    Print,
    Length,
    Type,
    String,
    Bytes,
    Integer,
    Float,
    Boolean,
    Enumerate,
    Range,
    Input,
    Args,
    Now,
    Abs,
    Min,
    Max,
    Exit,
}

impl BuiltinKind {
    pub fn name(self) -> &'static str {
        match self {
            BuiltinKind::Print => "print",
            BuiltinKind::Length => "length",
            BuiltinKind::Type => "type",
            BuiltinKind::String => "string",
            BuiltinKind::Bytes => "bytes",
            BuiltinKind::Integer => "integer",
            BuiltinKind::Float => "float",
            BuiltinKind::Boolean => "boolean",
            BuiltinKind::Enumerate => "enumerate",
            BuiltinKind::Range => "range",
            BuiltinKind::Input => "input",
            BuiltinKind::Args => "args",
            BuiltinKind::Now => "now",
            BuiltinKind::Abs => "abs",
            BuiltinKind::Min => "min",
            BuiltinKind::Max => "max",
            BuiltinKind::Exit => "exit",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "print" => BuiltinKind::Print,
            "length" => BuiltinKind::Length,
            "type" => BuiltinKind::Type,
            "string" => BuiltinKind::String,
            "bytes" => BuiltinKind::Bytes,
            "integer" => BuiltinKind::Integer,
            "float" => BuiltinKind::Float,
            "boolean" => BuiltinKind::Boolean,
            "enumerate" => BuiltinKind::Enumerate,
            "range" => BuiltinKind::Range,
            "input" => BuiltinKind::Input,
            "args" => BuiltinKind::Args,
            "now" => BuiltinKind::Now,
            "abs" => BuiltinKind::Abs,
            "min" => BuiltinKind::Min,
            "max" => BuiltinKind::Max,
            "exit" => BuiltinKind::Exit,
            _ => return None,
        })
    }
}

/// A generic function (source declaration, bundled native export, or builtin
/// generic function). Calls instantiate fresh constrained type variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericFnInfo {
    pub id: u32,
    pub name: String,
    pub type_params: Vec<TypeParamDef>,
    pub sig: FuncType,
    pub special: Option<SpecialFn>,
}

/// One candidate signature in an overload set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverloadCandidate {
    pub type_params: Vec<TypeParamDef>,
    pub sig: FuncType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverloadFn {
    pub id: u32,
    pub name: String,
    pub candidates: Vec<OverloadCandidate>,
    pub special: Option<SpecialFn>,
}

/// Named host value types (SPEC §10.3, §10.5): the built-in host types
/// plus nominal host types declared by dynamic plugin descriptors.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HostKind {
    File,
    Process,
    ProcessInput,
    ProcessOutput,
    Plugin { module: String, name: String },
}

impl HostKind {
    pub fn name(&self) -> &str {
        match self {
            HostKind::File => "file",
            HostKind::Process => "process",
            HostKind::ProcessInput => "process_input",
            HostKind::ProcessOutput => "process_output",
            HostKind::Plugin { name, .. } => name.as_str(),
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "file" => HostKind::File,
            "process" => HostKind::Process,
            "process_input" => HostKind::ProcessInput,
            "process_output" => HostKind::ProcessOutput,
            _ => return None,
        })
    }

    pub fn key(&self) -> String {
        match self {
            HostKind::Plugin { module, name } => format!("{}.{}", module, name),
            other => other.name().to_string(),
        }
    }
}

/// Arity of a plugin-declared host method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostMethodArity {
    Exact(usize),
    Range(usize, Option<usize>),
    Any,
}

impl HostMethodArity {
    pub fn allows(&self, count: usize) -> bool {
        match self {
            HostMethodArity::Exact(n) => count == *n,
            HostMethodArity::Range(min, Some(max)) => count >= *min && count <= *max,
            HostMethodArity::Range(min, None) => count >= *min,
            HostMethodArity::Any => true,
        }
    }
    pub fn describe(&self) -> String {
        match self {
            HostMethodArity::Exact(n) => n.to_string(),
            HostMethodArity::Range(min, Some(max)) => format!("{}..{}", min, max),
            HostMethodArity::Range(min, None) => format!("at least {}", min),
            HostMethodArity::Any => "any number of".to_string(),
        }
    }
}

/// One method signature of a plugin-declared or embedder-registered host
/// type. Host methods act through the shared handle (SPEC §7.1), so mutating
/// methods need no place-mutation distinction in the static type. Untyped
/// declarations leave `sig` as `None` and cross the boundary as `any`; typed
/// native/plugin/embedder declarations supply checked parameter/return types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostMethodDecl {
    pub name: String,
    pub arity: HostMethodArity,
    pub is_async: bool,
    /// Optional statically typed method signature. When present, call
    /// arguments and the result are checked against it instead of `any`.
    pub sig: Option<FuncType>,
}

/// Static descriptor for one plugin-declared or embedder-registered host type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTypeDecl {
    pub module: String,
    pub name: String,
    pub methods: Vec<HostMethodDecl>,
    pub properties: Vec<String>,
    /// Checked property types for trusted native/embedder signatures. Any
    /// property listed in `properties` but absent here remains `any`.
    pub property_types: BTreeMap<String, Ty>,
    pub is_iterator: bool,
    /// Checked iterator element type for iterator host types (None = any).
    pub iterator_item: Option<Ty>,
    /// Protocol close hook is available (runtime `.close()` on this host type).
    pub has_close: bool,
}

/// Static type of an expression/value (SPEC §4.13). Types are erased before
/// bytecode; this representation is the front-end's checked vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    None,
    Bool,
    Int,
    Float,
    String,
    Bytes,
    Error,
    Never,
    Any,
    List(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Task(Box<Ty>),
    Channel(Box<Ty>),
    Cell(Box<Ty>),
    Iterator(Box<Ty>),
    Optional(Box<Ty>),
    Record(u32, String, Vec<Ty>),
    Enum(u32, String, Vec<Ty>),
    Host(HostKind),
    Function(Rc<FuncType>),
    GenericFn(Rc<GenericFnInfo>),
    Overload(Rc<OverloadFn>),
    GenericParam {
        id: u32,
        name: String,
        constraints: Constraints,
    },
    Module {
        id: u32,
        name: String,
        boundary: bool,
    },
    Var(u32),
}

impl Ty {
    pub fn list(elem: Ty) -> Ty {
        Ty::List(Box::new(elem))
    }
    pub fn map(key: Ty, value: Ty) -> Ty {
        Ty::Map(Box::new(key), Box::new(value))
    }
    pub fn task(inner: Ty) -> Ty {
        Ty::Task(Box::new(inner))
    }
    pub fn channel(inner: Ty) -> Ty {
        Ty::Channel(Box::new(inner))
    }
    pub fn cell(inner: Ty) -> Ty {
        Ty::Cell(Box::new(inner))
    }
    pub fn iterator(inner: Ty) -> Ty {
        Ty::Iterator(Box::new(inner))
    }
    pub fn optional(inner: Ty) -> Ty {
        Ty::Optional(Box::new(inner))
    }
    pub fn function(sig: FuncType) -> Ty {
        Ty::Function(Rc::new(sig))
    }
    pub fn is_optional(&self) -> bool {
        matches!(self, Ty::Optional(_))
    }
    pub fn is_never(&self) -> bool {
        matches!(self, Ty::Never)
    }
    pub fn is_any(&self) -> bool {
        matches!(self, Ty::Any)
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::None => write!(f, "none"),
            Ty::Bool => write!(f, "bool"),
            Ty::Int => write!(f, "int"),
            Ty::Float => write!(f, "float"),
            Ty::String => write!(f, "string"),
            Ty::Bytes => write!(f, "bytes"),
            Ty::Error => write!(f, "error"),
            Ty::Never => write!(f, "never"),
            Ty::Any => write!(f, "any"),
            Ty::List(t) => write!(f, "list<{}>", t),
            Ty::Map(k, v) => write!(f, "map<{}, {}>", k, v),
            Ty::Task(t) => write!(f, "task<{}>", t),
            Ty::Channel(t) => write!(f, "channel<{}>", t),
            Ty::Cell(t) => write!(f, "cell<{}>", t),
            Ty::Iterator(t) => write!(f, "iterator<{}>", t),
            Ty::Optional(t) => {
                if matches!(**t, Ty::Function(_) | Ty::GenericFn(_) | Ty::Overload(_)) {
                    write!(f, "({})?", t)
                } else {
                    write!(f, "{}?", t)
                }
            }
            Ty::Record(_, name, args) => {
                write!(f, "{}", name)?;
                if !args.is_empty() {
                    write!(f, "<")?;
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{}", a)?;
                    }
                    write!(f, ">")?;
                }
                Ok(())
            }
            Ty::Enum(_, name, args) => {
                write!(f, "{}", name)?;
                if !args.is_empty() {
                    write!(f, "<")?;
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{}", a)?;
                    }
                    write!(f, ">")?;
                }
                Ok(())
            }
            Ty::Host(kind) => write!(f, "{}", kind.name()),
            Ty::Function(sig) => {
                if sig.is_async {
                    write!(f, "async ")?;
                }
                write!(f, "(")?;
                for (i, p) in sig.params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    if let Some(name) = &p.name {
                        write!(f, "{}: ", name)?;
                    }
                    write!(f, "{}", p.ty)?;
                    if p.optional {
                        write!(f, " = ...")?;
                    }
                }
                if let Some(rest) = &sig.variadic {
                    if !sig.params.is_empty() {
                        write!(f, ", ")?;
                    }
                    if let Some(name) = &rest.name {
                        write!(f, "{}...: ", name)?;
                    } else {
                        write!(f, "...: ")?;
                    }
                    write!(f, "{}", rest.ty)?;
                }
                write!(f, ") -> {}", sig.ret)
            }
            Ty::GenericFn(g) => {
                write!(f, "generic function {}", g.name)?;
                if !g.type_params.is_empty() {
                    write!(f, "<")?;
                    for (i, p) in g.type_params.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{}", p.name)?;
                        if !p.constraints.is_empty() {
                            write!(f, ": {}", p.constraints.describe())?;
                        }
                    }
                    write!(f, ">")?;
                }
                Ok(())
            }
            Ty::Overload(o) => write!(f, "overloaded function {}", o.name),
            Ty::GenericParam { name, .. } => write!(f, "{}", name),
            Ty::Module { name, boundary, .. } => {
                if *boundary {
                    write!(f, "<any module {}>", name)
                } else {
                    write!(f, "<module {}>", name)
                }
            }
            Ty::Var(id) => write!(f, "?{}", id),
        }
    }
}

/// A type exported from a module namespace (`from mod import Name` or
/// `ns.Name`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeExport {
    Record(u32, String),
    Enum(u32, String),
    Host { module: String, name: String },
}

/// Checked module interface: exported value bindings (with fixed static
/// types) and exported record/enum declarations (SPEC §9.3/§9.5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModuleInterface {
    pub name: String,
    pub exports: BTreeMap<String, Ty>,
    pub types: BTreeMap<String, TypeExport>,
    /// Dynamic untyped plugin boundary: every attribute access yields `any`.
    pub boundary_any: bool,
}

impl ModuleInterface {
    pub fn any_boundary(name: impl Into<String>) -> Self {
        ModuleInterface {
            name: name.into(),
            exports: BTreeMap::new(),
            types: BTreeMap::new(),
            boundary_any: true,
        }
    }
}
