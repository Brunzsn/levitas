//! Conservative inlining eligibility analysis for tiny single-assignment
//! user functions.
//!
//! Inlining is only considered for direct `function name(...) { ... }`
//! declarations whose defining binding is provably never reassigned or
//! redeclared in the relevant scope (module globals for top-level
//! declarations, function-wide locals for nested declarations). The callee
//! must be synchronous, capture-free, non-self-referential, non-recursive,
//! free of try/finally/loops/await/nested functions, satisfy a small AST
//! size budget, and every local read in its body must be definitely
//! assigned first. Anything not proven here falls back to the ordinary
//! dynamic call path, preserving all diagnostics and runtime behavior.

use super::*;

/// Maximum AST node count for a callee body to be considered "tiny".
pub(crate) const MAX_INLINE_NODE_COUNT: usize = 64;
/// Maximum nested inlined call depth (including transitive inlining inside
/// an inlined body). Deeper calls fall back to the ordinary call path.
pub(crate) const MAX_INLINE_DEPTH: usize = 4;
/// Conservative per-proto budget for emitted inline code (word-equivalent
/// cost units). When reached, further inline candidates fall back to normal
/// calls, bounding code growth and keeping relative conditional jumps safe
/// together with the proto's long-jump selection.
pub(crate) const MAX_INLINE_EXPANSION_WORDS: usize = 16_384;

/// Conservative word-equivalent cost of inlining one callee: a generous
/// upper bound on emitted instructions/operands per AST node plus wrapper
/// loads/cleanup/returns and per-parameter argument copies.
pub(crate) fn inline_cost(body_nodes: usize, arity: usize) -> usize {
    body_nodes
        .saturating_mul(96)
        .saturating_add(128)
        .saturating_add(arity.saturating_mul(16))
}

/// One eligible inlined callee declaration, with all metadata copied out of
/// the scope graph so later proto compilation (which drains ScopeInfo's
/// local names) cannot invalidate it.
pub(crate) struct InlineFn<'a> {
    pub(crate) scope_id: usize,
    pub(crate) body: &'a [Stmt],
    pub(crate) body_node_count: usize,
    pub(crate) local_names: Vec<String>,
    pub(crate) locals_sorted: Vec<u16>,
    pub(crate) self_slot: Option<u16>,
    /// Raw local slot of each positional parameter, in declaration order.
    pub(crate) param_slots: Vec<u16>,
}

#[derive(Default)]
pub(crate) struct InlineAnalysis<'a> {
    by_owner: HashMap<(usize, String), Rc<InlineFn<'a>>>,
}

impl<'a> InlineAnalysis<'a> {
    pub(crate) fn analyze(
        graph: &ScopeGraph,
        stmts: &'a [Stmt],
        module: &ModuleContext,
    ) -> Self {
        let mut out = InlineAnalysis::default();
        if module.dynamic {
            // Dynamic modules (REPL snippets, script-mode chunks) can be
            // recompiled/reassigned across chunks: keep every call dynamic.
            return out;
        }
        let mut root_fns: Vec<RootFn<'a>> = Vec::new();
        collect_scope_bindings(graph, 0, None, None, stmts, module, &mut root_fns, &mut out);
        // Reject root-level callables participating in any recursion cycle,
        // including indirect cycles through global aliases, container/cell
        // mutation, nested function-expression bodies, and parameter defaults.
        let cyclic = root_recursion_cycles(graph, stmts, &root_fns);
        if !cyclic.is_empty() {
            out.by_owner.retain(|(owner, name), _| {
                *owner != 0 || !cyclic.contains(name.as_str())
            });
        }
        out
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.by_owner.is_empty()
    }

    pub(crate) fn lookup(&self, owner_scope: usize, name: &str) -> Option<Rc<InlineFn<'a>>> {
        self.by_owner.get(&(owner_scope, name.to_string())).cloned()
    }
}

struct RootFn<'a> {
    name: &'a str,
    params: &'a [Param],
    body: &'a [Stmt],
    child_scope: usize,
}

struct ScopeEvents<'a> {
    fn_def_count: HashMap<&'a str, usize>,
    other: HashSet<&'a str>,
    direct: Vec<&'a Stmt>,
}

fn collect_scope_bindings<'a>(
    graph: &ScopeGraph,
    owner_scope: usize,
    self_name: Option<&'a str>,
    params: Option<&'a [Param]>,
    body: &'a [Stmt],
    module: &ModuleContext,
    root_fns: &mut Vec<RootFn<'a>>,
    out: &mut InlineAnalysis<'a>,
) {
    let mut events = ScopeEvents {
        fn_def_count: HashMap::new(),
        other: HashSet::new(),
        direct: Vec::new(),
    };
    if let Some(name) = self_name {
        events.other.insert(name);
    }
    if let Some(params) = params {
        for p in params {
            events.other.insert(p.name.as_str());
            if let Some(default) = &p.default {
                scan_expr(graph, owner_scope, default, module, &mut events, out);
            }
        }
    }
    scan_block(graph, owner_scope, body, true, module, &mut events, out);

    for stmt in &events.direct {
        let StmtKind::FnDef { name, params, body: callee_body, is_async } = &stmt.kind else {
            continue;
        };
        let name = name.as_str();
        let child_scope = graph.child_scope(owner_scope, *stmt as *const Stmt as usize);
        if owner_scope == 0 {
            root_fns.push(RootFn {
                name,
                params: params.as_slice(),
                body: callee_body.as_slice(),
                child_scope,
            });
        }
        if events.fn_def_count.get(name).copied().unwrap_or(0) != 1
            || events.other.contains(name)
        {
            continue;
        }
        if *is_async {
            continue;
        }
        if owner_scope == 0 {
            if module.imports.contains(name) || !module.globals.contains_key(name) {
                continue;
            }
        } else if graph.scopes[owner_scope].local_slot(name).is_none() {
            continue;
        }
        if !eligible_callee(graph, child_scope, name, params, callee_body) {
            continue;
        }
        let scope = &graph.scopes[child_scope];
        let local_names = scope.local_names.borrow().clone();
        let locals_sorted = scope.locals_sorted.clone();
        let mut param_slots = Vec::with_capacity(params.len());
        let mut ok = true;
        for p in params {
            match scope.local_slot(&p.name) {
                Some(slot) => param_slots.push(slot),
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        out.by_owner.insert(
            (owner_scope, name.to_string()),
            Rc::new(InlineFn {
                scope_id: child_scope,
                body: callee_body.as_slice(),
                body_node_count: inline_body_node_count(callee_body),
                local_names,
                locals_sorted,
                self_slot: scope.self_slot,
                param_slots,
            }),
        );
    }
}

fn scan_block<'a>(
    graph: &ScopeGraph,
    owner_scope: usize,
    stmts: &'a [Stmt],
    top_level: bool,
    module: &ModuleContext,
    events: &mut ScopeEvents<'a>,
    out: &mut InlineAnalysis<'a>,
) {
    for stmt in stmts {
        scan_stmt(graph, owner_scope, stmt, top_level, module, events, out);
    }
}

fn scan_stmt<'a>(
    graph: &ScopeGraph,
    owner_scope: usize,
    stmt: &'a Stmt,
    top_level: bool,
    module: &ModuleContext,
    events: &mut ScopeEvents<'a>,
    out: &mut InlineAnalysis<'a>,
) {
    match &stmt.kind {
        StmtKind::Expr(e) => scan_expr(graph, owner_scope, e, module, events, out),
        StmtKind::Assign { target, op: _, value } => {
            record_expr_target_bindings(&target.kind, &mut events.other);
            scan_expr(graph, owner_scope, value, module, events, out);
            scan_expr(graph, owner_scope, target, module, events, out);
        }
        StmtKind::If { cond, then_body, else_body } => {
            scan_expr(graph, owner_scope, cond, module, events, out);
            scan_block(graph, owner_scope, then_body, false, module, events, out);
            scan_block(graph, owner_scope, else_body, false, module, events, out);
        }
        StmtKind::While { cond, body } => {
            scan_expr(graph, owner_scope, cond, module, events, out);
            scan_block(graph, owner_scope, body, false, module, events, out);
        }
        StmtKind::For { pattern, iter, body } => {
            record_expr_target_bindings(&pattern.kind, &mut events.other);
            scan_expr(graph, owner_scope, iter, module, events, out);
            scan_block(graph, owner_scope, body, false, module, events, out);
        }
        StmtKind::FnDef { name, params, body, is_async: _ } => {
            let name = name.as_str();
            if top_level {
                *events.fn_def_count.entry(name).or_insert(0) += 1;
                events.direct.push(stmt);
            } else {
                events.other.insert(name);
            }
            let child = graph.child_scope(owner_scope, stmt as *const Stmt as usize);
            collect_scope_bindings(
                graph,
                child,
                Some(name),
                Some(params),
                body,
                module,
                &mut Vec::new(),
                out,
            );
        }
        StmtKind::EnumDecl { name, .. } | StmtKind::RecordDecl { name, .. } => {
            events.other.insert(name.as_str());
        }
        StmtKind::Return(Some(e)) => scan_expr(graph, owner_scope, e, module, events, out),
        StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
        StmtKind::Throw(e) => scan_expr(graph, owner_scope, e, module, events, out),
        StmtKind::Try { try_body, catch_binding, catch_body, finally_body } => {
            if let Some(name) = catch_binding {
                events.other.insert(name.as_str());
            }
            scan_block(graph, owner_scope, try_body, false, module, events, out);
            if let Some(body) = catch_body {
                scan_block(graph, owner_scope, body, false, module, events, out);
            }
            if let Some(body) = finally_body {
                scan_block(graph, owner_scope, body, false, module, events, out);
            }
        }
        StmtKind::Import { .. } | StmtKind::FromImport { .. } => {}
    }
}

