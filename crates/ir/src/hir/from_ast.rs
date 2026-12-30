//! AST -> HIR lowering for the VM IR pipeline (IR.md).
//!
//! This is the first stage of the default VM pipeline: it converts a parsed
//! Levitas program or function into the structured, line- and ownership-aware
//! HIR model in [`super`]. It does not execute code.
//!
//! # What is preserved
//!
//! - Source lines on every emitted [`HirInst`]: expression operations use the
//!   expression line; assignment stores / place writes / throws use the
//!   statement line, preserving the source diagnostic lines.
//! - Function-wide local slot order, parameter locals, `self_slot`, capture
//!   order and capture sources, using the shared binding collection in
//!   `levitas_analysis::bindings`.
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
    SliceBounds, SlotRef, TypeTestDesc, ValueClass, ValueId, ValueTarget,
};
use super::{
    BindTarget, EnumerateBind, HirFunction, HirInst, HirInstKind, HirMatchArm, HirMatchGuard,
    HirStmt, Region,
};
use crate::{ModuleContext, RootOptions};
use levitas_analysis::bindings::collect_function_locals_ref_sorted;
use levitas_core::Number;
use levitas_core::ops::{BinaryOp, MethodFlags, MethodId, UnaryOp, apply_binary, apply_unary};
use levitas_core::value::{prelude_record_type, EnumTypeVal, EnumVariantVal, RecordTypeVal, Value, validate_map_key};
use levitas_stdlib::builtin_static;
use levitas_syntax::ast::{
    AssignOp, CallArg, Expr, ExprKind, FormattedPart, MatchArm, MatchBody, Param,
    Pattern as AstPattern, Stmt, StmtKind, Type as AstType, TypeKind, TypeParam,
};
use levitas_stdlib::BuiltinId;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

