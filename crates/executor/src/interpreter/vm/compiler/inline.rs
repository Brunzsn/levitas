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
    by_owner: HashMap<usize, HashMap<String, Rc<InlineFn<'a>>>>,
}

impl<'a> InlineAnalysis<'a> {
    pub(crate) fn analyze(
        graph: &ScopeGraph,
        decls: &ScopeDecls<'a>,
        module: &ModuleContext,
    ) -> Self {
        let mut out = InlineAnalysis::default();
        if module.dynamic {
            // Dynamic modules (REPL snippets, script-mode chunks) can be
            // recompiled/reassigned across chunks: keep every call dynamic.
            return out;
        }
        let mut owner_bindings: HashMap<usize, ScopeEvents<'a>> = HashMap::new();
        let mut root_candidates: Vec<&'a str> = Vec::new();
        for decl in &decls.fn_decls {
            if !decl.direct || decl.is_async {
                continue;
            }
            let name = decl.name;
            if decl.owner_scope == 0 {
                if module.imports.contains(name) || !module.globals.contains_key(name) {
                    continue;
                }
            } else if graph.scopes[decl.owner_scope].local_slot(name).is_none() {
                continue;
            }
            let Some(body_node_count) =
                eligible_callee(graph, decl.child_scope, name, decl.params, decl.body)
            else {
                continue;
            };
            let Some(scope_body) = decls.scope_bodies.get(decl.owner_scope) else {
                continue;
            };
            let events = owner_bindings
                .entry(decl.owner_scope)
                .or_insert_with(|| collect_scope_bindings(scope_body));
            if events.fn_def_count.get(name).copied().unwrap_or(0) != 1
                || events.other.contains(name)
            {
                continue;
            }
            let scope = &graph.scopes[decl.child_scope];
            let local_names = scope.local_names.borrow().clone();
            let locals_sorted = scope.locals_sorted.clone();
            let mut param_slots = Vec::with_capacity(decl.params.len());
            let mut ok = true;
            for p in decl.params {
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
            if decl.owner_scope == 0 {
                root_candidates.push(name);
            }
            out.by_owner
                .entry(decl.owner_scope)
                .or_default()
                .insert(
                    name.to_string(),
                    Rc::new(InlineFn {
                        scope_id: decl.child_scope,
                        body: decl.body,
                        body_node_count,
                        local_names,
                        locals_sorted,
                        self_slot: scope.self_slot,
                        param_slots,
                    }),
                );
        }
        // Reject root-level inlinable callables participating in any recursion
        // cycle, including indirect cycles through global aliases,
        // container/cell mutation, nested function-expression bodies, and
        // parameter defaults. Only walk reachable root functions when there
        // is actually a root candidate to check.
        if !root_candidates.is_empty() {
            let cyclic = root_recursion_cycles(graph, decls, &root_candidates);
            if !cyclic.is_empty() {
                if let Some(root_fns) = out.by_owner.get_mut(&0) {
                    root_fns.retain(|name, _| !cyclic.contains(name.as_str()));
                    if root_fns.is_empty() {
                        out.by_owner.remove(&0);
                    }
                }
            }
        }
        out
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.by_owner.is_empty()
    }

    pub(crate) fn lookup(&self, owner_scope: usize, name: &str) -> Option<Rc<InlineFn<'a>>> {
        self.by_owner
            .get(&owner_scope)
            .and_then(|fns| fns.get(name))
            .cloned()
    }
}

#[derive(Default)]
struct ScopeEvents<'a> {
    fn_def_count: HashMap<&'a str, usize>,
    other: HashSet<&'a str>,
}

/// Collect binding events for one owner scope only. Candidate declarations
/// were already discovered during the scope pass, so this runs only for
/// scopes that own an eligible tiny function, and it never descends into
/// nested function bodies.
fn collect_scope_bindings<'a>(scope_body: &ScopeBody<'a>) -> ScopeEvents<'a> {
    let mut events = ScopeEvents::default();
    if let Some(name) = scope_body.name {
        events.other.insert(name);
    }
    for p in scope_body.params {
        events.other.insert(p.name.as_str());
        if let Some(default) = &p.default {
            scan_expr(default, &mut events);
        }
    }
    scan_block(scope_body.body, true, &mut events);
    events
}

fn scan_block<'a>(stmts: &'a [Stmt], top_level: bool, events: &mut ScopeEvents<'a>) {
    for stmt in stmts {
        scan_stmt(stmt, top_level, events);
    }
}