fn record_expr_target_bindings<'a>(kind: &'a ExprKind, other: &mut HashSet<&'a str>) {
    match kind {
        ExprKind::Var(name) => {
            other.insert(name.as_str());
        }
        ExprKind::List(items) => {
            for item in items {
                record_expr_target_bindings(&item.kind, other);
            }
        }
        ExprKind::Paren(inner) => record_expr_target_bindings(&inner.kind, other),
        _ => {}
    }
}

fn record_pattern_bindings<'a>(pat: &'a Pattern, other: &mut HashSet<&'a str>) {
    match pat {
        Pattern::Binding(name) => {
            other.insert(name.as_str());
        }
        Pattern::Variant { fields, .. } => {
            for (_, sub) in fields {
                record_pattern_bindings(sub, other);
            }
        }
        _ => {}
    }
}

fn scan_expr<'a>(
    graph: &ScopeGraph,
    owner_scope: usize,
    expr: &'a Expr,
    module: &ModuleContext,
    events: &mut ScopeEvents<'a>,
    out: &mut InlineAnalysis<'a>,
) {
    match &expr.kind {
        ExprKind::Var(_)
        | ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_) => {}
        ExprKind::FormattedString(parts) => {
            for part in parts {
                if let FormattedPart::Expr(e) = part {
                    scan_expr(graph, owner_scope, e, module, events, out);
                }
            }
        }
        ExprKind::List(items) => {
            for item in items {
                scan_expr(graph, owner_scope, item, module, events, out);
            }
        }
        ExprKind::Map(pairs) => {
            for (k, v) in pairs {
                scan_expr(graph, owner_scope, k, module, events, out);
                scan_expr(graph, owner_scope, v, module, events, out);
            }
        }
        ExprKind::Unary(_, operand)
        | ExprKind::Paren(operand)
        | ExprKind::Get(operand, _) => {
            scan_expr(graph, owner_scope, operand, module, events, out);
        }
        ExprKind::Binary(_, left, right) => {
            scan_expr(graph, owner_scope, left, module, events, out);
            scan_expr(graph, owner_scope, right, module, events, out);
        }
        ExprKind::Call(callee, args) => {
            scan_expr(graph, owner_scope, callee, module, events, out);
            for arg in args {
                scan_expr(graph, owner_scope, &arg.expr, module, events, out);
            }
        }
        ExprKind::Index(obj, idx) => {
            scan_expr(graph, owner_scope, obj, module, events, out);
            scan_expr(graph, owner_scope, idx, module, events, out);
        }
        ExprKind::Slice { object, start, stop, step } => {
            scan_expr(graph, owner_scope, object, module, events, out);
            for part in [start, stop, step].into_iter().flatten() {
                scan_expr(graph, owner_scope, part, module, events, out);
            }
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            scan_expr(graph, owner_scope, cond, module, events, out);
            scan_expr(graph, owner_scope, then_expr, module, events, out);
            scan_expr(graph, owner_scope, else_expr, module, events, out);
        }
        ExprKind::Function { name, params, body, is_async: _ } => {
            let child = graph.child_scope(owner_scope, expr as *const Expr as usize);
            collect_scope_bindings(
                graph,
                child,
                name.as_deref(),
                Some(params),
                body,
                module,
                &mut Vec::new(),
                out,
            );
        }
        ExprKind::Construct { head, fields } => {
            scan_expr(graph, owner_scope, head, module, events, out);
            for (_, v) in fields {
                scan_expr(graph, owner_scope, v, module, events, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            scan_expr(graph, owner_scope, scrutinee, module, events, out);
            for arm in arms {
                record_pattern_bindings(&arm.pattern, &mut events.other);
                if let Some(g) = &arm.guard {
                    scan_expr(graph, owner_scope, g, module, events, out);
                }
                match &arm.body {
                    MatchBody::Expr(e) => scan_expr(graph, owner_scope, e, module, events, out),
                    MatchBody::Block(stmts) => {
                        scan_block(graph, owner_scope, stmts, false, module, events, out)
                    }
                }
            }
        }
    }
}

fn eligible_callee<'a>(
    graph: &ScopeGraph,
    scope_id: usize,
    name: &str,
    params: &'a [Param],
    body: &'a [Stmt],
) -> bool {
    let scope = &graph.scopes[scope_id];
    if !scope.capture_map.is_empty() || !scope.captures.is_empty() {
        return false;
    }
    if scope.self_used.get() {
        return false;
    }
    let mut param_names = HashSet::new();
    for p in params {
        if p.default.is_some() || p.name == name || !param_names.insert(p.name.as_str()) {
            return false;
        }
    }
    if inline_body_node_count(body) > MAX_INLINE_NODE_COUNT {
        return false;
    }
    if body_mentions_ident_block(body, name) {
        return false;
    }
    if !syntax_ok_block(body) {
        return false;
    }
    DefAssign { graph, scope_id }.check_body(params, body)
}

