use levitas_syntax::ast::{
    AssignOp, Expr, ExprKind, FormattedPart, MatchBody, Param, Pattern, Stmt, StmtKind,
};
use std::collections::HashSet;

pub fn collect_pattern_bindings(pattern: &Expr, out: &mut HashSet<String>) {
    match &pattern.kind {
        ExprKind::Paren(inner) => collect_pattern_bindings(inner, out),
        ExprKind::Var(name) => {
            out.insert(name.clone());
        }
        ExprKind::List(items) => {
            for item in items {
                collect_pattern_bindings(item, out);
            }
        }
        _ => {}
    }
}

fn collect_match_pattern_bindings(pattern: &Pattern, out: &mut HashSet<String>) {
    match pattern {
        Pattern::Binding(name) => {
            if name != "_" {
                out.insert(name.clone());
            }
        }
        Pattern::TypedBinding { name, .. } => {
            if name != "_" {
                out.insert(name.clone());
            }
        }
        Pattern::Variant { fields, .. } => {
            for (_, sub) in fields {
                collect_match_pattern_bindings(sub, out);
            }
        }
        _ => {}
    }
}

fn collect_match_bindings_in_expr(expr: &Expr, out: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Match { scrutinee, arms } => {
            collect_match_bindings_in_expr(scrutinee, out);
            for arm in arms {
                collect_match_pattern_bindings(&arm.pattern, out);
                if let Some(guard) = &arm.guard {
                    collect_match_bindings_in_expr(guard, out);
                }
                match &arm.body {
                    MatchBody::Expr(e) => collect_match_bindings_in_expr(e, out),
                    MatchBody::Block(stmts) => collect_block_bindings_into(stmts, out),
                }
            }
        }
        ExprKind::List(items) => {
            for item in items {
                collect_match_bindings_in_expr(item, out);
            }
        }
        ExprKind::Map(pairs) => {
            for (k, v) in pairs {
                collect_match_bindings_in_expr(k, out);
                collect_match_bindings_in_expr(v, out);
            }
        }
        ExprKind::Unary(_, inner) => collect_match_bindings_in_expr(inner, out),
        ExprKind::Binary(_, left, right) => {
            collect_match_bindings_in_expr(left, out);
            collect_match_bindings_in_expr(right, out);
        }
        ExprKind::Call(callee, args) => {
            collect_match_bindings_in_expr(callee, out);
            for arg in args {
                collect_match_bindings_in_expr(&arg.expr, out);
            }
        }
        ExprKind::Index(base, key) => {
            collect_match_bindings_in_expr(base, out);
            collect_match_bindings_in_expr(key, out);
        }
        ExprKind::Slice { object, start, stop, step } => {
            collect_match_bindings_in_expr(object, out);
            for part in [start, stop, step].into_iter().flatten() {
                collect_match_bindings_in_expr(part, out);
            }
        }
        ExprKind::Get(base, _) => collect_match_bindings_in_expr(base, out),
        ExprKind::Paren(inner) => collect_match_bindings_in_expr(inner, out),
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            collect_match_bindings_in_expr(cond, out);
            collect_match_bindings_in_expr(then_expr, out);
            collect_match_bindings_in_expr(else_expr, out);
        }
        ExprKind::Construct { fields, .. } => {
            for (_, value) in fields {
                collect_match_bindings_in_expr(value, out);
            }
        }
        ExprKind::TypeTest { value, .. } => collect_match_bindings_in_expr(value, out),
        ExprKind::FormattedString(parts) => {
            for part in parts {
                if let FormattedPart::Expr(e) = part {
                    collect_match_bindings_in_expr(e, out);
                }
            }
        }
        ExprKind::Var(_) | ExprKind::NoneLit | ExprKind::BoolLit(_) | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_) | ExprKind::BytesLit(_) | ExprKind::Function { .. } => {}
    }
}

fn collect_block_bindings_into(stmts: &[Stmt], out: &mut HashSet<String>) {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Assign { target, op, value } => {
                match &target.kind {
                    ExprKind::Var(name) => {
                        out.insert(name.clone());
                    }
                    ExprKind::List(_) if *op == AssignOp::Set => {
                        collect_pattern_bindings(target, out);
                    }
                    _ => {}
                }
                collect_match_bindings_in_expr(value, out);
            }
            StmtKind::If { cond, then_body, else_body } => {
                collect_match_bindings_in_expr(cond, out);
                collect_block_bindings_into(then_body, out);
                collect_block_bindings_into(else_body, out);
            }
            StmtKind::While { cond, body } => {
                collect_match_bindings_in_expr(cond, out);
                collect_block_bindings_into(body, out);
            }
            StmtKind::For { pattern, iter, body } => {
                collect_pattern_bindings(pattern, out);
                collect_match_bindings_in_expr(iter, out);
                collect_block_bindings_into(body, out);
            }
            StmtKind::TypedBinding { name, value, .. } => {
                out.insert(name.clone());
                collect_match_bindings_in_expr(value, out);
            }
            StmtKind::FnDef { name, .. } => {
                out.insert(name.clone());
            }
            StmtKind::EnumDecl { name, .. } | StmtKind::RecordDecl { name, .. } => {
                out.insert(name.clone());
            }
            StmtKind::Expr(expr) => collect_match_bindings_in_expr(expr, out),
            StmtKind::Return(Some(expr)) => collect_match_bindings_in_expr(expr, out),
            StmtKind::Throw(expr) => collect_match_bindings_in_expr(expr, out),
            StmtKind::Try { try_body, catch_binding, catch_body, finally_body } => {
                if let Some(name) = catch_binding {
                    out.insert(name.clone());
                }
                collect_block_bindings_into(try_body, out);
                if let Some(body) = catch_body {
                    collect_block_bindings_into(body, out);
                }
                if let Some(body) = finally_body {
                    collect_block_bindings_into(body, out);
                }
            }
            StmtKind::Import { .. } | StmtKind::FromImport { .. } => {}
            StmtKind::Break | StmtKind::Continue | StmtKind::Return(None) => {}
        }
    }
}

