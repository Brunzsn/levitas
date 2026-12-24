//! AST -> HIR lowering for the VM IR pipeline (IR.md).
//!
//! This module is a standalone front-end step: it converts a parsed Levitas
//! program or function into the structured, line- and ownership-aware HIR
//! model in [`super`]. It does not execute code and is not wired into the
//! legacy bytecode compiler or runtime.
//!
//! # What is preserved
//!
//! - Source lines on every emitted [`HirInst`]: expression operations use the
//!   expression line; assignment stores / place writes / throws use the
//!   statement line, matching the legacy compiler's diagnostic lines.
//! - Function-wide local slot order, parameter locals, `self_slot`, capture
//!   order and capture sources, using the same binding walk as
//!   `levitas_analysis::bindings` and the legacy scope pass.
//! - Static name resolution through [`ModuleContext`]: locals, captures,
//!   imports (with the dense import-slot table when available), module globals,
//!   static builtins (as `Value::BuiltinRef` constants), dynamic names
//!   (`LoadName`) and definitely-undefined names (`LoadUndefined`).
//! - Evaluation order: RHS before place index sub-expressions, callee before
//!   arguments for ordinary calls, arguments before receiver for method calls,
//!   left-to-right list/map/format operands, and short-circuit `and`/`or`.
//! - Structured control flow: `if`, `while`, `for`, `try/catch/finally`,
//!   `match`, `return`, `break`, `continue`, `throw`, functions and closures.
//! - Ownership classes are annotated on every defined `ValueId`: known
//!   scalar/owned literal results are precise and statically unknown dynamic
//!   loads/calls/attribute/index/await results use `ValueClass::Unknown`,
//!   which follows conservative linear ownership/drop discipline.
//! - HIR carries statement lines, `capture_names`, scope-resolved pattern
//!   head roots, `MethodCall` receiver-place/method metadata, dotted
//!   `ConstructHead` preparation, `HirMatchGuard` evaluation regions and
//!   expression-match result targets, `For`/`ForRange`/`ForEnumerate`
//!   lines, and default-parameter evaluation regions.
//! - Dynamic map keys emit an explicit `ValidateMapKey` immediately after the
//!   key expression and before its value expression; invalid constant keys
//!   emit `Raise` at the key line.
//! - `range(...)` and unshadowed `enumerate(...)` calls in `for` iterators are
//!   recognized with the legacy fallback rules and lowered to high-level
//!   `ForRange`/`ForEnumerate` forms with both statement and call lines.
//! - Expression-position merge temps (`<temp:N>`) are cleared immediately
//!   after being loaded for the surrounding expression so they do not extend
//!   owned/shared value reachability.
//! - `HirStmt::Bind` and `HirStmt::InlineRegion` are not produced by AST
//!   lowering: line-bearing environment/place instructions are used instead
//!   of `Bind`, and `InlineRegion` is bookkeeping for the later inline pass.
//!   `Import` / `FromImport` statements are compile-time module metadata only
//!   (already reflected in `ModuleContext`), exactly as in the legacy compiler.
//! - `While` conditions are evaluated inside the wrapper loop body with a
//!   constant-true wrapper loop and an explicit `Break` in the else branch,
//!   so dynamic conditions are re-evaluated on every iteration and `continue`.

use super::super::{
    CaptureIdx, CaptureSource, ConstId, ConstructHead, ExportSlot, FormatPart, FunctionId,
    GlobalSlot, ImportSlot, Line, LocalDecl, LocalId, MethodReceiver, NameId, Operand,
    ParamDecl, ParamDefault, Pattern, PatternHeadRoot, PatternId, Place, PlaceSegment,
    SliceBounds, SlotRef, ValueClass, ValueId, ValueTarget,
};
use super::{
    BindTarget, EnumerateBind, HirFunction, HirInst, HirInstKind, HirMatchArm, HirMatchGuard,
    HirStmt, Region,
};
use crate::interpreter::vm::compiler::{ModuleContext, RootOptions};
use levitas_analysis::bindings::collect_function_locals_ref_sorted;
use levitas_core::Number;
use levitas_core::ops::{BinaryOp, MethodFlags, MethodId, UnaryOp, apply_binary, apply_unary};
use levitas_core::value::{EnumTypeVal, EnumVariantVal, RecordTypeVal, Value, validate_map_key};
use levitas_stdlib::builtin_static;
use levitas_syntax::ast::{
    AssignOp, CallArg, Expr, ExprKind, FormattedPart, MatchArm, MatchBody, Param,
    Pattern as AstPattern, Stmt, StmtKind,
};
use levitas_stdlib::BuiltinId;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

/// Sentinel matching the legacy compiler's fallback import slot when a module
/// context carries imports without a dense slot map.
const IMPORT_SLOT_NONE: u16 = u16::MAX;

/// Error reported when AST lowering cannot faithfully represent a construct
/// or hits an internal binding/scope inconsistency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowerError {
    pub line: usize,
    pub construct: &'static str,
    pub message: String,
}

impl LowerError {
    pub fn new(line: usize, construct: &'static str, message: impl Into<String>) -> Self {
        Self {
            line,
            construct,
            message: message.into(),
        }
    }
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line > 0 {
            write!(
                f,
                "line {}: {}: {}",
                self.line, self.construct, self.message
            )
        } else {
            write!(f, "{}: {}", self.construct, self.message)
        }
    }
}

impl std::error::Error for LowerError {}

pub type LowerResult<T> = Result<T, LowerError>;

/// Lower a parsed module/root snippet into a root [`HirFunction`].
///
/// `module` is the same compile-time module context used by the legacy
/// compiler (globals, imports, dense import/export slots, dynamic/mutable
/// flags). `options` controls the root flow-line/repl-result metadata.
pub fn lower_program(
    stmts: &[Stmt],
    module: &ModuleContext,
    options: RootOptions,
) -> LowerResult<HirFunction> {
    let mut analysis = ScopeAnalysis::new();
    analysis.analyze_root(stmts);
    lower_function_impl(
        module,
        &analysis,
        0,
        "<module>",
        &[],
        stmts,
        false,
        options.flow_line_zero,
        options.repl_result,
        false,
    )
}

/// Alias for [`lower_program`], emphasizing lowering of a top-level root body.
pub fn lower_root(
    stmts: &[Stmt],
    module: &ModuleContext,
    options: RootOptions,
) -> LowerResult<HirFunction> {
    lower_program(stmts, module, options)
}

/// Lower a standalone parsed function (named or anonymous) into a
/// [`HirFunction`] with `is_function = true`.
pub fn lower_function(
    name: Option<&str>,
    params: &[Param],
    body: &[Stmt],
    is_async: bool,
    module: &ModuleContext,
) -> LowerResult<HirFunction> {
    let mut analysis = ScopeAnalysis::new();
    let scope_id = analysis.analyze_top_function(name, params, body);
    let display_name = name.unwrap_or("<function>");
    lower_function_impl(
        module,
        &analysis,
        scope_id,
        display_name,
        params,
        body,
        is_async,
        false,
        false,
        true,
    )
}

// ---------------------------------------------------------------------------
// Scope / capture analysis
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum RefTarget {
    Local(u16),
    Capture(u16),
}

struct ScopeInfo {
    parent: Option<usize>,
    is_function: bool,
    local_names: Vec<String>,
    local_map: HashMap<String, u16>,
    self_slot: Option<u16>,
    capture_map: HashMap<String, u16>,
    capture_sources: Vec<CaptureSource>,
    capture_names: Vec<String>,
}

impl ScopeInfo {
    fn new_function(parent: Option<usize>, is_function: bool) -> Self {
        Self {
            parent,
            is_function,
            local_names: Vec::new(),
            local_map: HashMap::new(),
            self_slot: None,
            capture_map: HashMap::new(),
            capture_sources: Vec::new(),
            capture_names: Vec::new(),
        }
    }

    #[inline]
    fn local_slot(&self, name: &str) -> Option<u16> {
        self.local_map.get(name).copied()
    }
}

struct ScopeAnalysis {
    scopes: Vec<ScopeInfo>,
    /// AST function node address -> analyzed function scope id. The mapping is
    /// only used while lowering the same immutable AST, mirroring the legacy
    /// scope graph's node-pointer keys.
    child_scopes: HashMap<usize, usize>,
}

impl ScopeAnalysis {
    fn new() -> Self {
        Self {
            scopes: vec![ScopeInfo::new_function(None, false)],
            child_scopes: HashMap::new(),
        }
    }

    fn analyze_root(&mut self, stmts: &[Stmt]) {
        self.analyze_block(0, stmts);
    }

    fn analyze_top_function(
        &mut self,
        name: Option<&str>,
        params: &[Param],
        body: &[Stmt],
    ) -> usize {
        let scope = self.create_function_scope(0, name, params, body);
        self.analyze_function(scope, params, body);
        scope
    }

    fn create_function_scope(
        &mut self,
        parent: usize,
        name: Option<&str>,
        params: &[Param],
        body: &[Stmt],
    ) -> usize {
        let all_locals = collect_function_locals_ref_sorted(name, params, body);
        let mut local_names: Vec<String> = Vec::with_capacity(all_locals.len());
        let mut seen: HashSet<&str> = HashSet::with_capacity(all_locals.len());
        let mut self_slot = None;
        if let Some(function_name) = name {
            seen.insert(function_name);
            self_slot = Some(0);
            local_names.push(function_name.to_string());
        }
        for param in params {
            if seen.insert(param.name.as_str()) {
                local_names.push(param.name.clone());
            }
        }
        for local in all_locals {
            if seen.insert(local) {
                local_names.push(local.to_string());
            }
        }
        let mut local_map = HashMap::with_capacity(local_names.len());
        for (slot, local_name) in local_names.iter().enumerate() {
            local_map.entry(local_name.clone()).or_insert(slot as u16);
        }
        let id = self.scopes.len();
        self.scopes.push(ScopeInfo {
            parent: Some(parent),
            is_function: true,
            local_names,
            local_map,
            self_slot,
            capture_map: HashMap::new(),
            capture_sources: Vec::new(),
            capture_names: Vec::new(),
        });
        id
    }

    fn resolve_name(&mut self, scope_id: usize, name: &str) -> Option<RefTarget> {
        if let Some(slot) = self.scopes[scope_id].local_slot(name) {
            return Some(RefTarget::Local(slot));
        }
        if !self.scopes[scope_id].is_function {
            return None;
        }
        if let Some(&idx) = self.scopes[scope_id].capture_map.get(name) {
            return Some(RefTarget::Capture(idx));
        }
        let parent = self.scopes[scope_id].parent?;
        let parent_ref = self.resolve_name(parent, name)?;
        let source = match parent_ref {
            RefTarget::Local(slot) => CaptureSource::ParentLocal(LocalId(slot)),
            RefTarget::Capture(idx) => CaptureSource::ParentCapture(CaptureIdx(idx)),
        };
        let idx = self.scopes[scope_id].capture_sources.len() as u16;
        self.scopes[scope_id]
            .capture_map
            .insert(name.to_string(), idx);
        self.scopes[scope_id].capture_sources.push(source);
        self.scopes[scope_id].capture_names.push(name.to_string());
        Some(RefTarget::Capture(idx))
    }

    fn add_child(
        &mut self,
        parent: usize,
        node_ptr: usize,
        name: Option<&str>,
        params: &[Param],
        body: &[Stmt],
    ) -> usize {
        let child = self.create_function_scope(parent, name, params, body);
        self.child_scopes.insert(node_ptr, child);
        self.analyze_function(child, params, body);
        child
    }

    fn analyze_function(&mut self, scope: usize, params: &[Param], body: &[Stmt]) {
        for param in params {
            if let Some(default) = &param.default {
                self.analyze_expr(scope, default);
            }
        }
        self.analyze_block(scope, body);
    }

    fn analyze_block(&mut self, scope: usize, stmts: &[Stmt]) {
        for stmt in stmts {
            self.analyze_stmt(scope, stmt);
        }
    }