fn stmt_node_count(stmt: &Stmt) -> usize {
    1 + match &stmt.kind {
        StmtKind::Expr(e) => inline_expr_node_count(e),
        StmtKind::Assign { target, value, .. } => {
            inline_expr_node_count(target) + inline_expr_node_count(value)
        }
        StmtKind::If { cond, then_body, else_body } => {
            inline_expr_node_count(cond)
                + inline_block_node_count(then_body)
                + inline_block_node_count(else_body)
        }
        StmtKind::While { cond, body } => {
            inline_expr_node_count(cond) + inline_block_node_count(body)
        }
        StmtKind::For { pattern, iter, body } => {
            inline_expr_node_count(pattern)
                + inline_expr_node_count(iter)
                + inline_block_node_count(body)
        }
        StmtKind::FnDef { params, body, .. } => {
            params.iter().map(|p| p.default.as_ref().map(|d| inline_expr_node_count(d)).unwrap_or(0)).sum::<usize>()
                + inline_block_node_count(body)
                + 1
        }
        StmtKind::Return(Some(e)) | StmtKind::Throw(e) => inline_expr_node_count(e),
        StmtKind::Try { try_body, catch_body, finally_body, .. } => {
            inline_block_node_count(try_body)
                + catch_body.as_ref().map(|b| inline_block_node_count(b)).unwrap_or(0)
                + finally_body.as_ref().map(|b| inline_block_node_count(b)).unwrap_or(0)
        }
        StmtKind::EnumDecl { variants, .. } => variants.len(),
        StmtKind::RecordDecl { fields, .. } => fields.len(),
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import { .. }
        | StmtKind::FromImport { .. } => 0,
    }
}

fn inline_block_node_count(stmts: &[Stmt]) -> usize {
    stmts.iter().map(stmt_node_count).sum()
}

fn inline_body_node_count(body: &[Stmt]) -> usize {
    inline_block_node_count(body)
}

fn inline_pattern_node_count(pat: &Pattern) -> usize {
    1 + match pat {
        Pattern::Variant { fields, .. } => {
            fields.iter().map(|(_, p)| inline_pattern_node_count(p)).sum()
        }
        _ => 0,
    }
}

fn inline_expr_node_count(expr: &Expr) -> usize {
    1 + match &expr.kind {
        ExprKind::FormattedString(parts) => parts
            .iter()
            .map(|p| match p {
                FormattedPart::Expr(e) => inline_expr_node_count(e),
                FormattedPart::Text(_) => 0,
            })
            .sum::<usize>(),
        ExprKind::List(items) => items.iter().map(inline_expr_node_count).sum(),
        ExprKind::Map(pairs) => pairs
            .iter()
            .map(|(k, v)| inline_expr_node_count(k) + inline_expr_node_count(v))
            .sum(),
        ExprKind::Unary(_, operand)
        | ExprKind::Paren(operand)
        | ExprKind::Get(operand, _) => inline_expr_node_count(operand),
        ExprKind::Binary(_, left, right) => {
            inline_expr_node_count(left) + inline_expr_node_count(right)
        }
        ExprKind::Call(callee, args) => {
            inline_expr_node_count(callee)
                + args.iter().map(|a| inline_expr_node_count(&a.expr)).sum::<usize>()
        }
        ExprKind::Index(obj, idx) => {
            inline_expr_node_count(obj) + inline_expr_node_count(idx)
        }
        ExprKind::Slice { object, start, stop, step } => {
            inline_expr_node_count(object)
                + [start, stop, step]
                    .into_iter()
                    .flatten()
                    .map(|p| inline_expr_node_count(p))
                    .sum::<usize>()
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            inline_expr_node_count(cond)
                + inline_expr_node_count(then_expr)
                + inline_expr_node_count(else_expr)
        }
        ExprKind::Function { params, body, .. } => {
            params
                .iter()
                .map(|p| p.default.as_ref().map(|d| inline_expr_node_count(d)).unwrap_or(0))
                .sum::<usize>()
                + inline_block_node_count(body)
        }
        ExprKind::Construct { head, fields } => {
            inline_expr_node_count(head)
                + fields.iter().map(|(_, v)| inline_expr_node_count(v)).sum::<usize>()
        }
        ExprKind::Match { scrutinee, arms } => {
            inline_expr_node_count(scrutinee)
                + arms
                    .iter()
                    .map(|arm| {
                        inline_pattern_node_count(&arm.pattern)
                            + arm.guard.as_ref().map(|g| inline_expr_node_count(g)).unwrap_or(0)
                            + match &arm.body {
                                MatchBody::Expr(e) => inline_expr_node_count(e),
                                MatchBody::Block(stmts) => inline_block_node_count(stmts),
                            }
                    })
                    .sum::<usize>()
        }
        _ => 0,
    }
}

fn body_mentions_ident_block(stmts: &[Stmt], name: &str) -> bool {
    stmts.iter().any(|s| body_mentions_ident_stmt(s, name))
}

fn body_mentions_ident_stmt(stmt: &Stmt, name: &str) -> bool {
    match &stmt.kind {
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) | StmtKind::Throw(e) => {
            expr_mentions_ident(e, name)
        }
        StmtKind::Assign { target, value, .. } => {
            expr_mentions_ident(target, name) || expr_mentions_ident(value, name)
        }
        StmtKind::If { cond, then_body, else_body } => {
            expr_mentions_ident(cond, name)
                || body_mentions_ident_block(then_body, name)
                || body_mentions_ident_block(else_body, name)
        }
        StmtKind::While { cond, body } => {
            expr_mentions_ident(cond, name) || body_mentions_ident_block(body, name)
        }
        StmtKind::For { pattern, iter, body } => {
            expr_mentions_ident(pattern, name)
                || expr_mentions_ident(iter, name)
                || body_mentions_ident_block(body, name)
        }
        StmtKind::FnDef { name: n, .. } => n == name,
        StmtKind::EnumDecl { name: n, .. } | StmtKind::RecordDecl { name: n, .. } => n == name,
        StmtKind::Try { try_body, catch_binding, catch_body, finally_body } => {
            catch_binding.as_deref() == Some(name)
                || body_mentions_ident_block(try_body, name)
                || catch_body
                    .as_ref()
                    .map(|b| body_mentions_ident_block(b, name))
                    .unwrap_or(false)
                || finally_body
                    .as_ref()
                    .map(|b| body_mentions_ident_block(b, name))
                    .unwrap_or(false)
        }
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import { .. }
        | StmtKind::FromImport { .. } => false,
    }
}

