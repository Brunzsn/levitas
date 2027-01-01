use super::pattern::BindingOrigin;
use super::{Checker, FlowState, GlobalBinding, GlobalKind, Site};
use crate::diag::TypeDiagnostic;
use crate::ty::{HostKind, Ty};
use levitas_syntax::ast::{
    AssignOp, Expr, ExprKind, Stmt, StmtKind,
};

#[derive(Debug, Clone)]
enum PlaceSeg {
    Field(String),
    Index(Expr),
}

#[derive(Debug, Clone)]
enum RootKind {
    Local { name: String, simple: bool },
    Capture,
    GlobalOwn { name: String, simple: bool },
    Import,
    Namespace,
    Builtin,
    NewGlobal { name: String },
    TypeName,
    Undefined,
}

#[derive(Debug, Clone)]
struct PlaceInfo {
    ty: Option<Ty>,
    root: RootKind,
    readonly_error: bool,
}

impl<'w> Checker<'w> {
    pub(crate) fn check_stmts(&mut self, stmts: &[Stmt]) {
        for stmt in stmts {
            self.check_stmt(stmt);
        }
    }

    fn flow_mark_assigned(&mut self, name: &str) {
        match self.funcs.last_mut() {
            Some(f) => {
                f.flow.assigned.insert(name.to_string());
                f.flow.refined.remove(name);
            }
            None => {
                self.top_flow.assigned.insert(name.to_string());
                self.top_flow.refined.remove(name);
            }
        }
    }

    fn flow_clear_refined(&mut self, name: &str) {
        match self.funcs.last_mut() {
            Some(f) => {
                f.flow.refined.remove(name);
            }
            None => {
                self.top_flow.refined.remove(name);
            }
        }
    }

    fn flow_is_assigned(&self, name: &str) -> bool {
        match self.funcs.last() {
            Some(f) => f.flow.assigned.contains(name),
            None => self.top_flow.assigned.contains(name),
        }
    }

