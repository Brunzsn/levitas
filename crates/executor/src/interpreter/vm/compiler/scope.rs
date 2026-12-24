//! Static scope and capture analysis for the bytecode compiler.

use super::*;

/// Function body origin recorded by the existing scope pass. Inline
/// analysis uses it to rescan only scopes that own an eligible tiny
/// declaration, and the root cycle check uses it to inspect root function
/// bodies lazily instead of walking every function on every compile.
pub(crate) struct ScopeBody<'a> {
    pub(crate) name: Option<&'a str>,
    pub(crate) params: &'a [Param],
    pub(crate) body: &'a [Stmt],
}

/// One named `FnDef` declaration discovered during the scope pass.
pub(crate) struct FnDeclRef<'a> {
    pub(crate) owner_scope: usize,
    pub(crate) child_scope: usize,
    pub(crate) name: &'a str,
    pub(crate) params: &'a [Param],
    pub(crate) body: &'a [Stmt],
    pub(crate) is_async: bool,
    /// True when this is a direct statement of the owner scope body rather
    /// than a declaration nested inside an `if`/`while`/`for`/`try` block.
    pub(crate) direct: bool,
}

/// Side tables collected during the normal scope pass, avoiding a second
/// full AST walk for inline analysis.
#[derive(Default)]
pub(crate) struct ScopeDecls<'a> {
    /// Indexed by scope id; root scope 0 is pushed by `analyze_root`.
    pub(crate) scope_bodies: Vec<ScopeBody<'a>>,
    pub(crate) fn_decls: Vec<FnDeclRef<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) enum RefTarget {
    Local(u16),
    Capture(u16),
}

pub(crate) struct ScopeInfo {
    pub(crate) parent: Option<usize>,
    pub(crate) is_function: bool,
    pub(crate) node_count: usize,
    pub(crate) local_names: RefCell<Vec<String>>,
    /// Slots into local_names, sorted by name for binary-search lookup.
    pub(crate) locals_sorted: Vec<u16>,
    /// Register index of raw local slot 0. Zero for real function/root
    /// scopes; an inlining pass sets this to the fresh caller register
    /// block allocated for the inlined callee.
    pub(crate) local_base: u16,
    pub(crate) self_slot: Option<u16>,
    /// Set during analysis when a reference resolves to the self
    /// slot, including a nested scope resolving it as a
    /// capture source; `finish` publishes it as `Proto::reads_self`
    /// so call setup can skip materializing an unread self value.
    pub(crate) self_used: Cell<bool>,
    pub(crate) captures: Vec<String>,
    pub(crate) capture_map: HashMap<String, u16>,
    pub(crate) capture_sources: Vec<CaptureSource>,
}

impl ScopeInfo {
    #[inline]
    pub(crate) fn local_slot(&self, name: &str) -> Option<u16> {
        let names = self.local_names.borrow();
        self.locals_sorted
            .binary_search_by(|&slot| names[slot as usize].as_str().cmp(name))
            .ok()
            .map(|idx| self.local_base + self.locals_sorted[idx])
    }
}

pub(crate) struct ScopeGraph {
    pub(crate) scopes: Vec<ScopeInfo>,
    pub(crate) children: HashMap<(usize, usize), usize>,
}

impl ScopeGraph {
    pub(crate) fn new() -> Self {
        let root = ScopeInfo {
            parent: None,
            is_function: false,
            node_count: 0,
            local_names: RefCell::new(Vec::new()),
            locals_sorted: Vec::new(),
            local_base: 0,
            self_slot: None,
            self_used: Cell::new(false),
            captures: Vec::new(),
            capture_map: HashMap::new(),
            capture_sources: Vec::new(),
        };
        ScopeGraph {
            scopes: vec![root],
            children: HashMap::new(),
        }
    }

