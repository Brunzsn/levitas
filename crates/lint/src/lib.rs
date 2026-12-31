#![forbid(unsafe_code)]

//! Static style/quality linter for Levitas source files.
//!
//! Lint never executes code and never loads dynamic plugins. It owns lex/parse
//! errors and style warnings only; semantic/type errors (undefined names,
//! definite assignment, read-only mutation, exhaustiveness, misplaced
//! control flow, and so on) are reported by the compile gate in
//! `levitas-types` / `lv check` / `lv run` / `lv build`.

use levitas_core::Number;
use levitas_core::ops::BinaryOp;
use levitas_diagnostics::{Diagnostic, SourceMap};
use levitas_stdlib::is_builtin;
use levitas_syntax::ast::{AssignOp, Expr, ExprKind, FormattedPart, MatchBody, Pattern, Stmt, StmtKind};

/// Stable diagnostic code for lex/parse errors.
pub const SYNTAX_CODE: &str = "syntax";
/// Stable diagnostic code for a binding that shadows a builtin name.
pub const SHADOWED_BUILTIN_CODE: &str = "shadowed-builtin";
/// Stable diagnostic code for an empty function/loop/if body.
pub const EMPTY_BLOCK_CODE: &str = "empty-block";
/// Stable diagnostic code for equality against a fractional float literal.
pub const FLOAT_EQUALITY_CODE: &str = "float-equality";

/// Lint one source file without executing it or loading dynamic plugins.
///
/// Lint reports syntax errors (severity error) and style/quality warnings with
/// stable diagnostic codes:
/// - `syntax`: lex or parse error
/// - `shadowed-builtin`: a binding shadows a builtin name
/// - `empty-block`: a function, loop, or `if` branch has an empty body
/// - `float-equality`: an equality comparison involves a fractional literal
///
/// Lint does not perform type checking and does not report semantic errors
/// owned by the compile gate (for example undefined names, uninitialized
/// locals, read-only mutation, or non-exhaustive matches). Use `lv check` for
/// full verification.
pub fn lint_source(source: &str) -> Vec<Diagnostic> {
    let parsed = match levitas_syntax::parse_tool(source) {
        Ok(parsed) => parsed,
        Err(e) => return vec![Diagnostic::error(Some(SYNTAX_CODE), e.span, e.message)],
    };
    let map = SourceMap::new(source);
    lint_stmts(&parsed.stmts, &map)
}

/// Lint an already parsed statement list against its source map. Tooling
/// calls `lint_source`; this entry point is used by in-memory tool drivers.
///
/// Only style/quality rules run here; the caller/tooling is responsible for
/// reporting syntax errors and for deferring semantic/type errors to the
/// compile gate.
pub fn lint_stmts(stmts: &[Stmt], map: &SourceMap<'_>) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    lint_block(stmts, map, &mut diagnostics);
    diagnostics
}