fn expr_mentions_ident(expr: &Expr, name: &str) -> bool {
    match &expr.kind {
        ExprKind::Var(n) => n == name,
        ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_) => false,
        ExprKind::FormattedString(parts) => parts.iter().any(|p| match p {
            FormattedPart::Expr(e) => expr_mentions_ident(e, name),
            FormattedPart::Text(_) => false,
        }),
        ExprKind::List(items) => items.iter().any(|e| expr_mentions_ident(e, name)),
        ExprKind::Map(pairs) => pairs
            .iter()
            .any(|(k, v)| expr_mentions_ident(k, name) || expr_mentions_ident(v, name)),
        ExprKind::Unary(_, operand)
        | ExprKind::Paren(operand)
        | ExprKind::Get(operand, _) => expr_mentions_ident(operand, name),
        ExprKind::Binary(_, left, right) => {
            expr_mentions_ident(left, name) || expr_mentions_ident(right, name)
        }
        ExprKind::Call(callee, args) => {
            expr_mentions_ident(callee, name)
                || args.iter().any(|a| expr_mentions_ident(&a.expr, name))
        }
        ExprKind::Index(obj, idx) => {
            expr_mentions_ident(obj, name) || expr_mentions_ident(idx, name)
        }
        ExprKind::Slice { object, start, stop, step } => {
            expr_mentions_ident(object, name)
                || [start, stop, step]
                    .into_iter()
                    .flatten()
                    .any(|e| expr_mentions_ident(e, name))
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            expr_mentions_ident(cond, name)
                || expr_mentions_ident(then_expr, name)
                || expr_mentions_ident(else_expr, name)
        }
        ExprKind::Function { name: n, .. } => n.as_deref() == Some(name),
        ExprKind::Construct { head, fields } => {
            expr_mentions_ident(head, name)
                || fields.iter().any(|(_, v)| expr_mentions_ident(v, name))
        }
        ExprKind::Match { scrutinee, arms } => {
            expr_mentions_ident(scrutinee, name)
                || arms.iter().any(|arm| {
                    pattern_mentions_ident(&arm.pattern, name)
                        || arm.guard.as_ref().map(|g| expr_mentions_ident(g, name)).unwrap_or(false)
                        || match &arm.body {
                            MatchBody::Expr(e) => expr_mentions_ident(e, name),
                            MatchBody::Block(stmts) => body_mentions_ident_block(stmts, name),
                        }
                })
        }
    }
}

fn pattern_mentions_ident(pat: &Pattern, name: &str) -> bool {
    match pat {
        Pattern::Binding(n) => n == name,
        Pattern::Variant { head, fields, .. } => {
            head.first().map(|h| h == name).unwrap_or(false)
                || fields.iter().any(|(_, p)| pattern_mentions_ident(p, name))
        }
        _ => false,
    }
}

fn syntax_ok_block(stmts: &[Stmt]) -> bool {
    stmts.iter().all(syntax_ok_stmt)
}

fn syntax_ok_stmt(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) => syntax_ok_expr(e),
        StmtKind::Return(None) => true,
        StmtKind::Assign { target, value, .. } => {
            syntax_ok_expr(target) && syntax_ok_expr(value)
        }
        StmtKind::If { cond, then_body, else_body } => {
            syntax_ok_expr(cond) && syntax_ok_block(then_body) && syntax_ok_block(else_body)
        }
        StmtKind::While { .. }
        | StmtKind::For { .. }
        | StmtKind::FnDef { .. }
        | StmtKind::EnumDecl { .. }
        | StmtKind::RecordDecl { .. }
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Try { .. }
        | StmtKind::Throw(_)
        | StmtKind::Import { .. }
        | StmtKind::FromImport { .. } => false,
    }
}

fn syntax_ok_match_block(stmts: &[Stmt]) -> bool {
    stmts.iter().all(|stmt| match &stmt.kind {
        StmtKind::Expr(e) => syntax_ok_expr(e),
        StmtKind::Assign { target, value, .. } => {
            syntax_ok_expr(target) && syntax_ok_expr(value)
        }
        _ => false,
    })
}

fn syntax_ok_expr(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Var(_)
        | ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_) => true,
        ExprKind::FormattedString(parts) => parts.iter().all(|p| match p {
            FormattedPart::Expr(e) => syntax_ok_expr(e),
            FormattedPart::Text(_) => true,
        }),
        ExprKind::List(items) => items.iter().all(syntax_ok_expr),
        ExprKind::Map(pairs) => pairs
            .iter()
            .all(|(k, v)| syntax_ok_expr(k) && syntax_ok_expr(v)),
        ExprKind::Unary(UnaryOp::Await, _) => false,
        ExprKind::Unary(_, operand)
        | ExprKind::Paren(operand)
        | ExprKind::Get(operand, _) => syntax_ok_expr(operand),
        ExprKind::Binary(_, left, right) => syntax_ok_expr(left) && syntax_ok_expr(right),
        ExprKind::Call(callee, args) => {
            syntax_ok_expr(callee) && args.iter().all(|a| syntax_ok_expr(&a.expr))
        }
        ExprKind::Index(obj, idx) => syntax_ok_expr(obj) && syntax_ok_expr(idx),
        ExprKind::Slice { object, start, stop, step } => {
            syntax_ok_expr(object)
                && [start, stop, step]
                    .into_iter()
                    .flatten()
                    .all(|e| syntax_ok_expr(e))
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            syntax_ok_expr(cond) && syntax_ok_expr(then_expr) && syntax_ok_expr(else_expr)
        }
        ExprKind::Function { .. } => false,
        ExprKind::Construct { head, fields } => {
            syntax_ok_expr(head) && fields.iter().all(|(_, v)| syntax_ok_expr(v))
        }
        ExprKind::Match { scrutinee, arms } => {
            syntax_ok_expr(scrutinee)
                && arms.iter().all(|arm| {
                    arm.guard.as_ref().map(syntax_ok_expr).unwrap_or(true)
                        && match &arm.body {
                            MatchBody::Expr(e) => syntax_ok_expr(e),
                            MatchBody::Block(stmts) => syntax_ok_match_block(stmts),
                        }
                })
        }
    }
}

struct RootEdges<'a> {
    edges: HashMap<&'a str, HashSet<&'a str>>,
}

impl<'a> RootEdges<'a> {
    fn add(&mut self, target: &'a str, refs: &HashSet<&'a str>, exclude_self: bool) {
        let entry = self.edges.entry(target).or_default();
        for &r in refs {
            if exclude_self && r == target {
                continue;
            }
            entry.insert(r);
        }
    }

    fn add_names<'b>(&mut self, targets: &[&'a str], refs: &HashSet<&'a str>) {
        for &target in targets {
            self.add(target, refs, true);
        }
    }
}