    pub(crate) fn create_function_scope(
        &mut self,
        parent: usize,
        name: Option<&str>,
        params: &[Param],
        body: &[Stmt],
    ) -> usize {
        let all_locals = collect_function_locals_ref_sorted(name, params, body);
        let mut local_names: Vec<String> = Vec::with_capacity(all_locals.len());
        // Seen-set for the function name + parameters: the first occurrence
        // of each name wins its slot (silently dropping later duplicates),
        // and a collected local is appended only when it is neither the
        // function name nor a parameter.
        // `all_locals` is already sorted and de-duplicated, so remaining
        // locals keep their sorted order; total work is linear in
        // params + locals instead of O(P^2 + P*L).
        let mut seen: HashSet<&str> = HashSet::with_capacity(all_locals.len());
        let mut self_slot: Option<u16> = None;
        if let Some(n) = name {
            seen.insert(n);
            self_slot = Some(0);
            local_names.push(n.to_string());
        }
        for p in params {
            if seen.insert(p.name.as_str()) {
                local_names.push(p.name.clone());
            }
        }
        for n in all_locals {
            if seen.insert(n) {
                local_names.push(n.to_string());
            }
        }
        let mut locals_sorted: Vec<u16> = (0..local_names.len() as u16).collect();
        locals_sorted.sort_unstable_by(|&a, &b| {
            local_names[a as usize].cmp(&local_names[b as usize])
        });
        let id = self.scopes.len();
        self.scopes.push(ScopeInfo {
            parent: Some(parent),
            is_function: true,
            node_count: 0,
            local_names: RefCell::new(local_names),
            locals_sorted,
            local_base: 0,
            self_slot,
            self_used: Cell::new(false),
            captures: Vec::new(),
            capture_map: HashMap::new(),
            capture_sources: Vec::new(),
        });
        id
    }

    pub(crate) fn child_scope(&self, parent: usize, node_ptr: usize) -> usize {
        self.children[&(parent, node_ptr)]
    }

    pub(crate) fn resolve_name(&mut self, scope_id: usize, name: &str) -> Option<RefTarget> {
        if let Some(slot) = self.scopes[scope_id].local_slot(name) {
            // A direct read (or a nested scope's capture of this
            // slot, which recurses back here) proves the self value
            // must be materialized on every call.
            if self.scopes[scope_id].self_slot == Some(slot) {
                self.scopes[scope_id].self_used.set(true);
            }
            return Some(RefTarget::Local(slot));
        }
        if !self.scopes[scope_id].is_function {
            return None;
        }
        if !self.scopes[scope_id].capture_map.is_empty() {
            if let Some(idx) = self.scopes[scope_id].capture_map.get(name) {
                return Some(RefTarget::Capture(*idx));
            }
        }
        let parent = self.scopes[scope_id].parent?;
        let parent_ref = self.resolve_name(parent, name)?;
        let source = match parent_ref {
            RefTarget::Local(slot) => CaptureSource::ParentLocal(slot),
            RefTarget::Capture(idx) => CaptureSource::ParentCapture(idx),
        };
        // The recursive call above could not have added anything to this scope.
        let idx = self.scopes[scope_id].captures.len() as u16;
        self.scopes[scope_id].captures.push(name.to_string());
        self.scopes[scope_id].capture_map.insert(name.to_string(), idx);
        self.scopes[scope_id].capture_sources.push(source);
        Some(RefTarget::Capture(idx))
    }