fn lint_block(stmts: &[Stmt], map: &SourceMap<'_>, out: &mut Vec<Diagnostic>) {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Import { .. } | StmtKind::FromImport { .. } => {}
            StmtKind::Expr(expr) => lint_expr(expr, map, out),
            StmtKind::Assign { target, op, value } => {
                match &target.kind {
                    ExprKind::List(_) if *op == AssignOp::Set => check_pattern_names(target, map, out),
                    ExprKind::Var(name) => check_binding_name(name, target.line, map, out),
                    _ => {}
                }
                lint_expr(target, map, out);
                lint_expr(value, map, out);
            }
            StmtKind::TypedBinding { name, value, .. } => {
                check_binding_name(name, stmt.line, map, out);
                lint_expr(value, map, out);
            }
            StmtKind::If { cond, then_body, else_body } => {
                lint_expr(cond, map, out);
                if then_body.is_empty() {
                    out.push(Diagnostic::warning(
                        Some(EMPTY_BLOCK_CODE),
                        map.span_at(stmt.line, 1),
                        "empty if branch",
                    ));
                }
                lint_block(then_body, map, out);
                lint_block(else_body, map, out);
            }
            StmtKind::While { cond, body } => {
                lint_expr(cond, map, out);
                if body.is_empty() {
                    out.push(Diagnostic::warning(
                        Some(EMPTY_BLOCK_CODE),
                        map.span_at(stmt.line, 1),
                        "empty while loop body",
                    ));
                }
                lint_block(body, map, out);
            }
            StmtKind::For { pattern, iter, body } => {
                check_pattern_names(pattern, map, out);
                lint_expr(iter, map, out);
                if body.is_empty() {
                    out.push(Diagnostic::warning(
                        Some(EMPTY_BLOCK_CODE),
                        map.span_at(stmt.line, 1),
                        "empty for loop body",
                    ));
                }
                lint_block(body, map, out);
            }
            StmtKind::FnDef { name, params, body, .. } => {
                check_binding_name(name, stmt.line, map, out);
                for param in params {
                    check_binding_name(&param.name, stmt.line, map, out);
                    if let Some(default) = &param.default {
                        lint_expr(default, map, out);
                    }
                }
                if body.is_empty() {
                    out.push(Diagnostic::warning(
                        Some(EMPTY_BLOCK_CODE),
                        map.span_at(stmt.line, 1),
                        format!("function '{}' has an empty body", name),
                    ));
                }
                lint_block(body, map, out);
            }
            StmtKind::EnumDecl { name, .. } => check_binding_name(name, stmt.line, map, out),
            StmtKind::RecordDecl { name, .. } => check_binding_name(name, stmt.line, map, out),
            StmtKind::Try { try_body, catch_binding, catch_body, finally_body } => {
                if let Some(name) = catch_binding {
                    check_binding_name(name, stmt.line, map, out);
                }
                lint_block(try_body, map, out);
                if let Some(body) = catch_body {
                    lint_block(body, map, out);
                }
                if let Some(body) = finally_body {
                    lint_block(body, map, out);
                }
            }
            StmtKind::Throw(expr) => lint_expr(expr, map, out),
            StmtKind::Return(expr) => {
                if let Some(expr) = expr {
                    lint_expr(expr, map, out);
                }
            }
            StmtKind::Break | StmtKind::Continue => {}
        }
    }
}

fn lint_expr(expr: &Expr, map: &SourceMap<'_>, out: &mut Vec<Diagnostic>) {
    match &expr.kind {
        ExprKind::List(items) => {
            for item in items {
                lint_expr(item, map, out);
            }
        }
        ExprKind::Map(pairs) => {
            for (key, value) in pairs {
                lint_expr(key, map, out);
                lint_expr(value, map, out);
            }
        }
        ExprKind::Unary(_, operand) => lint_expr(operand, map, out),
        ExprKind::Binary(op, left, right) => {
            if matches!(op, BinaryOp::Eq | BinaryOp::NotEq)
                && (is_fractional_literal(left) || is_fractional_literal(right))
            {
                out.push(Diagnostic::warning(
                    Some(FLOAT_EQUALITY_CODE),
                    map.span_at(expr.line, 1),
                    "equality comparison with a fractional float literal (floats are rarely exactly equal)",
                ));
            }
            lint_expr(left, map, out);
            lint_expr(right, map, out);
        }
        ExprKind::Call(callee, args) => {
            lint_expr(callee, map, out);
            for arg in args {
                lint_expr(&arg.expr, map, out);
            }
        }
        ExprKind::Index(object, index) => {
            lint_expr(object, map, out);
            lint_expr(index, map, out);
        }
        ExprKind::Slice { object, start, stop, step } => {
            lint_expr(object, map, out);
            for part in [start, stop, step].into_iter().flatten() {
                lint_expr(part, map, out);
            }
        }
        ExprKind::Get(object, _) => lint_expr(object, map, out),
        ExprKind::Paren(inner) => lint_expr(inner, map, out),
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            lint_expr(cond, map, out);
            lint_expr(then_expr, map, out);
            lint_expr(else_expr, map, out);
        }
        ExprKind::Construct { head, fields } => {
            lint_expr(head, map, out);
            for (_, value) in fields {
                lint_expr(value, map, out);
            }
        }
        ExprKind::TypeTest { value, .. } => lint_expr(value, map, out),
        ExprKind::Function { name, params, body, .. } => {
            if let Some(name) = name {
                check_binding_name(name, expr.line, map, out);
            }
            for param in params {
                check_binding_name(&param.name, expr.line, map, out);
                if let Some(default) = &param.default {
                    lint_expr(default, map, out);
                }
            }
            if body.is_empty() {
                out.push(Diagnostic::warning(
                    Some(EMPTY_BLOCK_CODE),
                    map.span_at(expr.line, 1),
                    "function has an empty body",
                ));
            }
            lint_block(body, map, out);
        }
        ExprKind::Match { scrutinee, arms } => {
            lint_expr(scrutinee, map, out);
            for arm in arms {
                check_match_pattern(&arm.pattern, expr.line, map, out);
                if let Some(guard) = &arm.guard {
                    lint_expr(guard, map, out);
                }
                match &arm.body {
                    MatchBody::Expr(e) => lint_expr(e, map, out),
                    MatchBody::Block(stmts) => lint_block(stmts, map, out),
                }
            }
        }
        ExprKind::FormattedString(parts) => {
            for part in parts {
                if let FormattedPart::Expr(e) = part {
                    lint_expr(e, map, out);
                }
            }
        }
        ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_)
        | ExprKind::Var(_) => {}
    }
}

