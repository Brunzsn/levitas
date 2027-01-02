use levitas_core::Number;
use levitas_core::ops::{BinaryOp, UnaryOp};
use levitas_diagnostics::Span;

#[derive(Debug, Clone)]
pub enum FormattedPart {
    Text(String),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub line: usize,
    pub kind: ExprKind,
}

/// A type expression (SPEC §3, §4.13): named/qualified types with optional
/// generic arguments, `T?` optionals, and function types. Types are erased
/// before runtime, but the syntax tree preserves them for the checker and
/// formatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Type {
    pub line: usize,
    pub span: Span,
    pub kind: TypeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeKind {
    Named { path: Vec<String>, args: Vec<Type> },
    Optional(Box<Type>),
    Function { params: Vec<FnTypeParam>, ret: Box<Type>, is_async: bool },
}

/// One parameter in a function type: `name: Type` or `name: Type = ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnTypeParam {
    pub line: usize,
    pub name: String,
    pub ty: Type,
    /// True for `= ...` (optional/defaultable parameter in a function type).
    pub optional: bool,
}

/// One generic parameter: `T` or `T: Eq + Ord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeParam {
    pub line: usize,
    pub span: Span,
    pub name: String,
    pub constraints: Vec<String>,
}

/// A record/enum field: `name: Type` (the type is `None` only for legacy
/// untyped declarations accepted for 0.1.x compatibility).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedField {
    pub line: usize,
    pub name: String,
    pub ty: Option<Type>,
}

/// One formal parameter: `name`, `name: Type`, `name = default`, or
/// `name: Type = default` (SPEC §3, §6.3).
#[derive(Debug, Clone)]
pub struct Param {
    pub line: usize,
    pub name: String,
    pub ty: Option<Type>,
    pub default: Option<Box<Expr>>,
}

/// One call argument: positional (`expr`) or keyword (`name = expr`) (SPEC §3, §6.3).
#[derive(Debug, Clone)]
pub struct CallArg {
    pub keyword: Option<String>,
    pub expr: Expr,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    NoneLit,
    BoolLit(bool),
    NumberLit(Number),
    StrLit(String),
    BytesLit(Vec<u8>),
    FormattedString(Vec<FormattedPart>),
    Var(String),
    List(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<CallArg>),
    Index(Box<Expr>, Box<Expr>),
    Slice { object: Box<Expr>, start: Option<Box<Expr>>, stop: Option<Box<Expr>>, step: Option<Box<Expr>> },
    Get(Box<Expr>, String),
    /// Parenthesized expression: transparent when evaluated, but not a
    /// place (SPEC 7.1/5.5), so a parenthesized receiver is a temporary.
    Paren(Box<Expr>),
    IfExpr { cond: Box<Expr>, then_expr: Box<Expr>, else_expr: Box<Expr> },
    Function {
        name: Option<String>,
        type_params: Vec<TypeParam>,
        params: Vec<Param>,
        return_type: Option<Box<Type>>,
        body: Vec<Stmt>,
        is_async: bool,
    },
    /// `value is Type` (SPEC §3.3, §4.13): type-test expression at comparison
    /// precedence, non-associative with comparisons.
    TypeTest { value: Box<Expr>, ty: Box<Type> },
    // Construction literal Head { field: value, ... }: head is the dotted
    // path as an expression; field initializers keep source order
    // (validation and storage order are the runtime's job, spec 3.3/4.10/4.11).
    Construct { head: Box<Expr>, fields: Vec<(String, Expr)> },
    Match { scrutinee: Box<Expr>, arms: Vec<MatchArm> },
}

#[derive(Debug, Clone)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: MatchBody,
}

#[derive(Debug, Clone)]
pub enum MatchBody {
    Expr(Expr),
    Block(Vec<Stmt>),
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Wildcard,
    Binding(String),
    /// `name: Type` typed match binding pattern (SPEC §3, §4.13).
    TypedBinding { name: String, ty: Type },
    NoneLit,
    BoolLit(bool),
    NumberLit(Number),
    StrLit(String),
    BytesLit(Vec<u8>),
    // Head.Variant with optional field subpatterns; a bare field name is
    // shorthand binding for the same-named field.
    Variant { head: Vec<String>, variant: String, fields: Vec<(String, Pattern)> },
}

#[derive(Debug, Clone)]
pub struct Stmt {
    pub line: usize,
    pub kind: StmtKind,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    Expr(Expr),
    Assign { target: Box<Expr>, op: AssignOp, value: Expr },
    /// `name: Type = expr` typed local/top-level binding (SPEC §3).
    TypedBinding { name: String, ty: Box<Type>, value: Expr },
    If { cond: Expr, then_body: Vec<Stmt>, else_body: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    For { pattern: Box<Expr>, iter: Expr, body: Vec<Stmt> },
    FnDef {
        name: String,
        type_params: Vec<TypeParam>,
        params: Vec<Param>,
        return_type: Option<Box<Type>>,
        body: Vec<Stmt>,
        is_async: bool,
    },
    EnumDecl { name: String, type_params: Vec<TypeParam>, variants: Vec<EnumVariantDecl> },
    RecordDecl { name: String, type_params: Vec<TypeParam>, fields: Vec<TypedField> },
    Return(Option<Expr>),
    Break,
    Continue,
    Try { try_body: Vec<Stmt>, catch_binding: Option<String>, catch_body: Option<Vec<Stmt>>, finally_body: Option<Vec<Stmt>> },
    Throw(Expr),
    Import { module: Vec<String>, alias: Option<String> },
    FromImport { module: Vec<String>, items: Vec<(String, Option<String>)>, exported: bool },
}

#[derive(Debug, Clone)]
pub struct EnumVariantDecl {
    pub name: String,
    // Declared fields in declaration order; empty for a nullary
    // variant and for a zero-field variant (both are the same value).
    pub fields: Vec<TypedField>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp { Set, Add, Sub, Mul, Div, Rem, Pow }

impl AssignOp {
    pub fn binary(self) -> Option<BinaryOp> {
        Some(match self {
            AssignOp::Set => return None,
            AssignOp::Add => BinaryOp::Add,
            AssignOp::Sub => BinaryOp::Sub,
            AssignOp::Mul => BinaryOp::Mul,
            AssignOp::Div => BinaryOp::Div,
            AssignOp::Rem => BinaryOp::Rem,
            AssignOp::Pow => BinaryOp::Pow,
        })
    }
}
