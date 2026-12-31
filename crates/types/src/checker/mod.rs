use crate::diag::TypeDiagnostic;
use crate::result::ModuleKind;
use crate::solve::{assign, deref, deref_deep, join_types, unify, Solver, UnifyError, VarOrigin};
use crate::ty::{
    Constraints, FuncType, GenericFnInfo, ModuleInterface, OverloadFn, SpecialFn, TypeExport,
    TypeParamDef, Ty,
};
use crate::world::{subst, subst_ty, World};
use levitas_diagnostics::{Span, Severity};
use levitas_syntax::ast::{Stmt, Type as AstType};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

pub mod call;
pub mod expr;
pub mod func;
pub mod interface;
pub mod methods;
pub mod pattern;
pub mod stmt;
pub mod types;

#[derive(Debug, Clone)]
pub(crate) struct LineMap {
    line_starts: Vec<usize>,
    source_len: usize,
}

impl LineMap {
    pub fn empty() -> Self {
        LineMap { line_starts: vec![0], source_len: 0 }
    }

    pub fn new(source: &str) -> Self {
        let mut line_starts = vec![0];
        for (i, b) in source.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        LineMap { line_starts, source_len: source.len() }
    }

    pub fn line_col(&self, offset: usize) -> (usize, usize) {
        let offset = offset.min(self.source_len);
        let line_idx = match self.line_starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let start = self.line_starts[line_idx];
        // Column counts bytes conservatively when the source text is absent;
        // spans only come from parsed source where offsets align on tokens.
        (line_idx + 1, offset.saturating_sub(start) + 1)
    }