/// Sentinel matching the legacy compiler's fallback import slot when a module
/// context carries imports without a dense slot map.
mod constants;
mod scope;
use constants::*;
use scope::*;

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
    let inherited = HashSet::new();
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
        &[],
        &inherited,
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
    let inherited = HashSet::new();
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
        &[],
        &inherited,
    )
}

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
    active_type_params: HashSet<String>,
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
    type_params: &[TypeParam],
    inherited_type_params: &HashSet<String>,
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
        active_type_params: inherited_type_params
            .iter()
            .cloned()
            .chain(type_params.iter().map(|p| p.name.clone()))
            .collect(),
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
            StmtKind::TypedBinding { name, value, .. } => {
                self.lower_typed_binding(region, name, value, stmt.line)?;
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
                type_params,
                params,
                body,
                is_async,
                ..
            } => {
                let node_ptr = stmt as *const Stmt as usize;
                let child_id = self.lower_nested_function(
                    node_ptr,
                    Some(name.as_str()),
                    type_params,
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
            StmtKind::EnumDecl { name, variants, .. } => {
                let decl_id = format!(
                    "{}:enum:{}:{}",
                    self.module.module_identity, name, stmt.line
                );
                let decl = EnumTypeVal::with_decl_id(
                    decl_id,
                    name.clone(),
                    variants
                        .iter()
                        .map(|variant| {
                            EnumVariantVal::new(
                                variant.name.clone(),
                                variant.fields.iter().map(|field| field.name.clone()).collect(),
                            )
                        })
                        .collect(),
                );
                let value =
                    self.const_operand_with_inst(region, Value::EnumType(Rc::new(decl)), stmt.line);
                let target = self.resolve_value_target(name, stmt.line)?;
                self.bind_target_value(region, target, value.operand, stmt.line);
            }
            StmtKind::RecordDecl { name, fields, .. } => {
                let decl_id = format!(
                    "{}:record:{}:{}",
                    self.module.module_identity, name, stmt.line
                );
                let decl = RecordTypeVal::with_decl_id(
                    decl_id,
                    name.clone(),
                    fields.iter().map(|field| field.name.clone()).collect(),
                );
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

    fn lower_typed_binding(
        &mut self,
        region: &mut Region,
        name: &str,
        value: &Expr,
        line: usize,
    ) -> LowerResult<()> {
        // Type annotations are erased before runtime in this wave: a typed
        // binding lowers exactly like a plain assignment.
        let rhs = self.lower_expr(region, value)?;
        let binding = self.resolve_value_target(name, line)?;
        self.bind_target_value(region, binding, rhs.operand, line);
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
        type_params: &[TypeParam],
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
            type_params,
            &self.active_type_params,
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
                type_params,
                params,
                body,
                is_async,
                ..
            } => {
                let node_ptr = expr as *const Expr as usize;
                let child_id = self.lower_nested_function(
                    node_ptr,
                    name.as_deref(),
                    type_params,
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
            ExprKind::TypeTest { value, ty } => {
                let value = self.lower_expr(region, value)?;
                let desc = self.lower_type_test_desc(ty)?;
                let pattern = self.push_pattern(Pattern::TypeTest(desc));
                Ok(self.emit_value(
                    region,
                    HirInstKind::TestPattern {
                        pattern,
                        value: value.operand,
                    },
                    line,
                    ValueClass::Scalar,
                ))
            }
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
        let prelude_head = if !is_dotted {
            let stripped = strip_parens(head);
            if let ExprKind::Var(name) = &stripped.kind {
                self.prelude_record_const(name)
                    .map(|id| ConstructHead::Value(Operand::Const(id)))
            } else {
                None
            }
        } else {
            None
        };
        let head = if let Some(head) = prelude_head {
            head
        } else if is_dotted {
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

    fn resolve_type_path_root(&mut self, name: &str) -> PatternHeadRoot {
        // Type positions resolve through imports/globals, never through
        // value-level locals or captures that happen to share the name.
        if self.module.imports.contains(name) {
            let slot = ImportSlot(self.module.import_slot(name).unwrap_or(IMPORT_SLOT_NONE));
            let name = self.intern_name(name);
            return PatternHeadRoot::Slot(SlotRef::Import { slot, name });
        }
        if let Some(&slot) = self.module.globals.get(name) {
            return PatternHeadRoot::Slot(SlotRef::Global(GlobalSlot(slot)));
        }
        let name = self.intern_name(name);
        if self.module.dynamic {
            PatternHeadRoot::Slot(SlotRef::Name(name))
        } else {
            PatternHeadRoot::Undefined(name)
        }
    }

    fn prelude_record_const(&mut self, name: &str) -> Option<ConstId> {
        // A module may still bind a legacy/runtime declaration with a prelude
        // name (or a local/import may shadow it); only use the canonical
        // compiler-known prelude descriptor when nothing in scope binds it.
        if self.scope().local_slot(name).is_some()
            || self.scope().capture_map.contains_key(name)
            || self.module.imports.contains(name)
            || self.module.globals.contains_key(name)
        {
            return None;
        }
        let ty = prelude_record_type(name)?;
        Some(self.intern_const(Value::RecordType(ty)))
    }

    fn known_concrete_type_name(&self, name: &str) -> bool {
        matches!(
            name,
            "any"
                | "never"
                | "none"
                | "bool"
                | "int"
                | "float"
                | "string"
                | "bytes"
                | "error"
                | "list"
                | "map"
                | "cell"
                | "task"
                | "channel"
                | "iterator"
                | "file"
                | "process"
                | "process_input"
                | "process_output"
                | "Pair"
                | "IteratorStep"
                | "RecvResult"
        ) || self.module.globals.contains_key(name)
            || self.module.imports.contains(name)
            || self.module.namespace_imports.contains_key(name)
    }

    fn find_active_type_param(&self, ty: &AstType) -> Option<String> {
        match &ty.kind {
            TypeKind::Named { path, args } => {
                if path.len() == 1 {
                    let name = path[0].as_str();
                    if self.active_type_params.contains(name)
                        || !self.known_concrete_type_name(name)
                    {
                        return Some(path[0].clone());
                    }
                }
                args.iter().find_map(|arg| self.find_active_type_param(arg))
            }
            TypeKind::Optional(inner) => self.find_active_type_param(inner),
            TypeKind::Function { params, ret, .. } => params
                .iter()
                .find_map(|param| self.find_active_type_param(&param.ty))
                .or_else(|| self.find_active_type_param(ret)),
        }
    }

    fn lower_type_test_desc(&mut self, ty: &AstType) -> LowerResult<TypeTestDesc> {
        if let Some(param) = self.find_active_type_param(ty) {
            return Err(LowerError::new(
                ty.line,
                "type-test",
                format!(
                    "cannot lower runtime type test for generic or unknown type (generic type parameter '{}')",
                    param
                ),
            ));
        }
        Ok(match &ty.kind {
            TypeKind::Optional(inner) => TypeTestDesc::Optional(Box::new(
                self.lower_type_test_desc(inner)?,
            )),
            TypeKind::Function { is_async, .. } => TypeTestDesc::Function {
                is_async: *is_async,
            },
            TypeKind::Named { path, args } => {
                if path.len() == 1 {
                    let name = path[0].as_str();
                    match name {
                        "any" => return Ok(TypeTestDesc::Any),
                        "never" => return Ok(TypeTestDesc::Never),
                        "none" => return Ok(TypeTestDesc::None),
                        "bool" => return Ok(TypeTestDesc::Bool),
                        "int" => return Ok(TypeTestDesc::Int),
                        "float" => return Ok(TypeTestDesc::Float),
                        "string" => return Ok(TypeTestDesc::String),
                        "bytes" => return Ok(TypeTestDesc::Bytes),
                        "error" => return Ok(TypeTestDesc::Error),
                        "list" | "cell" | "task" | "channel" | "iterator" | "map" => {
                            let mut lowered: Vec<TypeTestDesc> = Vec::new();
                            for a in args {
                                lowered.push(self.lower_type_test_desc(a)?);
                            }
                            return Ok(match name {
                                "list" => TypeTestDesc::List(Box::new(
                                    lowered.first().cloned().unwrap_or(TypeTestDesc::Any),
                                )),
                                "cell" => TypeTestDesc::Cell(Box::new(
                                    lowered.first().cloned().unwrap_or(TypeTestDesc::Any),
                                )),
                                "task" => TypeTestDesc::Task(Box::new(
                                    lowered.first().cloned().unwrap_or(TypeTestDesc::Any),
                                )),
                                "channel" => TypeTestDesc::Channel(Box::new(
                                    lowered.first().cloned().unwrap_or(TypeTestDesc::Any),
                                )),
                                "iterator" => TypeTestDesc::Iterator(Box::new(
                                    lowered.first().cloned().unwrap_or(TypeTestDesc::Any),
                                )),
                                _ => TypeTestDesc::Map(
                                    Box::new(lowered.first().cloned().unwrap_or(TypeTestDesc::Any)),
                                    Box::new(lowered.get(1).cloned().unwrap_or(TypeTestDesc::Any)),
                                ),
                            });
                        }
                        "file" | "process" | "process_input" | "process_output" => {
                            let name = self.intern_name(name);
                            return Ok(TypeTestDesc::Host(name));
                        }
                        _ => {}
                    }
                }
                if path.len() == 1 {
                    if let Some(id) = self.prelude_record_const(&path[0]) {
                        let head_name = self.intern_name(&path[0]);
                        return Ok(TypeTestDesc::Nominal {
                            root: PatternHeadRoot::Const(id),
                            head: vec![head_name],
                        });
                    }
                }
                let root_name = path
                    .first()
                    .map(|s| s.as_str())
                    .unwrap_or("");
                let root_known = self.module.imports.contains(root_name)
                    || self.module.globals.contains_key(root_name);
                if root_name.is_empty() || !root_known {
                    return Err(LowerError::new(
                        ty.line,
                        "type-test",
                        format!(
                            "cannot lower runtime type test for generic or unknown type '{}'",
                            path.join(".")
                        ),
                    ));
                }
                let root = self.resolve_type_path_root(root_name);
                let head = path.iter().map(|s| self.intern_name(s)).collect();
                TypeTestDesc::Nominal { root, head }
            }
        })
    }

    fn lower_match_pattern(&mut self, pattern: &AstPattern, line: usize) -> LowerResult<Pattern> {
        match pattern {
            AstPattern::Wildcard => Ok(Pattern::Wildcard),
            AstPattern::Binding(name) => Ok(Pattern::Bind(self.resolve_value_target(name, line)?)),
            AstPattern::TypedBinding { name, ty } => {
                let desc = self.lower_type_test_desc(ty)?;
                if name == "_" {
                    Ok(Pattern::TypeTest(desc))
                } else {
                    Ok(Pattern::TypedBind {
                        target: self.resolve_value_target(name, line)?,
                        ty: desc,
                    })
                }
            }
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
mod tests;