fn check_binding_name(name: &str, line: usize, map: &SourceMap<'_>, out: &mut Vec<Diagnostic>) {
    if is_builtin(name) {
        out.push(Diagnostic::warning(
            Some(SHADOWED_BUILTIN_CODE),
            map.span_at(line, 1),
            format!("binding '{}' shadows a builtin", name),
        ));
    }
}

fn check_pattern_names(pattern: &Expr, map: &SourceMap<'_>, out: &mut Vec<Diagnostic>) {
    match &pattern.kind {
        ExprKind::Var(name) => check_binding_name(name, pattern.line, map, out),
        ExprKind::Paren(inner) => check_pattern_names(inner, map, out),
        ExprKind::List(items) => {
            for item in items {
                check_pattern_names(item, map, out);
            }
        }
        _ => {}
    }
}

fn check_match_pattern(pattern: &Pattern, line: usize, map: &SourceMap<'_>, out: &mut Vec<Diagnostic>) {
    match pattern {
        Pattern::Binding(name) => check_binding_name(name, line, map, out),
        Pattern::TypedBinding { name, .. } => check_binding_name(name, line, map, out),
        Pattern::Variant { fields, .. } => {
            for (_, field) in fields {
                check_match_pattern(field, line, map, out);
            }
        }
        Pattern::Wildcard
        | Pattern::NoneLit
        | Pattern::BoolLit(_)
        | Pattern::NumberLit(_)
        | Pattern::StrLit(_)
        | Pattern::BytesLit(_) => {}
    }
}