fn root_recursion_cycles<'a>(
    graph: &ScopeGraph,
    stmts: &'a [Stmt],
    root_fns: &[RootFn<'a>],
) -> HashSet<&'a str> {
    let mut graph_edges = RootEdges { edges: HashMap::new() };
    for f in root_fns {
        add_root_fn_edges(graph, f.name, f.params, f.body, f.child_scope, &mut graph_edges);
    }
    collect_root_scope_fn_edges_block(graph, stmts, &mut graph_edges);
    collect_root_edges_block(stmts, &mut graph_edges);
    let nodes: HashSet<&'a str> = graph_edges.edges.keys().copied().collect();
    nodes
        .iter()
        .copied()
        .filter(|start| {
            let mut visited: HashSet<&'a str> = HashSet::new();
            let mut stack: Vec<&'a str> = graph_edges
                .edges
                .get(start)
                .map(|s| s.iter().copied().collect())
                .unwrap_or_default();
            while let Some(node) = stack.pop() {
                if node == *start {
                    return true;
                }
                if !visited.insert(node) {
                    continue;
                }
                if let Some(next) = graph_edges.edges.get(node) {
                    stack.extend(next.iter().copied());
                }
            }
            false
        })
        .collect()
}


fn add_root_fn_edges<'a>(
    graph: &ScopeGraph,
    name: &'a str,
    params: &'a [Param],
    body: &'a [Stmt],
    child_scope: usize,
    graph_edges: &mut RootEdges<'a>,
) {
    let mut refs = HashSet::new();
    for p in params {
        if let Some(default) = &p.default {
            collect_all_expr_refs(default, &mut refs);
        }
    }
    collect_all_block_refs(body, &mut refs);
    let scope = &graph.scopes[child_scope];
    let targets: HashSet<&'a str> = refs
        .into_iter()
        .filter(|r| scope.local_slot(r).is_none())
        .collect();
    graph_edges.add(name, &targets, false);
}

/// Walk root-scope control-flow blocks/expressions (excluding nested
/// function scopes) to include every root FnDef declaration—including
/// declarations nested in if/while/for/try/match blocks, which still bind
/// module globals—in the recursion graph.
fn collect_root_scope_fn_edges_block<'a>(
    graph: &ScopeGraph,
    stmts: &'a [Stmt],
    graph_edges: &mut RootEdges<'a>,
) {
    for stmt in stmts {
        collect_root_scope_fn_edges_stmt(graph, stmt, graph_edges);
    }
}

fn collect_root_scope_fn_edges_stmt<'a>(
    graph: &ScopeGraph,
    stmt: &'a Stmt,
    graph_edges: &mut RootEdges<'a>,
) {
    match &stmt.kind {
        StmtKind::FnDef { name, params, body, .. } => {
            let child_scope = graph.child_scope(0, stmt as *const Stmt as usize);
            add_root_fn_edges(
                graph,
                name.as_str(),
                params.as_slice(),
                body.as_slice(),
                child_scope,
                graph_edges,
            );
        }
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) | StmtKind::Throw(e) => {
            collect_root_scope_fn_edges_expr(graph, e, graph_edges);
        }
        StmtKind::Assign { target, value, .. } => {
            collect_root_scope_fn_edges_expr(graph, target, graph_edges);
            collect_root_scope_fn_edges_expr(graph, value, graph_edges);
        }
        StmtKind::If { cond, then_body, else_body } => {
            collect_root_scope_fn_edges_expr(graph, cond, graph_edges);
            collect_root_scope_fn_edges_block(graph, then_body, graph_edges);
            collect_root_scope_fn_edges_block(graph, else_body, graph_edges);
        }
        StmtKind::While { cond, body } => {
            collect_root_scope_fn_edges_expr(graph, cond, graph_edges);
            collect_root_scope_fn_edges_block(graph, body, graph_edges);
        }
        StmtKind::For { pattern, iter, body } => {
            collect_root_scope_fn_edges_expr(graph, pattern, graph_edges);
            collect_root_scope_fn_edges_expr(graph, iter, graph_edges);
            collect_root_scope_fn_edges_block(graph, body, graph_edges);
        }
        StmtKind::Try { try_body, catch_body, finally_body, .. } => {
            collect_root_scope_fn_edges_block(graph, try_body, graph_edges);
            if let Some(body) = catch_body {
                collect_root_scope_fn_edges_block(graph, body, graph_edges);
            }
            if let Some(body) = finally_body {
                collect_root_scope_fn_edges_block(graph, body, graph_edges);
            }
        }
        StmtKind::EnumDecl { .. }
        | StmtKind::RecordDecl { .. }
        | StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import { .. }
        | StmtKind::FromImport { .. } => {}
    }
}

fn collect_root_scope_fn_edges_expr<'a>(
    graph: &ScopeGraph,
    expr: &'a Expr,
    graph_edges: &mut RootEdges<'a>,
) {
    match &expr.kind {
        ExprKind::Var(_)
        | ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_)
        | ExprKind::Function { .. } => {}
        ExprKind::FormattedString(parts) => {
            for part in parts {
                if let FormattedPart::Expr(e) = part {
                    collect_root_scope_fn_edges_expr(graph, e, graph_edges);
                }
            }
        }
        ExprKind::List(items) => {
            for item in items {
                collect_root_scope_fn_edges_expr(graph, item, graph_edges);
            }
        }
        ExprKind::Map(pairs) => {
            for (k, v) in pairs {
                collect_root_scope_fn_edges_expr(graph, k, graph_edges);
                collect_root_scope_fn_edges_expr(graph, v, graph_edges);
            }
        }
        ExprKind::Unary(_, operand)
        | ExprKind::Paren(operand)
        | ExprKind::Get(operand, _) => {
            collect_root_scope_fn_edges_expr(graph, operand, graph_edges);
        }
        ExprKind::Binary(_, left, right) => {
            collect_root_scope_fn_edges_expr(graph, left, graph_edges);
            collect_root_scope_fn_edges_expr(graph, right, graph_edges);
        }
        ExprKind::Call(callee, args) => {
            collect_root_scope_fn_edges_expr(graph, callee, graph_edges);
            for arg in args {
                collect_root_scope_fn_edges_expr(graph, &arg.expr, graph_edges);
            }
        }
        ExprKind::Index(obj, idx) => {
            collect_root_scope_fn_edges_expr(graph, obj, graph_edges);
            collect_root_scope_fn_edges_expr(graph, idx, graph_edges);
        }
        ExprKind::Slice { object, start, stop, step } => {
            collect_root_scope_fn_edges_expr(graph, object, graph_edges);
            for part in [start, stop, step].into_iter().flatten() {
                collect_root_scope_fn_edges_expr(graph, part, graph_edges);
            }
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            collect_root_scope_fn_edges_expr(graph, cond, graph_edges);
            collect_root_scope_fn_edges_expr(graph, then_expr, graph_edges);
            collect_root_scope_fn_edges_expr(graph, else_expr, graph_edges);
        }
        ExprKind::Construct { head, fields } => {
            collect_root_scope_fn_edges_expr(graph, head, graph_edges);
            for (_, v) in fields {
                collect_root_scope_fn_edges_expr(graph, v, graph_edges);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_root_scope_fn_edges_expr(graph, scrutinee, graph_edges);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_root_scope_fn_edges_expr(graph, g, graph_edges);
                }
                match &arm.body {
                    MatchBody::Expr(e) => {
                        collect_root_scope_fn_edges_expr(graph, e, graph_edges)
                    }
                    MatchBody::Block(stmts) => {
                        collect_root_scope_fn_edges_block(graph, stmts, graph_edges)
                    }
                }
            }
        }
    }
}