    pub(crate) fn require_bool_condition(&mut self, ty: &Ty, site: Site, what: &str) -> bool {
        let t = self.resolve(ty);
        if t == Ty::Bool || t == Ty::Never {
            return true;
        }
        if let Ty::Var(_) = t {
            return self.require_assign(&Ty::Bool, ty, site);
        }
        if self.reject_any(&t, site, Some("bool")) {
            return false;
        }
        let path = self.path_string();
        let mut d = TypeDiagnostic::error(
            path,
            site.line,
            site.col,
            site.span,
            format!("{} must be bool, found {}", what, t),
        );
        d.notes.push("expected type: bool".to_string());
        d.notes.push(format!("found type: {}", t));
        self.diagnostics.push(d);
        false
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        let site = Site::line(stmt.line);
        match &stmt.kind {
            StmtKind::Expr(expr) => {
                let ty = self.check_expr(expr, None);
                if matches!(self.resolve(&ty), Ty::Never) {
                    self.mark_flow_unreachable();
                }
            }
            StmtKind::TypedBinding { name, ty, value } => {
                self.check_typed_binding(name, ty, value, stmt.line);
            }
            StmtKind::Assign { target, op, value } => {
                self.check_assign(target, *op, value, stmt.line);
            }
            StmtKind::If { cond, then_body, else_body } => {
                let cty = self.check_expr(cond, None);
                self.require_bool_condition(&cty, Site::line(cond.line), "if condition");
                let cond_never = matches!(self.resolve(&cty), Ty::Never);
                let saved = self.current_flow();
                if cond_never {
                    // Both branches are statically unreachable: still check
                    // them for diagnostics, but suppress completion flows so
                    // no unreachable branch contributes catch/finally entries.
                    self.suppress_completions_begin();
                    let true_flow = self.refine_condition(cond, true, &saved);
                    self.set_current_flow(true_flow);
                    self.check_stmts(then_body);
                    let false_flow = self.refine_condition(cond, false, &saved);
                    self.set_current_flow(false_flow);
                    self.check_stmts(else_body);
                    self.suppress_completions_end();
                    let mut merged = saved;
                    merged.reachable = false;
                    self.set_current_flow(merged);
                } else {
                    let true_flow = self.refine_condition(cond, true, &saved);
                    self.set_current_flow(true_flow);
                    self.check_stmts(then_body);
                    let then_exit = self.current_flow();
                    let false_flow = self.refine_condition(cond, false, &saved);
                    self.set_current_flow(false_flow);
                    self.check_stmts(else_body);
                    let else_exit = self.current_flow();
                    let merged = self.merge_flows(&then_exit, &else_exit);
                    self.set_current_flow(merged);
                }
            }
            StmtKind::While { cond, body } => {
                let cty = self.check_expr(cond, None);
                self.require_bool_condition(&cty, Site::line(cond.line), "while condition");
                let cond_never = matches!(self.resolve(&cty), Ty::Never);
                let saved = self.current_flow();
                if cond_never {
                    self.suppress_completions_begin();
                }
                let true_flow = self.refine_condition(cond, true, &saved);
                self.set_current_flow(true_flow);
                self.enter_loop();
                self.check_stmts(body);
                let breaks = self.leave_loop();
                if cond_never {
                    self.suppress_completions_end();
                }
                let mut after: Option<FlowState> = None;
                if !is_literal_true(cond) && !cond_never {
                    let false_flow = self.refine_condition(cond, false, &saved);
                    if false_flow.reachable {
                        after = Some(false_flow);
                    }
                }
                if !cond_never {
                    for bf in breaks {
                        if bf.reachable {
                            after = Some(match after {
                                Some(existing) => self.merge_flows(&existing, &bf),
                                None => bf,
                            });
                        }
                    }
                }
                self.set_current_flow(after.unwrap_or_else(|| {
                    let mut flow = saved.clone();
                    flow.reachable = false;
                    flow
                }));
            }
            StmtKind::For { pattern, iter, body } => {
                let it_ty = self.check_expr(iter, None);
                let saved = self.current_flow();
                if matches!(self.resolve(&it_ty), Ty::Never) {
                    self.suppress_completions_begin();
                    let mut flow = saved.clone();
                    self.bind_unreachable_loop_pattern(pattern, &mut flow, Site::line(stmt.line));
                    self.set_current_flow(flow);
                    self.enter_loop();
                    self.check_stmts(body);
                    let _ = self.leave_loop();
                    self.suppress_completions_end();
                    self.mark_flow_unreachable();
                    return;
                }
                let elem = self.iterable_element_type(&it_ty, Site::line(iter.line));
                let mut flow = saved.clone();
                if !flow.reachable {
                    flow.assigned.clear();
                }
                self.set_current_flow(flow.clone());
                if pattern_is_destructuring(pattern) {
                    // Loop destructuring binds each element with a runtime
                    // shape/type/length check that can throw before the body
                    // or later statements run; record the flow entering the
                    // binding operation.
                    self.record_throw_completion(flow.clone());
                }
                self.enter_loop();
                self.bind_expr_pattern(pattern, &elem, &mut flow, Site::line(stmt.line), BindingOrigin::Loop);
                self.set_current_flow(flow);
                self.check_stmts(body);
                let breaks = self.leave_loop();
                let mut after: Option<FlowState> = if saved.reachable { Some(saved.clone()) } else { None };
                for bf in breaks {
                    if bf.reachable {
                        after = Some(match after {
                            Some(existing) => self.merge_flows(&existing, &bf),
                            None => bf,
                        });
                    }
                }
                self.set_current_flow(after.unwrap_or_else(|| {
                    let mut flow = saved.clone();
                    flow.reachable = false;
                    flow
                }));
            }
            StmtKind::FnDef { name, type_params, params, return_type, body, is_async, .. } => {
                if self.in_function() {
                    let fty = self.check_function_literal(
                        Some(name),
                        type_params,
                        params,
                        return_type.as_deref(),
                        body,
                        *is_async,
                        stmt.line,
                        None,
                        None,
                    );
                    let existing = self.funcs.last().and_then(|f| {
                        f.locals.get(name).map(|l| (l.ty.clone(), l.annotated))
                    });
                    if let Some((old_ty, _)) = existing {
                        let _ok = self.require_assign(&fty, &old_ty, site);
                        let resolved = self.resolve(&old_ty);
                        if !matches!(resolved, Ty::Var(_)) {
                            if let Some(f) = self.funcs.last_mut() {
                                if let Some(info) = f.locals.get_mut(name) {
                                    info.ty = resolved;
                                }
                            }
                        }
                    } else if let Some(f) = self.funcs.last_mut() {
                        f.locals.insert(
                            name.clone(),
                            super::LocalInfo {
                                ty: fty,
                                annotated: false,
                                line: stmt.line,
                            },
                        );
                    }
                    self.flow_mark_assigned(name);
                } else {
                    // Top-level function bodies are checked in the pending
                    // pass, but the module-global binding itself is initialized
                    // when this definition statement executes.
                    self.flow_mark_assigned(name);
                }
            }
            StmtKind::EnumDecl { name, .. } => {
                if self.in_function() {
                    self.error_at(
                        site,
                        format!("enum '{}' must be declared at module top level", name),
                    );
                }
            }
            StmtKind::RecordDecl { name, .. } => {
                if self.in_function() {
                    self.error_at(
                        site,
                        format!("record '{}' must be declared at module top level", name),
                    );
                }
            }
            StmtKind::Return(expr) => {
                if !self.in_function() {
                    self.error_at(site, "'return' outside a function");
                    if let Some(e) = expr {
                        self.check_expr(e, None);
                    }
                    return;
                }
                let return_ty = self
                    .funcs
                    .last()
                    .map(|f| f.return_ty.clone())
                    .unwrap_or(Ty::None);
                let ret_site = expr.as_ref().map(|e| Site::line(e.line)).unwrap_or(site);
                let flow_before = self.current_flow();
                let value_never = match expr {
                    Some(e) => {
                        let ty = self.check_expr(e, Some(&return_ty));
                        matches!(self.resolve(&ty), Ty::Never)
                    }
                    None => {
                        self.require_assign(&Ty::None, &return_ty, ret_site);
                        false
                    }
                };
                if !value_never {
                    if let Some(f) = self.funcs.last_mut() {
                        f.has_return = true;
                    }
                    self.record_return_completion(flow_before);
                }
                self.mark_flow_unreachable();
            }
            StmtKind::Break => {
                if self.loop_depth() == 0 {
                    self.error_at(site, "'break' outside a loop");
                }
                if self.loop_depth() > 0 {
                    self.record_loop_break(self.current_flow());
                }
                self.mark_flow_unreachable();
            }
            StmtKind::Continue => {
                if self.loop_depth() == 0 {
                    self.error_at(site, "'continue' outside a loop");
                }
                if self.loop_depth() > 0 {
                    let depth = self.loop_depth();
                    let flow = self.current_flow();
                    self.record_continue_completion(flow, depth);
                }
                self.mark_flow_unreachable();
            }
            StmtKind::Try { try_body, catch_binding, catch_body, finally_body } => {
                self.check_try(try_body, catch_binding.as_deref(), catch_body.as_deref(), finally_body.as_deref(), stmt.line);
            }
            StmtKind::Throw(expr) => {
                let flow_before = self.current_flow();
                let ty = self.check_expr(expr, None);
                let r = self.resolve(&ty);
                if matches!(r, Ty::Never) {
                    self.mark_flow_unreachable();
                    return;
                }
                if self.reject_any(&r, site, Some("error or string")) {
                    // fallthrough to mark unreachable
                } else if !matches!(r, Ty::Error | Ty::String | Ty::Never) {
                    let path = self.path_string();
                    let mut d = TypeDiagnostic::error(
                        path,
                        site.line,
                        site.col,
                        site.span,
                        format!("throw expects an error or string, found {}", r),
                    );
                    d.notes.push("expected type: error or string".to_string());
                    d.notes.push(format!("found type: {}", r));
                    self.diagnostics.push(d);
                }
                self.record_throw_completion(flow_before);
                self.mark_flow_unreachable();
            }
            StmtKind::Import { .. } | StmtKind::FromImport { .. } => {
                if self.in_function() {
                    self.error_at(site, "import declarations are allowed only at module top level");
                }
            }
        }
    }