fn is_fractional_literal(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::NumberLit(Number::Float(f)) => f.is_finite() && f.fract() != 0.0,
        ExprKind::Paren(inner) | ExprKind::Unary(_, inner) => is_fractional_literal(inner),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use levitas_diagnostics::Severity;

    #[test]
    fn syntax_errors_are_errors_with_stable_code() {
        let diagnostics = lint_source("function {\n");
        assert_eq!(diagnostics.len(), 1, "{:?}", diagnostics);
        assert_eq!(diagnostics[0].severity, Severity::Error);
        assert_eq!(diagnostics[0].code, Some(SYNTAX_CODE));
    }

    #[test]
    fn reports_initial_rule_set_with_stable_codes_and_warning_severity() {
        let diagnostics = lint_source("x = 1.5\nif x == 1.5 {\n}\nfunction print() {\n}");
        let codes: Vec<_> = diagnostics.iter().filter_map(|d| d.code).collect();
        assert!(codes.contains(&FLOAT_EQUALITY_CODE), "{:?}", diagnostics);
        assert!(codes.contains(&EMPTY_BLOCK_CODE), "{:?}", diagnostics);
        assert!(codes.contains(&SHADOWED_BUILTIN_CODE), "{:?}", diagnostics);
        assert!(diagnostics.iter().all(|d| d.severity == Severity::Warning), "{:?}", diagnostics);
        assert!(diagnostics.iter().all(|d| d.code.is_some()), "{:?}", diagnostics);
    }

    #[test]
    fn warns_on_empty_loop_and_function_bodies() {
        let source = "while false {\n}\nfor x in range(3) {\n}\nfunction f() {\n}\n";
        let diagnostics = lint_source(source);
        let empty: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == Some(EMPTY_BLOCK_CODE))
            .map(|d| d.message.as_str())
            .collect();
        assert_eq!(
            empty,
            vec![
                "empty while loop body",
                "empty for loop body",
                "function 'f' has an empty body",
            ],
            "{:?}",
            diagnostics
        );
        assert!(lint_source("x = 1\nprint(x)\n").is_empty());
    }

    #[test]
    fn accepts_lexical_closures() {
        let source = "function make() {\n  n = 10\n  return (d) => n + d\n}\nprint(make()(5))";
        assert!(lint_source(source).is_empty());
    }

    #[test]
    fn does_not_report_undefined_names() {
        for source in [
            "print(missing)",
            "print(f\"{missing}\")",
            "x: int = missing\nprint(x is UnknownType)",
        ] {
            let diagnostics = lint_source(source);
            assert!(
                diagnostics.iter().all(|d| d.code != Some("undefined-variable")),
                "{source:?}: {:?}",
                diagnostics
            );
            assert!(diagnostics.is_empty(), "{source:?}: {:?}", diagnostics);
        }
    }

    #[test]
    fn does_not_report_misplaced_control_flow() {
        for source in ["return 1", "break", "continue"] {
            let diagnostics = lint_source(source);
            assert!(
                diagnostics.iter().all(|d| d.code != Some("misplaced-control-flow")),
                "{source:?}: {:?}",
                diagnostics
            );
            assert!(diagnostics.is_empty(), "{source:?}: {:?}", diagnostics);
        }
    }

    #[test]
    fn does_not_report_compile_gate_type_readonly_or_exhaustiveness_errors() {
        for source in [
            "x: int = \"nope\"",
            "function outer() -> none { xs = [1]\n function inner() -> none { xs.append(2) } }",
            "function f() -> none { s = \"abc\"\n s[0] = \"x\" }",
            "enum E { A, B }\nfunction f(e: E) -> int { return match e { E.A => 1 } }",
            "function f(b: bool) -> int { return match b { true => 1 } }",
            "function f() -> int { return x }",
            "import a\nimport a\nprint(1)",
        ] {
            let diagnostics = lint_source(source);
            assert!(
                diagnostics.iter().all(|d| d.severity != Severity::Error),
                "{source:?}: {:?}",
                diagnostics
            );
        }
    }

    #[test]
    fn accepts_async_syntax_and_checks_await_operands() {
        assert!(lint_source("async function f(a) { return await a }\nprint(f)").is_empty());
        assert!(lint_source("await print(1)").is_empty());
        let diagnostics = lint_source("async function f() { return await missing }");
        assert!(diagnostics.is_empty(), "{:?}", diagnostics);
        let diagnostics = lint_source("function f() { return await t }");
        assert!(diagnostics.iter().any(|d| d.code == Some(SYNTAX_CODE)), "{:?}", diagnostics);
    }

    #[test]
    fn clean_source_has_no_diagnostics() {
        assert!(lint_source("x = 1\nprint(x)\n").is_empty());
    }

    #[test]
    fn lints_interpolation_expressions() {
        let diagnostics = lint_source("x = 1.5\nprint(f\"{x == 1.5}\")");
        assert!(diagnostics.iter().any(|d| d.code == Some(FLOAT_EQUALITY_CODE)), "{:?}", diagnostics);
    }

    #[test]
    fn detects_parenthesized_fractional_equality() {
        let diagnostics = lint_source("x = 1.5\nprint(x == (1.5))");
        assert!(diagnostics.iter().any(|d| d.code == Some(FLOAT_EQUALITY_CODE)), "{:?}", diagnostics);
    }

    #[test]
    fn accepts_typed_syntax_and_checks_style_rules() {
        let source = "record Point { x: int, y: int }\nenum Shape { Circle { radius: float }, Empty }\nfunction area(shape: Shape) -> float {\n  size: int = 1\n  return match shape {\n    Shape.Circle { radius } => radius\n    Shape.Empty => 0.0\n  }\n}\np: Point? = Point { x: 1, y: 2 }\nprint(area(Shape.Circle { radius: 2.0 }), p is Point)\n";
        let diagnostics = lint_source(source);
        assert!(diagnostics.is_empty(), "{:?}", diagnostics);

        let diagnostics = lint_source("x: int = missing\nprint(x is UnknownType)\nfunction print() {\n}\n");
        let codes: Vec<_> = diagnostics.iter().filter_map(|d| d.code).collect();
        assert!(codes.contains(&SHADOWED_BUILTIN_CODE), "{:?}", diagnostics);
        assert!(codes.contains(&EMPTY_BLOCK_CODE), "{:?}", diagnostics);
        assert!(diagnostics.iter().all(|d| d.code != Some("undefined-variable")), "{:?}", diagnostics);
    }

    #[test]
    fn checks_match_and_catch_bindings_for_shadowed_builtins() {
        let diagnostics = lint_source("function f(xs: list<int>) -> int {\n  try { return match xs { v: int => v } } catch print { return 0 }\n}\n");
        let shadowed: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == Some(SHADOWED_BUILTIN_CODE))
            .map(|d| d.message.as_str())
            .collect();
        assert!(shadowed.iter().any(|m| m.contains("'print'")), "{:?}", diagnostics);
    }
}