    pub(crate) fn add_child<'a>(
        &mut self,
        parent: usize,
        node_ptr: usize,
        name: Option<&'a str>,
        params: &'a [Param],
        body: &'a [Stmt],
        decls: &mut ScopeDecls<'a>,
    ) -> usize {
        let child = self.create_function_scope(parent, name, params, body);
        debug_assert_eq!(decls.scope_bodies.len(), child);
        decls.scope_bodies.push(ScopeBody { name, params, body });
        self.children.insert((parent, node_ptr), child);
        self.analyze_function(child, params, body, decls);
        child
    }

    pub(crate) fn analyze_root<'a>(&mut self, stmts: &'a [Stmt], decls: &mut ScopeDecls<'a>) {
        debug_assert!(decls.scope_bodies.is_empty());
        decls.scope_bodies.push(ScopeBody {
            name: None,
            params: &[],
            body: stmts,
        });
        self.analyze_block_at(0, stmts, true, decls);
    }

    pub(crate) fn analyze_function<'a>(
        &mut self,
        scope: usize,
        params: &'a [Param],
        body: &'a [Stmt],
        decls: &mut ScopeDecls<'a>,
    ) {
        for p in params {
            if let Some(default) = &p.default {
                self.analyze_expr(scope, default, decls);
            }
        }
        self.analyze_block_at(scope, body, true, decls);
    }

    fn analyze_block_at<'a>(
        &mut self,
        scope: usize,
        stmts: &'a [Stmt],
        top_level: bool,
        decls: &mut ScopeDecls<'a>,
    ) {
        for stmt in stmts {
            self.analyze_stmt_at(scope, stmt, top_level, decls);
        }
    }

    fn analyze_stmt_at<'a>(
        &mut self,
        scope: usize,
        stmt: &'a Stmt,
        top_level: bool,
        decls: &mut ScopeDecls<'a>,
    ) {
        self.scopes[scope].node_count += 1;
        match &stmt.kind {
            StmtKind::Expr(e) => self.analyze_expr(scope, e, decls),
            StmtKind::Assign { target, op, value } => {
                self.scopes[scope].node_count += expr_node_count(target);
                match &target.kind {
                    ExprKind::List(_) => {}
                    ExprKind::Var(name) => {
                        if *op != AssignOp::Set {
                            self.resolve_name(scope, name);
                        }
                    }
                    _ => self.analyze_place_target(scope, target, decls),
                }
                self.analyze_expr(scope, value, decls);
            }
            StmtKind::If { cond, then_body, else_body } => {
                self.analyze_expr(scope, cond, decls);
                self.analyze_block_at(scope, then_body, false, decls);
                self.analyze_block_at(scope, else_body, false, decls);
            }
            StmtKind::While { cond, body } => {
                self.analyze_expr(scope, cond, decls);
                self.analyze_block_at(scope, body, false, decls);
            }
            StmtKind::For { pattern, iter, body } => {
                self.scopes[scope].node_count += expr_node_count(pattern);
                self.analyze_expr(scope, iter, decls);
                self.analyze_block_at(scope, body, false, decls);
            }
            StmtKind::FnDef { name, params, body, is_async } => {
                let ptr = stmt as *const Stmt as usize;
                let child = self.add_child(
                    scope,
                    ptr,
                    Some(name.as_str()),
                    params.as_slice(),
                    body.as_slice(),
                    decls,
                );
                decls.fn_decls.push(FnDeclRef {
                    owner_scope: scope,
                    child_scope: child,
                    name: name.as_str(),
                    params: params.as_slice(),
                    body: body.as_slice(),
                    is_async: *is_async,
                    direct: top_level,
                });
            }
            StmtKind::EnumDecl { .. } | StmtKind::RecordDecl { .. } => {}
            StmtKind::Return(Some(e)) | StmtKind::Throw(e) => {
                self.analyze_expr(scope, e, decls)
            }
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Try { try_body, catch_body, finally_body, .. } => {
                self.analyze_block_at(scope, try_body, false, decls);
                if let Some(b) = catch_body {
                    self.analyze_block_at(scope, b, false, decls);
                }
                if let Some(b) = finally_body {
                    self.analyze_block_at(scope, b, false, decls);
                }
            }
            StmtKind::Import { .. } | StmtKind::FromImport { .. } => {}
        }
    }

    pub(crate) fn analyze_place_target<'a>(
        &mut self,
        scope: usize,
        target: &'a Expr,
        decls: &mut ScopeDecls<'a>,
    ) {
        // Mirror place_parts: only a chain rooted at a variable evaluates its
        // index subexpressions (and reads the root binding).
        fn collect<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) -> Option<&'a str> {
            match &expr.kind {
                ExprKind::Var(name) => Some(name.as_str()),
                ExprKind::Index(obj, idx) => {
                    let root = collect(obj, out)?;
                    out.push(idx);
                    Some(root)
                }
                ExprKind::Get(obj, _) => collect(obj, out),
                _ => None,
            }
        }
        let mut indices = Vec::new();
        if let Some(root) = collect(target, &mut indices) {
            // collect appends indices in source order; analysis order is not observable.
            self.resolve_name(scope, root);
            for idx in indices {
                self.analyze_expr(scope, idx, decls);
            }
        }
    }

    pub(crate) fn analyze_expr<'a>(
        &mut self,
        scope: usize,
        expr: &'a Expr,
        decls: &mut ScopeDecls<'a>,
    ) {
        self.scopes[scope].node_count += 1;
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
                    if let FormattedPart::Expr(e) = part {
                        self.analyze_expr(scope, e, decls);
                    }
                }
            }
            ExprKind::List(items) => {
                for item in items {
                    self.analyze_expr(scope, item, decls);
                }
            }
            ExprKind::Map(pairs) => {
                for (k, v) in pairs {
                    self.analyze_expr(scope, k, decls);
                    self.analyze_expr(scope, v, decls);
                }
            }
            ExprKind::Unary(_, operand) | ExprKind::Paren(operand) | ExprKind::Get(operand, _) => {
                self.analyze_expr(scope, operand, decls);
            }
            ExprKind::Binary(_, left, right) => {
                self.analyze_expr(scope, left, decls);
                self.analyze_expr(scope, right, decls);
            }
            ExprKind::Call(callee, args) => {
                self.analyze_expr(scope, callee, decls);
                for arg in args {
                    self.analyze_expr(scope, &arg.expr, decls);
                }
            }
            ExprKind::Index(obj, idx) => {
                self.analyze_expr(scope, obj, decls);
                self.analyze_expr(scope, idx, decls);
            }
            ExprKind::Slice { object, start, stop, step } => {
                self.analyze_expr(scope, object, decls);
                for part in [start, stop, step].into_iter().flatten() {
                    self.analyze_expr(scope, part, decls);
                }
            }
            ExprKind::IfExpr { cond, then_expr, else_expr } => {
                self.analyze_expr(scope, cond, decls);
                self.analyze_expr(scope, then_expr, decls);
                self.analyze_expr(scope, else_expr, decls);
            }
            ExprKind::Function { name, params, body, .. } => {
                let ptr = expr as *const Expr as usize;
                let _ = self.add_child(
                    scope,
                    ptr,
                    name.as_deref(),
                    params.as_slice(),
                    body.as_slice(),
                    decls,
                );
            }
            ExprKind::Construct { head, fields } => {
                self.analyze_expr(scope, head, decls);
                for (_, v) in fields {
                    self.analyze_expr(scope, v, decls);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.analyze_expr(scope, scrutinee, decls);
                for arm in arms {
                    self.analyze_pattern(scope, &arm.pattern);
                    if let Some(g) = &arm.guard {
                        self.analyze_expr(scope, g, decls);
                    }
                    match &arm.body {
                        MatchBody::Expr(e) => self.analyze_expr(scope, e, decls),
                        MatchBody::Block(stmts) => {
                            self.analyze_block_at(scope, stmts, false, decls)
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn analyze_pattern(&mut self, scope: usize, pat: &Pattern) {
        if let Pattern::Variant { head, fields, .. } = pat {
            if let Some(root) = head.first() {
                self.resolve_name(scope, root);
            }
            for (_, sub) in fields {
                self.analyze_pattern(scope, sub);
            }
        }
    }
}

