//! Scope and capture analysis for HIR lowering.

use super::*;

// ---------------------------------------------------------------------------
// Scope / capture analysis
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum RefTarget {
    Local(u16),
    Capture(u16),
}

pub(super) struct ScopeInfo {
    pub(super) parent: Option<usize>,
    pub(super) is_function: bool,
    pub(super) local_names: Vec<String>,
    pub(super) local_map: HashMap<String, u16>,
    pub(super) self_slot: Option<u16>,
    pub(super) capture_map: HashMap<String, u16>,
    pub(super) capture_sources: Vec<CaptureSource>,
    pub(super) capture_names: Vec<String>,
}

impl ScopeInfo {
    pub(super) fn new_function(parent: Option<usize>, is_function: bool) -> Self {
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
    pub(super) fn local_slot(&self, name: &str) -> Option<u16> {
        self.local_map.get(name).copied()
    }
}

pub(super) struct ScopeAnalysis {
    pub(super) scopes: Vec<ScopeInfo>,
    /// AST function node address -> analyzed function scope id. The mapping is
    /// only used while lowering the same immutable AST, mirroring the legacy
    /// scope graph's node-pointer keys.
    pub(super) child_scopes: HashMap<usize, usize>,
}

impl ScopeAnalysis {
    pub(super) fn new() -> Self {
        Self {
            scopes: vec![ScopeInfo::new_function(None, false)],
            child_scopes: HashMap::new(),
        }
    }

    pub(super) fn analyze_root(&mut self, stmts: &[Stmt]) {
        self.analyze_block(0, stmts);
    }

    pub(super) fn analyze_top_function(
        &mut self,
        name: Option<&str>,
        params: &[Param],
        body: &[Stmt],
    ) -> usize {
        let scope = self.create_function_scope(0, name, params, body);
        self.analyze_function(scope, params, body);
        scope
    }

    pub(super) fn create_function_scope(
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

    pub(super) fn add_child(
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

    pub(super) fn analyze_function(&mut self, scope: usize, params: &[Param], body: &[Stmt]) {
        for param in params {
            if let Some(default) = &param.default {
                self.analyze_expr(scope, default);
            }
        }
        self.analyze_block(scope, body);
    }

    pub(super) fn analyze_block(&mut self, scope: usize, stmts: &[Stmt]) {
        for stmt in stmts {
            self.analyze_stmt(scope, stmt);
        }
    }

    pub(super) fn analyze_stmt(&mut self, scope: usize, stmt: &Stmt) {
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
            StmtKind::TypedBinding { value, .. } => self.analyze_expr(scope, value),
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

    pub(super) fn analyze_place_target(&mut self, scope: usize, target: &Expr) {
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

    pub(super) fn analyze_expr(&mut self, scope: usize, expr: &Expr) {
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
            ExprKind::TypeTest { value, .. } => self.analyze_expr(scope, value),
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

    pub(super) fn analyze_match_pattern(&mut self, scope: usize, pattern: &AstPattern) {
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