    fn mark_flow_unreachable(&mut self) {
        match self.funcs.last_mut() {
            Some(f) => f.flow.reachable = false,
            None => self.top_flow.reachable = false,
        }
    }

    fn iterable_element_type(&mut self, ty: &Ty, site: Site) -> Ty {
        let t = self.resolve(ty);
        if self.reject_any(&t, site, Some("list, map, string, bytes, or iterator")) {
            return Ty::Never;
        }
        match t {
            Ty::List(e) => self.resolve(&e),
            Ty::Map(k, _) => self.resolve(&k),
            Ty::String => Ty::String,
            Ty::Bytes => Ty::Int,
            Ty::Iterator(e) => self.resolve(&e),
            Ty::Host(HostKind::Plugin { module, name }) => {
                let decl = self.world.host_type(&module, &name).cloned();
                match decl {
                    Some(decl) if decl.is_iterator => decl.iterator_item.unwrap_or(Ty::Any),
                    _ => {
                        self.error_at(site, format!("cannot iterate over host type '{}'", name));
                        Ty::Never
                    }
                }
            }
            Ty::Var(_) => {
                let elem = self.fresh_var(
                    crate::ty::Constraints::NONE,
                    "cannot infer element type of iterated value; add a type annotation",
                    site,
                );
                if !self.require_assign(&Ty::list(elem.clone()), ty, site) {
                    return Ty::Never;
                }
                self.resolve(&elem)
            }
            other => {
                self.error_at(site, format!("cannot iterate over {}", other));
                Ty::Never
            }
        }
    }

    fn bind_unreachable_loop_pattern(
        &mut self,
        pattern: &Expr,
        flow: &mut FlowState,
        site: Site,
    ) {
        match &pattern.kind {
            ExprKind::Paren(inner) => {
                self.bind_unreachable_loop_pattern(inner, flow, site)
            }
            ExprKind::Var(name) => {
                self.bind_pattern_name(name, &Ty::Never, flow, site, BindingOrigin::Loop);
            }
            ExprKind::List(items) => {
                for item in items {
                    self.bind_unreachable_loop_pattern(item, flow, site);
                }
            }
            _ => {
                self.error_at(site, "invalid destructuring pattern");
            }
        }
    }