fn collect_pattern_binding_names<'a>(pat: &'a Pattern, out: &mut Vec<&'a str>) {
    match pat {
        Pattern::Binding(name) => out.push(name.as_str()),
        Pattern::Variant { fields, .. } => {
            for (_, sub) in fields {
                collect_pattern_binding_names(sub, out);
            }
        }
        _ => {}
    }
}

fn collect_pattern_head_refs<'a>(pat: &'a Pattern, out: &mut HashSet<&'a str>) {
    if let Pattern::Variant { head, fields, .. } = pat {
        if let Some(root) = head.first() {
            out.insert(root.as_str());
        }
        for (_, sub) in fields {
            collect_pattern_head_refs(sub, out);
        }
    }
}

fn collect_expr_binding_names<'a>(kind: &'a ExprKind, out: &mut Vec<&'a str>) {
    match kind {
        ExprKind::Var(name) => out.push(name.as_str()),
        ExprKind::List(items) => {
            for item in items {
                collect_expr_binding_names(&item.kind, out);
            }
        }
        ExprKind::Paren(inner) => collect_expr_binding_names(&inner.kind, out),
        _ => {}
    }
}

fn place_root_var<'a>(expr: &'a Expr) -> Option<&'a str> {
    match &expr.kind {
        ExprKind::Var(name) => Some(name.as_str()),
        ExprKind::Index(obj, _) | ExprKind::Get(obj, _) => place_root_var(obj),
        _ => None,
    }
}

fn collect_root_edges_block<'a>(stmts: &'a [Stmt], graph_edges: &mut RootEdges<'a>) {
    for stmt in stmts {
        collect_root_edges_stmt(stmt, graph_edges);
    }
}

fn collect_root_edges_stmt<'a>(stmt: &'a Stmt, graph_edges: &mut RootEdges<'a>) {
    match &stmt.kind {
        StmtKind::Expr(e) => collect_root_storage_edges_expr(e, graph_edges),
        StmtKind::Assign { target, value, .. } => {
            let mut value_refs = HashSet::new();
            collect_all_expr_refs(value, &mut value_refs);
            match &target.kind {
                ExprKind::Var(name) => graph_edges.add(name.as_str(), &value_refs, false),
                ExprKind::List(_) => {
                    let mut names = Vec::new();
                    collect_expr_binding_names(&target.kind, &mut names);
                    graph_edges.add_names(&names, &value_refs);
                }
                _ => {
                    if let Some(root) = place_root_var(target) {
                        let mut refs = value_refs;
                        collect_all_expr_refs(target, &mut refs);
                        graph_edges.add(root, &refs, true);
                    }
                }
            }
            collect_root_storage_edges_expr(value, graph_edges);
            collect_root_storage_edges_expr(target, graph_edges);
        }
        StmtKind::If { cond, then_body, else_body } => {
            collect_root_storage_edges_expr(cond, graph_edges);
            collect_root_edges_block(then_body, graph_edges);
            collect_root_edges_block(else_body, graph_edges);
        }
        StmtKind::While { cond, body } => {
            collect_root_storage_edges_expr(cond, graph_edges);
            collect_root_edges_block(body, graph_edges);
        }
        StmtKind::For { pattern, iter, body } => {
            let mut iter_refs = HashSet::new();
            collect_all_expr_refs(iter, &mut iter_refs);
            let mut names = Vec::new();
            collect_expr_binding_names(&pattern.kind, &mut names);
            graph_edges.add_names(&names, &iter_refs);
            collect_root_storage_edges_expr(iter, graph_edges);
            collect_root_storage_edges_expr(pattern, graph_edges);
            collect_root_edges_block(body, graph_edges);
        }
        StmtKind::Try { try_body, catch_binding, catch_body, finally_body } => {
            if let Some(name) = catch_binding {
                let mut refs = HashSet::new();
                collect_all_block_refs(try_body, &mut refs);
                if let Some(root) = graph_edges.edges.get_mut(name.as_str()) {
                    root.extend(refs);
                } else {
                    graph_edges.edges.insert(name.as_str(), refs);
                }
            }
            collect_root_edges_block(try_body, graph_edges);
            if let Some(body) = catch_body {
                collect_root_edges_block(body, graph_edges);
            }
            if let Some(body) = finally_body {
                collect_root_edges_block(body, graph_edges);
            }
        }
        StmtKind::Return(Some(e)) | StmtKind::Throw(e) => {
            collect_root_storage_edges_expr(e, graph_edges)
        }
        StmtKind::FnDef { .. }
        | StmtKind::EnumDecl { .. }
        | StmtKind::RecordDecl { .. }
        | StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import { .. }
        | StmtKind::FromImport { .. } => {}
    }
}

fn collect_root_storage_edges_expr<'a>(expr: &'a Expr, graph_edges: &mut RootEdges<'a>) {
    use levitas_core::ops::{MethodFlags, MethodId};
    match &expr.kind {
        ExprKind::Var(_)
        | ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_)
        | ExprKind::Function { .. } => {}
        ExprKind::FormattedString(parts) => {
            for part in parts {
                if let FormattedPart::Expr(e) = part {
                    collect_root_storage_edges_expr(e, graph_edges);
                }
            }
        }
        ExprKind::List(items) => {
            for item in items {
                collect_root_storage_edges_expr(item, graph_edges);
            }
        }
        ExprKind::Map(pairs) => {
            for (k, v) in pairs {
                collect_root_storage_edges_expr(k, graph_edges);
                collect_root_storage_edges_expr(v, graph_edges);
            }
        }
        ExprKind::Unary(_, operand)
        | ExprKind::Paren(operand)
        | ExprKind::Get(operand, _) => collect_root_storage_edges_expr(operand, graph_edges),
        ExprKind::Binary(_, left, right) => {
            collect_root_storage_edges_expr(left, graph_edges);
            collect_root_storage_edges_expr(right, graph_edges);
        }
        ExprKind::Call(callee, args) => {
            collect_root_storage_edges_expr(callee, graph_edges);
            for arg in args {
                collect_root_storage_edges_expr(&arg.expr, graph_edges);
            }
            if let ExprKind::Get(receiver, method) = &callee.kind {
                if MethodId::from_name(method)
                    .flags()
                    .contains(MethodFlags::MUTATING_NAME)
                {
                    if let Some(root) = place_root_var(receiver) {
                        let mut refs = HashSet::new();
                        for arg in args {
                            collect_all_expr_refs(&arg.expr, &mut refs);
                        }
                        graph_edges.add(root, &refs, true);
                    }
                }
            }
        }
        ExprKind::Index(obj, idx) => {
            collect_root_storage_edges_expr(obj, graph_edges);
            collect_root_storage_edges_expr(idx, graph_edges);
        }
        ExprKind::Slice { object, start, stop, step } => {
            collect_root_storage_edges_expr(object, graph_edges);
            for part in [start, stop, step].into_iter().flatten() {
                collect_root_storage_edges_expr(part, graph_edges);
            }
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            collect_root_storage_edges_expr(cond, graph_edges);
            collect_root_storage_edges_expr(then_expr, graph_edges);
            collect_root_storage_edges_expr(else_expr, graph_edges);
        }
        ExprKind::Construct { head, fields } => {
            collect_root_storage_edges_expr(head, graph_edges);
            for (_, v) in fields {
                collect_root_storage_edges_expr(v, graph_edges);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_root_storage_edges_expr(scrutinee, graph_edges);
            let mut scrut_refs = HashSet::new();
            collect_all_expr_refs(scrutinee, &mut scrut_refs);
            for arm in arms {
                let mut bindings = Vec::new();
                collect_pattern_binding_names(&arm.pattern, &mut bindings);
                graph_edges.add_names(&bindings, &scrut_refs);
                if let Some(g) = &arm.guard {
                    collect_root_storage_edges_expr(g, graph_edges);
                }
                match &arm.body {
                    MatchBody::Expr(e) => collect_root_storage_edges_expr(e, graph_edges),
                    MatchBody::Block(stmts) => collect_root_edges_block(stmts, graph_edges),
                }
            }
        }
    }
}