/// All names bound in a statement list, including nested blocks/loops/try and
/// match pattern bindings in expressions, but not descending into nested
/// function bodies.
pub fn collect_bindings(stmts: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    collect_block_bindings_into(stmts, &mut out);
    out
}

pub fn collect_block_bindings(stmts: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    collect_block_bindings_into(stmts, &mut out);
    out
}

/// Every local name of a function (SPEC §6.4): own name, parameters,
/// bindings anywhere in the body, and pattern bindings in parameter default
/// expressions.
pub fn collect_function_locals(
    name: Option<&str>,
    params: &[Param],
    body: &[Stmt],
) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some(name) = name {
        out.insert(name.to_string());
    }
    for p in params {
        out.insert(p.name.clone());
    }
    for p in params {
        if let Some(default) = &p.default {
            collect_match_bindings_in_expr(default, &mut out);
        }
    }
    collect_block_bindings_into(body, &mut out);
    out
}

/// Names referenced (read) in an expression/statement body, used for simple
/// self-recursion detection when annotations are missing.
pub fn collect_expr_var_refs(expr: &Expr, out: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Var(name) => {
            out.insert(name.clone());
        }
        ExprKind::List(items) => {
            for i in items {
                collect_expr_var_refs(i, out);
            }
        }
        ExprKind::Map(pairs) => {
            for (k, v) in pairs {
                collect_expr_var_refs(k, out);
                collect_expr_var_refs(v, out);
            }
        }
        ExprKind::Unary(_, inner) | ExprKind::Paren(inner) => collect_expr_var_refs(inner, out),
        ExprKind::Binary(_, l, r) => {
            collect_expr_var_refs(l, out);
            collect_expr_var_refs(r, out);
        }
        ExprKind::Call(callee, args) => {
            collect_expr_var_refs(callee, out);
            for a in args {
                collect_expr_var_refs(&a.expr, out);
            }
        }
        ExprKind::Index(base, key) => {
            collect_expr_var_refs(base, out);
            collect_expr_var_refs(key, out);
        }
        ExprKind::Slice { object, start, stop, step } => {
            collect_expr_var_refs(object, out);
            for part in [start, stop, step].into_iter().flatten() {
                collect_expr_var_refs(part, out);
            }
        }
        ExprKind::Get(base, _) => collect_expr_var_refs(base, out),
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            collect_expr_var_refs(cond, out);
            collect_expr_var_refs(then_expr, out);
            collect_expr_var_refs(else_expr, out);
        }
        ExprKind::TypeTest { value, .. } => collect_expr_var_refs(value, out),
        ExprKind::Construct { head, fields } => {
            collect_expr_var_refs(head, out);
            for (_, v) in fields {
                collect_expr_var_refs(v, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_expr_var_refs(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_expr_var_refs(g, out);
                }
                match &arm.body {
                    MatchBody::Expr(e) => collect_expr_var_refs(e, out),
                    MatchBody::Block(stmts) => collect_stmt_var_refs(stmts, out),
                }
            }
        }
        ExprKind::FormattedString(parts) => {
            for p in parts {
                if let FormattedPart::Expr(e) = p {
                    collect_expr_var_refs(e, out);
                }
            }
        }
        ExprKind::Function { name: _, params, body, .. } => {
            for p in params {
                if let Some(d) = &p.default {
                    collect_expr_var_refs(d, out);
                }
            }
            collect_stmt_var_refs(body, out);
        }
        ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_) => {}
    }
}

pub fn collect_stmt_var_refs(stmts: &[Stmt], out: &mut HashSet<String>) {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Expr(e) | StmtKind::Throw(e) => collect_expr_var_refs(e, out),
            StmtKind::Return(Some(e)) => collect_expr_var_refs(e, out),
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Assign { target, value, .. } => {
                collect_expr_var_refs(target, out);
                collect_expr_var_refs(value, out);
            }
            StmtKind::TypedBinding { value, .. } => collect_expr_var_refs(value, out),
            StmtKind::If { cond, then_body, else_body } => {
                collect_expr_var_refs(cond, out);
                collect_stmt_var_refs(then_body, out);
                collect_stmt_var_refs(else_body, out);
            }
            StmtKind::While { cond, body } => {
                collect_expr_var_refs(cond, out);
                collect_stmt_var_refs(body, out);
            }
            StmtKind::For { pattern, iter, body } => {
                collect_expr_var_refs(pattern, out);
                collect_expr_var_refs(iter, out);
                collect_stmt_var_refs(body, out);
            }
            StmtKind::FnDef { name, params, body, .. } => {
                out.insert(name.clone());
                for p in params {
                    if let Some(d) = &p.default {
                        collect_expr_var_refs(d, out);
                    }
                }
                collect_stmt_var_refs(body, out);
            }
            StmtKind::Try { try_body, catch_body, finally_body, .. } => {
                collect_stmt_var_refs(try_body, out);
                if let Some(b) = catch_body {
                    collect_stmt_var_refs(b, out);
                }
                if let Some(b) = finally_body {
                    collect_stmt_var_refs(b, out);
                }
            }
            StmtKind::EnumDecl { .. } | StmtKind::RecordDecl { .. } => {}
            StmtKind::Import { .. } | StmtKind::FromImport { .. } => {}
        }
    }
}