    fn check_typed_binding(&mut self, name: &str, ty: &levitas_syntax::ast::Type, value: &Expr, line: usize) {
        let site = Site::line(line);
        let existing_ann = if !self.in_function() {
            self.module.globals.get(name).and_then(|g| {
                if matches!(g.kind, GlobalKind::OwnValue | GlobalKind::OwnInferred) {
                    Some(self.resolve(&g.ty))
                } else {
                    None
                }
            })
        } else {
            None
        };
        let ann = existing_ann.unwrap_or_else(|| self.resolve_type(ty, super::types::TypeMode::Annotation));
        let value_ty = self.check_expr(value, Some(&ann));
        let value_is_never = matches!(self.resolve(&value_ty), Ty::Never);
        if self.in_function() {
            let existing = self.funcs.last().and_then(|f| {
                f.locals.get(name).map(|l| (l.ty.clone(), l.annotated))
            });
            match existing {
                Some((old_ty, _)) => {
                    if self.resolve(&old_ty) != self.resolve(&ann) {
                        self.require_unify(&old_ty, &ann, site);
                    }
                    if let Some(f) = self.funcs.last_mut() {
                        if let Some(info) = f.locals.get_mut(name) {
                            info.ty = ann.clone();
                            info.annotated = true;
                        }
                    }
                }
                None => {
                    if let Some(f) = self.funcs.last_mut() {
                        f.locals.insert(
                            name.to_string(),
                            super::LocalInfo {
                                ty: ann.clone(),
                                annotated: true,
                                line,
                            },
                        );
                    }
                }
            }
            if value_is_never {
                self.mark_flow_unreachable();
            } else {
                self.flow_mark_assigned(name);
            }
        } else {
            if let Some(existing) = self.module.globals.get(name).cloned() {
                match existing.kind {
                    GlobalKind::ImportValue
                    | GlobalKind::ImportNamespace
                    | GlobalKind::ImportType => {
                        self.error_at(site, format!("cannot assign to imported binding '{}'", name));
                        return;
                    }
                    GlobalKind::TypeName => {
                        self.error_at(site, format!("cannot assign to type name '{}'", name));
                        return;
                    }
                    GlobalKind::OwnValue
                    | GlobalKind::OwnFunction
                    | GlobalKind::OwnInferred => {
                        if self.resolve(&existing.ty) != self.resolve(&ann) {
                            self.require_assign(&ann, &existing.ty, site);
                        }
                    }
                }
            } else {
                self.module.globals.insert(
                    name.to_string(),
                    GlobalBinding {
                        ty: ann.clone(),
                        kind: GlobalKind::OwnValue,
                        type_export: None,
                        namespace_id: None,
                        namespace_display: None,
                        namespace_boundary: false,
                        annotated: true,
                    },
                );
            }
            if value_is_never {
                self.mark_flow_unreachable();
            } else {
                self.flow_mark_assigned(name);
            }
        }
    }