fn collect_all_block_refs<'a>(stmts: &'a [Stmt], out: &mut HashSet<&'a str>) {
    for stmt in stmts {
        collect_all_stmt_refs(stmt, out);
    }
}

fn collect_all_stmt_refs<'a>(stmt: &'a Stmt, out: &mut HashSet<&'a str>) {
    match &stmt.kind {
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) | StmtKind::Throw(e) => {
            collect_all_expr_refs(e, out)
        }
        StmtKind::Assign { target, value, .. } => {
            match &target.kind {
                ExprKind::Var(_) | ExprKind::List(_) => {}
                _ => collect_all_expr_refs(target, out),
            }
            collect_all_expr_refs(value, out);
        }
        StmtKind::If { cond, then_body, else_body } => {
            collect_all_expr_refs(cond, out);
            collect_all_block_refs(then_body, out);
            collect_all_block_refs(else_body, out);
        }
        StmtKind::While { cond, body } => {
            collect_all_expr_refs(cond, out);
            collect_all_block_refs(body, out);
        }
        StmtKind::For { iter, body, .. } => {
            collect_all_expr_refs(iter, out);
            collect_all_block_refs(body, out);
        }
        StmtKind::FnDef { params, body, .. } => {
            for p in params {
                if let Some(d) = &p.default {
                    collect_all_expr_refs(d, out);
                }
            }
            collect_all_block_refs(body, out);
        }
        StmtKind::Try { try_body, catch_body, finally_body, .. } => {
            collect_all_block_refs(try_body, out);
            if let Some(b) = catch_body {
                collect_all_block_refs(b, out);
            }
            if let Some(b) = finally_body {
                collect_all_block_refs(b, out);
            }
        }
        StmtKind::EnumDecl { .. }
        | StmtKind::RecordDecl { .. }
        | StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import { .. }
        | StmtKind::FromImport { .. } => {}
    }
}

fn collect_all_expr_refs<'a>(expr: &'a Expr, out: &mut HashSet<&'a str>) {
    match &expr.kind {
        ExprKind::Var(name) => {
            out.insert(name.as_str());
        }
        ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_) => {}
        ExprKind::Function { params, body, .. } => {
            for p in params {
                if let Some(d) = &p.default {
                    collect_all_expr_refs(d, out);
                }
            }
            collect_all_block_refs(body, out);
        }
        ExprKind::FormattedString(parts) => {
            for part in parts {
                if let FormattedPart::Expr(e) = part {
                    collect_all_expr_refs(e, out);
                }
            }
        }
        ExprKind::List(items) => {
            for item in items {
                collect_all_expr_refs(item, out);
            }
        }
        ExprKind::Map(pairs) => {
            for (k, v) in pairs {
                collect_all_expr_refs(k, out);
                collect_all_expr_refs(v, out);
            }
        }
        ExprKind::Unary(_, operand)
        | ExprKind::Paren(operand)
        | ExprKind::Get(operand, _) => collect_all_expr_refs(operand, out),
        ExprKind::Binary(_, left, right) => {
            collect_all_expr_refs(left, out);
            collect_all_expr_refs(right, out);
        }
        ExprKind::Call(callee, args) => {
            collect_all_expr_refs(callee, out);
            for arg in args {
                collect_all_expr_refs(&arg.expr, out);
            }
        }
        ExprKind::Index(obj, idx) => {
            collect_all_expr_refs(obj, out);
            collect_all_expr_refs(idx, out);
        }
        ExprKind::Slice { object, start, stop, step } => {
            collect_all_expr_refs(object, out);
            for part in [start, stop, step].into_iter().flatten() {
                collect_all_expr_refs(part, out);
            }
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            collect_all_expr_refs(cond, out);
            collect_all_expr_refs(then_expr, out);
            collect_all_expr_refs(else_expr, out);
        }
        ExprKind::Construct { head, fields } => {
            collect_all_expr_refs(head, out);
            for (_, v) in fields {
                collect_all_expr_refs(v, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_all_expr_refs(scrutinee, out);
            for arm in arms {
                collect_pattern_head_refs(&arm.pattern, out);
                if let Some(g) = &arm.guard {
                    collect_all_expr_refs(g, out);
                }
                match &arm.body {
                    MatchBody::Expr(e) => collect_all_expr_refs(e, out),
                    MatchBody::Block(stmts) => collect_all_block_refs(stmts, out),
                }
            }
        }
    }
}

struct DefAssign<'a> {
    graph: &'a ScopeGraph,
    scope_id: usize,
}

impl<'a> DefAssign<'a> {
    fn is_local(&self, name: &str) -> bool {
        self.graph.scopes[self.scope_id].local_slot(name).is_some()
    }

    fn check_body(&self, params: &'a [Param], body: &'a [Stmt]) -> bool {
        let mut assigned: HashSet<&'a str> =
            params.iter().map(|p| p.name.as_str()).collect();
        matches!(self.check_block(body, &mut assigned), Ok(_))
    }