    pub fn line_col_with_source(&self, source: &str, offset: usize) -> (usize, usize) {
        let offset = offset.min(source.len());
        let line_idx = match self.line_starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let start = self.line_starts[line_idx];
        let col = source.get(start..offset).map(|s| s.chars().count()).unwrap_or(0) + 1;
        (line_idx + 1, col)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Site {
    pub line: usize,
    pub col: usize,
    pub span: Option<Span>,
}

impl Site {
    pub fn line(line: usize) -> Self {
        Site { line: line.max(1), col: 1, span: None }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ImportDeclSpec {
    pub dotted: String,
    pub dep_graph_id: usize,
    pub dep_namespace_id: u32,
    pub dep_display: String,
    pub line: usize,
    pub kind: ImportSpecKind,
}

#[derive(Debug, Clone)]
pub(crate) enum ImportSpecKind {
    Namespace { binding: String },
    From { items: Vec<(String, String)> },
}

#[derive(Debug, Clone)]
pub(crate) struct ModuleInput {
    pub id: usize,
    pub namespace_id: u32,
    pub display: String,
    pub path: Option<String>,
    pub source: String,
    pub stmts: Vec<Stmt>,
    pub imports: Vec<ImportDeclSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GlobalKind {
    OwnValue,
    OwnFunction,
    OwnInferred,
    TypeName,
    ImportValue,
    ImportNamespace,
    ImportType,
}

#[derive(Debug, Clone)]
pub(crate) struct GlobalBinding {
    pub ty: Ty,
    pub kind: GlobalKind,
    pub type_export: Option<TypeExport>,
    pub namespace_id: Option<u32>,
    pub namespace_display: Option<String>,
    pub namespace_boundary: bool,
    pub annotated: bool,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct NamespaceImport {
    pub dep_graph_id: usize,
    pub namespace_id: u32,
    pub display: String,
    pub boundary: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct LocalInfo {
    pub ty: Ty,
    pub annotated: bool,
    pub line: usize,
    pub is_param: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct CaptureBinding {
    pub ty: Ty,
    pub available: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct CaptureFrame {
    pub bindings: HashMap<String, CaptureBinding>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FlowState {
    pub reachable: bool,
    pub assigned: HashSet<String>,
    pub refined: HashMap<String, Ty>,
}

impl FlowState {
    pub fn new() -> Self {
        FlowState { reachable: true, assigned: HashSet::new(), refined: HashMap::new() }
    }

    pub fn unreachable() -> Self {
        FlowState { reachable: false, assigned: HashSet::new(), refined: HashMap::new() }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CompletionFrame {
    pub flows: Vec<FlowState>,
    pub has_catch: bool,
    pub has_finally: bool,
    pub in_catch: bool,
    pub loop_depth: usize,
    /// Flows that can enter this frame's catch body (explicit throw sites).
    pub throw_entry_flows: Vec<FlowState>,
    /// Abrupt exits that run finallys but are never caught (return/never).
    pub pending_uncatchable: Vec<FlowState>,
    pub pending_returns: Vec<FlowState>,
    pub pending_throws: Vec<FlowState>,
    pub pending_continues: Vec<FlowState>,
    pub pending_breaks: Vec<FlowState>,
}

#[derive(Debug, Clone)]
pub(crate) struct FunctionState {
    pub name: Option<String>,
    pub return_ty: Ty,
    pub return_inferred: bool,
    pub return_var_id: Option<u32>,
    pub is_async: bool,
    pub locals: HashMap<String, LocalInfo>,
    pub captures: Vec<CaptureFrame>,
    pub flow: FlowState,
    pub loop_depth: usize,
    pub has_return: bool,
    pub loop_breaks: Vec<Vec<FlowState>>,
    pub completion_frames: Vec<CompletionFrame>,
    pub allow_await: bool,
    pub signature_annotated: bool,
    pub generic_params: HashMap<String, Ty>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LookupKind {
    Local,
    Capture,
    GlobalOwn,
    GlobalImport,
    NamespaceImport,
    Builtin,
}

impl LookupKind {
    pub fn is_read_only(self) -> bool {
        matches!(self, LookupKind::Capture | LookupKind::GlobalImport | LookupKind::NamespaceImport)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedValue {
    pub ty: Ty,
    pub kind: LookupKind,
    pub name: String,
}

#[derive(Debug, Clone)]
pub(crate) enum VarLookup {
    Value(ResolvedValue),
    TypeName {
        export: TypeExport,
        via_namespace: Option<String>,
    },
    TypePathHead {
        /// `Var(Color)` where Color names an enum/record type.
        export: TypeExport,
    },
    NotFound,
}

#[derive(Clone)]
pub(crate) struct ModuleCtx {
    pub id: usize,
    pub namespace_id: u32,
    pub display: String,
    pub path: Option<String>,
    pub source: String,
    pub line_map: LineMap,
    pub globals: HashMap<String, GlobalBinding>,
    pub namespaces: HashMap<String, NamespaceImport>,
    pub own_types: HashMap<String, TypeExport>,
    pub imported_types: HashMap<String, TypeExport>,
    pub import_bindings: Vec<String>,
    pub own_names: HashSet<String>,
    pub predeclared_functions: HashSet<String>,
    pub type_scopes: Vec<HashMap<String, Ty>>,
    pub type_param_scopes: Vec<HashMap<String, TypeParamDef>>,
    pub interface: ModuleInterface,
    pub module_kind: ModuleKind,
}

impl ModuleCtx {
    pub(crate) fn empty(id: usize, namespace_id: u32, display: String) -> Self {
        ModuleCtx {
            id,
            namespace_id,
            display,
            path: None,
            source: String::new(),
            line_map: LineMap::empty(),
            globals: HashMap::new(),
            namespaces: HashMap::new(),
            own_types: HashMap::new(),
            imported_types: HashMap::new(),
            import_bindings: Vec::new(),
            own_names: HashSet::new(),
            predeclared_functions: HashSet::new(),
            type_scopes: Vec::new(),
            type_param_scopes: Vec::new(),
            interface: ModuleInterface::default(),
            module_kind: ModuleKind::Source,
        }
    }
}

pub(crate) struct Checker<'w> {
    pub world: &'w mut World,
    pub solver: Solver,
    pub diagnostics: Vec<TypeDiagnostic>,
    pub module: ModuleCtx,
    pub funcs: Vec<FunctionState>,
    pub top_flow: FlowState,
    pub top_loop_depth: usize,
    pub top_loop_breaks: Vec<Vec<FlowState>>,
    pub top_completion_frames: Vec<CompletionFrame>,
    pub var_start: usize,
    pub checking_module_id: usize,
    pub never_results: usize,
    /// While checking a statically unreachable branch, completion/throw
    /// flow recording is suppressed so unreachable code never contributes
    /// catch-entry or finally-entry flows.
    pub(crate) suppress_completions: usize,
    /// Incremental REPL root module mode: top-level functions may be
    /// redeclared with a compatible signature across inputs.
    pub(crate) repl_mode: bool,
    /// Names already declared by top-level function definitions in the
    /// current REPL input (so same-input duplicates are rejected even
    /// though cross-input redeclarations are allowed).
    pub(crate) repl_declared: HashSet<String>,
}

impl<'w> Checker<'w> {
    pub fn new(world: &'w mut World) -> Self {
        Checker {
            world,
            solver: Solver::default(),
            diagnostics: Vec::new(),
            module: ModuleCtx {
                id: 0,
                namespace_id: 0,
                display: String::new(),
                path: None,
                source: String::new(),
                line_map: LineMap::empty(),
                globals: HashMap::new(),
                namespaces: HashMap::new(),
                own_types: HashMap::new(),
                imported_types: HashMap::new(),
                import_bindings: Vec::new(),
                own_names: HashSet::new(),
                predeclared_functions: HashSet::new(),
                type_scopes: Vec::new(),
                type_param_scopes: Vec::new(),
                interface: ModuleInterface::default(),
                module_kind: ModuleKind::Source,
            },
            funcs: Vec::new(),
            top_flow: FlowState::new(),
            top_loop_depth: 0,
            top_loop_breaks: Vec::new(),
            top_completion_frames: Vec::new(),
            var_start: 0,
            checking_module_id: 0,
            never_results: 0,
            suppress_completions: 0,
            repl_mode: false,
            repl_declared: HashSet::new(),
        }
    }

    pub fn set_module(&mut self, input: ModuleInput, kind: ModuleKind) {
        self.module = ModuleCtx {
            id: input.id,
            namespace_id: input.namespace_id,
            display: input.display,
            path: input.path,
            source: input.source.clone(),
            line_map: LineMap::new(&input.source),
            globals: HashMap::new(),
            namespaces: HashMap::new(),
            own_types: HashMap::new(),
            imported_types: HashMap::new(),
            import_bindings: Vec::new(),
            own_names: HashSet::new(),
            predeclared_functions: HashSet::new(),
            type_scopes: Vec::new(),
            type_param_scopes: Vec::new(),
            interface: ModuleInterface::default(),
            module_kind: kind,
        };
        self.funcs.clear();
        self.top_flow = FlowState::new();
        self.top_loop_depth = 0;
        self.top_loop_breaks.clear();
        self.top_completion_frames.clear();
        self.var_start = self.solver.vars.len();
        self.checking_module_id = input.id;
        self.suppress_completions = 0;
        self.repl_mode = false;
        self.repl_declared.clear();
    }

    pub fn path_string(&self) -> Option<String> {
        self.module.path.clone()
    }

    pub fn site_line(&self, line: usize) -> Site {
        Site::line(line)
    }

    pub fn site_type(&self, ty: &AstType) -> Site {
        let (line, col) = self
            .module
            .line_map
            .line_col_with_source(&self.module.source, ty.span.start);
        Site { line, col, span: Some(ty.span) }
    }

    pub fn site_offset(&self, offset: usize) -> (usize, usize) {
        self.module.line_map.line_col_with_source(&self.module.source, offset)
    }

    pub fn push_diag(&mut self, diag: TypeDiagnostic) {
        self.diagnostics.push(diag);
    }

    pub fn error_at(&mut self, site: Site, message: impl Into<String>) {
        let path = self.path_string();
        self.diagnostics.push(TypeDiagnostic::error(
            path, site.line, site.col, site.span, message,
        ));
    }

    pub fn error_at_with_note(&mut self, site: Site, message: impl Into<String>, note: impl Into<String>) {
        let path = self.path_string();
        let mut diag = TypeDiagnostic::error(path, site.line, site.col, site.span, message);
        diag.notes.push(note.into());
        self.diagnostics.push(diag);
    }

    pub fn warning_at(&mut self, site: Site, message: impl Into<String>) {
        let path = self.path_string();
        self.diagnostics.push(TypeDiagnostic::warning(
            path, site.line, site.col, site.span, message,
        ));
    }

    pub fn fresh_var(&mut self, constraints: Constraints, message: impl Into<String>, site: Site) -> Ty {
        let path = self.path_string();
        let origin = VarOrigin {
            module_id: self.checking_module_id,
            path,
            line: site.line,
            col: site.col,
            span: site.span,
            message: message.into(),
        };
        self.solver.fresh_var(constraints, origin)
    }

    pub fn resolve(&self, ty: &Ty) -> Ty {
        deref(&self.solver, ty)
    }

    pub fn resolve_deep(&self, ty: &Ty) -> Ty {
        deref_deep(&self.solver, ty)
    }

    pub fn emit_type_error(&mut self, site: Site, err: UnifyError) {
        let path = self.path_string();
        match err {
            UnifyError::Mismatch(expected, found) => {
                let message = format!("type mismatch: expected {}, found {}", expected, found);
                let diag = TypeDiagnostic::error(path, site.line, site.col, site.span, message)
                    .with_type_notes(&expected.to_string(), &found.to_string());
                self.diagnostics.push(diag);
            }
            UnifyError::Constraint(ty, constraint) => {
                let ty = self.resolve_deep(&ty);
                let message = format!("type {} does not satisfy {}", ty, constraint.describe());
                self.diagnostics.push(TypeDiagnostic::error(
                    path, site.line, site.col, site.span, message,
                ));
            }
            UnifyError::AnyUse(expected, found) => {
                let message = "cannot use value of type any here; narrow it first with 'is' or match";
                let diag = TypeDiagnostic::error(path, site.line, site.col, site.span, message)
                    .with_type_notes(&expected.to_string(), &found.to_string());
                // Expected-type propagation can report the same boundary use
                // at both the inner expression and the enclosing expression;
                // keep one diagnostic per exact site/notes pair.
                let duplicate = self.diagnostics.iter().any(|existing| {
                    existing.path == diag.path
                        && existing.line == diag.line
                        && existing.col == diag.col
                        && existing.span == diag.span
                        && existing.message == diag.message
                });
                if !duplicate {
                    self.diagnostics.push(diag);
                }
            }
            UnifyError::Occurs => {
                self.diagnostics.push(TypeDiagnostic::error(
                    path, site.line, site.col, site.span, "type inference cycle",
                ));
            }
        }
    }

    pub fn require_assign(&mut self, actual: &Ty, expected: &Ty, site: Site) -> bool {
        let actual = self.resolve(actual);
        let expected = self.resolve(expected);
        // Generic functions and overloads resolve to a concrete function type
        // when an expected function type is supplied.
        if let Ty::Function(exp) = &expected {
            match self.resolve_overload_or_generic_to(&actual, exp, site, false) {
                Ok(true) => return true,
                Ok(false) => {}
                Err(err) => {
                    self.emit_type_error(site, err);
                    return false;
                }
            }
        }
        match assign(&actual, &expected, &mut self.solver, self.world) {
            Ok(()) => true,
            Err(err) => {
                self.emit_type_error(site, err);
                false
            }
        }
    }

    pub fn require_unify(&mut self, actual: &Ty, expected: &Ty, site: Site) -> bool {
        match unify(actual, expected, &mut self.solver, self.world) {
            Ok(_) => true,
            Err(err) => {
                self.emit_type_error(site, err);
                false
            }
        }
    }

    pub fn try_unify(&mut self, actual: &Ty, expected: &Ty) -> bool {
        unify(actual, expected, &mut self.solver, self.world).is_ok()
    }

    pub fn try_assign(&mut self, actual: &Ty, expected: &Ty) -> bool {
        assign(actual, expected, &mut self.solver, self.world).is_ok()
    }

    pub fn join(&mut self, a: &Ty, b: &Ty, site: Site) -> Ty {
        match join_types(a, b, &mut self.solver, self.world) {
            Ok(t) => t,
            Err(err) => {
                self.emit_type_error(site, err);
                Ty::Any
            }
        }
    }

    pub fn check_constraints_at(&mut self, ty: &Ty, constraints: Constraints, site: Site) -> bool {
        match crate::solve::check_constraints(ty, constraints, &mut self.solver, self.world) {
            Ok(()) => true,
            Err((bad, c)) => {
                self.emit_type_error(site, UnifyError::Constraint(bad, c));
                false
            }
        }
    }

    pub fn satisfy_constraint(&mut self, ty: &Ty, constraint: Constraints, site: Site) -> bool {
        self.check_constraints_at(ty, constraint, site)
    }

    pub fn effective_ty(&self, name: &str, base: &Ty) -> Ty {
        if let Some(f) = self.funcs.last() {
            if let Some(r) = f.flow.refined.get(name) {
                return self.resolve(r);
            }
        } else if let Some(r) = self.top_flow.refined.get(name) {
            return self.resolve(r);
        }
        self.resolve(base)
    }

    pub fn current_flow(&self) -> FlowState {
        match self.funcs.last() {
            Some(f) => f.flow.clone(),
            None => self.top_flow.clone(),
        }
    }

    pub fn set_current_flow(&mut self, flow: FlowState) {
        match self.funcs.last_mut() {
            Some(f) => f.flow = flow,
            None => self.top_flow = flow,
        }
    }

    /// Push a generic type-parameter scope for a declaration/function body.
    pub fn push_type_params(&mut self, params: &[levitas_syntax::ast::TypeParam], line: usize) -> Vec<TypeParamDef> {
        let mut defs = Vec::new();
        let mut scope = HashMap::new();
        let mut def_scope = HashMap::new();
        for p in params {
            let site = self.site_type_param(p);
            if scope.contains_key(&p.name) {
                self.error_at(site, format!("duplicate type parameter '{}'", p.name));
                continue;
            }
            let mut constraints = Constraints::NONE;
            for c in &p.constraints {
                match c.as_str() {
                    "Eq" => constraints = constraints.union(Constraints::EQ),
                    "Ord" => constraints = constraints.union(Constraints::ORD),
                    "Key" => constraints = constraints.union(Constraints::KEY),
                    other => {
                        self.error_at(site, format!("unknown generic constraint '{}' (expected Eq, Ord, or Key)", other));
                    }
                }
            }
            let def = self.world.alloc_type_param(&p.name, constraints);
            let ty = Ty::GenericParam { id: def.id, name: def.name.clone(), constraints: def.constraints };
            scope.insert(p.name.clone(), ty);
            def_scope.insert(p.name.clone(), def.clone());
            defs.push(def);
        }
        let _ = line;
        self.module.type_scopes.push(scope);
        self.module.type_param_scopes.push(def_scope);
        defs
    }

    pub fn site_type_param(&self, p: &levitas_syntax::ast::TypeParam) -> Site {
        let (line, col) = self
            .module
            .line_map
            .line_col_with_source(&self.module.source, p.span.start);
        Site { line, col, span: Some(p.span) }
    }

    pub fn pop_type_params(&mut self) {
        self.module.type_scopes.pop();
        self.module.type_param_scopes.pop();
    }

    pub fn lookup_type_param(&self, name: &str) -> Option<Ty> {
        for scope in self.module.type_scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(ty.clone());
            }
        }
        None
    }

    /// Capture frames for a nested function defined at the current point in
    /// the enclosing function.
    pub fn make_capture_frames(&self) -> Vec<CaptureFrame> {
        let Some(parent) = self.funcs.last() else {
            return Vec::new();
        };
        let mut bindings = HashMap::new();
        for (name, info) in &parent.locals {
            let available = parent.flow.assigned.contains(name);
            let ty = parent
                .flow
                .refined
                .get(name)
                .cloned()
                .unwrap_or_else(|| self.resolve(&info.ty));
            bindings.insert(name.clone(), CaptureBinding { ty, available });
        }
        let mut frames = vec![CaptureFrame { bindings }];
        frames.extend(parent.captures.clone());
        frames
    }

    pub fn current_function(&mut self) -> Option<&mut FunctionState> {
        self.funcs.last_mut()
    }

    pub fn current_function_ref(&self) -> Option<&FunctionState> {
        self.funcs.last()
    }

    pub fn current_return_context(&self) -> Option<(Ty, bool)> {
        self.funcs
            .last()
            .map(|f| (f.return_ty.clone(), f.is_async))
    }

    pub fn in_function(&self) -> bool {
        !self.funcs.is_empty()
    }

    pub fn loop_depth(&self) -> usize {
        match self.funcs.last() {
            Some(f) => f.loop_depth,
            None => self.top_loop_depth,
        }
    }

    pub fn enter_loop(&mut self) {
        match self.funcs.last_mut() {
            Some(f) => {
                f.loop_depth += 1;
                f.loop_breaks.push(Vec::new());
            }
            None => {
                self.top_loop_depth += 1;
                self.top_loop_breaks.push(Vec::new());
            }
        }
    }

    pub fn leave_loop(&mut self) -> Vec<FlowState> {
        match self.funcs.last_mut() {
            Some(f) => {
                f.loop_depth = f.loop_depth.saturating_sub(1);
                f.loop_breaks.pop().unwrap_or_default()
            }
            None => {
                self.top_loop_depth = self.top_loop_depth.saturating_sub(1);
                self.top_loop_breaks.pop().unwrap_or_default()
            }
        }
    }

    pub fn record_loop_break(&mut self, flow: FlowState) {
        self.record_loop_break_at_depth(flow, self.loop_depth());
    }

    pub(crate) fn suppress_completions_begin(&mut self) {
        self.suppress_completions += 1;
    }

    pub(crate) fn suppress_completions_end(&mut self) {
        self.suppress_completions = self.suppress_completions.saturating_sub(1);
    }

    fn push_unique_flow(flows: &mut Vec<FlowState>, flow: FlowState) {
        if !flows.contains(&flow) {
            flows.push(flow);
        }
    }

    pub fn record_loop_break_at_depth(&mut self, flow: FlowState, depth: usize) {
        if !flow.reachable || self.suppress_completions > 0 {
            return;
        }
        match self.funcs.last_mut() {
            Some(f) => {
                for frame in f.completion_frames.iter_mut().rev() {
                    if frame.has_finally && frame.loop_depth == depth {
                        Self::push_unique_flow(&mut frame.pending_breaks, flow.clone());
                        Self::push_unique_flow(&mut frame.flows, flow);
                        return;
                    }
                }
                if let Some(top) = f.loop_breaks.last_mut() {
                    Self::push_unique_flow(top, flow);
                }
            }
            None => {
                for frame in self.top_completion_frames.iter_mut().rev() {
                    if frame.has_finally && frame.loop_depth == depth {
                        Self::push_unique_flow(&mut frame.pending_breaks, flow.clone());
                        Self::push_unique_flow(&mut frame.flows, flow);
                        return;
                    }
                }
                if let Some(top) = self.top_loop_breaks.last_mut() {
                    Self::push_unique_flow(top, flow);
                }
            }
        }
    }

    fn route_break_exit(&mut self, flow: FlowState, depth: usize) {
        self.record_loop_break_at_depth(flow, depth);
    }

    pub fn push_completion_frame(&mut self, has_catch: bool, has_finally: bool) {
        let frame = CompletionFrame {
            flows: Vec::new(),
            has_catch,
            has_finally,
            in_catch: false,
            loop_depth: self.loop_depth(),
            throw_entry_flows: Vec::new(),
            pending_uncatchable: Vec::new(),
            pending_returns: Vec::new(),
            pending_throws: Vec::new(),
            pending_continues: Vec::new(),
            pending_breaks: Vec::new(),
        };
        match self.funcs.last_mut() {
            Some(f) => f.completion_frames.push(frame),
            None => self.top_completion_frames.push(frame),
        }
    }

    pub fn set_completion_in_catch(&mut self, value: bool) {
        match self.funcs.last_mut() {
            Some(f) => {
                if let Some(frame) = f.completion_frames.last_mut() {
                    frame.in_catch = value;
                }
            }
            None => {
                if let Some(frame) = self.top_completion_frames.last_mut() {
                    frame.in_catch = value;
                }
            }
        }
    }

    pub fn pop_completion_frame(&mut self) -> CompletionFrame {
        match self.funcs.last_mut() {
            Some(f) => f
                .completion_frames
                .pop()
                .unwrap_or(CompletionFrame {
                    flows: Vec::new(),
                    has_catch: false,
                    has_finally: false,
                    in_catch: false,
                    loop_depth: 0,
                    throw_entry_flows: Vec::new(),
                    pending_uncatchable: Vec::new(),
                    pending_returns: Vec::new(),
                    pending_throws: Vec::new(),
                    pending_continues: Vec::new(),
                    pending_breaks: Vec::new(),
                }),
            None => self
                .top_completion_frames
                .pop()
                .unwrap_or(CompletionFrame {
                    flows: Vec::new(),
                    has_catch: false,
                    has_finally: false,
                    in_catch: false,
                    loop_depth: 0,
                    throw_entry_flows: Vec::new(),
                    pending_uncatchable: Vec::new(),
                    pending_returns: Vec::new(),
                    pending_throws: Vec::new(),
                    pending_continues: Vec::new(),
                    pending_breaks: Vec::new(),
                }),
        }
    }

    pub fn take_throw_entry_flows(&mut self) -> Vec<FlowState> {
        match self.funcs.last_mut() {
            Some(f) => f
                .completion_frames
                .last_mut()
                .map(|frame| std::mem::take(&mut frame.throw_entry_flows))
                .unwrap_or_default(),
            None => self
                .top_completion_frames
                .last_mut()
                .map(|frame| std::mem::take(&mut frame.throw_entry_flows))
                .unwrap_or_default(),
        }
    }

    /// Record an uncatchable abrupt completion (return or a bottom-valued
    /// statement/expression) into the innermost enclosing finally frame.
    pub fn record_uncatchable_completion(&mut self, flow: FlowState) {
        if !flow.reachable || self.suppress_completions > 0 {
            return;
        }
        let push = |frames: &mut Vec<CompletionFrame>, flow: FlowState| -> bool {
            for frame in frames.iter_mut().rev() {
                if frame.has_finally {
                    Self::push_unique_flow(&mut frame.pending_uncatchable, flow.clone());
                    Self::push_unique_flow(&mut frame.flows, flow);
                    return true;
                }
            }
            false
        };
        match self.funcs.last_mut() {
            Some(f) => {
                let _ = push(&mut f.completion_frames, flow);
            }
            None => {
                let _ = push(&mut self.top_completion_frames, flow);
            }
        }
    }

    pub fn record_never_completion_flow(&mut self, flow: FlowState) {
        // A never-returning expression may terminate by throwing; record the
        // flow at that point as a catchable throw entry (routing through any
        // intervening finally frames before an outer catch).
        self.record_throw_completion(flow);
    }

    pub fn record_return_completion(&mut self, flow: FlowState) {
        if !flow.reachable || self.suppress_completions > 0 {
            return;
        }
        let push = |frames: &mut Vec<CompletionFrame>, flow: FlowState| -> bool {
            for frame in frames.iter_mut().rev() {
                if frame.has_finally {
                    Self::push_unique_flow(&mut frame.pending_returns, flow.clone());
                    Self::push_unique_flow(&mut frame.flows, flow);
                    return true;
                }
            }
            false
        };
        match self.funcs.last_mut() {
            Some(f) => {
                let _ = push(&mut f.completion_frames, flow);
            }
            None => {
                let _ = push(&mut self.top_completion_frames, flow);
            }
        }
    }

    /// Record a catchable throw: the innermost active catch in a try body
    /// receives the flow; otherwise it runs the innermost finally (then
    /// propagates to outer catches/finallys after that finally exits).
    pub fn record_throw_completion(&mut self, flow: FlowState) {
        if !flow.reachable || self.suppress_completions > 0 {
            return;
        }
        fn route(frames: &mut Vec<CompletionFrame>, flow: FlowState) {
            for frame in frames.iter_mut().rev() {
                if frame.has_catch && !frame.in_catch {
                    if !frame.throw_entry_flows.contains(&flow) {
                        frame.throw_entry_flows.push(flow);
                    }
                    return;
                }
                if frame.has_finally {
                    if !frame.pending_throws.contains(&flow) {
                        frame.pending_throws.push(flow.clone());
                    }
                    if !frame.flows.contains(&flow) {
                        frame.flows.push(flow);
                    }
                    return;
                }
            }
        }
        match self.funcs.last_mut() {
            Some(f) => route(&mut f.completion_frames, flow),
            None => route(&mut self.top_completion_frames, flow),
        }
    }

    pub fn record_continue_completion(&mut self, flow: FlowState, depth: usize) {
        if !flow.reachable || self.suppress_completions > 0 {
            return;
        }
        let push = |frames: &mut Vec<CompletionFrame>, flow: FlowState| -> bool {
            for frame in frames.iter_mut().rev() {
                if frame.has_finally && frame.loop_depth == depth {
                    Self::push_unique_flow(&mut frame.pending_continues, flow.clone());
                    Self::push_unique_flow(&mut frame.flows, flow);
                    return true;
                }
            }
            false
        };
        match self.funcs.last_mut() {
            Some(f) => {
                let _ = push(&mut f.completion_frames, flow);
            }
            None => {
                let _ = push(&mut self.top_completion_frames, flow);
            }
        }
    }

    pub fn route_continue_exit(&mut self, flow: FlowState, depth: usize) {
        self.record_continue_completion(flow, depth);
    }

    pub fn bind_bottom_never(&mut self, id: u32) {
        if let Some(var) = self.solver.vars.get_mut(id as usize) {
            var.binding = Some(Ty::Never);
            var.bottom_only = true;
        }
    }

    pub fn rebind_var_checked(&mut self, id: u32, new_ty: &Ty, site: Site) -> bool {
        if let Some(var) = self.solver.vars.get_mut(id as usize) {
            var.binding = None;
        }
        match crate::solve::assign(new_ty, &Ty::Var(id), &mut self.solver, self.world) {
            Ok(()) => true,
            Err(err) => {
                self.emit_type_error(site, err);
                false
            }
        }
    }

    pub fn allow_await(&self) -> bool {
        match self.funcs.last() {
            Some(f) => f.allow_await,
            None => true,
        }
    }

    pub fn report_unresolved_vars(&mut self) {
        let start = self.var_start;
        for idx in start..self.solver.vars.len() {
            let binding = self.solver.vars[idx].binding.clone();
            let unresolved = match binding {
                None => true,
                Some(t) => matches!(deref(&self.solver, &t), Ty::Var(_)),
            };
            if !unresolved
                || self.solver.vars[idx].reported
                || self.solver.vars[idx].bottom_only
            {
                continue;
            }
            if self.solver.vars[idx].origin.module_id != self.module.id {
                continue;
            }
            let origin = self.solver.vars[idx].origin.clone();
            self.solver.vars[idx].reported = true;
            self.diagnostics.push(TypeDiagnostic::error(
                origin.path,
                origin.line,
                origin.col,
                origin.span,
                origin.message,
            ));
        }
    }

    pub fn instantiate_generic(
        &mut self,
        type_params: &[TypeParamDef],
        site: Site,
        fn_name: &str,
    ) -> (Vec<Ty>, HashMap<u32, Ty>) {
        let mut args = Vec::with_capacity(type_params.len());
        let mut map = HashMap::new();
        for p in type_params {
            let var = self.fresh_var(
                p.constraints,
                format!("cannot infer type argument '{}' for '{}'; add a type annotation", p.name, fn_name),
                site,
            );
            map.insert(p.id, var.clone());
            args.push(var);
        }
        (args, map)
    }

    pub fn instantiate_func_type(
        &mut self,
        type_params: &[TypeParamDef],
        template: &FuncType,
        site: Site,
        fn_name: &str,
    ) -> (FuncType, Vec<Ty>) {
        let (args, map) = self.instantiate_generic(type_params, site, fn_name);
        let mut sig = template.clone();
        for p in &mut sig.params {
            p.ty = subst(&p.ty, &map);
        }
        if let Some(rest) = &mut sig.variadic {
            rest.ty = subst(&rest.ty, &map);
        }
        sig.ret = subst(&sig.ret, &map);
        (sig, args)
    }

    pub fn resolve_ty(&self, ty: &Ty) -> Ty {
        deref(&self.solver, ty)
    }

    /// Convert generic/overload values when assigned/compared against an
    /// expected concrete function type. Returns Ok(true) when handled, Ok(false)
    /// when the argument is not generic/overload.
    pub fn resolve_overload_or_generic_to(
        &mut self,
        actual: &Ty,
        expected: &FuncType,
        site: Site,
        trial: bool,
    ) -> Result<bool, UnifyError> {
        let actual = self.resolve(actual);
        match &actual {
            Ty::GenericFn(g) => {
                if let Some(special) = g.special {
                    let _ = special;
                    // Special generic functions cannot be represented as a
                    // plain function value here.
                    return Err(UnifyError::Mismatch(
                        Ty::Function(Rc::new(expected.clone())),
                        actual,
                    ));
                }
                if trial {
                    let mut solver = self.solver.clone();
                    let mut map = HashMap::new();
                    for p in &g.type_params {
                        let id = solver.vars.len() as u32;
                        solver.vars.push(crate::solve::VarInfo {
                            binding: None,
                            constraints: p.constraints,
                            origin: VarOrigin {
                                module_id: self.checking_module_id,
                                path: self.module.path.clone(),
                                line: site.line,
                                col: site.col,
                                span: site.span,
                                message: String::new(),
                            },
                            reported: true,
                            bottom_only: false,
                        });
                        map.insert(p.id, Ty::Var(id));
                    }
                    let mut sig = g.sig.clone();
                    for p in &mut sig.params {
                        p.ty = subst(&p.ty, &map);
                    }
                    if let Some(r) = &mut sig.variadic {
                        r.ty = subst(&r.ty, &map);
                    }
                    sig.ret = subst(&sig.ret, &map);
                    assign(&Ty::Function(Rc::new(sig)), &Ty::Function(Rc::new(expected.clone())), &mut solver, self.world)?;
                    Ok(true)
                } else {
                    let (sig, _) = self.instantiate_func_type(&g.type_params, &g.sig, site, &g.name);
                    assign(&Ty::Function(Rc::new(sig)), &Ty::Function(Rc::new(expected.clone())), &mut self.solver, self.world)?;
                    Ok(true)
                }
            }
            Ty::Overload(o) => {
                let mut solver = self.solver.clone();
                let mut matched = false;
                for cand in &o.candidates {
                    let mut trial_solver = solver.clone();
                    let mut map = HashMap::new();
                    for p in &cand.type_params {
                        let id = trial_solver.vars.len() as u32;
                        trial_solver.vars.push(crate::solve::VarInfo {
                            binding: None,
                            constraints: p.constraints,
                            origin: VarOrigin {
                                module_id: self.checking_module_id,
                                path: self.module.path.clone(),
                                line: site.line,
                                col: site.col,
                                span: site.span,
                                message: String::new(),
                            },
                            reported: true,
                            bottom_only: false,
                        });
                        map.insert(p.id, Ty::Var(id));
                    }
                    let mut sig = cand.sig.clone();
                    for p in &mut sig.params {
                        p.ty = subst(&p.ty, &map);
                    }
                    if let Some(r) = &mut sig.variadic {
                        r.ty = subst(&r.ty, &map);
                    }
                    sig.ret = subst(&sig.ret, &map);
                    if assign(&Ty::Function(Rc::new(sig)), &Ty::Function(Rc::new(expected.clone())), &mut trial_solver, self.world).is_ok() {
                        if matched {
                            return Err(UnifyError::Mismatch(
                                Ty::Function(Rc::new(expected.clone())),
                                actual,
                            ));
                        }
                        matched = true;
                        solver = trial_solver;
                    }
                }
                if matched {
                    if trial {
                        Ok(true)
                    } else {
                        // Commit the solving constraints of the chosen
                        // candidate by re-running against the real solver.
                        for cand in &o.candidates {
                            let mut trial_solver = self.solver.clone();
                            let mut map = HashMap::new();
                            for p in &cand.type_params {
                                let id = trial_solver.vars.len() as u32;
                                trial_solver.vars.push(crate::solve::VarInfo {
                                    binding: None,
                                    constraints: p.constraints,
                                    origin: VarOrigin {
                                        module_id: self.checking_module_id,
                                        path: self.module.path.clone(),
                                        line: site.line,
                                        col: site.col,
                                        span: site.span,
                                        message: String::new(),
                                    },
                                    reported: true,
                                    bottom_only: false,
                                });
                                map.insert(p.id, Ty::Var(id));
                            }
                            let mut sig = cand.sig.clone();
                            for p in &mut sig.params {
                                p.ty = subst(&p.ty, &map);
                            }
                            if let Some(r) = &mut sig.variadic {
                                r.ty = subst(&r.ty, &map);
                            }
                            sig.ret = subst(&sig.ret, &map);
                            if assign(&Ty::Function(Rc::new(sig)), &Ty::Function(Rc::new(expected.clone())), &mut trial_solver, self.world).is_ok() {
                                self.solver = trial_solver;
                                return Ok(true);
                            }
                        }
                        Ok(true)
                    }
                } else {
                    Err(UnifyError::Mismatch(
                        Ty::Function(Rc::new(expected.clone())),
                        actual,
                    ))
                }
            }
            _ => Ok(false),
        }
    }

    pub fn coerce_to_expected(&mut self, actual: Ty, expected: Option<&Ty>, site: Site) -> Ty {
        if let Some(exp) = expected {
            self.require_assign(&actual, exp, site);
        }
        self.resolve(&actual)
    }
}