    fn check_assign(&mut self, target: &Expr, op: AssignOp, value: &Expr, line: usize) {
        let site = Site::line(line);
        if matches!(target.kind, ExprKind::List(_)) && op == AssignOp::Set {
            let rhs_ty = self.check_expr(value, None);
            if matches!(self.resolve(&rhs_ty), Ty::Never) {
                self.mark_flow_unreachable();
                return;
            }
            // Destructuring itself can fail (shape/type/length mismatch)
            // after earlier assignments in the try body; record the flow
            // entering the binding operation.
            let before_binding = self.current_flow();
            self.record_throw_completion(before_binding.clone());
            let mut flow = before_binding;
            self.bind_expr_pattern(target, &rhs_ty, &mut flow, site, BindingOrigin::Destructure);
            self.set_current_flow(flow);
            return;
        }
        let is_set = op == AssignOp::Set;
        let flow_before = self.current_flow();
        if place_contains_index(target) {
            // Indexed place assignment can fail (bounds/missing key/type)
            // after previous assignments; keep a throw snapshot.
            self.record_throw_completion(flow_before.clone());
        }
        let info = self.resolve_place(target, is_set, line);
        match op {
            AssignOp::Set => {
                let rhs_never = if let Some(place_ty) = &info.ty {
                    let vty = if matches!(self.resolve(place_ty), Ty::Never) {
                        self.check_expr(value, None)
                    } else {
                        self.check_expr(value, Some(place_ty))
                    };
                    matches!(self.resolve(&vty), Ty::Never)
                } else {
                    let vty = self.check_expr(value, None);
                    let rhs_never = matches!(self.resolve(&vty), Ty::Never);
                    if let RootKind::NewGlobal { name } = &info.root {
                        if !name.starts_with('_') {
                            self.error_at(
                                site,
                                format!(
                                    "exported top-level binding '{}' requires an explicit type annotation (use '{}: T = ...')",
                                    name, name
                                ),
                            );
                        }
                        let name = name.clone();
                        if !self.module.globals.contains_key(&name) {
                            self.module.globals.insert(
                                name.clone(),
                                GlobalBinding {
                                    ty: vty.clone(),
                                    kind: GlobalKind::OwnInferred,
                                    type_export: None,
                                    namespace_id: None,
                                    namespace_display: None,
                                    namespace_boundary: false,
                                    annotated: false,
                                },
                            );
                        }
                        if !rhs_never {
                            self.flow_mark_assigned(&name);
                        }
                    }
                    rhs_never
                };
                if rhs_never {
                    self.mark_flow_unreachable();
                } else if !info.readonly_error {
                    match &info.root {
                        RootKind::Local { name, simple } | RootKind::GlobalOwn { name, simple }
                            if *simple =>
                        {
                            self.flow_mark_assigned(name);
                        }
                        _ => {}
                    }
                }
            }
            _ => {
                let binop = op.binary().expect("compound assign has binary op");
                let mut compound_never = false;
                let op_flow = self.current_flow();
                if let Some(place_ty) = &info.ty {
                    if matches!(self.resolve(place_ty), Ty::Never) {
                        let rhs = self.check_expr(value, None);
                        compound_never = matches!(self.resolve(&rhs), Ty::Never);
                    } else {
                        let place_resolved = self.resolve(place_ty);
                        let rhs_ty = self.check_expr(value, None);
                        if matches!(place_resolved, Ty::Int | Ty::Float) {
                            // Compound arithmetic can fail (zero divisor,
                            // overflow, shift/range errors) at this point.
                            self.record_throw_completion(op_flow.clone());
                        }
                        let result = self.binary_arith(binop, place_ty, &rhs_ty, site, Some(place_ty));
                        if matches!(self.resolve(&result), Ty::Never) {
                            compound_never = true;
                        }
                        self.require_assign(&result, place_ty, site);
                    }
                } else {
                    let rhs = self.check_expr(value, None);
                    compound_never = matches!(self.resolve(&rhs), Ty::Never);
                }
                if compound_never {
                    self.mark_flow_unreachable();
                }
                if !info.readonly_error {
                    match &info.root {
                        RootKind::Local { name, simple } | RootKind::GlobalOwn { name, simple } if *simple => {
                            self.flow_clear_refined(name);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn resolve_place(&mut self, target: &Expr, is_set: bool, line: usize) -> PlaceInfo {
        let site = Site::line(line);
        let mut segs: Vec<PlaceSeg> = Vec::new();
        let Some(root_name) = decompose_place(target, &mut segs) else {
            if let Some((module, field)) = self.mutation_path_info(target).module_access {
                self.error_at(
                    site,
                    format!("module '{}' is read-only: cannot mutate '.{}'", module, field),
                );
            } else {
                self.error_at(site, "invalid assignment target");
            }
            return PlaceInfo { ty: None, root: RootKind::Undefined, readonly_error: true };
        };
        let simple = segs.is_empty();
        let in_func = self.in_function();
        let root_kind: RootKind;
        let root_ty: Option<Ty>;
        let mut readonly_error = false;

        let flow_assigned = self.flow_is_assigned(&root_name);
        let mut local_entry: Option<(Ty, bool)> = None;
        let mut capture_entry: Option<(Ty, bool)> = None;
        let mut global_entry: Option<GlobalBinding> = None;
        if in_func {
            if let Some(func) = self.funcs.last() {
                if let Some(info) = func.locals.get(&root_name) {
                    local_entry = Some((info.ty.clone(), info.annotated));
                } else {
                    for frame in &func.captures {
                        if let Some(b) = frame.bindings.get(&root_name) {
                            capture_entry = Some((b.ty.clone(), b.available));
                            break;
                        }
                    }
                }
            }
        }
        if local_entry.is_none() && capture_entry.is_none() {
            global_entry = self.module.globals.get(&root_name).cloned();
        }

        if let Some((lty, _)) = local_entry {
            root_kind = RootKind::Local { name: root_name.clone(), simple };
            let ty = if simple {
                self.resolve(&lty)
            } else {
                self.effective_ty(&root_name, &lty)
            };
            root_ty = Some(ty);
            if simple {
                if !is_set && !flow_assigned {
                    self.error_at(
                        site,
                        format!("local variable '{}' is used before assignment", root_name),
                    );
                    readonly_error = true;
                }
            } else if !flow_assigned {
                self.error_at(
                    site,
                    format!("local variable '{}' is used before assignment", root_name),
                );
                readonly_error = true;
            }
        } else if let Some((cty, available)) = capture_entry {
            root_kind = RootKind::Capture;
            root_ty = Some(self.resolve(&cty));
            if !available {
                self.error_at(
                    site,
                    format!("local variable '{}' is used before assignment", root_name),
                );
            }
            self.error_at(
                site,
                format!(
                    "cannot mutate captured binding '{}' (captured by value; use a cell)",
                    root_name
                ),
            );
            readonly_error = true;
        } else if let Some(binding) = global_entry {
            match binding.kind {
                GlobalKind::OwnValue | GlobalKind::OwnFunction | GlobalKind::OwnInferred => {
                    root_kind = RootKind::GlobalOwn { name: root_name.clone(), simple };
                    if !in_func
                        && !(is_set && simple)
                        && !self.top_flow.assigned.contains(&root_name)
                    {
                        self.error_at(
                            site,
                            format!(
                                "global variable '{}' is used before assignment",
                                root_name
                            ),
                        );
                        readonly_error = true;
                    }
                    let ty = if simple {
                        self.resolve(&binding.ty)
                    } else {
                        self.effective_ty(&root_name, &binding.ty)
                    };
                    root_ty = Some(ty);
                }
                GlobalKind::ImportValue | GlobalKind::ImportType => {
                    root_kind = RootKind::Import;
                    root_ty = Some(self.resolve(&binding.ty));
                    if simple {
                        self.error_at(site, format!("cannot assign to imported binding '{}'", root_name));
                    } else {
                        self.error_at(
                            site,
                            format!("cannot mutate imported binding '{}' (read-only)", root_name),
                        );
                    }
                    readonly_error = true;
                }
                GlobalKind::ImportNamespace => {
                    let display = binding.namespace_display.clone().unwrap_or_default();
                    root_kind = RootKind::Namespace;
                    root_ty = Some(Ty::Module {
                        id: binding.namespace_id.unwrap_or(0),
                        name: display.clone(),
                        boundary: binding.namespace_boundary,
                    });
                    if simple {
                        self.error_at(site, format!("cannot assign to imported binding '{}'", root_name));
                    } else if let Some(PlaceSeg::Field(first)) = segs.first() {
                        if segs.len() == 1 {
                            self.error_at(
                                site,
                                format!("module '{}' is read-only: cannot assign '.{}'", display, first),
                            );
                        } else {
                            self.error_at(
                                site,
                                format!("module '{}' is read-only: cannot mutate '.{}'", display, first),
                            );
                        }
                    } else {
                        self.error_at(site, format!("module '{}' is read-only", display));
                    }
                    readonly_error = true;
                }
                GlobalKind::TypeName => {
                    root_kind = RootKind::TypeName;
                    root_ty = None;
                    self.error_at(site, format!("cannot assign to type name '{}'", root_name));
                    readonly_error = true;
                }
            }
        } else if self.module.own_types.contains_key(&root_name)
            || self.module.imported_types.contains_key(&root_name)
            || self.world.prelude_type(&root_name).is_some()
        {
            root_kind = RootKind::TypeName;
            root_ty = None;
            self.error_at(site, format!("cannot assign to type name '{}'", root_name));
            readonly_error = true;
        } else if self.world.catalog.builtins.contains_key(&root_name) {
            root_kind = RootKind::Builtin;
            root_ty = None;
            self.error_at(site, format!("undefined name '{}'", root_name));
            readonly_error = true;
        } else if !in_func && simple && is_set {
            root_kind = RootKind::NewGlobal { name: root_name.clone() };
            root_ty = None;
        } else {
            root_kind = RootKind::Undefined;
            root_ty = None;
            self.error_at(site, format!("undefined name '{}'", root_name));
            readonly_error = true;
        }

        if root_ty.is_none() {
            // Still typecheck index expressions in the target when the root
            // is unknown/read-only so inner errors are not silently skipped.
            for seg in &segs {
                if let PlaceSeg::Index(key) = seg {
                    self.check_expr(key, None);
                }
            }
            return PlaceInfo { ty: None, root: root_kind, readonly_error };
        }
        let mut cur = root_ty.unwrap();
        let seg_len = segs.len();
        for (idx, seg) in segs.into_iter().enumerate() {
            let is_last = idx + 1 == seg_len;
            match seg {
                PlaceSeg::Field(field) => {
                    cur = self.place_field_type(&cur, &field, is_last, readonly_error, site);
                }
                PlaceSeg::Index(key) => {
                    cur = self.place_index_type(&cur, &key, is_last, readonly_error, site);
                }
            }
            if matches!(self.resolve(&cur), Ty::Never) && !readonly_error {
                return PlaceInfo { ty: Some(Ty::Never), root: root_kind, readonly_error };
            }
        }
        PlaceInfo { ty: Some(self.resolve(&cur)), root: root_kind, readonly_error }
    }

    fn place_field_type(
        &mut self,
        cur_ty: &Ty,
        field: &str,
        is_last: bool,
        readonly: bool,
        site: Site,
    ) -> Ty {
        let t = self.resolve(cur_ty);
        match t {
            Ty::Module { id, name, boundary } => {
                if !readonly {
                    if field.starts_with('_') {
                        self.error_at(site, format!("name '{}' in module '{}' is private", field, name));
                    } else if is_last {
                        self.error_at(
                            site,
                            format!("module '{}' is read-only: cannot assign '.{}'", name, field),
                        );
                    } else {
                        self.error_at(
                            site,
                            format!("module '{}' is read-only: cannot mutate '.{}'", name, field),
                        );
                    }
                    return Ty::Never;
                }
                if field.starts_with('_') {
                    self.error_at(site, format!("name '{}' in module '{}' is private", field, name));
                    return Ty::Never;
                }
                if boundary {
                    return Ty::Any;
                }
                let Some(interface) = self.world.interface(id).cloned() else {
                    self.error_at(site, format!("module '{}' has no exported name '{}'", name, field));
                    return Ty::Never;
                };
                if let Some(ty) = interface.exports.get(field) {
                    ty.clone()
                } else if field.starts_with('_') {
                    self.error_at(site, format!("name '{}' in module '{}' is private", field, name));
                    Ty::Never
                } else {
                    self.error_at(site, format!("module '{}' has no exported name '{}'", name, field));
                    Ty::Never
                }
            }
            Ty::Map(k, v) => {
                if matches!(self.resolve(&k), Ty::String) {
                    self.resolve(&v)
                } else {
                    self.error_at(
                        site,
                        format!("maps with non-string key type {} do not support attribute access '.{}'", self.resolve(&k), field),
                    );
                    Ty::Never
                }
            }
            Ty::Record(id, name, args) => {
                let fields = self.world.record_field_types(id, &args).unwrap_or_default();
                if let Some(f) = fields.iter().find(|f| f.name == field) {
                    f.ty.clone()
                } else {
                    self.error_at(site, format!("record '{}' has no field '{}'", name, field));
                    Ty::Never
                }
            }
            Ty::Enum(_, name, _) => {
                if !readonly {
                    self.error_at(site, format!("enum values are immutable (cannot assign field '{}' of {})", field, name));
                }
                Ty::Never
            }
            Ty::Error => {
                if !readonly {
                    self.error_at(site, "error values are immutable");
                }
                match field {
                    "message" | "kind" => Ty::String,
                    _ => {
                        self.error_at(site, format!("error has no property '{}'", field));
                        Ty::Never
                    }
                }
            }
            Ty::Host(kind) => {
                if !readonly {
                    self.error_at(site, format!("host property '{}' is read-only", field));
                }
                let _ = is_last;
                self.host_property(&kind, field, site)
            }
            Ty::Optional(_) => {
                self.error_at(
                    site,
                    format!("cannot assign attribute '.{}' on optional value; narrow it first with 'is' or match", field),
                );
                Ty::Never
            }
            Ty::Any => {
                if !readonly {
                    self.reject_any(&Ty::Any, site, Some("concrete container or record"));
                }
                Ty::Never
            }
            other => {
                self.error_at(site, format!("value of type {} has no field '{}'", other, field));
                Ty::Never
            }
        }
    }

    fn place_index_type(
        &mut self,
        cur_ty: &Ty,
        key: &Expr,
        is_last: bool,
        readonly: bool,
        site: Site,
    ) -> Ty {
        let t = self.resolve(cur_ty);
        match t {
            Ty::List(elem) => {
                self.check_expr(key, Some(&Ty::Int));
                self.resolve(&elem)
            }
            Ty::Map(k, v) => {
                self.check_expr(key, Some(&k));
                self.resolve(&v)
            }
            Ty::Bytes => {
                self.check_expr(key, Some(&Ty::Int));
                if !is_last && !readonly {
                    self.error_at(
                        site,
                        "cannot mutate through a bytes index (bytes elements are numbers)",
                    );
                }
                Ty::Int
            }
            Ty::String => {
                self.check_expr(key, Some(&Ty::Int));
                if !readonly {
                    self.error_at(site, "strings are immutable");
                }
                Ty::Never
            }
            Ty::Optional(_) => {
                self.check_expr(key, None);
                self.error_at(
                    site,
                    "cannot assign through an optional value; narrow it first with 'is' or match",
                );
                Ty::Never
            }
            Ty::Any => {
                self.check_expr(key, None);
                if !readonly {
                    self.reject_any(&Ty::Any, site, Some("list, map, or bytes"));
                }
                Ty::Never
            }
            other => {
                self.check_expr(key, None);
                self.error_at(site, format!("cannot assign through index of value of type {}", other));
                Ty::Never
            }
        }
    }

    fn check_try(
        &mut self,
        try_body: &[Stmt],
        catch_binding: Option<&str>,
        catch_body: Option<&[Stmt]>,
        finally_body: Option<&[Stmt]>,
        line: usize,
    ) {
        let site = Site::line(line);
        let base = self.current_flow();
        let has_catch = catch_body.is_some();
        let has_finally = finally_body.is_some();
        self.push_completion_frame(has_catch, has_finally);
        self.set_current_flow(base.clone());
        self.check_stmts(try_body);
        let try_exit = self.current_flow();
        let throw_entry_flows = self.take_throw_entry_flows();
        let normal_exit = if let Some(cbody) = catch_body {
            let mut catch_entry: Option<FlowState> = None;
            for flow in throw_entry_flows {
                if !flow.reachable {
                    continue;
                }
                catch_entry = Some(match catch_entry {
                    Some(existing) => self.merge_flows(&existing, &flow),
                    None => flow,
                });
            }
            self.set_completion_in_catch(true);
            let mut catch_flow = catch_entry.unwrap_or_else(|| base.clone());
            if let Some(name) = catch_binding {
                self.bind_pattern_name(name, &Ty::Error, &mut catch_flow, site, BindingOrigin::Catch);
            }
            self.set_current_flow(catch_flow);
            self.check_stmts(cbody);
            let catch_exit = self.current_flow();
            self.set_completion_in_catch(false);
            self.merge_flows(&try_exit, &catch_exit)
        } else {
            try_exit
        };
        let completion = self.pop_completion_frame();
        if let Some(fbody) = finally_body {
            let mut entry: Option<FlowState> = None;
            if normal_exit.reachable {
                entry = Some(normal_exit.clone());
            }
            for flow in &completion.flows {
                if !flow.reachable {
                    continue;
                }
                entry = Some(match entry {
                    Some(existing) => self.merge_flows(&existing, flow),
                    None => flow.clone(),
                });
            }
            let entry_reachable = entry.is_some();
            let finally_entry = entry.unwrap_or_else(|| base.clone());
            self.set_current_flow(finally_entry);
            self.check_stmts(fbody);
            let finally_exit = self.current_flow();
            if finally_exit.reachable {
                let abrupt_out = |original: &FlowState,
                                  checker: &Self|
                 -> FlowState {
                    let mut out = finally_exit.clone();
                    out.reachable = true;
                    out.assigned = original
                        .assigned
                        .union(&finally_exit.assigned)
                        .cloned()
                        .collect();
                    for (k, v) in &original.refined {
                        if let Some(v2) = finally_exit.refined.get(k) {
                            if checker.resolve(v) == checker.resolve(v2) {
                                out.refined.insert(k.clone(), checker.resolve(v));
                            }
                        }
                    }
                    out
                };
                for flow in completion.pending_breaks {
                    let out = abrupt_out(&flow, self);
                    self.route_break_exit(out, completion.loop_depth);
                }
                for flow in completion.pending_continues {
                    let out = abrupt_out(&flow, self);
                    self.route_continue_exit(out, completion.loop_depth);
                }
                for flow in completion.pending_returns {
                    let out = abrupt_out(&flow, self);
                    self.record_return_completion(out);
                }
                for flow in completion.pending_uncatchable {
                    let out = abrupt_out(&flow, self);
                    self.record_uncatchable_completion(out);
                }
                for flow in completion.pending_throws {
                    let out = abrupt_out(&flow, self);
                    self.record_throw_completion(out);
                }
            }
            if !finally_exit.reachable {
                let mut out = finally_exit;
                out.reachable = false;
                self.set_current_flow(out);
            } else if normal_exit.reachable && entry_reachable {
                let mut out = FlowState::new();
                out.assigned = normal_exit
                    .assigned
                    .union(&finally_exit.assigned)
                    .cloned()
                    .collect();
                for (k, v) in &normal_exit.refined {
                    if let Some(v2) = finally_exit.refined.get(k) {
                        if self.resolve(v) == self.resolve(v2) {
                            out.refined.insert(k.clone(), self.resolve(v));
                        }
                    }
                }
                self.set_current_flow(out);
            } else {
                let mut out = finally_exit;
                out.reachable = false;
                self.set_current_flow(out);
            }
        } else {
            self.set_current_flow(normal_exit);
        }
    }
}

fn place_contains_index(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Index(_, _) | ExprKind::Slice { .. } => true,
        ExprKind::Get(base, _) | ExprKind::Paren(base) => place_contains_index(base),
        _ => false,
    }
}

fn decompose_place(expr: &Expr, segs: &mut Vec<PlaceSeg>) -> Option<String> {
    match &expr.kind {
        ExprKind::Var(name) => Some(name.clone()),
        ExprKind::Get(base, field) => {
            let root = decompose_place(base, segs)?;
            segs.push(PlaceSeg::Field(field.clone()));
            Some(root)
        }
        ExprKind::Index(base, key) => {
            let root = decompose_place(base, segs)?;
            segs.push(PlaceSeg::Index((**key).clone()));
            Some(root)
        }
        _ => None,
    }
}

fn pattern_is_destructuring(pattern: &Expr) -> bool {
    match &pattern.kind {
        ExprKind::Paren(inner) => pattern_is_destructuring(inner),
        ExprKind::List(_) => true,
        _ => false,
    }
}

fn is_literal_true(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::BoolLit(true) => true,
        ExprKind::Paren(inner) => is_literal_true(inner),
        _ => false,
    }
}