    fn analyze_stmt(&mut self, scope: usize, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Expr(expr) => self.analyze_expr(scope, expr),
            StmtKind::Assign { target, op, value } => {
                match &target.kind {
                    ExprKind::List(_) => {}
                    ExprKind::Var(name) => {
                        if *op != AssignOp::Set {
                            self.resolve_name(scope, name);
                        }
                    }
                    _ => self.analyze_place_target(scope, target),
                }
                self.analyze_expr(scope, value);
            }
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                self.analyze_expr(scope, cond);
                self.analyze_block(scope, then_body);
                self.analyze_block(scope, else_body);
            }
            StmtKind::While { cond, body } => {
                self.analyze_expr(scope, cond);
                self.analyze_block(scope, body);
            }
            StmtKind::For { iter, body, .. } => {
                self.analyze_expr(scope, iter);
                self.analyze_block(scope, body);
            }
            StmtKind::FnDef {
                name, params, body, ..
            } => {
                let ptr = stmt as *const Stmt as usize;
                self.add_child(scope, ptr, Some(name.as_str()), params, body);
            }
            StmtKind::EnumDecl { .. } | StmtKind::RecordDecl { .. } => {}
            StmtKind::Return(Some(expr)) | StmtKind::Throw(expr) => self.analyze_expr(scope, expr),
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Try {
                try_body,
                catch_body,
                finally_body,
                ..
            } => {
                self.analyze_block(scope, try_body);
                if let Some(body) = catch_body {
                    self.analyze_block(scope, body);
                }
                if let Some(body) = finally_body {
                    self.analyze_block(scope, body);
                }
            }
            StmtKind::Import { .. } | StmtKind::FromImport { .. } => {}
        }
    }

    fn analyze_place_target(&mut self, scope: usize, target: &Expr) {
        fn collect<'a>(expr: &'a Expr, indices: &mut Vec<&'a Expr>) -> Option<&'a str> {
            match &expr.kind {
                ExprKind::Var(name) => Some(name.as_str()),
                ExprKind::Index(obj, idx) => {
                    let root = collect(obj, indices)?;
                    indices.push(idx);
                    Some(root)
                }
                ExprKind::Get(obj, _) => collect(obj, indices),
                _ => None,
            }
        }
        let mut indices = Vec::new();
        if let Some(root) = collect(target, &mut indices) {
            self.resolve_name(scope, root);
            for idx in indices {
                self.analyze_expr(scope, idx);
            }
        }
    }

    fn analyze_expr(&mut self, scope: usize, expr: &Expr) {
        match &expr.kind {
            ExprKind::Var(name) => {
                self.resolve_name(scope, name);
            }
            ExprKind::NoneLit
            | ExprKind::BoolLit(_)
            | ExprKind::NumberLit(_)
            | ExprKind::StrLit(_)
            | ExprKind::BytesLit(_) => {}
            ExprKind::FormattedString(parts) => {
                for part in parts {
                    if let FormattedPart::Expr(inner) = part {
                        self.analyze_expr(scope, inner);
                    }
                }
            }
            ExprKind::List(items) => {
                for item in items {
                    self.analyze_expr(scope, item);
                }
            }
            ExprKind::Map(pairs) => {
                for (key, value) in pairs {
                    self.analyze_expr(scope, key);
                    self.analyze_expr(scope, value);
                }
            }
            ExprKind::Unary(_, operand) | ExprKind::Paren(operand) | ExprKind::Get(operand, _) => {
                self.analyze_expr(scope, operand)
            }
            ExprKind::Binary(_, left, right) => {
                self.analyze_expr(scope, left);
                self.analyze_expr(scope, right);
            }
            ExprKind::Call(callee, args) => {
                self.analyze_expr(scope, callee);
                for arg in args {
                    self.analyze_expr(scope, &arg.expr);
                }
            }
            ExprKind::Index(obj, idx) => {
                self.analyze_expr(scope, obj);
                self.analyze_expr(scope, idx);
            }
            ExprKind::Slice {
                object,
                start,
                stop,
                step,
            } => {
                self.analyze_expr(scope, object);
                for part in [start, stop, step].into_iter().flatten() {
                    self.analyze_expr(scope, part);
                }
            }
            ExprKind::IfExpr {
                cond,
                then_expr,
                else_expr,
            } => {
                self.analyze_expr(scope, cond);
                self.analyze_expr(scope, then_expr);
                self.analyze_expr(scope, else_expr);
            }
            ExprKind::Function {
                name, params, body, ..
            } => {
                let ptr = expr as *const Expr as usize;
                self.add_child(scope, ptr, name.as_deref(), params, body);
            }
            ExprKind::Construct { head, fields } => {
                self.analyze_expr(scope, head);
                for (_, value) in fields {
                    self.analyze_expr(scope, value);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.analyze_expr(scope, scrutinee);
                for arm in arms {
                    self.analyze_match_pattern(scope, &arm.pattern);
                    if let Some(guard) = &arm.guard {
                        self.analyze_expr(scope, guard);
                    }
                    match &arm.body {
                        MatchBody::Expr(inner) => self.analyze_expr(scope, inner),
                        MatchBody::Block(stmts) => self.analyze_block(scope, stmts),
                    }
                }
            }
        }
    }

    fn analyze_match_pattern(&mut self, scope: usize, pattern: &AstPattern) {
        if let AstPattern::Variant { head, fields, .. } = pattern {
            if let Some(root) = head.first() {
                self.resolve_name(scope, root);
            }
            for (_, sub) in fields {
                self.analyze_match_pattern(scope, sub);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Constant pool helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ConstKey {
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

fn const_key(value: &Value) -> ConstKey {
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
        Value::Record(value) => ConstKey::Ptr("record", Rc::as_ptr(value) as usize),
        Value::EnumValue(value) => ConstKey::Ptr("enum_value", Rc::as_ptr(value) as usize),
        Value::Module(value) => ConstKey::Ptr("module", Rc::as_ptr(value) as usize),
        Value::Error(value) => ConstKey::Ptr("error", Rc::as_ptr(value) as usize),
        Value::Cell(value) => ConstKey::Ptr("cell", Rc::as_ptr(value) as usize),
        Value::Task(value) => ConstKey::Ptr("task", Rc::as_ptr(value) as usize),
        Value::Channel(value) => ConstKey::Ptr("channel", Rc::as_ptr(value) as usize),
    }
}

fn same_constant(left: &Value, right: &Value) -> bool {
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

fn constant_class(value: &Value) -> ValueClass {
    match value {
        Value::None
        | Value::Bool(_)
        | Value::Number(_)
        | Value::Builtin(_)
        | Value::BuiltinRef(_)
        | Value::EnumType(_)
        | Value::RecordType(_) => ValueClass::Scalar,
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

fn join_class(left: ValueClass, right: ValueClass) -> ValueClass {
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

fn strip_parens(mut expr: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &expr.kind {
        expr = inner;
    }
    expr
}

enum RawSeg<'a> {
    Index(&'a Expr),
    Key(&'a str),
}

fn collect_dotted_path<'a>(expr: &'a Expr, out: &mut Vec<&'a str>) -> bool {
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

fn decompose_place_target(expr: &Expr) -> Option<(String, Vec<RawSeg<'_>>)> {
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

fn const_eval_scalar(expr: &Expr) -> Option<Value> {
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

fn method_is_place_mutating(method: &str) -> bool {
    MethodId::from_name(method)
        .flags()
        .contains(MethodFlags::MUTATING_NAME)
}

// ---------------------------------------------------------------------------
// Function lowering
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct LoweredExpr {
    operand: Operand,
    class: ValueClass,
}

struct FunctionLowerer<'a> {
    module: &'a ModuleContext,
    analysis: &'a ScopeAnalysis,
    scope_id: usize,
    function: HirFunction,
    next_value: u32,
    const_index: HashMap<ConstKey, u32>,
    name_index: HashMap<String, u32>,
    /// Lexical loop nesting depth in this function/root for lowering invalid
    /// break/continue into runtime flow errors (SPEC 6.4/11).
    loop_depth: u32,
    /// Source line of the enclosing top-level statement while lowering the
    /// root body. Legacy root flow diagnostics (file/REPL top-level return,
    /// break, continue) report the line of that top-level statement.
    root_stmt_line: usize,
}

#[allow(clippy::too_many_arguments)]
fn lower_function_impl(
    module: &ModuleContext,
    analysis: &ScopeAnalysis,
    scope_id: usize,
    name: &str,
    params: &[Param],
    body: &[Stmt],
    is_async: bool,
    flow_line_zero: bool,
    repl_result: bool,
    is_function: bool,
) -> LowerResult<HirFunction> {
    let scope = &analysis.scopes[scope_id];
    let local_decls: Vec<LocalDecl> = scope
        .local_names
        .iter()
        .map(|name| LocalDecl { name: name.clone() })
        .collect();
    let mut function = HirFunction::new(name);
    function.is_function = is_function;
    function.is_async = is_async;
    function.flow_line_zero = flow_line_zero;
    function.repl_result = repl_result;
    function.self_slot = scope.self_slot.map(LocalId);
    function.local_decls = local_decls;
    function.capture_sources = scope.capture_sources.clone();
    function.capture_names = scope.capture_names.clone();
    function.params = params
        .iter()
        .map(|param| {
            let slot = scope.local_slot(&param.name).ok_or_else(|| {
                LowerError::new(
                    param
                        .default
                        .as_ref()
                        .map(|default| default.line)
                        .unwrap_or(0),
                    "parameter",
                    format!("no local slot for parameter '{}'", param.name),
                )
            })?;
            Ok(ParamDecl {
                name: param.name.clone(),
                local: LocalId(slot),
                has_default: param.default.is_some(),
                default: None,
            })
        })
        .collect::<LowerResult<Vec<_>>>()?;

    let mut lowerer = FunctionLowerer {
        module,
        analysis,
        scope_id,
        function,
        next_value: 0,
        const_index: HashMap::new(),
        name_index: HashMap::new(),
        loop_depth: 0,
        root_stmt_line: 0,
    };

    // Default-value expressions evaluate in the callee's own scope at call
    // time; store their regions on the parameter metadata so HIR
    // normalization can synthesize the bound-parameter prologue.
    for (index, param) in params.iter().enumerate() {
        if let Some(default) = &param.default {
            let mut region = Region::default();
            let value = lowerer.lower_expr(&mut region, default)?;
            let line = Line::new(default.line as u32);
            lowerer.function.params[index].default = Some(ParamDefault {
                region,
                value: value.operand,
                line,
            });
        }
    }

    let mut body_region = Region::default();
    if is_function {
        lowerer.lower_statements(&mut body_region, body)?;
    } else {
        lowerer.lower_top_statements(&mut body_region, body)?;
    }
    lowerer.function.body = body_region;
    Ok(lowerer.function)
}

impl<'a> FunctionLowerer<'a> {
    fn scope(&self) -> &ScopeInfo {
        &self.analysis.scopes[self.scope_id]
    }

    fn fresh_value(&mut self, class: ValueClass) -> ValueId {
        let id = ValueId(self.next_value);
        self.next_value += 1;
        self.function.annotate_value(id, class);
        id
    }

    fn emit_value(
        &mut self,
        region: &mut Region,
        kind: HirInstKind,
        line: usize,
        class: ValueClass,
    ) -> LoweredExpr {
        debug_assert_eq!(kind.result_count(), 1, "emit_value requires one result");
        let value = self.fresh_value(class);
        region.stmts.push(HirStmt::Inst(HirInst::new(
            kind,
            vec![value],
            Line::new(line as u32),
        )));
        LoweredExpr {
            operand: Operand::Value(value),
            class,
        }
    }

    fn emit_unit(&mut self, region: &mut Region, kind: HirInstKind, line: usize) {
        debug_assert_eq!(kind.result_count(), 0, "emit_unit requires no results");
        region.stmts.push(HirStmt::Inst(HirInst::new(
            kind,
            Vec::new(),
            Line::new(line as u32),
        )));
    }

    fn emit_multi(
        &mut self,
        region: &mut Region,
        kind: HirInstKind,
        classes: &[ValueClass],
        line: usize,
    ) -> Vec<ValueId> {
        debug_assert_eq!(kind.result_count(), classes.len());
        let results: Vec<ValueId> = classes.iter().map(|&class| self.fresh_value(class)).collect();
        region.stmts.push(HirStmt::Inst(HirInst::new(
            kind,
            results.clone(),
            Line::new(line as u32),
        )));
        results
    }

    fn load_temp_and_clear(
        &mut self,
        region: &mut Region,
        temp: LocalId,
        line: usize,
        class: ValueClass,
    ) -> LoweredExpr {
        let loaded = self.emit_value(region, HirInstKind::LoadLocal(temp), line, class);
        let cleared = self.const_operand(Value::None).operand;
        self.emit_unit(
            region,
            HirInstKind::StoreLocal {
                local: temp,
                value: cleared,
            },
            line,
        );
        loaded
    }

    fn intern_const(&mut self, value: Value) -> ConstId {
        let key = const_key(&value);
        if let Some(&idx) = self.const_index.get(&key) {
            if same_constant(&self.function.constants[idx as usize], &value) {
                return ConstId(idx);
            }
        }
        let idx = self.function.constants.len() as u32;
        self.function.constants.push(value);
        self.const_index.insert(key, idx);
        ConstId(idx)
    }

    fn const_operand(&mut self, value: Value) -> LoweredExpr {
        let class = constant_class(&value);
        let id = self.intern_const(value);
        LoweredExpr {
            operand: Operand::Const(id),
            class,
        }
    }

    fn const_operand_with_inst(
        &mut self,
        region: &mut Region,
        value: Value,
        line: usize,
    ) -> LoweredExpr {
        let class = constant_class(&value);
        let id = self.intern_const(value);
        self.emit_value(region, HirInstKind::Const(id), line, class)
    }

    fn operand_class(&self, operand: Operand) -> ValueClass {
        match operand {
            Operand::Const(id) => constant_class(&self.function.constants[id.index()]),
            Operand::Value(value) => self
                .function
                .value_class(value)
                .unwrap_or(ValueClass::Unknown),
        }
    }

    fn intern_name(&mut self, name: &str) -> NameId {
        if let Some(&idx) = self.name_index.get(name) {
            return NameId(idx);
        }
        let idx = self.function.names.len() as u32;
        self.function.names.push(name.to_string());
        self.name_index.insert(name.to_string(), idx);
        NameId(idx)
    }

    fn push_pattern(&mut self, pattern: Pattern) -> PatternId {
        let idx = self.function.patterns.len() as u32;
        self.function.patterns.push(pattern);
        PatternId(idx)
    }

    fn alloc_temp_local(&mut self, purpose: &str) -> LowerResult<LocalId> {
        let slot = self.function.local_decls.len();
        let slot_u16 = u16::try_from(slot).map_err(|_| {
            LowerError::new(
                0,
                "locals",
                format!("too many function locals while allocating a {purpose} temp"),
            )
        })?;
        self.function.local_decls.push(LocalDecl {
            name: format!("<temp:{slot_u16}:{purpose}>"),
        });
        Ok(LocalId(slot_u16))
    }

    fn resolve_value_target(&mut self, name: &str, line: usize) -> LowerResult<ValueTarget> {
        if let Some(slot) = self.scope().local_slot(name) {
            return Ok(ValueTarget::Local(LocalId(slot)));
        }
        if self.module.imports.contains(name) {
            let slot = ImportSlot(self.module.import_slot(name).unwrap_or(IMPORT_SLOT_NONE));
            let name = self.intern_name(name);
            return Ok(ValueTarget::Import { slot, name });
        }
        if let Some(&slot) = self.module.globals.get(name) {
            return Ok(ValueTarget::Global(GlobalSlot(slot)));
        }
        Err(LowerError::new(
            line,
            "binding",
            format!("no binding slot for '{name}'"),
        ))
    }

    fn resolve_slot_ref(&mut self, root: &str, _line: usize) -> SlotRef {
        if let Some(slot) = self.scope().local_slot(root) {
            return SlotRef::Local(LocalId(slot));
        }
        if let Some(&idx) = self.scope().capture_map.get(root) {
            return SlotRef::Capture(CaptureIdx(idx));
        }
        if self.module.imports.contains(root) {
            let slot = ImportSlot(self.module.import_slot(root).unwrap_or(IMPORT_SLOT_NONE));
            let name = self.intern_name(root);
            return SlotRef::Import { slot, name };
        }
        if let Some(&slot) = self.module.globals.get(root) {
            return SlotRef::Global(GlobalSlot(slot));
        }
        SlotRef::Name(self.intern_name(root))
    }

    fn emit_load_var(
        &mut self,
        region: &mut Region,
        name: &str,
        line: usize,
    ) -> LowerResult<LoweredExpr> {
        if let Some(slot) = self.scope().local_slot(name) {
            return Ok(self.emit_value(
                region,
                HirInstKind::LoadLocal(LocalId(slot)),
                line,
                ValueClass::Unknown,
            ));
        }
        if let Some(&idx) = self.scope().capture_map.get(name) {
            return Ok(self.emit_value(
                region,
                HirInstKind::LoadCapture(CaptureIdx(idx)),
                line,
                ValueClass::Unknown,
            ));
        }
        if self.module.imports.contains(name) {
            let slot = ImportSlot(self.module.import_slot(name).unwrap_or(IMPORT_SLOT_NONE));
            let name = self.intern_name(name);
            return Ok(self.emit_value(
                region,
                HirInstKind::LoadImport { slot, name },
                line,
                ValueClass::Unknown,
            ));
        }
        if let Some(&slot) = self.module.globals.get(name) {
            return Ok(self.emit_value(
                region,
                HirInstKind::LoadGlobal(GlobalSlot(slot)),
                line,
                ValueClass::Unknown,
            ));
        }
        if let Some((_, builtin)) = builtin_static(name) {
            return Ok(self.const_operand(Value::BuiltinRef(builtin)));
        }
        let name = self.intern_name(name);
        if self.module.dynamic {
            Ok(self.emit_value(region, HirInstKind::LoadName(name), line, ValueClass::Unknown))
        } else {
            // LoadUndefined always raises; never produces a usable value.
            Ok(self.emit_value(
                region,
                HirInstKind::LoadUndefined(name),
                line,
                ValueClass::Scalar,
            ))
        }
    }

    fn bind_target_value(
        &mut self,
        region: &mut Region,
        target: ValueTarget,
        value: Operand,
        line: usize,
    ) {
        match target {
            ValueTarget::Local(local) => {
                self.emit_unit(region, HirInstKind::StoreLocal { local, value }, line);
            }
            ValueTarget::Global(global) => {
                self.emit_unit(region, HirInstKind::StoreGlobal { global, value }, line);
            }
            ValueTarget::Import { slot, name } => {
                let place = Place {
                    root: SlotRef::Import { slot, name },
                    segments: Vec::new(),
                };
                self.emit_unit(
                    region,
                    HirInstKind::AssignPlace {
                        place,
                        value,
                        op: None,
                    },
                    line,
                );
            }
        }
    }

    fn emit_raise(&mut self, region: &mut Region, kind: &str, message: &str, line: usize) {
        let kind = self.intern_name(kind);
        let message = self.intern_name(message);
        self.emit_unit(region, HirInstKind::Raise { kind, message }, line);
    }

    // -----------------------------------------------------------------------
    // Statements
    // -----------------------------------------------------------------------

    fn lower_region(&mut self, stmts: &[Stmt]) -> LowerResult<Region> {
        let mut region = Region::default();
        self.lower_statements(&mut region, stmts)?;
        Ok(region)
    }

    fn lower_loop_body(&mut self, body: &[Stmt]) -> LowerResult<Region> {
        self.loop_depth += 1;
        let region = self.lower_region(body);
        self.loop_depth -= 1;
        region
    }

    fn lower_statements(&mut self, region: &mut Region, stmts: &[Stmt]) -> LowerResult<()> {
        for stmt in stmts {
            self.lower_stmt(region, stmt)?;
        }
        Ok(())
    }

    /// Lower root-level statements, recording each top-level statement's line
    /// for root flow diagnostics whose legacy line is the enclosing top-level
    /// statement's line (SPEC 6.2/11).
    fn lower_top_statements(&mut self, region: &mut Region, stmts: &[Stmt]) -> LowerResult<()> {
        let last_index = stmts.len().saturating_sub(1);
        for (index, stmt) in stmts.iter().enumerate() {
            self.root_stmt_line = stmt.line;
            if self.function.repl_result
                && index == last_index
                && matches!(stmt.kind, StmtKind::Expr(_))
            {
                if let StmtKind::Expr(expr) = &stmt.kind {
                    let value = self.lower_expr(region, expr)?;
                    region.stmts.push(HirStmt::ReplResult {
                        value: value.operand,
                        line: Line::new(stmt.line as u32),
                    });
                    continue;
                }
            }
            self.lower_stmt(region, stmt)?;
        }
        Ok(())
    }

    fn flow_line(&self, stmt_line: usize) -> usize {
        if self.function.is_function {
            stmt_line
        } else {
            self.root_stmt_line
        }
    }

    fn lower_stmt(&mut self, region: &mut Region, stmt: &Stmt) -> LowerResult<()> {
        let stmt_line = Line::new(stmt.line as u32);
        match &stmt.kind {
            StmtKind::Expr(expr) => {
                let normalized = strip_parens(expr);
                if let ExprKind::Match { scrutinee, arms } = &normalized.kind {
                    self.lower_match_impl(region, scrutinee, arms, normalized.line, false)?;
                } else {
                    self.lower_expr(region, expr)?;
                }
            }
            StmtKind::Assign { target, op, value } => {
                self.lower_assign(region, target, *op, value, stmt.line)?;
            }
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                let cond = self.lower_expr(region, cond)?;
                let then_region = self.lower_region(then_body)?;
                let else_region = self.lower_region(else_body)?;
                region.stmts.push(HirStmt::If {
                    line: stmt_line,
                    cond: cond.operand,
                    then_region,
                    else_region,
                });
            }
            StmtKind::While { cond, body } => {
                // HirStmt::While has a single condition Operand and no
                // condition region. Evaluated conditions must be recomputed on
                // every iteration (and by `continue`), so emit the condition
                // instructions inside the loop body ahead of an If that either
                // runs the source body or breaks out of the wrapper loop.
                let mut loop_body = Region::default();
                let cond = self.lower_expr(&mut loop_body, cond)?;
                let source_body = self.lower_loop_body(body)?;
                let break_else = Region::new(vec![HirStmt::Break {
                    line: stmt_line,
                }]);
                loop_body.stmts.push(HirStmt::If {
                    line: stmt_line,
                    cond: cond.operand,
                    then_region: source_body,
                    else_region: break_else,
                });
                let always_true = self.const_operand(Value::Bool(true)).operand;
                region.stmts.push(HirStmt::While {
                    line: stmt_line,
                    cond: always_true,
                    body: loop_body,
                });
            }
            StmtKind::For {
                pattern,
                iter,
                body,
            } => {
                self.lower_for_stmt(region, pattern, iter, body, stmt.line)?;
            }
            StmtKind::FnDef {
                name,
                params,
                body,
                is_async,
            } => {
                let node_ptr = stmt as *const Stmt as usize;
                let child_id = self.lower_nested_function(
                    node_ptr,
                    Some(name.as_str()),
                    params,
                    body,
                    *is_async,
                    stmt.line,
                )?;
                let closure = self.emit_value(
                    region,
                    HirInstKind::MakeClosure(child_id),
                    stmt.line,
                    ValueClass::Owned,
                );
                let target = self.resolve_value_target(name, stmt.line)?;
                self.bind_target_value(region, target, closure.operand, stmt.line);
            }
            StmtKind::EnumDecl { name, variants } => {
                let decl = EnumTypeVal::new(
                    name.clone(),
                    variants
                        .iter()
                        .map(|variant| {
                            EnumVariantVal::new(variant.name.clone(), variant.fields.clone())
                        })
                        .collect(),
                );
                let value =
                    self.const_operand_with_inst(region, Value::EnumType(Rc::new(decl)), stmt.line);
                let target = self.resolve_value_target(name, stmt.line)?;
                self.bind_target_value(region, target, value.operand, stmt.line);
            }
            StmtKind::RecordDecl { name, fields } => {
                let decl = RecordTypeVal::new(name.clone(), fields.clone());
                let value = self.const_operand_with_inst(
                    region,
                    Value::RecordType(Rc::new(decl)),
                    stmt.line,
                );
                let target = self.resolve_value_target(name, stmt.line)?;
                self.bind_target_value(region, target, value.operand, stmt.line);
            }
            StmtKind::Return(expr) => {
                let flow_line = self.flow_line(stmt.line);
                let value = match expr {
                    Some(expr) => Some(self.lower_expr(region, expr)?.operand),
                    None => None,
                };
                // Top-level return is modeled as a return terminator as well;
                // SSA lowering routes it through active finally frames and
                // emits the frame-exit flow operation, so try/catch cannot
                // intercept it and the runtime reports the invalid-flow error.
                region.stmts.push(HirStmt::Return {
                    value,
                    line: Line::new(flow_line as u32),
                });
            }
            StmtKind::Break => {
                let flow_line = self.flow_line(stmt.line);
                region.stmts.push(HirStmt::Break {
                    line: Line::new(flow_line as u32),
                });
            }
            StmtKind::Continue => {
                let flow_line = self.flow_line(stmt.line);
                region.stmts.push(HirStmt::Continue {
                    line: Line::new(flow_line as u32),
                });
            }
            StmtKind::Try {
                try_body,
                catch_binding,
                catch_body,
                finally_body,
            } => {
                let try_region = self.lower_region(try_body)?;
                let catch_binding = match catch_binding {
                    Some(name) => Some(BindTarget::Slot(
                        self.resolve_value_target(name, stmt.line)?,
                    )),
                    None => None,
                };
                let catch_region = match catch_body {
                    Some(body) => Some(self.lower_region(body)?),
                    None => None,
                };
                let finally_region = match finally_body {
                    Some(body) => Some(self.lower_region(body)?),
                    None => None,
                };
                region.stmts.push(HirStmt::Try {
                    line: stmt_line,
                    try_region,
                    catch_binding,
                    catch_region,
                    finally_region,
                });
            }
            StmtKind::Throw(expr) => {
                let value = self.lower_expr(region, expr)?;
                self.emit_unit(region, HirInstKind::Throw(value.operand), stmt.line);
            }
            StmtKind::Import { .. } | StmtKind::FromImport { .. } => {
                // Compile-time metadata already represented by ModuleContext.
            }
        }
        Ok(())
    }

    fn builtin_unshadowed(&self, name: &str, builtin: BuiltinId) -> bool {
        !self.module.dynamic
            && builtin_static(name).map(|(id, _)| id) == Some(builtin)
            && self.scope().local_slot(name).is_none()
            && !self.scope().capture_map.contains_key(name)
            && !self.module.imports.contains(name)
            && !self.module.globals.contains_key(name)
    }

    fn build_bind_target(&mut self, expr: &Expr) -> LowerResult<BindTarget> {
        let pattern = self.build_bind_pattern(expr)?;
        Ok(match pattern {
            Pattern::Bind(target) => BindTarget::Slot(target),
            other => BindTarget::Pattern(self.push_pattern(other)),
        })
    }

    fn direct_loop_target(&mut self, expr: &Expr, line: usize) -> LowerResult<Option<BindTarget>> {
        let ExprKind::Var(name) = &strip_parens(expr).kind else {
            return Ok(None);
        };
        Ok(match self.resolve_value_target(name, line)? {
            ValueTarget::Local(local) => Some(BindTarget::Slot(ValueTarget::Local(local))),
            ValueTarget::Global(global) => Some(BindTarget::Slot(ValueTarget::Global(global))),
            ValueTarget::Import { .. } => None,
        })
    }

    fn lower_for_stmt(
        &mut self,
        region: &mut Region,
        pattern: &Expr,
        iter: &Expr,
        body: &[Stmt],
        line: usize,
    ) -> LowerResult<()> {
        let stmt_line = Line::new(line as u32);
        let stripped = strip_parens(iter);
        if let ExprKind::Call(callee, args) = &stripped.kind {
            let callee = strip_parens(callee);
            if let ExprKind::Var(name) = &callee.kind {
                if self.builtin_unshadowed(name, BuiltinId::Range)
                    && !args.is_empty()
                    && args.len() <= 3
                    && args.iter().all(|arg| arg.keyword.is_none())
                {
                    let iter_line = Line::new(stripped.line as u32);
                    let target = self.build_bind_target(pattern)?;
                    let (start, stop, step) = match args.len() {
                        1 => {
                            let stop = self.lower_expr(region, &args[0].expr)?;
                            let start = self.const_operand(Value::int(0)).operand;
                            (start, stop.operand, None)
                        }
                        2 => {
                            let start = self.lower_expr(region, &args[0].expr)?;
                            let stop = self.lower_expr(region, &args[1].expr)?;
                            (start.operand, stop.operand, None)
                        }
                        _ => {
                            let start = self.lower_expr(region, &args[0].expr)?;
                            let stop = self.lower_expr(region, &args[1].expr)?;
                            let step = self.lower_expr(region, &args[2].expr)?;
                            (start.operand, stop.operand, Some(step.operand))
                        }
                    };
                    let body = self.lower_loop_body(body)?;
                    region.stmts.push(HirStmt::ForRange {
                        line: stmt_line,
                        iter_line,
                        target,
                        start,
                        stop,
                        step,
                        body,
                    });
                    return Ok(());
                }
                if self.builtin_unshadowed(name, BuiltinId::Enumerate)
                    && args.len() == 1
                    && args[0].keyword.is_none()
                {
                    let iter_line = Line::new(stripped.line as u32);
                    let iter = self.lower_expr(region, &args[0].expr)?;
                    let bind = if matches!(strip_parens(pattern).kind, ExprKind::Var(_)) {
                        EnumerateBind::Pair(self.build_bind_target(pattern)?)
                    } else if let ExprKind::List(items) = &strip_parens(pattern).kind {
                        if items.len() == 2 {
                            if let Some(index) = self.direct_loop_target(&items[0], line)? {
                                let value = self.build_bind_target(&items[1])?;
                                EnumerateBind::Direct { index, value }
                            } else {
                                EnumerateBind::Pair(self.build_bind_target(pattern)?)
                            }
                        } else {
                            EnumerateBind::Pair(self.build_bind_target(pattern)?)
                        }
                    } else {
                        EnumerateBind::Pair(self.build_bind_target(pattern)?)
                    };
                    let body = self.lower_loop_body(body)?;
                    region.stmts.push(HirStmt::ForEnumerate {
                        line: stmt_line,
                        iter_line,
                        bind,
                        iter: iter.operand,
                        body,
                    });
                    return Ok(());
                }
            }
        }
        let iter = self.lower_expr(region, iter)?;
        let pattern = self.build_bind_pattern(pattern)?;
        let pattern_id = self.push_pattern(pattern);
        let body = self.lower_loop_body(body)?;
        region.stmts.push(HirStmt::For {
            line: stmt_line,
            pattern: pattern_id,
            iter: iter.operand,
            body,
        });
        Ok(())
    }

    fn lower_assign(
        &mut self,
        region: &mut Region,
        target: &Expr,
        op: AssignOp,
        value: &Expr,
        line: usize,
    ) -> LowerResult<()> {
        if let ExprKind::List(_) = &target.kind {
            if op != AssignOp::Set {
                return Err(LowerError::new(
                    line,
                    "assignment",
                    "compound assignment to a destructuring list pattern is not representable",
                ));
            }
            let rhs = self.lower_expr(region, value)?;
            let pattern = self.build_bind_pattern(target)?;
            let pattern_id = self.push_pattern(pattern);
            self.emit_unit(
                region,
                HirInstKind::BindPattern {
                    pattern: pattern_id,
                    value: rhs.operand,
                },
                line,
            );
            return Ok(());
        }

        if let ExprKind::Var(name) = &target.kind {
            let rhs = self.lower_expr(region, value)?;
            let binding = self.resolve_value_target(name, line)?;
            if let Some(binary_op) = op.binary() {
                let root = match binding {
                    ValueTarget::Local(local) => SlotRef::Local(local),
                    ValueTarget::Global(global) => SlotRef::Global(global),
                    ValueTarget::Import { slot, name } => SlotRef::Import { slot, name },
                };
                let place = Place {
                    root,
                    segments: Vec::new(),
                };
                self.emit_unit(
                    region,
                    HirInstKind::AssignPlace {
                        place,
                        value: rhs.operand,
                        op: Some(binary_op),
                    },
                    line,
                );
            } else {
                self.bind_target_value(region, binding, rhs.operand, line);
            }
            return Ok(());
        }

        // Place target: RHS first, then index sub-expressions left-to-right.
        let rhs = self.lower_expr(region, value)?;
        let Some((root, raw_segments)) = decompose_place_target(target) else {
            self.emit_raise(region, "value", "invalid assignment target", line);
            return Ok(());
        };
        let mut segments = Vec::with_capacity(raw_segments.len());
        for segment in raw_segments {
            match segment {
                RawSeg::Key(name) => {
                    segments.push(PlaceSegment::Attr(self.intern_name(name)));
                }
                RawSeg::Index(key_expr) => {
                    let key = self.lower_expr(region, key_expr)?;
                    segments.push(PlaceSegment::Index(key.operand));
                }
            }
        }
        let root = self.resolve_slot_ref(&root, line);
        let place = Place { root, segments };
        self.emit_unit(
            region,
            HirInstKind::AssignPlace {
                place,
                value: rhs.operand,
                op: op.binary(),
            },
            line,
        );
        Ok(())
    }

    fn build_bind_pattern(&mut self, expr: &Expr) -> LowerResult<Pattern> {
        match &expr.kind {
            ExprKind::Paren(inner) => self.build_bind_pattern(inner),
            ExprKind::Var(name) => Ok(Pattern::Bind(self.resolve_value_target(name, expr.line)?)),
            ExprKind::List(items) => {
                let mut patterns = Vec::with_capacity(items.len());
                for item in items {
                    patterns.push(self.build_bind_pattern(item)?);
                }
                Ok(Pattern::List(patterns))
            }
            _ => Err(LowerError::new(
                expr.line,
                "pattern",
                "invalid destructuring pattern",
            )),
        }
    }

    // -----------------------------------------------------------------------
    // Expressions
    // -----------------------------------------------------------------------

    fn lower_nested_function(
        &mut self,
        node_ptr: usize,
        name: Option<&str>,
        params: &[Param],
        body: &[Stmt],
        is_async: bool,
        line: usize,
    ) -> LowerResult<FunctionId> {
        let scope_id = *self.analysis.child_scopes.get(&node_ptr).ok_or_else(|| {
            LowerError::new(
                line,
                "function",
                "missing analyzed scope for nested function",
            )
        })?;
        let display_name = name.unwrap_or("<function>");
        let child = lower_function_impl(
            self.module,
            self.analysis,
            scope_id,
            display_name,
            params,
            body,
            is_async,
            false,
            false,
            true,
        )?;
        let id = FunctionId(self.function.children.len() as u32);
        self.function.children.push(child);
        Ok(id)
    }

    fn lower_expr(&mut self, region: &mut Region, expr: &Expr) -> LowerResult<LoweredExpr> {
        let line = expr.line;
        match &expr.kind {
            ExprKind::NoneLit => Ok(self.const_operand(Value::None)),
            ExprKind::BoolLit(value) => Ok(self.const_operand(Value::Bool(*value))),
            ExprKind::NumberLit(value) => Ok(self.const_operand(Value::Number(*value))),
            ExprKind::StrLit(value) => Ok(self.const_operand(Value::str(value))),
            ExprKind::BytesLit(value) => Ok(self.const_operand(Value::bytes(value.clone()))),
            ExprKind::FormattedString(parts) => {
                let mut lowered_parts = Vec::with_capacity(parts.len());
                for part in parts {
                    match part {
                        FormattedPart::Text(text) => {
                            lowered_parts.push(FormatPart::Text(text.clone()));
                        }
                        FormattedPart::Expr(inner) => {
                            let value = self.lower_expr(region, inner)?;
                            lowered_parts.push(FormatPart::Value(value.operand));
                        }
                    }
                }
                Ok(self.emit_value(
                    region,
                    HirInstKind::Format(lowered_parts),
                    line,
                    ValueClass::Owned,
                ))
            }
            ExprKind::Var(name) => self.emit_load_var(region, name, line),
            ExprKind::Paren(inner) => self.lower_expr(region, inner),
            ExprKind::List(items) => {
                let mut operands = Vec::with_capacity(items.len());
                for item in items {
                    operands.push(self.lower_expr(region, item)?.operand);
                }
                Ok(self.emit_value(region, HirInstKind::List(operands), line, ValueClass::Owned))
            }
            ExprKind::Map(pairs) => self.lower_map_literal(region, pairs, line),
            ExprKind::Unary(op, operand) => match op {
                UnaryOp::Await => {
                    let value = self.lower_expr(region, operand)?;
                    Ok(self.emit_value(
                        region,
                        HirInstKind::Await(value.operand),
                        line,
                        ValueClass::Unknown,
                    ))
                }
                _ => {
                    let value = self.lower_expr(region, operand)?;
                    Ok(self.emit_value(
                        region,
                        HirInstKind::Unary {
                            op: *op,
                            value: value.operand,
                        },
                        line,
                        ValueClass::Scalar,
                    ))
                }
            },
            ExprKind::Binary(op, left, right) => match op {
                BinaryOp::And | BinaryOp::Or => self.lower_logical(region, *op, left, right, line),
                _ => {
                    let left_value = self.lower_expr(region, left)?;
                    let right_value = self.lower_expr(region, right)?;
                    let class = match op {
                        BinaryOp::Add | BinaryOp::Mul => {
                            if left_value.class == ValueClass::Scalar
                                && right_value.class == ValueClass::Scalar
                            {
                                ValueClass::Scalar
                            } else {
                                ValueClass::Unknown
                            }
                        }
                        _ => ValueClass::Scalar,
                    };
                    Ok(self.emit_value(
                        region,
                        HirInstKind::Binary {
                            op: *op,
                            lhs: left_value.operand,
                            rhs: right_value.operand,
                        },
                        line,
                        class,
                    ))
                }
            },
            ExprKind::IfExpr {
                cond,
                then_expr,
                else_expr,
            } => self.lower_if_expr(region, cond, then_expr, else_expr, line),
            ExprKind::Index(object, index) => {
                // A simple local base is not loaded until the index operation
                // runs in the legacy compiler; the key is computed first so
                // key errors/overflow win over an uninitialized base local,
                // while base expression side effects still precede key effects.
                let local_base = match &strip_parens(object).kind {
                    ExprKind::Var(name) => self.scope().local_slot(name).is_some(),
                    _ => false,
                };
                let (base, key) = if local_base {
                    let index = self.lower_expr(region, index)?;
                    let object = self.lower_expr(region, object)?;
                    (object.operand, index.operand)
                } else {
                    let object = self.lower_expr(region, object)?;
                    let index = self.lower_expr(region, index)?;
                    (object.operand, index.operand)
                };
                Ok(self.emit_value(
                    region,
                    HirInstKind::Index {
                        base,
                        key,
                    },
                    line,
                    ValueClass::Unknown,
                ))
            }
            ExprKind::Slice {
                object,
                start,
                stop,
                step,
            } => {
                let object = self.lower_expr(region, object)?;
                let start = match start {
                    Some(expr) => Some(self.lower_expr(region, expr)?.operand),
                    None => None,
                };
                let stop = match stop {
                    Some(expr) => Some(self.lower_expr(region, expr)?.operand),
                    None => None,
                };
                let step = match step {
                    Some(expr) => Some(self.lower_expr(region, expr)?.operand),
                    None => None,
                };
                Ok(self.emit_value(
                    region,
                    HirInstKind::Slice {
                        base: object.operand,
                        bounds: SliceBounds { start, stop, step },
                    },
                    line,
                    ValueClass::Owned,
                ))
            }
            ExprKind::Get(object, name) => {
                let export = self.export_slot_for_expr(object, name);
                let object = self.lower_expr(region, object)?;
                let attr = self.intern_name(name);
                Ok(self.emit_value(
                    region,
                    HirInstKind::GetAttr {
                        base: object.operand,
                        attr,
                        export,
                    },
                    line,
                    ValueClass::Unknown,
                ))
            }
            ExprKind::Function {
                name,
                params,
                body,
                is_async,
            } => {
                let node_ptr = expr as *const Expr as usize;
                let child_id = self.lower_nested_function(
                    node_ptr,
                    name.as_deref(),
                    params,
                    body,
                    *is_async,
                    line,
                )?;
                Ok(self.emit_value(
                    region,
                    HirInstKind::MakeClosure(child_id),
                    line,
                    ValueClass::Owned,
                ))
            }
            ExprKind::Call(callee, args) => {
                if let ExprKind::Get(receiver, method) = &callee.kind {
                    self.lower_method_call(region, receiver, method, args, line)
                } else {
                    self.lower_call(region, callee, args, line)
                }
            }
            ExprKind::Construct { head, fields } => {
                self.lower_construct(region, head, fields, line)
            }
            ExprKind::Match { scrutinee, arms } => self
                .lower_match_impl(region, scrutinee, arms, line, true)?
                .ok_or_else(|| {
                    LowerError::new(line, "match", "match expression did not produce a value")
                }),
        }
    }

    fn export_slot_for_expr(&self, object: &Expr, attr: &str) -> Option<ExportSlot> {
        let object = strip_parens(object);
        let ExprKind::Var(binding) = &object.kind else {
            return None;
        };
        let scope = self.scope();
        if scope.local_slot(binding).is_some() || scope.capture_map.contains_key(binding) {
            return None;
        }
        self.module
            .namespace_export_slot(binding, attr)
            .map(ExportSlot)
    }

    fn lower_map_literal(
        &mut self,
        region: &mut Region,
        pairs: &[(Expr, Expr)],
        line: usize,
    ) -> LowerResult<LoweredExpr> {
        let mut lowered = Vec::with_capacity(pairs.len());
        for (key_expr, value_expr) in pairs {
            let key = self.lower_expr(region, key_expr)?;
            // Dynamic keys are validated immediately after key evaluation and
            // before the paired value expression, matching the legacy
            // VALIDATE_MAP_KEY / MAKE_MAP_SRC timing. Statically valid
            // constants need no check; invalid constants raise immediately.
            match key.operand {
                Operand::Const(const_id) => {
                    let key_value = self.function.constants[const_id.index()].clone();
                    if let Err(error) = validate_map_key(&key_value, key_expr.line) {
                        self.emit_raise(region, error.kind(), error.msg(), key_expr.line);
                    }
                }
                Operand::Value(_) => {
                    self.emit_unit(
                        region,
                        HirInstKind::ValidateMapKey(key.operand),
                        key_expr.line,
                    );
                }
            }
            let value = self.lower_expr(region, value_expr)?;
            lowered.push((key.operand, value.operand));
        }
        Ok(self.emit_value(region, HirInstKind::Map(lowered), line, ValueClass::Owned))
    }

    fn lower_if_expr(
        &mut self,
        region: &mut Region,
        cond: &Expr,
        then_expr: &Expr,
        else_expr: &Expr,
        line: usize,
    ) -> LowerResult<LoweredExpr> {
        let cond = self.lower_expr(region, cond)?;
        let temp = self.alloc_temp_local("if-expr")?;
        let mut then_region = Region::default();
        let then_value = self.lower_expr(&mut then_region, then_expr)?;
        self.emit_unit(
            &mut then_region,
            HirInstKind::StoreLocal {
                local: temp,
                value: then_value.operand,
            },
            then_expr.line,
        );
        let mut else_region = Region::default();
        let else_value = self.lower_expr(&mut else_region, else_expr)?;
        self.emit_unit(
            &mut else_region,
            HirInstKind::StoreLocal {
                local: temp,
                value: else_value.operand,
            },
            else_expr.line,
        );
        let result_class = join_class(then_value.class, else_value.class);
        region.stmts.push(HirStmt::If {
            line: Line::new(line as u32),
            cond: cond.operand,
            then_region,
            else_region,
        });
        Ok(self.load_temp_and_clear(region, temp, line, result_class))
    }

    fn lower_logical(
        &mut self,
        region: &mut Region,
        op: BinaryOp,
        left: &Expr,
        right: &Expr,
        line: usize,
    ) -> LowerResult<LoweredExpr> {
        let left = self.lower_expr(region, left)?;
        let temp = self.alloc_temp_local(match op {
            BinaryOp::And => "and",
            _ => "or",
        })?;
        let true_operand = self.const_operand(Value::Bool(true)).operand;
        let false_operand = self.const_operand(Value::Bool(false)).operand;
        let mut then_region = Region::default();
        let mut else_region = Region::default();
        match op {
            BinaryOp::And => {
                let right = self.lower_expr(&mut then_region, right)?;
                let truthy = self.emit_value(
                    &mut then_region,
                    HirInstKind::Truthy(right.operand),
                    line,
                    ValueClass::Scalar,
                );
                self.emit_unit(
                    &mut then_region,
                    HirInstKind::StoreLocal {
                        local: temp,
                        value: truthy.operand,
                    },
                    line,
                );
                self.emit_unit(
                    &mut else_region,
                    HirInstKind::StoreLocal {
                        local: temp,
                        value: false_operand,
                    },
                    line,
                );
            }
            BinaryOp::Or => {
                self.emit_unit(
                    &mut then_region,
                    HirInstKind::StoreLocal {
                        local: temp,
                        value: true_operand,
                    },
                    line,
                );
                let right = self.lower_expr(&mut else_region, right)?;
                let truthy = self.emit_value(
                    &mut else_region,
                    HirInstKind::Truthy(right.operand),
                    line,
                    ValueClass::Scalar,
                );
                self.emit_unit(
                    &mut else_region,
                    HirInstKind::StoreLocal {
                        local: temp,
                        value: truthy.operand,
                    },
                    line,
                );
            }
            _ => unreachable!("lower_logical only handles and/or"),
        }
        region.stmts.push(HirStmt::If {
            line: Line::new(line as u32),
            cond: left.operand,
            then_region,
            else_region,
        });
        Ok(self.load_temp_and_clear(region, temp, line, ValueClass::Scalar))
    }

    fn lower_call_args(
        &mut self,
        region: &mut Region,
        args: &[CallArg],
    ) -> LowerResult<(Vec<Operand>, Vec<(NameId, Operand)>)> {
        let mut positional = Vec::new();
        let mut keywords = Vec::new();
        for arg in args {
            let value = self.lower_expr(region, &arg.expr)?;
            if let Some(keyword) = &arg.keyword {
                let name = self.intern_name(keyword);
                keywords.push((name, value.operand));
            } else {
                positional.push(value.operand);
            }
        }
        Ok((positional, keywords))
    }

    fn lower_call(
        &mut self,
        region: &mut Region,
        callee: &Expr,
        args: &[CallArg],
        line: usize,
    ) -> LowerResult<LoweredExpr> {
        let callee = self.lower_expr(region, callee)?;
        let (args, kwargs) = self.lower_call_args(region, args)?;
        Ok(self.emit_value(
            region,
            HirInstKind::Call {
                callee: callee.operand,
                args,
                kwargs,
            },
            line,
            ValueClass::Unknown,
        ))
    }

    fn lower_method_call(
        &mut self,
        region: &mut Region,
        receiver: &Expr,
        method: &str,
        args: &[CallArg],
        line: usize,
    ) -> LowerResult<LoweredExpr> {
        let receiver_place = decompose_place_target(receiver);
        let export = match &receiver_place {
            Some((root, raw)) if raw.is_empty() && self.module.imports.contains(root) => self
                .module
                .namespace_export_slot(root, method)
                .map(ExportSlot),
            _ => None,
        };
        // Method evaluation order: all arguments first, then the receiver
        // (place index sub-expressions left-to-right, or value expression).
        let (arg_operands, kwargs) = self.lower_call_args(region, args)?;
        let receiver = if let Some((root, raw_segments)) = receiver_place {
            let mut segments = Vec::with_capacity(raw_segments.len());
            for segment in raw_segments {
                match segment {
                    RawSeg::Key(name) => {
                        segments.push(PlaceSegment::Attr(self.intern_name(name)));
                    }
                    RawSeg::Index(key_expr) => {
                        let key = self.lower_expr(region, key_expr)?;
                        segments.push(PlaceSegment::Index(key.operand));
                    }
                }
            }
            let root = self.resolve_slot_ref(&root, line);
            MethodReceiver::Place(Place { root, segments })
        } else {
            MethodReceiver::Value(self.lower_expr(region, receiver)?.operand)
        };
        let method_id = MethodId::from_name(method);
        let method_flags = method_id.flags();
        let method = self.intern_name(method);
        Ok(self.emit_value(
            region,
            HirInstKind::MethodCall {
                receiver,
                method,
                method_id,
                method_flags,
                args: arg_operands,
                kwargs,
                export,
            },
            line,
            ValueClass::Unknown,
        ))
    }

    fn lower_construct(
        &mut self,
        region: &mut Region,
        head: &Expr,
        fields: &[(String, Expr)],
        line: usize,
    ) -> LowerResult<LoweredExpr> {
        let mut segs = Vec::new();
        let is_dotted = !matches!(head.kind, ExprKind::Var(_))
            && collect_dotted_path(head, &mut segs)
            && segs.len() >= 2;
        let head = if is_dotted {
            let root = segs[0].to_string();
            let prefix_len = segs.len() - 1;
            let mut current = self.emit_load_var(region, &root, line)?;
            for (offset, seg) in segs[1..prefix_len].iter().enumerate() {
                let attr = self.intern_name(seg);
                let export = if offset == 0 {
                    self.module.namespace_export_slot(&root, seg).map(ExportSlot)
                } else {
                    None
                };
                current = self.emit_value(
                    region,
                    HirInstKind::GetAttr {
                        base: current.operand,
                        attr,
                        export,
                    },
                    line,
                    ValueClass::Unknown,
                );
            }
            let last = self.intern_name(segs[prefix_len]);
            let prepared = self.emit_multi(
                region,
                HirInstKind::PrepareConstructHead {
                    head: current.operand,
                    name: last,
                },
                &[ValueClass::Unknown, ValueClass::Scalar],
                line,
            );
            ConstructHead::Dotted {
                head: Operand::Value(prepared[0]),
                variant_selected: Operand::Value(prepared[1]),
                variant: last,
            }
        } else {
            let head_value = self.lower_expr(region, head)?;
            self.emit_unit(
                region,
                HirInstKind::CheckConstructHead(head_value.operand),
                line,
            );
            ConstructHead::Value(head_value.operand)
        };
        let mut lowered_fields = Vec::with_capacity(fields.len());
        for (name, expr) in fields {
            let value = self.lower_expr(region, expr)?;
            let name = self.intern_name(name);
            lowered_fields.push((name, value.operand));
        }
        Ok(self.emit_value(
            region,
            HirInstKind::Construct {
                head,
                fields: lowered_fields,
            },
            line,
            ValueClass::Owned,
        ))
    }

    fn resolve_pattern_head_root(&mut self, name: &str) -> PatternHeadRoot {
        if let Some(slot) = self.scope().local_slot(name) {
            return PatternHeadRoot::Slot(SlotRef::Local(LocalId(slot)));
        }
        if let Some(&idx) = self.scope().capture_map.get(name) {
            return PatternHeadRoot::Slot(SlotRef::Capture(CaptureIdx(idx)));
        }
        if self.module.imports.contains(name) {
            let slot = ImportSlot(self.module.import_slot(name).unwrap_or(IMPORT_SLOT_NONE));
            let name = self.intern_name(name);
            return PatternHeadRoot::Slot(SlotRef::Import { slot, name });
        }
        if let Some(&slot) = self.module.globals.get(name) {
            return PatternHeadRoot::Slot(SlotRef::Global(GlobalSlot(slot)));
        }
        if let Some((_, builtin)) = builtin_static(name) {
            let id = self.intern_const(Value::BuiltinRef(builtin));
            return PatternHeadRoot::Const(id);
        }
        let name = self.intern_name(name);
        if self.module.dynamic {
            PatternHeadRoot::Slot(SlotRef::Name(name))
        } else {
            PatternHeadRoot::Undefined(name)
        }
    }

    fn lower_match_impl(
        &mut self,
        region: &mut Region,
        scrutinee: &Expr,
        arms: &[MatchArm],
        line: usize,
        want_value: bool,
    ) -> LowerResult<Option<LoweredExpr>> {
        let scrutinee = self.lower_expr(region, scrutinee)?;
        let temp = if want_value {
            Some(self.alloc_temp_local("match")?)
        } else {
            None
        };
        let mut lowered_arms = Vec::with_capacity(arms.len());
        let mut result_class: Option<ValueClass> = None;

        for arm in arms {
            let pattern = self.lower_match_pattern(&arm.pattern, line)?;
            let pattern = self.push_pattern(pattern);
            let guard = match &arm.guard {
                Some(guard_expr) => {
                    let mut guard_region = Region::default();
                    let value = self.lower_expr(&mut guard_region, guard_expr)?;
                    Some(HirMatchGuard {
                        region: guard_region,
                        value: value.operand,
                        line: Line::new(guard_expr.line as u32),
                    })
                }
                None => None,
            };

            let mut body = Region::default();
            let (result, result_line, arm_class) = match &arm.body {
                MatchBody::Expr(expr) => {
                    let value = self.lower_expr(&mut body, expr)?;
                    (
                        Some(value.operand),
                        Line::new(expr.line as u32),
                        value.class,
                    )
                }
                MatchBody::Block(stmts) => {
                    self.lower_statements(&mut body, stmts)?;
                    let none_line = stmts.last().map(|stmt| stmt.line).unwrap_or(line);
                    (None, Line::new(none_line as u32), ValueClass::Scalar)
                }
            };
            result_class = Some(match result_class {
                Some(existing) => join_class(existing, arm_class),
                None => arm_class,
            });
            lowered_arms.push(HirMatchArm {
                pattern,
                guard,
                body,
                result,
                result_line,
            });
        }

        region.stmts.push(HirStmt::Match {
            line: Line::new(line as u32),
            scrutinee: scrutinee.operand,
            arms: lowered_arms,
            result: temp.map(|temp| BindTarget::Slot(ValueTarget::Local(temp))),
        });
        match temp {
            Some(temp) => Ok(Some(self.load_temp_and_clear(
                region,
                temp,
                line,
                result_class.unwrap_or(ValueClass::Scalar),
            ))),
            None => Ok(None),
        }
    }

    fn lower_match_pattern(&mut self, pattern: &AstPattern, line: usize) -> LowerResult<Pattern> {
        match pattern {
            AstPattern::Wildcard => Ok(Pattern::Wildcard),
            AstPattern::Binding(name) => Ok(Pattern::Bind(self.resolve_value_target(name, line)?)),
            AstPattern::NoneLit => {
                let id = self.intern_const(Value::None);
                Ok(Pattern::Literal(id))
            }
            AstPattern::BoolLit(value) => {
                let id = self.intern_const(Value::Bool(*value));
                Ok(Pattern::Literal(id))
            }
            AstPattern::NumberLit(value) => {
                let id = self.intern_const(Value::Number(*value));
                Ok(Pattern::Literal(id))
            }
            AstPattern::StrLit(value) => {
                let id = self.intern_const(Value::str(value));
                Ok(Pattern::Literal(id))
            }
            AstPattern::BytesLit(value) => {
                let id = self.intern_const(Value::bytes(value.clone()));
                Ok(Pattern::Literal(id))
            }
            AstPattern::Variant {
                head,
                variant,
                fields,
            } => {
                let root_name = head.first().ok_or_else(|| {
                    LowerError::new(line, "pattern", "variant pattern requires a head path")
                })?;
                let root = self.resolve_pattern_head_root(root_name);
                let mut lowered_head = Vec::with_capacity(head.len());
                for segment in head {
                    lowered_head.push(self.intern_name(segment));
                }
                let variant_id = self.intern_name(variant);
                let mut lowered_fields = Vec::with_capacity(fields.len());
                for (field_name, subpattern) in fields {
                    let field_name = self.intern_name(field_name);
                    let subpattern = self.lower_match_pattern(subpattern, line)?;
                    lowered_fields.push((field_name, subpattern));
                }
                Ok(Pattern::Variant {
                    root,
                    head: lowered_head,
                    variant: variant_id,
                    fields: lowered_fields,
                    resolved_head: None,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use levitas_syntax::parse_source;

    fn context_from_stmts(stmts: &[Stmt]) -> ModuleContext {
        let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(stmts)
            .into_iter()
            .collect();
        names.sort();
        let globals = names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.clone(), index as u16))
            .collect();
        ModuleContext {
            globals,
            ..Default::default()
        }
    }

    fn lower_source(source: &str) -> HirFunction {
        let stmts = parse_source(source).expect("parse");
        let module = context_from_stmts(&stmts);
        lower_program(&stmts, &module, RootOptions::default()).expect("lower")
    }

    fn try_lower_source(source: &str) -> LowerResult<HirFunction> {
        let stmts = parse_source(source).expect("parse");
        let module = context_from_stmts(&stmts);
        lower_program(&stmts, &module, RootOptions::default())
    }

    fn insts_in(region: &Region) -> Vec<&HirInst> {
        let mut out = Vec::new();
        fn walk<'a>(region: &'a Region, out: &mut Vec<&'a HirInst>) {
            for stmt in &region.stmts {
                match stmt {
                    HirStmt::Inst(inst) => out.push(inst),
                    HirStmt::Bind { value_insts, .. } => out.extend(value_insts.iter()),
                    HirStmt::If {
                        then_region,
                        else_region,
                        ..
                    } => {
                        walk(then_region, out);
                        walk(else_region, out);
                    }
                    HirStmt::While { body, .. }
                    | HirStmt::For { body, .. }
                    | HirStmt::ForRange { body, .. }
                    | HirStmt::ForEnumerate { body, .. }
                    | HirStmt::InlineRegion { body, .. } => walk(body, out),
                    HirStmt::Match { arms, .. } => {
                        for arm in arms {
                            walk(&arm.body, out);
                        }
                    }
                    HirStmt::Try {
                        try_region,
                        catch_region,
                        finally_region,
                        ..
                    } => {
                        walk(try_region, out);
                        if let Some(region) = catch_region {
                            walk(region, out);
                        }
                        if let Some(region) = finally_region {
                            walk(region, out);
                        }
                    }
                    HirStmt::Return { .. }
                    | HirStmt::ReplResult { .. }
                    | HirStmt::Break { .. }
                    | HirStmt::Continue { .. }
                    | HirStmt::Throw { .. }
                    | HirStmt::Cleanup(_) => {}
                }
            }
        }
        walk(region, &mut out);
        out
    }

    #[test]
    fn lower_function_entrypoint_and_root_options() {
        let source = "function f(a) {\n  return a\n}\n";
        let stmts = parse_source(source).expect("parse");
        let StmtKind::FnDef { params, body, .. } = &stmts[0].kind else {
            panic!("expected FnDef");
        };
        let function = lower_function(Some("f"), params, body, false, &ModuleContext::default())
            .expect("lower standalone function");
        assert!(function.is_function);
        assert_eq!(function.name, "f");
        assert_eq!(function.self_slot, Some(LocalId(0)));
        assert_eq!(
            function
                .local_decls
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>(),
            vec!["f", "a"]
        );
        assert_eq!(
            function.params,
            vec![ParamDecl { default: None,
                name: "a".to_string(),
                local: LocalId(1),
                has_default: false,
            }]
        );
        assert_eq!(function.body.stmts.len(), 2);
        assert!(matches!(
            function.body.stmts[1],
            HirStmt::Return { value: Some(Operand::Value(_)), .. }
        ));

        let root = lower_program(
            &[],
            &ModuleContext::default(),
            RootOptions {
                flow_line_zero: true,
                repl_result: true,
            },
        )
        .expect("lower empty root");
        assert!(!root.is_function);
        assert!(root.flow_line_zero);
        assert!(root.repl_result);
        assert!(root.body.stmts.is_empty());
    }

    #[test]
    fn lowers_root_statements_with_lines_constants_and_classes() {
        let function = lower_source("x = 1\ny = \"hi\"\nz = [x, y]\nm = {\"k\": true}\n");
        assert!(!function.is_function);
        assert!(function.local_decls.is_empty());
        assert_eq!(function.body.stmts.len(), 8);

        let insts = insts_in(&function.body);
        let list = insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::List(_)))
            .expect("list op");
        assert_eq!(list.line, Line::new(3));
        let list_value = list.results[0];
        assert_eq!(function.value_class(list_value), Some(ValueClass::Owned));
        match &list.kind {
            HirInstKind::List(items) => {
                assert_eq!(items.len(), 2);
                assert!(matches!(items[0], Operand::Value(_)));
                assert!(matches!(items[1], Operand::Value(_)));
            }
            _ => unreachable!(),
        }

        let map = insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Map(_)))
            .expect("map op");
        assert_eq!(map.line, Line::new(4));
        assert_eq!(
            function.value_class(map.results[0]),
            Some(ValueClass::Owned)
        );
        match &map.kind {
            HirInstKind::Map(pairs) => {
                assert_eq!(pairs.len(), 1);
                assert!(matches!(pairs[0].0, Operand::Const(_)));
                assert!(matches!(pairs[0].1, Operand::Const(_)));
            }
            _ => unreachable!(),
        }

        let loads: Vec<_> = insts
            .iter()
            .filter(|inst| matches!(inst.kind, HirInstKind::LoadGlobal(_)))
            .collect();
        assert_eq!(loads.len(), 2);
        assert!(loads.iter().all(|inst| inst.line == Line::new(3)));
        for load in &loads {
            assert_eq!(
                function.value_class(load.results[0]),
                Some(ValueClass::Unknown)
            );
        }

        let stores: Vec<_> = function
            .body
            .stmts
            .iter()
            .filter_map(|stmt| match stmt {
                HirStmt::Inst(inst) => match &inst.kind {
                    HirInstKind::StoreGlobal { .. } => Some(inst.line),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            stores,
            vec![Line::new(1), Line::new(2), Line::new(3), Line::new(4)]
        );
        assert!(matches!(
            &function.constants[0],
            Value::Number(Number::Int(1))
        ));
    }

    #[test]
    fn lowers_functions_locals_captures_and_children() {
        let function = lower_source(
            "g = 1\nfunction outer(a) {\n  local = a + g\n  function inner(b) {\n    return b + local + a\n  }\n  return inner\n}\n",
        );
        assert_eq!(function.children.len(), 1);
        let outer = &function.children[0];
        assert_eq!(outer.name, "outer");
        assert!(outer.is_function);
        assert!(!outer.is_async);
        assert_eq!(outer.self_slot, Some(LocalId(0)));
        assert_eq!(
            outer
                .local_decls
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>(),
            vec!["outer", "a", "inner", "local"]
        );
        assert_eq!(
            outer.params,
            vec![ParamDecl { default: None,
                name: "a".to_string(),
                local: LocalId(1),
                has_default: false,
            }]
        );
        assert!(outer.capture_sources.is_empty());
        assert_eq!(outer.children.len(), 1);

        let inner = &outer.children[0];
        assert_eq!(inner.name, "inner");
        assert_eq!(
            inner
                .local_decls
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>(),
            vec!["inner", "b"]
        );
        assert_eq!(inner.self_slot, Some(LocalId(0)));
        assert_eq!(
            inner.capture_sources,
            vec![
                CaptureSource::ParentLocal(LocalId(3)),
                CaptureSource::ParentLocal(LocalId(1)),
            ]
        );

        let outer_insts = insts_in(&outer.body);
        assert!(outer_insts.iter().any(|inst| matches!(
            &inst.kind,
            HirInstKind::Binary {
                op: BinaryOp::Add,
                ..
            }
        ) && inst.line == Line::new(3)));
        assert!(outer_insts.iter().any(|inst| matches!(
            &inst.kind,
            HirInstKind::StoreLocal { local, .. } if *local == LocalId(3)
        ) && inst.line == Line::new(3)));
        assert!(outer_insts.iter().any(|inst| matches!(
            &inst.kind,
            HirInstKind::LoadGlobal(GlobalSlot(0))
        ) && inst.line == Line::new(3)));

        let inner_insts = insts_in(&inner.body);
        let captures: Vec<_> = inner_insts
            .iter()
            .filter_map(|inst| match inst.kind {
                HirInstKind::LoadCapture(idx) => Some((idx, inst.line)),
                _ => None,
            })
            .collect();
        assert_eq!(
            captures,
            vec![(CaptureIdx(0), Line::new(5)), (CaptureIdx(1), Line::new(5)),]
        );
        assert!(inner_insts.iter().any(|inst| matches!(
            &inst.kind,
            HirInstKind::LoadLocal(local) if *local == LocalId(1)
        ) && inst.line == Line::new(5)));
        for inst in inner_insts {
            if !matches!(
                inst.kind,
                HirInstKind::StoreLocal { .. }
                    | HirInstKind::LoadLocal(_)
                    | HirInstKind::LoadCapture(_)
                    | HirInstKind::LoadGlobal(_)
                    | HirInstKind::Binary { .. }
                    | HirInstKind::StoreGlobal { .. }
                    | HirInstKind::AssignPlace { .. }
                    | HirInstKind::BindPattern { .. }
                    | HirInstKind::Raise { .. }
                    | HirInstKind::Throw(_)
                    | HirInstKind::NoMatch(_)
                    | HirInstKind::Const(_)
                    | HirInstKind::Call { .. }
                    | HirInstKind::MethodCall { .. }
                    | HirInstKind::MakeClosure(_)
                    | HirInstKind::List(_)
                    | HirInstKind::Map(_)
                    | HirInstKind::Format(_)
                    | HirInstKind::Slice { .. }
                    | HirInstKind::Construct { .. }
                    | HirInstKind::GetAttr { .. }
                    | HirInstKind::Index { .. }
                    | HirInstKind::Await(_)
                    | HirInstKind::Unary { .. }
                    | HirInstKind::Truthy(_)
                    | HirInstKind::LoadImport { .. }
                    | HirInstKind::LoadName(_)
                    | HirInstKind::LoadUndefined(_)
                    | HirInstKind::ReadPlace(_)
                    | HirInstKind::TestPattern { .. }
                    | HirInstKind::ResolveVariantHead { .. }
            ) {
                assert_eq!(inst.results.len(), 1);
                assert!(inner.value_class(inst.results[0]).is_some());
            }
        }
    }

    #[test]
    fn lowers_control_flow_and_recomputes_while_condition_in_body() {
        let function = lower_source(
            "function f(n) {\n  if n > 0 {\n    return 1\n  }\n  i = 0\n  total = 1\n  while i < n {\n    total += i\n    i += 1\n  }\n  return total\n}\n",
        );
        let f = &function.children[0];
        assert_eq!(
            f.local_decls
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>(),
            vec!["f", "n", "i", "total"]
        );
        assert_eq!(f.body.stmts.len(), 8);
        let HirStmt::If {
            cond, then_region, ..
        } = &f.body.stmts[2]
        else {
            panic!("expected If, got {:?}", f.body.stmts[2]);
        };
        assert!(matches!(cond, Operand::Value(_)));
        assert!(matches!(
            then_region.stmts.as_slice(),
            [HirStmt::Return { value: Some(Operand::Const(_)), .. }]
        ));
        assert!(matches!(
            f.body.stmts[3],
            HirStmt::Inst(HirInst {
                kind: HirInstKind::StoreLocal { local: LocalId(2), .. },
                line,
                ..
            }) if line == Line::new(5)
        ));
        assert!(matches!(
            f.body.stmts[4],
            HirStmt::Inst(HirInst {
                kind: HirInstKind::StoreLocal { local: LocalId(3), .. },
                line,
                ..
            }) if line == Line::new(6)
        ));

        let HirStmt::While { cond, body, ..} = &f.body.stmts[5] else {
            panic!("expected While, got {:?}", f.body.stmts[5]);
        };
        let true_id = cond
            .as_const()
            .expect("while wrapper condition is constant true");
        assert_eq!(f.constants[true_id.index()], Value::Bool(true));
        assert!(matches!(
            body.stmts[0],
            HirStmt::Inst(HirInst {
                kind: HirInstKind::LoadLocal(LocalId(2)),
                line,
                ..
            }) if line == Line::new(7)
        ));
        assert!(matches!(
            body.stmts[1],
            HirStmt::Inst(HirInst {
                kind: HirInstKind::LoadLocal(LocalId(1)),
                line,
                ..
            }) if line == Line::new(7)
        ));
        assert!(matches!(
            body.stmts[2],
            HirStmt::Inst(HirInst {
                kind: HirInstKind::Binary { op: BinaryOp::Lt, .. },
                line,
                ..
            }) if line == Line::new(7)
        ));
        let HirStmt::If {
            then_region,
            else_region,
            ..
        } = &body.stmts[3]
        else {
            panic!("expected inner If");
        };
        assert!(matches!(else_region.stmts.as_slice(), [HirStmt::Break { .. }]));
        let then_insts = insts_in(then_region);
        assert!(then_insts.iter().any(|inst| matches!(
            &inst.kind,
            HirInstKind::AssignPlace { place, op: Some(BinaryOp::Add), .. }
                if place.root == SlotRef::Local(LocalId(3))
        ) && inst.line == Line::new(8)));
        assert!(then_insts.iter().any(|inst| matches!(
            &inst.kind,
            HirInstKind::AssignPlace { place, op: Some(BinaryOp::Add), .. }
                if place.root == SlotRef::Local(LocalId(2))
        ) && inst.line == Line::new(9)));
    }

    fn contains_flow(region: &Region, want_continue: bool) -> bool {
        region.stmts.iter().any(|stmt| match stmt {
            HirStmt::Continue { .. } => want_continue,
            HirStmt::Break { .. } => !want_continue,
            HirStmt::If {
                then_region,
                else_region,
                ..
            } => {
                contains_flow(then_region, want_continue)
                    || contains_flow(else_region, want_continue)
            }
            _ => false,
        })
    }

    #[test]
    fn lowers_for_loops_with_direct_and_destructured_patterns() {
        let function = lower_source(
            "function loops(xs) {\n  for x in xs {\n    if x == 2 {\n      continue\n    }\n    if x == 3 {\n      break\n    }\n  }\n  for [a, b] in xs {\n    print(a, b)\n  }\n}\n",
        );
        let loops = &function.children[0];
        assert_eq!(
            loops
                .local_decls
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>(),
            vec!["loops", "xs", "a", "b", "x"]
        );
        let HirStmt::For {
            pattern,
            iter,
            body,
            ..
        } = &loops.body.stmts[1]
        else {
            panic!("expected first For, got {:?}", loops.body.stmts[1]);
        };
        assert!(matches!(iter, Operand::Value(_)));
        assert_eq!(
            loops.patterns[pattern.index()],
            Pattern::Bind(ValueTarget::Local(LocalId(4)))
        );
        let first_insts = insts_in(body);
        assert!(first_insts.iter().any(|inst| matches!(
            inst.kind,
            HirInstKind::Binary {
                op: BinaryOp::Eq,
                ..
            }
        ) && inst.line == Line::new(3)));
        assert!(
            first_insts
                .iter()
                .any(|inst| matches!(inst.kind, HirInstKind::LoadLocal(LocalId(4))))
        );
        assert!(contains_flow(body, true));
        assert!(contains_flow(body, false));

        let HirStmt::For { pattern, body, .. } = &loops.body.stmts[3] else {
            panic!("expected second For, got {:?}", loops.body.stmts[3]);
        };
        assert_eq!(
            loops.patterns[pattern.index()],
            Pattern::List(vec![
                Pattern::Bind(ValueTarget::Local(LocalId(2))),
                Pattern::Bind(ValueTarget::Local(LocalId(3))),
            ])
        );
        let call = insts_in(body)
            .into_iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
            .expect("print call");
        assert_eq!(call.line, Line::new(11));
        match &call.kind {
            HirInstKind::Call { callee, args, .. } => {
                let Operand::Const(const_id) = callee else {
                    panic!("print should resolve to a static builtin constant");
                };
                assert_eq!(
                    loops.constants[const_id.index()],
                    Value::BuiltinRef("print")
                );
                assert_eq!(args.len(), 2);
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn resolves_static_builtins_imports_globals_and_namespace_exports() {
        let source = "from m import foo\nimport ns\ng = 1\nfunction f(x) {\n  y = foo(x, k=2)\n  z = length(y)\n  w = g + ns.answer\n  return w\n}\n";
        let stmts = parse_source(source).expect("parse");
        let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(&stmts)
            .into_iter()
            .collect();
        names.sort();
        let globals = names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.clone(), index as u16))
            .collect();
        let mut imports = HashSet::new();
        imports.insert("foo".to_string());
        imports.insert("ns".to_string());
        let mut import_slots = HashMap::new();
        import_slots.insert("foo".to_string(), 1);
        import_slots.insert("ns".to_string(), 2);
        let mut namespace_imports = HashMap::new();
        namespace_imports.insert("ns".to_string(), 7usize);
        let mut module_export_slots = HashMap::new();
        let mut exports = HashMap::new();
        exports.insert("answer".to_string(), 3u16);
        module_export_slots.insert(7usize, exports);
        let module = ModuleContext {
            globals,
            imports,
            import_slots,
            namespace_imports,
            module_export_slots,
            dynamic: false,
            mutable_globals: false,
        };
        let root = lower_program(&stmts, &module, RootOptions::default()).expect("lower");
        assert_eq!(root.body.stmts.len(), 3);
        assert_eq!(root.children.len(), 1);
        let f = &root.children[0];
        assert_eq!(
            f.local_decls
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>(),
            vec!["f", "x", "w", "y", "z"]
        );

        let insts = insts_in(&f.body);
        let foo_load = insts
            .iter()
            .find(|inst| {
                matches!(
                    inst.kind,
                    HirInstKind::LoadImport {
                        slot: ImportSlot(1),
                        ..
                    }
                )
            })
            .expect("foo import load");
        assert_eq!(foo_load.line, Line::new(5));
        let call = insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
            .expect("foo call");
        assert_eq!(call.line, Line::new(5));
        match &call.kind {
            HirInstKind::Call {
                callee,
                args,
                kwargs,
            } => {
                assert_eq!(callee, &Operand::Value(foo_load.results[0]));
                assert_eq!(args.len(), 1);
                assert_eq!(kwargs.len(), 1);
                assert_eq!(f.names[kwargs[0].0.index()], "k");
            }
            _ => unreachable!(),
        }

        let length_call = insts
            .iter()
            .filter(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
            .nth(1)
            .expect("length call");
        assert_eq!(length_call.line, Line::new(6));
        match &length_call.kind {
            HirInstKind::Call {
                callee,
                args,
                kwargs,
            } => {
                assert!(kwargs.is_empty());
                assert_eq!(args.len(), 1);
                let Operand::Const(const_id) = callee else {
                    panic!("length callee should be a builtin constant");
                };
                assert_eq!(f.constants[const_id.index()], Value::BuiltinRef("length"));
            }
            _ => unreachable!(),
        }

        let get_attr = insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::GetAttr { .. }))
            .expect("namespace export read");
        match &get_attr.kind {
            HirInstKind::GetAttr { attr, export, .. } => {
                assert_eq!(f.names[attr.index()], "answer");
                assert_eq!(*export, Some(ExportSlot(3)));
            }
            _ => unreachable!(),
        }
        assert_eq!(get_attr.line, Line::new(7));
        assert!(insts.iter().any(|inst| matches!(
            inst.kind,
            HirInstKind::LoadGlobal(GlobalSlot(_))
        ) && inst.line == Line::new(7)));
        assert!(insts.iter().any(|inst| matches!(
            &inst.kind,
            HirInstKind::Binary {
                op: BinaryOp::Add,
                ..
            }
        ) && inst.line == Line::new(7)));
        assert!(insts.iter().any(|inst| matches!(
            &inst.kind,
            HirInstKind::StoreLocal { local, .. } if *local == LocalId(2)
        ) && inst.line == Line::new(7)));
    }

    #[test]
    fn lowers_maps_and_numeric_constant_subtypes() {
        let function = lower_source("a = 1\nb = 1\nc = 2.0\nd = 2\ne = {\"k\": true}\n");
        let int_1 = function
            .constants
            .iter()
            .filter(|value| matches!(value, Value::Number(Number::Int(1))))
            .count();
        assert_eq!(int_1, 1);
        let int_2 = function
            .constants
            .iter()
            .filter(|value| matches!(value, Value::Number(Number::Int(2))))
            .count();
        let float_2 = function
            .constants
            .iter()
            .filter(|value| {
                matches!(
                    value,
                    Value::Number(Number::Float(value))
                        if value.to_bits() == 2.0f64.to_bits()
                )
            })
            .count();
        assert_eq!((int_2, float_2), (1, 1));
        let map = insts_in(&function.body)
            .into_iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Map(_)))
            .expect("map op");
        assert_eq!(map.line, Line::new(5));
        assert_eq!(
            function.value_class(map.results[0]),
            Some(ValueClass::Owned)
        );
    }

    #[test]
    fn lowers_method_calls_with_place_receivers_and_method_metadata() {
        let function = lower_source("function f(xs) {\n  return xs.length()\n}\n");
        let f = &function.children[0];
        let insts = insts_in(&f.body);
        let call = insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::MethodCall { .. }))
            .expect("method call");
        assert_eq!(call.line, Line::new(2));
        match &call.kind {
            HirInstKind::MethodCall {
                receiver,
                method,
                method_id,
                method_flags,
                args,
                kwargs,
                export,
            } => {
                assert_eq!(
                    receiver,
                    &MethodReceiver::Place(Place {
                        root: SlotRef::Local(LocalId(1)),
                        segments: Vec::new(),
                    })
                );
                assert_eq!(f.names[method.index()], "length");
                assert_eq!(*method_id, MethodId::Length);
                assert!(method_flags.contains(levitas_core::ops::MethodFlags::READ_ONLY));
                assert!(args.is_empty());
                assert!(kwargs.is_empty());
                assert_eq!(*export, None);
            }
            _ => unreachable!(),
        }

        let mutating = lower_source("function f(xs) {\n  xs.append(1)\n}\n");
        let f = &mutating.children[0];
        let call_insts = insts_in(&f.body);
        let call = call_insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::MethodCall { .. }))
            .expect("mutating place method call");
        assert_eq!(call.line, Line::new(2));
        match &call.kind {
            HirInstKind::MethodCall {
                receiver,
                method,
                method_id,
                method_flags,
                args,
                ..
            } => {
                assert_eq!(
                    receiver,
                    &MethodReceiver::Place(Place {
                        root: SlotRef::Local(LocalId(1)),
                        segments: Vec::new(),
                    })
                );
                assert_eq!(f.names[method.index()], "append");
                assert_eq!(*method_id, MethodId::Append);
                assert!(method_flags.contains(levitas_core::ops::MethodFlags::MUTATING_NAME));
                assert_eq!(args.len(), 1);
            }
            _ => unreachable!(),
        }

        let temp = lower_source("function f(xs) {\n  return (xs).append(1)\n}\n");
        let f = &temp.children[0];
        let call_insts = insts_in(&f.body);
        let call = call_insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::MethodCall { .. }))
            .expect("parenthesized temporary method call");
        match &call.kind {
            HirInstKind::MethodCall { receiver, .. } => {
                assert!(matches!(receiver, MethodReceiver::Value(_)));
            }
            _ => unreachable!(),
        }
    }


    #[test]
    fn lowers_record_enum_declarations_constructs_and_dotted_heads() {
        let function = lower_source(
            "record Point { x, y }\nenum Color { Red, Blue { x } }\np = Point { x: 1, y: 2 }\nc = Color.Red\n",
        );
        let insts = insts_in(&function.body);
        let record_const = insts
            .iter()
            .find(|inst| match &inst.kind {
                HirInstKind::Const(id) => {
                    matches!(function.constants[id.index()], Value::RecordType(_))
                }
                _ => false,
            })
            .expect("record type const");
        assert_eq!(record_const.line, Line::new(1));
        let enum_const = insts
            .iter()
            .find(|inst| match &inst.kind {
                HirInstKind::Const(id) => {
                    matches!(function.constants[id.index()], Value::EnumType(_))
                }
                _ => false,
            })
            .expect("enum type const");
        assert_eq!(enum_const.line, Line::new(2));
        let construct = insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Construct { .. }))
            .expect("construct");
        assert_eq!(construct.line, Line::new(3));
        assert_eq!(
            function.value_class(construct.results[0]),
            Some(ValueClass::Owned)
        );
        assert!(insts.iter().any(|inst| matches!(
            inst.kind,
            HirInstKind::CheckConstructHead(_)
        )));
        match &construct.kind {
            HirInstKind::Construct { head, fields } => {
                assert!(matches!(head, ConstructHead::Value(Operand::Value(_))));
                assert_eq!(fields.len(), 2);
                assert_eq!(function.names[fields[0].0.index()], "x");
                assert_eq!(function.names[fields[1].0.index()], "y");
            }
            _ => unreachable!(),
        }
        let get_attr = insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::GetAttr { .. }))
            .expect("nullary enum variant read");
        assert_eq!(get_attr.line, Line::new(4));
        match &get_attr.kind {
            HirInstKind::GetAttr { attr, export, .. } => {
                assert_eq!(function.names[attr.index()], "Red");
                assert_eq!(*export, None);
            }
            _ => unreachable!(),
        }

        let dotted = lower_source("record Point { x, y }\nns = Point\nq = ns.Point { x: 1 }\n");
        let dotted_insts = insts_in(&dotted.body);
        let prepare = dotted_insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::PrepareConstructHead { .. }))
            .expect("dotted head prepare");
        assert_eq!(prepare.line, Line::new(3));
        assert_eq!(prepare.results.len(), 2);
        let construct = dotted_insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Construct { .. }))
            .expect("dotted construct");
        match &construct.kind {
            HirInstKind::Construct {
                head:
                    ConstructHead::Dotted {
                        variant_selected,
                        ..
                    },
                ..
            } => {
                assert_eq!(
                    *variant_selected,
                    Operand::Value(prepare.results[1])
                );
            }
            other => panic!("expected dotted construct, got {other:?}"),
        }
    }

    #[test]
    fn lowers_match_patterns_and_dynamic_guards() {
        let function = lower_source(
            "function describe(v) {\n  return match v {\n    0 => \"zero\"\n    n if true => f\"n={n}\"\n    _ => \"other\"\n  }\n}\n",
        );
        let describe = &function.children[0];
        assert_eq!(
            describe
                .local_decls
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>(),
            vec!["describe", "v", "n", "<temp:3:match>"]
        );
        assert_eq!(describe.patterns.len(), 3);
        assert!(matches!(
            describe.patterns[0],
            Pattern::Literal(id)
                if matches!(describe.constants[id.index()], Value::Number(Number::Int(0)))
        ));
        assert_eq!(
            describe.patterns[1],
            Pattern::Bind(ValueTarget::Local(LocalId(2)))
        );
        assert_eq!(describe.patterns[2], Pattern::Wildcard);

        let HirStmt::Match { scrutinee, arms, ..} = &describe.body.stmts[1] else {
            panic!("expected Match, got {:?}", describe.body.stmts[1]);
        };
        assert!(matches!(scrutinee, Operand::Value(_)));
        assert_eq!(arms.len(), 3);
        assert!(arms[0].guard.is_none());
        let guard = arms[1].guard.as_ref().expect("constant guard preserved");
        let Some(guard_id) = guard.value.as_const() else {
            panic!("constant guard should be an operand constant");
        };
        assert_eq!(describe.constants[guard_id.index()], Value::Bool(true));
        assert!(matches!(arms[1].result, Some(Operand::Value(_))));
        assert!(matches!(arms[2].result, Some(Operand::Const(_))));
        assert!(matches!(
            describe.body.stmts[2],
            HirStmt::Inst(HirInst {
                kind: HirInstKind::LoadLocal(LocalId(3)),
                line,
                ..
            }) if line == Line::new(2)
        ));
        assert!(matches!(
            describe.body.stmts[3],
            HirStmt::Inst(HirInst { kind: HirInstKind::StoreLocal { local: LocalId(3), .. }, .. })
        ));
        assert!(matches!(
            describe.body.stmts[4],
            HirStmt::Return { value: Some(Operand::Value(_)), .. }
        ));

        let dynamic = lower_source(
            "function f(v) {\n  return match v {\n    n if n > 0 => n\n    _ => 0\n  }\n}\n",
        );
        let f = &dynamic.children[0];
        let HirStmt::Match { arms, .. } = &f.body.stmts[1] else {
            panic!("expected match");
        };
        let guard = arms[0].guard.as_ref().expect("dynamic guard preserved");
        assert_eq!(guard.line, Line::new(3));
        let guard_insts = insts_in(&guard.region);
        assert!(guard_insts.iter().any(|inst| matches!(
            inst.kind,
            HirInstKind::Binary {
                op: BinaryOp::Gt,
                ..
            }
        ) && inst.line == Line::new(3)));
    }

    #[test]
    fn lowers_match_statement_and_block_arm_without_result_temp() {
        let function = lower_source(
            "function g(v) {\n  match v {\n    _ => {\n      print(v)\n    }\n  }\n}\n",
        );
        let g = &function.children[0];
        assert_eq!(
            g.local_decls
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>(),
            vec!["g", "v"]
        );
        assert_eq!(g.body.stmts.len(), 2);
        let HirStmt::Match { arms, .. } = &g.body.stmts[1] else {
            panic!("expected Match statement");
        };
        assert_eq!(arms.len(), 1);
        assert!(arms[0].result.is_none());
        let call = insts_in(&arms[0].body)
            .into_iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
            .expect("print call in block arm");
        assert_eq!(call.line, Line::new(4));
    }

    #[test]
    fn lowers_slices_formats_unary_binary_if_expr_and_short_circuit() {
        let function = lower_source(
            "function calc(a, b) {\n  s = f\"a={a}, b={b}\"\n  part = [1, 2, 3][a:b]\n  x = -a + (if a > 0 { b } else { 2 })\n  y = a and b or not a\n  return [s, part, x, y]\n}\n",
        );
        let calc = &function.children[0];
        let local_names: Vec<_> = calc
            .local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect();
        assert_eq!(
            &local_names[..7],
            &["calc", "a", "b", "part", "s", "x", "y"]
        );
        assert_eq!(local_names.len(), 10);
        assert!(
            local_names[7..]
                .iter()
                .all(|name| name.starts_with("<temp:"))
        );

        let insts = insts_in(&calc.body);
        let format = insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Format(_)))
            .expect("format");
        assert_eq!(format.line, Line::new(2));
        assert_eq!(calc.value_class(format.results[0]), Some(ValueClass::Owned));
        match &format.kind {
            HirInstKind::Format(parts) => {
                assert_eq!(parts.len(), 4);
                assert!(matches!(&parts[0], FormatPart::Text(text) if text == "a="));
                assert!(matches!(&parts[1], FormatPart::Value(Operand::Value(_))));
                assert!(matches!(&parts[2], FormatPart::Text(text) if text == ", b="));
                assert!(matches!(&parts[3], FormatPart::Value(Operand::Value(_))));
            }
            _ => unreachable!(),
        }

        let slice = insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Slice { .. }))
            .expect("slice");
        assert_eq!(slice.line, Line::new(3));
        assert_eq!(calc.value_class(slice.results[0]), Some(ValueClass::Owned));
        match &slice.kind {
            HirInstKind::Slice { bounds, .. } => {
                assert!(bounds.start.is_some());
                assert!(bounds.stop.is_some());
                assert!(bounds.step.is_none());
            }
            _ => unreachable!(),
        }

        let unary = insts
            .iter()
            .find(|inst| {
                matches!(
                    inst.kind,
                    HirInstKind::Unary {
                        op: UnaryOp::Neg,
                        ..
                    }
                )
            })
            .expect("negation");
        assert_eq!(unary.line, Line::new(4));
        assert_eq!(calc.value_class(unary.results[0]), Some(ValueClass::Scalar));
        let truthy_count = insts
            .iter()
            .filter(|inst| matches!(inst.kind, HirInstKind::Truthy(_)))
            .count();
        assert_eq!(truthy_count, 2, "and and or RHS truthiness conversions");
        let logical_if = calc
            .body
            .stmts
            .iter()
            .filter(|stmt| matches!(stmt, HirStmt::If { .. }))
            .count();
        assert!(
            logical_if >= 3,
            "if-expr, and, and or each use structured If"
        );
        let returns = calc
            .body
            .stmts
            .iter()
            .filter(|stmt| matches!(stmt, HirStmt::Return { value: Some(_), .. }))
            .count();
        assert_eq!(returns, 1);
        assert!(
            calc.value_classes
                .values()
                .any(|class| *class == ValueClass::Owned)
        );
        assert!(
            calc.value_classes
                .values()
                .any(|class| *class == ValueClass::Scalar)
        );
    }

    #[test]
    fn lowers_try_catch_finally_throw_and_await() {
        let function = lower_source(
            "async function h(x) {\n  try {\n    y = await x\n    if y == 0 {\n      throw \"zero\"\n    }\n    return y\n  } catch e {\n    return f\"err:{e}\"\n  } finally {\n    print(\"done\")\n  }\n}\n",
        );
        let h = &function.children[0];
        assert!(h.is_function);
        assert!(h.is_async);
        assert_eq!(
            h.local_decls
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>(),
            vec!["h", "x", "e", "y"]
        );
        assert_eq!(h.body.stmts.len(), 1);
        let HirStmt::Try {
            try_region,
            catch_binding,
            catch_region,
            finally_region, ..} = &h.body.stmts[0]
        else {
            panic!("expected Try, got {:?}", h.body.stmts[0]);
        };
        assert_eq!(
            catch_binding,
            &Some(BindTarget::Slot(ValueTarget::Local(LocalId(2))))
        );
        let try_insts = insts_in(try_region);
        let await_inst = try_insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Await(_)))
            .expect("await");
        assert_eq!(await_inst.line, Line::new(3));
        assert_eq!(
            h.value_class(await_inst.results[0]),
            Some(ValueClass::Unknown)
        );
        assert!(!try_insts.iter().any(|inst| matches!(
            inst.kind,
            HirInstKind::Unary {
                op: UnaryOp::Await,
                ..
            }
        )));
        let throw = try_insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Throw(_)))
            .expect("throw");
        assert_eq!(throw.line, Line::new(5));
        assert!(throw.results.is_empty());

        let catch_insts = insts_in(catch_region.as_ref().expect("catch region"));
        let catch_format = catch_insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Format(_)))
            .expect("catch format");
        assert_eq!(catch_format.line, Line::new(9));
        assert!(
            catch_region
                .as_ref()
                .unwrap()
                .stmts
                .iter()
                .any(|stmt| matches!(stmt, HirStmt::Return { value: Some(Operand::Value(_)), .. }))
        );

        let finally_insts = insts_in(finally_region.as_ref().expect("finally region"));
        let print_call = finally_insts
            .iter()
            .find(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
            .expect("print in finally");
        assert_eq!(print_call.line, Line::new(11));
    }

    #[test]
    fn lowers_default_parameter_metadata_and_allows_slot_collision() {
        let function =
            lower_source("function greet(name = \"world\", times = 2) {\n  return name\n}\n");
        let greet = &function.children[0];
        assert_eq!(greet.params.len(), 2);
        assert!(greet.params.iter().all(|param| param.has_default));
        assert_eq!(greet.params[0].local, LocalId(1));
        assert_eq!(greet.params[1].local, LocalId(2));
        assert_eq!(greet.body.stmts.len(), 2);
        for index in 0..2 {
            let default = greet.params[index]
                .default
                .as_ref()
                .expect("default expression region preserved");
            assert_eq!(default.line, Line::new(1));
            assert!(matches!(default.value, Operand::Const(_)));
        }

        let with_param_default = lower_source("function add(a, b = a + 1) {\n  return b\n}\n");
        let add = &with_param_default.children[0];
        let default = add.params[1]
            .default
            .as_ref()
            .expect("dependent default preserved");
        let default_insts = insts_in(&default.region);
        assert!(
            default_insts
                .iter()
                .any(|inst| matches!(inst.kind, HirInstKind::LoadLocal(LocalId(1))))
        );
        assert!(default_insts.iter().any(|inst| matches!(
            &inst.kind,
            HirInstKind::Binary {
                op: BinaryOp::Add,
                ..
            }
        ) && inst.line == Line::new(1)));

        // A default colliding with the self slot is representable through the
        // bound-parameter check (no probe-based collision workaround).
        let dup = lower_source("function dup(dup = 1) {\n  return dup\n}\n");
        let dup_fn = &dup.children[0];
        assert_eq!(dup_fn.params[0].local, LocalId(0));
        assert!(dup_fn.params[0].default.is_some());
    }

    #[test]
    fn resolves_dynamic_and_undefined_names_and_import_assignment() {
        let source = "function f() {\n  x = missing\n  y = maybe\n  z = foo\n}\n";
        let stmts = parse_source(source).expect("parse");
        let mut globals = HashMap::new();
        globals.insert("f".to_string(), 0);
        let mut imports = HashSet::new();
        imports.insert("foo".to_string());
        let mut import_slots = HashMap::new();
        import_slots.insert("foo".to_string(), 4);
        let module = ModuleContext {
            globals,
            imports,
            import_slots,
            dynamic: false,
            ..Default::default()
        };
        let function = lower_program(&stmts, &module, RootOptions::default()).expect("lower");
        let f = &function.children[0];
        let insts = insts_in(&f.body);
        assert!(
            insts
                .iter()
                .any(|inst| matches!(inst.kind, HirInstKind::LoadUndefined(_))
                    && inst.line == Line::new(2))
        );
        assert!(insts.iter().any(|inst| matches!(
            inst.kind,
            HirInstKind::LoadImport {
                slot: ImportSlot(4),
                ..
            }
        ) && inst.line == Line::new(4)));

        // Dynamic modules use name-based lookup for unresolved names.
        let dynamic_module = ModuleContext {
            globals: HashMap::new(),
            dynamic: true,
            ..Default::default()
        };
        let source = "missing\n";
        let stmts = parse_source(source).expect("parse");
        let root =
            lower_program(&stmts, &dynamic_module, RootOptions::default()).expect("lower dynamic");
        assert!(matches!(
            root.body.stmts.as_slice(),
            [HirStmt::Inst(HirInst { kind: HirInstKind::LoadName(_), line, .. })]
                if *line == Line::new(1)
        ));

        let assign_import = lower_source("function f() {\n  foo = 1\n}\n");
        // `foo` is a local in f because bare assignment makes it function-wide local.
        assert!(matches!(
            insts_in(&assign_import.children[0].body)
                .iter()
                .find(|inst| inst.line == Line::new(2))
                .unwrap()
                .kind,
            HirInstKind::StoreLocal { .. }
        ));

        let source = "foo = 1\n";
        let stmts = parse_source(source).expect("parse");
        let mut imports = HashSet::new();
        imports.insert("foo".to_string());
        let mut import_slots = HashMap::new();
        import_slots.insert("foo".to_string(), 3);
        let module = ModuleContext {
            imports,
            import_slots,
            dynamic: false,
            ..Default::default()
        };
        let root =
            lower_program(&stmts, &module, RootOptions::default()).expect("lower import assign");
        let inst = match &root.body.stmts[0] {
            HirStmt::Inst(inst) => inst,
            _ => panic!("expected import assignment inst"),
        };
        assert_eq!(inst.line, Line::new(1));
        match &inst.kind {
            HirInstKind::AssignPlace {
                place, op: None, ..
            } => {
                assert_eq!(
                    place.root,
                    SlotRef::Import {
                        slot: ImportSlot(3),
                        name: NameId(0),
                    }
                );
                assert!(place.segments.is_empty());
            }
            other => panic!("expected import AssignPlace, got {other:?}"),
        }
    }
}