fn scan_stmt<'a>(stmt: &'a Stmt, top_level: bool, events: &mut ScopeEvents<'a>) {
    match &stmt.kind {
        StmtKind::Expr(e) => scan_expr(e, events),
        StmtKind::Assign { target, op: _, value } => {
            record_expr_target_bindings(&target.kind, &mut events.other);
            scan_expr(value, events);
            scan_expr(target, events);
        }
        StmtKind::If { cond, then_body, else_body } => {
            scan_expr(cond, events);
            scan_block(then_body, false, events);
            scan_block(else_body, false, events);
        }
        StmtKind::While { cond, body } => {
            scan_expr(cond, events);
            scan_block(body, false, events);
        }
        StmtKind::For { pattern, iter, body } => {
            record_expr_target_bindings(&pattern.kind, &mut events.other);
            scan_expr(iter, events);
            scan_block(body, false, events);
        }
        StmtKind::FnDef { name, .. } => {
            let name = name.as_str();
            if top_level {
                *events.fn_def_count.entry(name).or_insert(0) += 1;
            } else {
                events.other.insert(name);
            }
        }
        StmtKind::EnumDecl { name, .. } | StmtKind::RecordDecl { name, .. } => {
            events.other.insert(name.as_str());
        }
        StmtKind::Return(Some(e)) => scan_expr(e, events),
        StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
        StmtKind::Throw(e) => scan_expr(e, events),
        StmtKind::Try { try_body, catch_binding, catch_body, finally_body } => {
            if let Some(name) = catch_binding {
                events.other.insert(name.as_str());
            }
            scan_block(try_body, false, events);
            if let Some(body) = catch_body {
                scan_block(body, false, events);
            }
            if let Some(body) = finally_body {
                scan_block(body, false, events);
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

fn scan_expr<'a>(expr: &'a Expr, events: &mut ScopeEvents<'a>) {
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
                    scan_expr(e, events);
                }
            }
        }
        ExprKind::List(items) => {
            for item in items {
                scan_expr(item, events);
            }
        }
        ExprKind::Map(pairs) => {
            for (k, v) in pairs {
                scan_expr(k, events);
                scan_expr(v, events);
            }
        }
        ExprKind::Unary(_, operand)
        | ExprKind::Paren(operand)
        | ExprKind::Get(operand, _) => scan_expr(operand, events),
        ExprKind::Binary(_, left, right) => {
            scan_expr(left, events);
            scan_expr(right, events);
        }
        ExprKind::Call(callee, args) => {
            scan_expr(callee, events);
            for arg in args {
                scan_expr(&arg.expr, events);
            }
        }
        ExprKind::Index(obj, idx) => {
            scan_expr(obj, events);
            scan_expr(idx, events);
        }
        ExprKind::Slice { object, start, stop, step } => {
            scan_expr(object, events);
            for part in [start, stop, step].into_iter().flatten() {
                scan_expr(part, events);
            }
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            scan_expr(cond, events);
            scan_expr(then_expr, events);
            scan_expr(else_expr, events);
        }
        ExprKind::Construct { head, fields } => {
            scan_expr(head, events);
            for (_, v) in fields {
                scan_expr(v, events);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            scan_expr(scrutinee, events);
            for arm in arms {
                record_pattern_bindings(&arm.pattern, &mut events.other);
                if let Some(g) = &arm.guard {
                    scan_expr(g, events);
                }
                match &arm.body {
                    MatchBody::Expr(e) => scan_expr(e, events),
                    MatchBody::Block(stmts) => scan_block(stmts, false, events),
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
) -> Option<usize> {
    let scope = &graph.scopes[scope_id];
    if !scope.capture_map.is_empty() || !scope.captures.is_empty() {
        return None;
    }
    if scope.self_used.get() {
        return None;
    }
    let mut param_names = HashSet::new();
    for p in params {
        if p.default.is_some() || p.name == name || !param_names.insert(p.name.as_str()) {
            return None;
        }
    }
    let nodes = measure_eligible_body(body, name)?;
    if !(DefAssign { graph, scope_id }).check_body(params, body) {
        return None;
    }
    Some(nodes)
}

fn bump_node(count: &mut usize) -> Option<()> {
    *count += 1;
    if *count > MAX_INLINE_NODE_COUNT {
        None
    } else {
        Some(())
    }
}

fn measure_eligible_body(body: &[Stmt], name: &str) -> Option<usize> {
    let mut count = 0usize;
    for stmt in body {
        measure_eligible_stmt(stmt, name, &mut count)?;
    }
    Some(count)
}

fn measure_eligible_block(stmts: &[Stmt], name: &str, count: &mut usize) -> Option<()> {
    for stmt in stmts {
        measure_eligible_stmt(stmt, name, count)?;
    }
    Some(())
}

/// One bounded pass that simultaneously enforces the tiny-body AST node
/// budget and the allowed syntax/self-reference restrictions. Ineligible
/// bodies (loops, try, nested functions, over-budget functions, ...) return
/// None at the first offending node instead of being walked repeatedly by
/// separate size, syntax, and self-reference passes.
fn measure_eligible_stmt(stmt: &Stmt, name: &str, count: &mut usize) -> Option<()> {
    bump_node(count)?;
    match &stmt.kind {
        StmtKind::Expr(e) => measure_eligible_expr(e, name, count),
        StmtKind::Return(Some(e)) => measure_eligible_expr(e, name, count),
        StmtKind::Return(None) => Some(()),
        StmtKind::Assign { target, value, .. } => {
            measure_eligible_expr(target, name, count)?;
            measure_eligible_expr(value, name, count)
        }
        StmtKind::If { cond, then_body, else_body } => {
            measure_eligible_expr(cond, name, count)?;
            measure_eligible_block(then_body, name, count)?;
            measure_eligible_block(else_body, name, count)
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
        | StmtKind::FromImport { .. } => None,
    }
}

fn measure_eligible_expr(expr: &Expr, name: &str, count: &mut usize) -> Option<()> {
    bump_node(count)?;
    match &expr.kind {
        ExprKind::Var(n) => {
            if n == name {
                None
            } else {
                Some(())
            }
        }
        ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_) => Some(()),
        ExprKind::FormattedString(parts) => {
            for part in parts {
                if let FormattedPart::Expr(e) = part {
                    measure_eligible_expr(e, name, count)?;
                }
            }
            Some(())
        }
        ExprKind::List(items) => {
            for item in items {
                measure_eligible_expr(item, name, count)?;
            }
            Some(())
        }
        ExprKind::Map(pairs) => {
            for (k, v) in pairs {
                measure_eligible_expr(k, name, count)?;
                measure_eligible_expr(v, name, count)?;
            }
            Some(())
        }
        ExprKind::Unary(op, operand) => {
            if matches!(op, UnaryOp::Await) {
                return None;
            }
            measure_eligible_expr(operand, name, count)
        }
        ExprKind::Paren(operand) | ExprKind::Get(operand, _) => {
            measure_eligible_expr(operand, name, count)
        }
        ExprKind::Binary(_, left, right) => {
            measure_eligible_expr(left, name, count)?;
            measure_eligible_expr(right, name, count)
        }
        ExprKind::Call(callee, args) => {
            measure_eligible_expr(callee, name, count)?;
            for arg in args {
                measure_eligible_expr(&arg.expr, name, count)?;
            }
            Some(())
        }
        ExprKind::Index(obj, idx) => {
            measure_eligible_expr(obj, name, count)?;
            measure_eligible_expr(idx, name, count)
        }
        ExprKind::Slice { object, start, stop, step } => {
            measure_eligible_expr(object, name, count)?;
            for part in [start, stop, step].into_iter().flatten() {
                measure_eligible_expr(part, name, count)?;
            }
            Some(())
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            measure_eligible_expr(cond, name, count)?;
            measure_eligible_expr(then_expr, name, count)?;
            measure_eligible_expr(else_expr, name, count)
        }
        ExprKind::Function { .. } => None,
        ExprKind::Construct { head, fields } => {
            measure_eligible_expr(head, name, count)?;
            for (_, v) in fields {
                measure_eligible_expr(v, name, count)?;
            }
            Some(())
        }
        ExprKind::Match { scrutinee, arms } => {
            measure_eligible_expr(scrutinee, name, count)?;
            for arm in arms {
                measure_eligible_pattern(&arm.pattern, name, count)?;
                if let Some(g) = &arm.guard {
                    measure_eligible_expr(g, name, count)?;
                }
                match &arm.body {
                    MatchBody::Expr(e) => measure_eligible_expr(e, name, count)?,
                    MatchBody::Block(stmts) => {
                        measure_eligible_match_block(stmts, name, count)?
                    }
                }
            }
            Some(())
        }
    }
}

fn measure_eligible_pattern(pat: &Pattern, name: &str, count: &mut usize) -> Option<()> {
    bump_node(count)?;
    match pat {
        Pattern::Binding(n) => {
            if n == name {
                None
            } else {
                Some(())
            }
        }
        Pattern::Variant { head, fields, .. } => {
            if head.first().map(|h| h == name).unwrap_or(false) {
                return None;
            }
            for (_, sub) in fields {
                measure_eligible_pattern(sub, name, count)?;
            }
            Some(())
        }
        _ => Some(()),
    }
}

fn measure_eligible_match_block(stmts: &[Stmt], name: &str, count: &mut usize) -> Option<()> {
    for stmt in stmts {
        bump_node(count)?;
        match &stmt.kind {
            StmtKind::Expr(e) => measure_eligible_expr(e, name, count)?,
            StmtKind::Assign { target, value, .. } => {
                measure_eligible_expr(target, name, count)?;
                measure_eligible_expr(value, name, count)?;
            }
            _ => return None,
        }
    }
    Some(())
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

struct RootFn<'a> {
    params: &'a [Param],
    body: &'a [Stmt],
    child_scope: usize,
}

fn root_recursion_cycles<'a>(
    graph: &ScopeGraph,
    decls: &ScopeDecls<'a>,
    candidates: &[&'a str],
) -> HashSet<&'a str> {
    let mut graph_edges = RootEdges { edges: HashMap::new() };
    let Some(root_scope) = decls.scope_bodies.first() else {
        return HashSet::new();
    };
    collect_root_edges_block(root_scope.body, &mut graph_edges);
    let mut root_fns: HashMap<&'a str, Vec<RootFn<'a>>> = HashMap::new();
    for decl in &decls.fn_decls {
        if decl.owner_scope == 0 {
            let name: &'a str = decl.name;
            root_fns.entry(name).or_default().push(RootFn {
                params: decl.params,
                body: decl.body,
                child_scope: decl.child_scope,
            });
        }
    }
    let mut expanded: HashSet<&'a str> = HashSet::new();
    let mut cyclic: HashSet<&'a str> = HashSet::new();
    for &start in candidates {
        if cyclic.contains(start) {
            continue;
        }
        if root_name_in_cycle(start, graph, &root_fns, &mut expanded, &mut graph_edges) {
            cyclic.insert(start);
        }
    }
    cyclic
}

/// Expand one root function's outgoing call/reference edges on demand.
/// Non-candidate root functions are only scanned when reachable from an
/// actual root candidate, so programs with no inlinable root functions never
/// pay for walking unrelated function bodies.
fn ensure_root_fn_edges<'a>(
    name: &'a str,
    graph: &ScopeGraph,
    root_fns: &HashMap<&'a str, Vec<RootFn<'a>>>,
    expanded: &mut HashSet<&'a str>,
    graph_edges: &mut RootEdges<'a>,
) {
    if !expanded.insert(name) {
        return;
    }
    let Some(decls) = root_fns.get(name) else {
        return;
    };
    for decl in decls {
        let mut refs = HashSet::new();
        for p in decl.params {
            if let Some(default) = &p.default {
                collect_all_expr_refs(default, &mut refs);
            }
        }
        collect_all_block_refs(decl.body, &mut refs);
        let scope = &graph.scopes[decl.child_scope];
        let targets: HashSet<&'a str> = refs
            .into_iter()
            .filter(|r| scope.local_slot(r).is_none())
            .collect();
        graph_edges.add(name, &targets, false);
    }
}

fn root_name_in_cycle<'a>(
    start: &'a str,
    graph: &ScopeGraph,
    root_fns: &HashMap<&'a str, Vec<RootFn<'a>>>,
    expanded: &mut HashSet<&'a str>,
    graph_edges: &mut RootEdges<'a>,
) -> bool {
    ensure_root_fn_edges(start, graph, root_fns, expanded, graph_edges);
    let mut visited: HashSet<&'a str> = HashSet::new();
    let mut stack: Vec<&'a str> = graph_edges
        .edges
        .get(start)
        .map(|s| s.iter().copied().collect())
        .unwrap_or_default();
    while let Some(node) = stack.pop() {
        if node == start {
            return true;
        }
        if !visited.insert(node) {
            continue;
        }
        ensure_root_fn_edges(node, graph, root_fns, expanded, graph_edges);
        if let Some(next) = graph_edges.edges.get(node) {
            stack.extend(next.iter().copied());
        }
    }
    false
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