    fn check_block(
        &self,
        stmts: &'a [Stmt],
        assigned: &mut HashSet<&'a str>,
    ) -> Result<bool, ()> {
        for stmt in stmts {
            if !self.check_stmt(stmt, assigned)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn check_stmt(
        &self,
        stmt: &'a Stmt,
        assigned: &mut HashSet<&'a str>,
    ) -> Result<bool, ()> {
        match &stmt.kind {
            StmtKind::Expr(e) => {
                self.check_expr(e, assigned)?;
                Ok(true)
            }
            StmtKind::Return(Some(e)) => {
                self.check_expr(e, assigned)?;
                Ok(false)
            }
            StmtKind::Return(None) => Ok(false),
            StmtKind::Assign { target, op, value } => {
                self.check_expr(value, assigned)?;
                match &target.kind {
                    ExprKind::Var(name) => {
                        if self.is_local(name) {
                            if *op != AssignOp::Set && !assigned.contains(name.as_str()) {
                                return Err(());
                            }
                            assigned.insert(name.as_str());
                        }
                    }
                    ExprKind::List(_) => {
                        if *op != AssignOp::Set {
                            return Err(());
                        }
                        if !self.collect_target_bindings(target, assigned) {
                            return Err(());
                        }
                    }
                    _ => {
                        if let Some((root, raw)) = decompose_place_target(target) {
                            if self.is_local(&root) && !assigned.contains(root.as_str()) {
                                return Err(());
                            }
                            for seg in raw {
                                if let RawSeg::Index(idx) = seg {
                                    self.check_expr(idx, assigned)?;
                                }
                            }
                        }
                    }
                }
                Ok(true)
            }
            StmtKind::If { cond, then_body, else_body } => {
                self.check_expr(cond, assigned)?;
                let base = assigned.clone();
                let mut then_state = base.clone();
                let then_falls = self.check_block(then_body, &mut then_state)?;
                let mut else_state = base;
                let else_falls = self.check_block(else_body, &mut else_state)?;
                if then_falls && else_falls {
                    *assigned = then_state
                        .intersection(&else_state)
                        .copied()
                        .collect();
                    Ok(true)
                } else if then_falls {
                    *assigned = then_state;
                    Ok(true)
                } else if else_falls {
                    *assigned = else_state;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            _ => Err(()),
        }
    }

    fn collect_target_bindings(
        &self,
        pattern: &'a Expr,
        assigned: &mut HashSet<&'a str>,
    ) -> bool {
        match &pattern.kind {
            ExprKind::Var(name) => {
                assigned.insert(name.as_str());
                true
            }
            ExprKind::List(items) => items
                .iter()
                .all(|item| self.collect_target_bindings(item, assigned)),
            ExprKind::Paren(inner) => self.collect_target_bindings(inner, assigned),
            _ => false,
        }
    }

    fn check_expr(
        &self,
        expr: &'a Expr,
        assigned: &mut HashSet<&'a str>,
    ) -> Result<(), ()> {
        match &expr.kind {
            ExprKind::Var(name) => {
                if self.is_local(name) && !assigned.contains(name.as_str()) {
                    return Err(());
                }
                Ok(())
            }
            ExprKind::NoneLit
            | ExprKind::BoolLit(_)
            | ExprKind::NumberLit(_)
            | ExprKind::StrLit(_)
            | ExprKind::BytesLit(_) => Ok(()),
            ExprKind::FormattedString(parts) => {
                for part in parts {
                    if let FormattedPart::Expr(e) = part {
                        self.check_expr(e, assigned)?;
                    }
                }
                Ok(())
            }
            ExprKind::List(items) => {
                for item in items {
                    self.check_expr(item, assigned)?;
                }
                Ok(())
            }
            ExprKind::Map(pairs) => {
                for (k, v) in pairs {
                    self.check_expr(k, assigned)?;
                    self.check_expr(v, assigned)?;
                }
                Ok(())
            }
            ExprKind::Unary(_, operand)
            | ExprKind::Paren(operand)
            | ExprKind::Get(operand, _) => self.check_expr(operand, assigned),
            ExprKind::Binary(BinaryOp::And | BinaryOp::Or, left, right) => {
                // Short-circuit: left always runs; right only when left does
                // not decide the result. Right must be valid when it does run,
                // and locals newly assigned only by right are not definitely
                // assigned after the expression.
                self.check_expr(left, assigned)?;
                let left_state = assigned.clone();
                let mut right_state = left_state.clone();
                self.check_expr(right, &mut right_state)?;
                *assigned = left_state.intersection(&right_state).copied().collect();
                Ok(())
            }
            ExprKind::Binary(_, left, right) => {
                self.check_expr(left, assigned)?;
                self.check_expr(right, assigned)
            }
            ExprKind::Call(callee, args) => {
                if let ExprKind::Get(receiver, _) = &callee.kind {
                    // compile_method_call evaluates arguments left-to-right
                    // before the receiver/place segments.
                    for arg in args {
                        self.check_expr(&arg.expr, assigned)?;
                    }
                    self.check_expr(receiver, assigned)
                } else {
                    self.check_expr(callee, assigned)?;
                    for arg in args {
                        self.check_expr(&arg.expr, assigned)?;
                    }
                    Ok(())
                }
            }
            ExprKind::Index(obj, idx) => {
                self.check_expr(obj, assigned)?;
                self.check_expr(idx, assigned)
            }
            ExprKind::Slice { object, start, stop, step } => {
                self.check_expr(object, assigned)?;
                for part in [start, stop, step].into_iter().flatten() {
                    self.check_expr(part, assigned)?;
                }
                Ok(())
            }
            ExprKind::IfExpr { cond, then_expr, else_expr } => {
                self.check_expr(cond, assigned)?;
                let base = assigned.clone();
                let mut then_state = base.clone();
                self.check_expr(then_expr, &mut then_state)?;
                let mut else_state = base;
                self.check_expr(else_expr, &mut else_state)?;
                *assigned = then_state.intersection(&else_state).copied().collect();
                Ok(())
            }
            ExprKind::Function { .. } => Err(()),
            ExprKind::Construct { head, fields } => {
                self.check_expr(head, assigned)?;
                for (_, v) in fields {
                    self.check_expr(v, assigned)?;
                }
                Ok(())
            }
            ExprKind::Match { scrutinee, arms } => {
                self.check_expr(scrutinee, assigned)?;
                let base = assigned.clone();
                let mut merged: Option<HashSet<&'a str>> = None;
                for arm in arms {
                    let mut arm_state = base.clone();
                    self.check_pattern_reads(&arm.pattern, &base)?;
                    self.bind_pattern_names(&arm.pattern, &mut arm_state);
                    if let Some(guard) = &arm.guard {
                        self.check_expr(guard, &mut arm_state)?;
                    }
                    match &arm.body {
                        MatchBody::Expr(e) => self.check_expr(e, &mut arm_state)?,
                        MatchBody::Block(stmts) => {
                            if !self.check_block(stmts, &mut arm_state)? {
                                return Err(());
                            }
                        }
                    }
                    merged = Some(match merged {
                        None => arm_state,
                        Some(prev) => prev.intersection(&arm_state).copied().collect(),
                    });
                }
                if let Some(merged) = merged {
                    *assigned = merged;
                } else {
                    *assigned = base;
                }
                Ok(())
            }
        }
    }

    fn check_pattern_reads(
        &self,
        pat: &'a Pattern,
        assigned: &HashSet<&'a str>,
    ) -> Result<(), ()> {
        match pat {
            Pattern::Variant { head, fields, .. } => {
                if let Some(root) = head.first() {
                    if self.is_local(root) && !assigned.contains(root.as_str()) {
                        return Err(());
                    }
                }
                for (_, sub) in fields {
                    self.check_pattern_reads(sub, assigned)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn bind_pattern_names(&self, pat: &'a Pattern, assigned: &mut HashSet<&'a str>) {
        match pat {
            Pattern::Binding(name) => {
                assigned.insert(name.as_str());
            }
            Pattern::Variant { fields, .. } => {
                for (_, sub) in fields {
                    self.bind_pattern_names(sub, assigned);
                }
            }
            _ => {}
        }
    }
}
