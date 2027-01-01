use super::*;
use crate::lexer;

fn parse_source(source: &str) -> Result<Vec<Stmt>, String> {
    let tokens = lexer::lex(source).expect("lex");
    parse(tokens).map_err(|e| e.to_string())
}

fn err_of(source: &str) -> String {
    parse_source(source).expect_err("expected parse error")
}

#[test]
fn stray_elif_is_a_parse_error() {
    assert_eq!(err_of("elif true {\n  print(\"x\")\n}"), "1:1: expected expression, found 'elif'");
    assert_eq!(
        err_of("if true {\n  elif true {\n    print(\"x\")\n  }\n}"),
        "2:3: expected expression, found 'elif'"
    );
}

#[test]
fn elif_cannot_be_used_as_an_identifier() {
    assert_eq!(err_of("elif = 1"), "1:1: expected expression, found 'elif'");
    assert_eq!(err_of("x = elif"), "1:5: expected expression, found 'elif'");
    assert_eq!(
        err_of("function f(elif) {\n  return 1\n}"),
        "1:16: expected parameter name, found 'elif'"
    );
    assert_eq!(
        err_of("function elif() {\n  return 1\n}"),
        "1:10: expected '(', found 'elif'"
    );
    assert_eq!(
        err_of("for elif in [1] {\n  print(\"x\")\n}"),
        "1:10: expected loop variable after 'for', found 'elif'"
    );
    assert_eq!(
        err_of("m = {\"a\": 1}\nprint(m.elif)"),
        "2:13: expected name after '.', found 'elif'"
    );
}

#[test]
fn elif_after_else_and_else_elif_are_rejected() {
    assert_eq!(
        err_of("if true {\n  print(\"a\")\n} else elif true {\n  print(\"b\")\n}"),
        "3:8: expected '{', found 'elif'"
    );
    assert_eq!(
        err_of("y = if false { 1 } else elif false { 2 }"),
        "1:25: expected '{', found 'elif'"
    );
    assert_eq!(
        err_of("if true {\n  print(\"a\")\n} else {\n  print(\"b\")\n} elif true {\n  print(\"c\")\n}"),
        "5:3: expected expression, found 'elif'"
    );
}

#[test]
fn if_expression_branch_is_exactly_one_expression() {
    assert_eq!(
        err_of("y = if true { 1; 2 } else { 3 }"),
        "1:16: expected '}', found Semi"
    );
    assert_eq!(
        err_of("y = if true { z = 1 } else { 3 }"),
        "1:17: expected '}', found Assign"
    );
    assert_eq!(
        err_of("y = if true { } else { 2 }"),
        "1:15: expected expression, found RBrace"
    );
}

#[test]
fn elif_requires_a_block_or_braced_expression() {
    assert_eq!(
        err_of("if true {\n  print(\"a\")\n} elif true print(\"b\")"),
        "3:13: expected '{', found identifier 'print'"
    );
    assert_eq!(
        err_of("y = if false { 1 } elif true 2"),
        "1:30: expected '{', found number '2'"
    );
}

#[test]
fn return_does_not_take_elif_as_a_value() {
    // `can_start_expr` excludes `elif`, so `return elif` leaves a stray
    // `elif` which is then a parse error in statement position.
    assert_eq!(
        err_of("function f() {\n  return elif\n}"),
        "2:10: expected expression, found 'elif'"
    );
}

#[test]
fn elif_statement_desugars_to_nested_if() {
    let stmts = parse_source(
        "if a {\n  x = 1\n} elif b {\n  x = 2\n} else {\n  x = 3\n}",
    )
    .expect("parse");
    assert_eq!(stmts.len(), 1);
    let StmtKind::If { cond, else_body, .. } = &stmts[0].kind else { panic!("expected if statement") };
    assert!(matches!(&cond.kind, ExprKind::Var(name) if name == "a"));
    assert_eq!(else_body.len(), 1);
    assert_eq!(else_body[0].line, 3);
    let StmtKind::If { cond, else_body, .. } = &else_body[0].kind else { panic!("expected nested if for elif") };
    assert!(matches!(&cond.kind, ExprKind::Var(name) if name == "b"));
    assert_eq!(else_body.len(), 1);
    let StmtKind::Assign { target, .. } = &else_body[0].kind else { panic!("expected else assignment") };
    assert!(matches!(&target.kind, ExprKind::Var(name) if name == "x"));
    assert_eq!(stmts[0].line, 1);
    assert_eq!(else_body[0].line, 6);
}

#[test]
fn mixed_elif_and_else_if_share_the_nested_shape() {
    let via_elif = parse_source("if a {\n} elif b {\n} else if c {\n} elif d {\n} else {\n}").expect("parse");
    let via_else_if = parse_source("if a {\n} else if b {\n} else if c {\n} else if d {\n} else {\n}").expect("parse");
    assert_eq!(format!("{:?}", via_elif), format!("{:?}", via_else_if));
}

#[test]
fn elif_expression_desugars_to_nested_if_expr() {
    let stmts = parse_source("y = if a { 1 } elif b { 2 } else { 3 }").expect("parse");
    let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!("expected assignment") };
    let ExprKind::IfExpr { else_expr, .. } = &value.kind else { panic!("expected if expression") };
    let ExprKind::IfExpr { cond, else_expr, .. } = &else_expr.kind else { panic!("expected nested if expression for elif") };
    assert!(matches!(&cond.kind, ExprKind::Var(name) if name == "b"));
    assert!(matches!(&else_expr.kind, ExprKind::NumberLit(n) if *n == levitas_core::Number::Int(3)));
}

#[test]
fn newline_before_elif_and_else_parses() {
    parse_source("if a {\n}\nelif b {\n}\nelse {\n}").expect("statement chain across lines");
    parse_source("y = if a { 1 }\nelif b { 2 }\nelse { 3 }").expect("expression chain across lines");
}

use crate::lexer::lex;

const CHAINED_MSG: &str =
    "comparison operators cannot be chained; use parentheses to group comparisons";

fn parse_first_expr(source: &str) -> Expr {
    let tokens = lex(source).expect("lexing should succeed");
    let stmts = match parse(tokens) {
        Ok(stmts) => stmts,
        Err(e) => panic!("expected successful parse of {:?}, got {}:{}: {}", source, e.line, e.col, e.msg),
    };
    match &stmts[0].kind {
        StmtKind::Expr(expr) => expr.clone(),
        _ => panic!("expected expression statement for {:?}", source),
    }
}

fn parse_err(source: &str) -> ParseError {
    let tokens = lex(source).expect("lexing should succeed");
    match parse(tokens) {
        Ok(_) => panic!("expected parse error for {:?}", source),
        Err(e) => e,
    }
}

fn as_binary(expr: &Expr) -> (BinaryOp, &Expr, &Expr) {
    match &expr.kind {
        ExprKind::Binary(op, left, right) => (*op, left, right),
        // Grouping parens are recorded in the AST (SPEC 7.1) but are
        // transparent for precedence/shape assertions here.
        ExprKind::Paren(inner) => as_binary(inner),
        _ => panic!("expected binary expression"),
    }
}

fn as_not(expr: &Expr) -> &Expr {
    match &expr.kind {
        ExprKind::Unary(UnaryOp::Not, operand) => operand,
        ExprKind::Paren(inner) => as_not(inner),
        _ => panic!("expected not expression"),
    }
}

fn as_var(expr: &Expr) -> &str {
    match &expr.kind {
        ExprKind::Var(name) => name,
        ExprKind::Paren(inner) => as_var(inner),
        _ => panic!("expected variable expression"),
    }
}

#[test]
fn chained_comparisons_are_parse_errors() {
    let cases: &[(&str, usize, usize)] = &[
        ("1 < 2 < 3", 1, 7),
        ("a == b == c", 1, 8),
        ("a < b == c", 1, 7),
        ("a == b < c", 1, 8),
        ("x in ys in zs", 1, 9),
        ("a != b != c", 1, 8),
        ("a <= b >= c", 1, 8),
        ("a > b < c", 1, 7),
        ("a >= b <= c", 1, 8),
        ("a in b == c", 1, 8),
        ("a == b in c", 1, 8),
        ("1 < 2 <= 3", 1, 7),
        ("a == b == c == d", 1, 8),
        ("1 + 2 < 3 + 4 < 5", 1, 15),
        ("not a == b == c", 1, 12),
        ("a == b == c and d", 1, 8),
        ("a and b == c == d", 1, 14),
        ("a == b or c == d == e", 1, 18),
        ("not (a == b) == c == d", 1, 19),
        ("(a == b == c)", 1, 9),
        ("[a == b == c]", 1, 9),
        ("x = a == b == c", 1, 12),
        ("if a == b == c { d }", 1, 11),
    ];
    for &(source, line, col) in cases {
        let err = parse_err(source);
        assert_eq!(err.msg, CHAINED_MSG, "source: {:?}", source);
        assert_eq!((err.line, err.col), (line, col), "source: {:?}", source);
        assert!(!err.is_eof, "source: {:?}", source);
        assert_eq!(
            err.to_string(),
            format!("{}:{}: {}", line, col, CHAINED_MSG),
            "source: {:?}",
            source
        );
    }
}

#[test]
fn chained_comparison_error_points_at_second_operator_on_later_line() {
    let err = parse_err("a == b\n  == c");
    assert_eq!(err.msg, CHAINED_MSG);
    assert_eq!((err.line, err.col), (2, 3));
    assert!(!err.is_eof);
}

#[test]
fn single_comparison_operators_still_parse() {
    let cases: &[(&str, BinaryOp)] = &[
        ("a == b", BinaryOp::Eq),
        ("a != b", BinaryOp::NotEq),
        ("a < b", BinaryOp::Lt),
        ("a <= b", BinaryOp::LtEq),
        ("a > b", BinaryOp::Gt),
        ("a >= b", BinaryOp::GtEq),
        ("x in ys", BinaryOp::In),
    ];
    for &(source, expected_op) in cases {
        let expr = parse_first_expr(source);
        let (op, left, right) = as_binary(&expr);
        assert_eq!(op, expected_op, "source: {:?}", source);
        assert!(matches!(left.kind, ExprKind::Var(_)), "source: {:?}", source);
        assert!(matches!(right.kind, ExprKind::Var(_)), "source: {:?}", source);
    }
}

#[test]
fn parenthesized_comparisons_remain_valid_and_group() {
    let expr = parse_first_expr("(1 < 2) == true");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Eq);
    let (left_op, _, _) = as_binary(left);
    assert_eq!(left_op, BinaryOp::Lt);
    assert!(matches!(right.kind, ExprKind::BoolLit(true)));

    let expr = parse_first_expr("(a == b) == c");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Eq);
    let (left_op, ll, lr) = as_binary(left);
    assert_eq!(left_op, BinaryOp::Eq);
    assert_eq!(as_var(ll), "a");
    assert_eq!(as_var(lr), "b");
    assert_eq!(as_var(right), "c");

    let expr = parse_first_expr("not (a == b) == c");
    let operand = as_not(&expr);
    let (op, left, right) = as_binary(operand);
    assert_eq!(op, BinaryOp::Eq);
    let (left_op, _, _) = as_binary(left);
    assert_eq!(left_op, BinaryOp::Eq);
    assert_eq!(as_var(right), "c");

    let expr = parse_first_expr("((a == b)) == c");
    let (op, left, _) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Eq);
    let (left_op, _, _) = as_binary(left);
    assert_eq!(left_op, BinaryOp::Eq);

    let expr = parse_first_expr("(a < b) == (c < d)");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Eq);
    assert_eq!(as_binary(left).0, BinaryOp::Lt);
    assert_eq!(as_binary(right).0, BinaryOp::Lt);

    let expr = parse_first_expr("x in ys and z in ws");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::And);
    assert_eq!(as_binary(left).0, BinaryOp::In);
    assert_eq!(as_binary(right).0, BinaryOp::In);
}

#[test]
fn comparison_precedence_relative_to_not_and_or_and_arithmetic() {
    let expr = parse_first_expr("not a == b");
    let operand = as_not(&expr);
    let (op, left, right) = as_binary(operand);
    assert_eq!(op, BinaryOp::Eq);
    assert_eq!(as_var(left), "a");
    assert_eq!(as_var(right), "b");

    let expr = parse_first_expr("not a in b");
    let (op, _, _) = as_binary(as_not(&expr));
    assert_eq!(op, BinaryOp::In);

    let expr = parse_first_expr("a == b and c");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::And);
    assert_eq!(as_binary(left).0, BinaryOp::Eq);
    assert_eq!(as_var(right), "c");

    let expr = parse_first_expr("a and b == c");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::And);
    assert_eq!(as_var(left), "a");
    assert_eq!(as_binary(right).0, BinaryOp::Eq);

    let expr = parse_first_expr("a or b == c and not d < e");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Or);
    assert_eq!(as_var(left), "a");
    let (and_op, and_left, and_right) = as_binary(right);
    assert_eq!(and_op, BinaryOp::And);
    assert_eq!(as_binary(and_left).0, BinaryOp::Eq);
    let (not_operand_op, _, _) = as_binary(as_not(and_right));
    assert_eq!(not_operand_op, BinaryOp::Lt);

    let expr = parse_first_expr("a + b == c * d");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Eq);
    assert_eq!(as_binary(left).0, BinaryOp::Add);
    assert_eq!(as_binary(right).0, BinaryOp::Mul);

    let expr = parse_first_expr("a < b + 1");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Lt);
    assert_eq!(as_var(left), "a");
    assert_eq!(as_binary(right).0, BinaryOp::Add);

    let expr = parse_first_expr("1 + 2 < 3 + 4");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Lt);
    assert_eq!(as_binary(left).0, BinaryOp::Add);
    assert_eq!(as_binary(right).0, BinaryOp::Add);
}

#[test]
fn arithmetic_precedence_and_associativity_unchanged() {
    let expr = parse_first_expr("a - b - c");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Sub);
    assert_eq!(as_binary(left).0, BinaryOp::Sub);
    assert_eq!(as_var(right), "c");

    let expr = parse_first_expr("a + b * c");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Add);
    assert_eq!(as_var(left), "a");
    assert_eq!(as_binary(right).0, BinaryOp::Mul);

    let expr = parse_first_expr("2 ** 3 ** 2");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Pow);
    assert!(matches!(left.kind, ExprKind::NumberLit(_)));
    assert_eq!(as_binary(right).0, BinaryOp::Pow);
}
fn parse_ok(source: &str) -> Vec<Stmt> {
    let tokens = crate::lexer::lex(source).expect("lex");
    parse(tokens).expect("parse")
}

// Grouping parens are recorded in the AST (SPEC 7.1, non-place
// receivers) but are transparent for shape assertions here.
fn unwrap_paren(expr: &Expr) -> &Expr {
    match &expr.kind {
        ExprKind::Paren(inner) => unwrap_paren(inner),
        _ => expr,
    }
}

fn assign_parts(stmt: &Stmt) -> (AssignOp, &Expr, &Expr) {
    match &stmt.kind {
        StmtKind::Assign { target, op, value } => (*op, unwrap_paren(target), unwrap_paren(value)),
        other => panic!("expected assignment, got {:?}", std::mem::discriminant(other)),
    }
}

fn expr_stmt(stmt: &Stmt) -> &Expr {
    match &stmt.kind {
        StmtKind::Expr(expr) => unwrap_paren(expr),
        other => panic!("expected expression stmt, got {:?}", std::mem::discriminant(other)),
    }
}

fn first_fn_body(stmts: &[Stmt]) -> &[Stmt] {
    match &stmts[0].kind {
        StmtKind::FnDef { body, .. } => body,
        other => panic!("expected fn def, got {:?}", std::mem::discriminant(other)),
    }
}

fn return_value(stmt: &Stmt) -> &Option<Expr> {
    match &stmt.kind {
        StmtKind::Return(value) => value,
        other => panic!("expected return, got {:?}", std::mem::discriminant(other)),
    }
}

#[test]
fn trailing_binary_operators_continue() {
    let cases: &[(&str, BinaryOp)] = &[
        ("+", BinaryOp::Add),
        ("-", BinaryOp::Sub),
        ("*", BinaryOp::Mul),
        ("/", BinaryOp::Div),
        ("%", BinaryOp::Rem),
        ("**", BinaryOp::Pow),
        ("==", BinaryOp::Eq),
        ("!=", BinaryOp::NotEq),
        ("<", BinaryOp::Lt),
        ("<=", BinaryOp::LtEq),
        (">", BinaryOp::Gt),
        (">=", BinaryOp::GtEq),
        ("in", BinaryOp::In),
        ("and", BinaryOp::And),
        ("or", BinaryOp::Or),
    ];
    for (tok, expected) in cases {
        let stmts = parse_ok(&format!("x = 1 {}\n2\n", tok));
        assert_eq!(stmts.len(), 1, "operator {}", tok);
        let value = assign_parts(&stmts[0]).2;
        match &value.kind {
            ExprKind::Binary(op, _, _) => assert_eq!(*op, *expected, "operator {}", tok),
            other => panic!("op {}: expected binary, got {:?}", tok, std::mem::discriminant(other)),
        }
    }
}

#[test]
fn trailing_prefix_assignment_and_arrow_continue() {
    // not
    let stmts = parse_ok("x = not\nfalse\n");
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Unary(UnaryOp::Not, _)));
    // unary minus
    let stmts = parse_ok("x = -\n5\n");
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Unary(UnaryOp::Neg, _)));
    // assignment operators
    let cases: &[(&str, AssignOp)] = &[
        ("=", AssignOp::Set),
        ("+=", AssignOp::Add),
        ("-=", AssignOp::Sub),
        ("*=", AssignOp::Mul),
        ("/=", AssignOp::Div),
        ("%=", AssignOp::Rem),
        ("**=", AssignOp::Pow),
    ];
    for (tok, expected) in cases {
        let stmts = parse_ok(&format!("x = 0\nx {}\n2\n", tok));
        assert_eq!(stmts.len(), 2, "assign op {}", tok);
        assert_eq!(assign_parts(&stmts[1]).0, *expected, "assign op {}", tok);
    }
    // arrow bodies
    for src in ["f = x =>\n x + 1\n", "f = (a, b) =>\n a + b\n"] {
        let stmts = parse_ok(src);
        assert_eq!(stmts.len(), 1, "{}", src);
        assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Function { .. }), "{}", src);
    }
    // dot at end of line
    let stmts = parse_ok("x = s.\nstrip()\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::Call(callee, _) if matches!(&callee.kind, ExprKind::Get(_, name) if name == "strip")));
    // colon at end of line inside a map
    let stmts = parse_ok("x = {\"a\":\n1}\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::Map(pairs) if pairs.len() == 1));
}

#[test]
fn multiline_delimiters_ignore_newlines() {
    // Grouping parens, including a leading operator inside them.
    let stmts = parse_ok("x = (10\n+ 5)\n");
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Binary(BinaryOp::Add, _, _)));
    let stmts = parse_ok("x = (\n\n5\n)\n");
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::NumberLit(levitas_core::Number::Int(5))));
    let stmts = parse_ok("x = (\nnot false)\n");
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Unary(UnaryOp::Not, _)));
    // Inside parens a call postfix on the next line still continues.
    let stmts = parse_ok("x = (f\n(1))\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::Call(_, args) if args.len() == 1));
    // Empty delimiters spread over lines.
    for src in ["x = f(\n)\n", "x = [\n]\n", "x = {\n}\n"] {
        assert_eq!(parse_ok(src).len(), 1, "{}", src);
    }
    // List literal, trailing comma, and leading operator inside brackets.
    let stmts = parse_ok("x = [\n1,\n2,\n]\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::List(items) if items.len() == 2));
    let stmts = parse_ok("x = [10\n+ 5]\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::List(items) if matches!(&items[0].kind, ExprKind::Binary(BinaryOp::Add, _, _))));
    // Call arguments across lines, comma starting a line, blank lines.
    let stmts = parse_ok("x = f(\n1,\n\n2\n, 3)\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::Call(_, args) if args.len() == 3));
    // Index and slice.
    let stmts = parse_ok("x = a[\n0\n+ 1\n]\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::Index(_, idx) if matches!(&idx.kind, ExprKind::Binary(BinaryOp::Add, _, _))));
    let stmts = parse_ok("x = a[1:\n2]\n");
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Slice { .. }));
    // Map literal: colon on its own line and trailing comma.
    let stmts = parse_ok("x = {\n\"a\"\n:\n1,\n\"b\": 2,\n}\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::Map(pairs) if pairs.len() == 2));
    // Parameter list across lines with trailing comma.
    let stmts = parse_ok("function f(\na,\nb,\n) { return a }\n");
    match &stmts[0].kind {
        StmtKind::FnDef { params, .. } => assert_eq!(params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["a", "b"]),
        other => panic!("expected fn def, got {:?}", std::mem::discriminant(other)),
    }
}

#[test]
fn fluent_chains_continue_and_dot5_starts_new_statement() {
    let stmts = parse_ok("x = s\n.strip()\n.lower()\n");
    assert_eq!(stmts.len(), 1);
    let value = assign_parts(&stmts[0]).2;
    assert!(matches!(&value.kind, ExprKind::Call(callee, args) if args.is_empty() && matches!(&callee.kind, ExprKind::Get(_, name) if name == "lower")), "{:?}", value.kind);
    // Fluent dots also continue a call result.
    let stmts = parse_ok("x = f()\n.g()\n");
    assert_eq!(stmts.len(), 1);
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::Call(callee, _) if matches!(&callee.kind, ExprKind::Get(_, name) if name == "g")));
    // A bare .5 is a number literal starting a new statement, not a fluent Get.
    let stmts = parse_ok("x = 1\n.5\ny = 2\n");
    assert_eq!(stmts.len(), 3);
    assert!(matches!(expr_stmt(&stmts[1]).kind, ExprKind::NumberLit(levitas_core::Number::Float(0.5))));
}

#[test]
fn else_and_block_brace_may_be_on_next_line() {
    let stmts = parse_ok("if false { print(1) }\nelse { print(2) }\n");
    match &stmts[0].kind {
        StmtKind::If { else_body, .. } => assert_eq!(else_body.len(), 1),
        other => panic!("expected if, got {:?}", std::mem::discriminant(other)),
    }
    let stmts = parse_ok("if false { print(1) }\nelse if true { print(2) }\nelse { print(3) }\n");
    match &stmts[0].kind {
        StmtKind::If { else_body, .. } => assert!(matches!(else_body[0].kind, StmtKind::If { .. })),
        other => panic!("expected if, got {:?}", std::mem::discriminant(other)),
    }
    for src in [
        "if false { print(1) } else\n{ print(2) }\n",
        "if true\n{ print(1) }\n",
        "while false\n{ print(1) }\n",
        "for x in [1]\n{ print(x) }\n",
        "for x\nin [1] { print(x) }\n",
        "for x in\n[1] { print(x) }\n",
        "function f()\n{ return 1 }\n",
        "f = function()\n{ return 1 }\n",
    ] {
        let stmts = parse_ok(src);
        assert_eq!(stmts.len(), 1, "{}", src);
    }
    // if-expression else on the next line
    let stmts = parse_ok("x = if true { 1 }\nelse { 2 }\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::IfExpr { else_expr, .. } if matches!(else_expr.kind, ExprKind::NumberLit(levitas_core::Number::Int(2)))));
}

#[test]
fn no_implicit_postfix_continuation_across_lines() {
    // a then (b) is two statements, not a call.
    let stmts = parse_ok("callee\n(other)\n");
    assert_eq!(stmts.len(), 2);
    assert!(matches!(expr_stmt(&stmts[0]).kind, ExprKind::Var(ref name) if name == "callee"));
    assert!(matches!(expr_stmt(&stmts[1]).kind, ExprKind::Var(ref name) if name == "other"));
    // f() then [0] is two statements, not indexing.
    let stmts = parse_ok("f()\n[0]\n");
    assert_eq!(stmts.len(), 2);
    assert!(matches!(expr_stmt(&stmts[0]).kind, ExprKind::Call(_, _)));
    assert!(matches!(&expr_stmt(&stmts[1]).kind, ExprKind::List(items) if items.len() == 1));
    // x = y then [a] = pair is a plain assignment, then a destructuring one.
    let stmts = parse_ok("x = y\n[a, b] = pair\n");
    assert_eq!(stmts.len(), 2);
    assert!(matches!(assign_parts(&stmts[0]).1.kind, ExprKind::Var(ref name) if name == "x"));
    assert!(matches!(&assign_parts(&stmts[1]).1.kind, ExprKind::List(items) if items.len() == 2));
}

#[test]
fn leading_operators_do_not_continue() {
    let err = parse_err("a\n+ b\n");
    assert_eq!(err.to_string(), "2:1: expected expression, found Plus");
    assert!(!err.is_eof);
    let err = parse_err("a\nand b\n");
    assert_eq!(err.to_string(), "2:1: expected expression, found 'and'");
    let err = parse_err("a\nin b\n");
    assert_eq!(err.to_string(), "2:1: expected expression, found 'in'");
    let err = parse_err("2\n** 3\n");
    assert_eq!(err.to_string(), "2:1: expected expression, found StarStar");
    // An assignment operator at the start of a line is not an assignment.
    let err = parse_err("x\n= 5\n");
    assert_eq!(err.to_string(), "2:1: expected expression, found Assign");
    // a newline -b is two statements; the second is unary negation.
    let stmts = parse_ok("a\n- b\n");
    assert_eq!(stmts.len(), 2);
    assert!(matches!(expr_stmt(&stmts[1]).kind, ExprKind::Unary(UnaryOp::Neg, ref operand) if matches!(operand.kind, ExprKind::Var(ref name) if name == "b")));
}

#[test]
fn return_value_rule_same_line_only() {
    // Same line: a value.
    let stmts = parse_ok("function f() { return 5 }\n");
    assert!(matches!(return_value(&first_fn_body(&stmts)[0]), Some(_)));
    // Next line: no value; the following expression is its own statement.
    let stmts = parse_ok("function f() {\n return\n 5\n}\n");
    let body = first_fn_body(&stmts);
    assert_eq!(body.len(), 2);
    assert!(return_value(&body[0]).is_none());
    assert!(matches!(expr_stmt(&body[1]).kind, ExprKind::NumberLit(levitas_core::Number::Int(5))));
    // Blank lines after return still mean no value.
    let stmts = parse_ok("function f() {\n return\n\n 5\n}\n");
    assert!(return_value(&first_fn_body(&stmts)[0]).is_none());
    // Allowed value starts on the same line.
    let values = [
        "5", "\"s\"", "true", "none", "[1]", "{\"a\": 1}", "(5)", ".5", "-5",
        "not false", "if true { 1 } else { 2 }", "function() { return 1 }", "x => x", "(a) => a",
    ];
    for value in values {
        let stmts = parse_ok(&format!("function f() {{ return {} }}\n", value));
        assert!(return_value(&first_fn_body(&stmts)[0]).is_some(), "return {}", value);
    }
    // Forbidden starts on the same line leave a bare return.
    let stmts = parse_ok("function f() { return while true { break } }\n");
    let body = first_fn_body(&stmts);
    assert!(return_value(&body[0]).is_none());
    assert!(matches!(body[1].kind, StmtKind::While { .. }));
    let stmts = parse_ok("function f() { return for x in [1] { print(x) } }\n");
    let body = first_fn_body(&stmts);
    assert!(return_value(&body[0]).is_none());
    assert!(matches!(body[1].kind, StmtKind::For { .. }));
    let stmts = parse_ok("function f() { return return 5 }\n");
    let body = first_fn_body(&stmts);
    assert!(return_value(&body[0]).is_none());
    assert!(matches!(return_value(&body[1]), Some(_)));
    for (kw, kind) in [("break", "break"), ("continue", "continue")] {
        let stmts = parse_ok(&format!("function f() {{ while true {{ return {} }} }}\n", kw));
        let body = first_fn_body(&stmts);
        let inner = match &body[0].kind {
            StmtKind::While { body, .. } => body,
            other => panic!("expected while, got {:?}", std::mem::discriminant(other)),
        };
        assert!(return_value(&inner[0]).is_none(), "return {}", kw);
        assert_eq!(format!("{:?}", inner[1].kind), if kind == "break" { "Break" } else { "Continue" });
    }
    // '}' and ';' and EOF start no value.
    let stmts = parse_ok("function f() { return }\n");
    assert!(return_value(&first_fn_body(&stmts)[0]).is_none());
    let stmts = parse_ok("function f() { return; }\n");
    assert!(return_value(&first_fn_body(&stmts)[0]).is_none());
    let stmts = parse_ok("return");
    assert!(return_value(&stmts[0]).is_none());
    // A leading '+' on the return line is a parse error, not a value.
    let err = parse_err("function f() { return +5 }\n");
    assert_eq!(err.msg, "expected expression, found Plus");
    // 'else' cannot start a return value.
    assert!(parse_err("function f() { if true { return else { print(1) } } }\n").msg.contains("found 'else'"));
}

#[test]
fn semicolons_and_blank_lines_are_separators() {
    let stmts = parse_ok("x = 1; y = 2;;\n;;\nz = 3;\n");
    assert_eq!(stmts.len(), 3);
    let stmts = parse_ok("\n\nx = 1\n\n\n\ny = 2\n\n");
    assert_eq!(stmts.len(), 2);
    let stmts = parse_ok("function f() { x = 1; return x; }\n");
    assert_eq!(first_fn_body(&stmts).len(), 2);
}

#[test]
fn block_comment_newlines_do_not_terminate_but_real_ones_do() {
    // Binary operator after a multi-line (nested) block comment still continues.
    let stmts = parse_ok("x = 1 /* outer /* inner\nstill */ comment */ + 2\n");
    assert_eq!(stmts.len(), 1);
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Binary(BinaryOp::Add, _, _)));
    // A real newline after the comment makes the '+' a leading operator.
    let err = parse_err("x = 1 /* c\n*/\n+ 2\n");
    assert_eq!(err.to_string(), "3:1: expected expression, found Plus");
    // Line comment: trailing operator continues, leading operator errors.
    let stmts = parse_ok("x = 1 + // c\n2\n");
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Binary(BinaryOp::Add, _, _)));
    let err = parse_err("x = 1 // c\n+ 2\n");
    assert_eq!(err.to_string(), "2:1: expected expression, found Plus");
    // Block-comment newline before a return value does not split it off.
    let stmts = parse_ok("function f() {\n return /* c\n*/ 5\n}\n");
    assert!(matches!(return_value(&first_fn_body(&stmts)[0]), Some(_)));
}

#[test]
fn block_bodies_still_separate_statements_inside_parens() {
    // The function body inside the call parens is a statement context:
    // "a = 5" and "(a)" are two statements there.
    let stmts = parse_ok("x = apply(function() {\n a = 5\n (a)\n return a\n})\n");
    assert_eq!(stmts.len(), 1);
    let value = assign_parts(&stmts[0]).2;
    let args = match &value.kind {
        ExprKind::Call(_, args) => args,
        other => panic!("expected call, got {:?}", std::mem::discriminant(other)),
    };
    let body = match &args[0].expr.kind {
        ExprKind::Function { body, .. } => body,
        other => panic!("expected function, got {:?}", std::mem::discriminant(other)),
    };
    assert_eq!(body.len(), 3);
    assert!(matches!(body[0].kind, StmtKind::Assign { .. }));
    assert!(matches!(expr_stmt(&body[1]).kind, ExprKind::Var(ref name) if name == "a"));
    assert!(matches!(body[2].kind, StmtKind::Return(Some(_))));
}

#[test]
fn if_expression_line_breaks() {
    let stmts = parse_ok("x = if true {\n 10\n}\nelse {\n 20\n}\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::IfExpr { then_expr, else_expr, .. }
        if matches!(then_expr.kind, ExprKind::NumberLit(levitas_core::Number::Int(10)))
        && matches!(else_expr.kind, ExprKind::NumberLit(levitas_core::Number::Int(20)))));
    // Trailing operator inside a branch continues the branch expression.
    let stmts = parse_ok("x = if true { 1 +\n2 } else { 3 }\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::IfExpr { then_expr, .. }
        if matches!(then_expr.kind, ExprKind::Binary(BinaryOp::Add, _, _))));
    // Leading operator inside a branch does not continue it.
    let err = parse_err("x = if true { 1\n+ 2 }\n");
    assert_eq!(err.to_string(), "2:1: expected '}', found Plus");
    // Probing for a missing else must not consume the newline: a leading
    // operator after the whole if-expression still starts a new statement.
    let err = parse_err("x = if true { 1 }\n+ 2\n");
    assert_eq!(err.to_string(), "2:1: expected expression, found Plus");
}

#[test]
fn incomplete_input_errors_are_eof() {
    for src in [
        "x = (1 +",
        "x = [1,",
        "x = 1 +\n",
        "x = 1 + // c\n",
        "if true {\n",
        "s.\n",
        "x =\n",
        "function f(\n",
        "x = {\n",
        "x = f(\n",
        "x = a[\n",
        "f = x =>\n",
        "x = not\n",
    ] {
        let err = parse_err(src);
        assert!(err.is_eof, "source {:?} error {}", src, err);
    }
}

#[test]
fn crlf_and_same_line_behavior_preserved() {
    let stmts = parse_ok("x = 1 +\r\n2\r\ny = 3\r\n- y\r\n");
    assert_eq!(stmts.len(), 3);
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Binary(BinaryOp::Add, _, _)));
    assert!(matches!(expr_stmt(&stmts[2]).kind, ExprKind::Unary(UnaryOp::Neg, _)));
    // Statements on one line without a separator keep parsing as before.
    let stmts = parse_ok("x = 1 y = 2\n");
    assert_eq!(stmts.len(), 2);
}

#[test]
fn elif_and_else_on_new_lines_with_following_statements() {
    let stmts = parse_ok("if a { x = 1 }\nelif b { x = 2 }\nelif c { x = 3 }\nelse { x = 4 }\ny = 5\n");
    assert_eq!(stmts.len(), 2);
    let StmtKind::If { else_body, .. } = &stmts[0].kind else { panic!("expected if statement") };
    let StmtKind::If { else_body, .. } = &else_body[0].kind else { panic!("expected nested if for elif b") };
    let StmtKind::If { else_body, .. } = &else_body[0].kind else { panic!("expected nested if for elif c") };
    assert!(matches!(else_body[0].kind, StmtKind::Assign { .. }));
    assert!(matches!(stmts[1].kind, StmtKind::Assign { .. }));
    let stmts = parse_ok("x = if a { 1 }\nelif b { 2 }\nelse { 3 }\ny = 4\n");
    assert_eq!(stmts.len(), 2);
    assert_eq!(parse_ok("if a { x = 1 }\nelif b\n{ x = 2 }\n").len(), 1);
    assert_eq!(parse_ok("if a { x = 1 }\nelse\nif b { x = 2 }\n").len(), 1);
}

#[test]
fn catch_and_finally_on_new_lines() {
    let stmts = parse_ok("try { x = 1 }\ncatch e { x = 2 }\nfinally { x = 3 }\n");
    assert_eq!(stmts.len(), 1);
    let StmtKind::Try { catch_binding, catch_body, finally_body, .. } = &stmts[0].kind else { panic!("expected try statement") };
    assert_eq!(catch_binding.as_deref(), Some("e"));
    assert!(catch_body.is_some());
    assert!(finally_body.is_some());
    let stmts = parse_ok("try { x = 1 }\nfinally { x = 2 }\n");
    assert!(matches!(&stmts[0].kind, StmtKind::Try { catch_body: None, finally_body: Some(_), .. }));
    assert_eq!(parse_ok("try\n{ x = 1 }\ncatch\n{ x = 2 }\n").len(), 1);
    let err = parse_err("try { x = 1 }\nprint(x)\n");
    assert!(err.msg.contains("expected 'catch' or 'finally' after try block"), "{}", err.msg);
}

#[test]
fn throw_and_try_newline_basics() {
    let stmts = parse_ok("throw\n\"boom\"\n");
    assert!(matches!(&stmts[0].kind, StmtKind::Throw(expr) if matches!(&expr.kind, ExprKind::StrLit(s) if s == "boom")));
    let stmts = parse_ok("throw \"a\" +\n\"b\"\n");
    assert!(matches!(&stmts[0].kind, StmtKind::Throw(expr) if matches!(expr.kind, ExprKind::Binary(BinaryOp::Add, _, _))));
    let stmts = parse_ok("function f() { return try { x = 1 } catch e { x = 2 } }\n");
    let body = first_fn_body(&stmts);
    assert!(return_value(&body[0]).is_none());
    assert!(matches!(body[1].kind, StmtKind::Try { .. }));
}

#[test]
fn chained_comparison_inside_parens_across_lines() {
    let err = parse_err("x = (a == b\n== c)\n");
    assert_eq!(err.to_string(), "2:1: comparison operators cannot be chained; use parentheses to group comparisons");
}
#[test]
fn formatted_strings_with_newline_termination() {
    let stmts = parse_ok("x = f\"hi {name}\"\nprint(x)\n");
    assert_eq!(stmts.len(), 2);
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::FormattedString(_)));
    let stmts = parse_ok("x = f\"a\" +\n\"b\"\n");
    assert_eq!(stmts.len(), 1);
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::Binary(BinaryOp::Add, left, _) if matches!(left.kind, ExprKind::FormattedString(_))));
    let stmts = parse_ok("x = f\" {s} \"\n.strip()\n");
    assert_eq!(stmts.len(), 1);
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::Call(callee, _) if matches!(&callee.kind, ExprKind::Get(obj, name) if name == "strip" && matches!(obj.kind, ExprKind::FormattedString(_)))));
    let stmts = parse_ok("print(\nf\"hi {name}\",\n2)\n");
    assert!(matches!(expr_stmt(&stmts[0]).kind, ExprKind::Call(_, ref args) if args.len() == 2 && matches!(args[0].expr.kind, ExprKind::FormattedString(_))));
    let stmts = parse_ok("x = [\nf\"{1 + 2}\",\n]\n");
    assert!(matches!(&assign_parts(&stmts[0]).2.kind, ExprKind::List(items) if matches!(items[0].kind, ExprKind::FormattedString(_))));
    assert_eq!(parse_ok("x = f\"outer {f'inner {v}'}\"\n").len(), 1);
}

fn await_operand(expr: &Expr) -> &Expr {
    match &expr.kind {
        ExprKind::Unary(UnaryOp::Await, operand) => operand,
        ExprKind::Paren(inner) => await_operand(inner),
        other => panic!("expected await expression, got {:?}", std::mem::discriminant(other)),
    }
}

#[test]
fn async_function_definition_and_expression_forms() {
    let stmts = parse_ok("async function f(a, b = 1) { return await a }\n");
    match &stmts[0].kind {
        StmtKind::FnDef { name, params, is_async, .. } => {
            assert!(is_async);
            assert_eq!(name, "f");
            assert_eq!(params.len(), 2);
            assert!(params[1].default.is_some());
        }
        other => panic!("expected async fn def, got {:?}", std::mem::discriminant(other)),
    }
    // Anonymous and named async function expressions.
    for (src, expected_name) in [
        ("x = async function(a) { return await a }\n", None),
        ("x = async function g(a) { return a }\n", Some("g")),
    ] {
        let stmts = parse_ok(src);
        match &assign_parts(&stmts[0]).2.kind {
            ExprKind::Function { name, is_async, .. } => {
                assert!(is_async, "{src}");
                assert_eq!(name.as_deref(), expected_name, "{src}");
            }
            other => panic!("expected async function expr for {src}, got {:?}", std::mem::discriminant(other)),
        }
    }
    // Statement position without a name is an expression statement.
    let stmts = parse_ok("async function() { return 1 }\n");
    assert!(matches!(expr_stmt(&stmts[0]).kind, ExprKind::Function { is_async: true, name: None, .. }));
    // Sync forms stay sync.
    let stmts = parse_ok("function f() { return 1 }\nx = function() { return 2 }\n");
    assert!(matches!(stmts[0].kind, StmtKind::FnDef { is_async: false, .. }));
    assert!(matches!(assign_parts(&stmts[1]).2.kind, ExprKind::Function { is_async: false, .. }));
}

#[test]
fn async_arrow_forms() {
    let cases: &[(&str, usize)] = &[
        ("f = async x => await x\n", 1),
        ("f = async () => await t\n", 0),
        ("f = async (a, b = 1) => await a\n", 2),
        ("f = async (a, b = 1,) => await a\n", 2),
    ];
    for &(src, expected_params) in cases {
        let stmts = parse_ok(src);
        assert_eq!(stmts.len(), 1, "{src}");
        match &assign_parts(&stmts[0]).2.kind {
            ExprKind::Function { name, params, body, is_async, .. } => {
                assert!(is_async, "{src}");
                assert_eq!(name, &None, "{src}");
                assert_eq!(params.len(), expected_params, "{src}");
                let StmtKind::Return(Some(body_expr)) = &body[0].kind else { panic!("expected desugared arrow return for {src}") };
                assert!(matches!(body_expr.kind, ExprKind::Unary(UnaryOp::Await, _)), "{src}");
            }
            other => panic!("expected async arrow for {src}, got {:?}", std::mem::discriminant(other)),
        }
    }
    // Defaults and required-before-defaulted rules still apply.
    let err = parse_err("f = async (a = 1, b) => a\n");
    assert!(err.msg.contains("required parameter 'b' cannot follow parameter 'a' with a default value"), "{err}");
    let err = parse_err("f = async (a, a) => a\n");
    assert!(err.msg.contains("duplicate parameter 'a'"), "{err}");
    // Async arrow as a call argument and as a statement.
    parse_ok("register(async (a) => await a)\n");
    let stmts = parse_ok("async x => await x\n");
    assert!(matches!(expr_stmt(&stmts[0]).kind, ExprKind::Function { is_async: true, .. }));
    // Sync arrows stay sync.
    let stmts = parse_ok("f = x => x\n");
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Function { is_async: false, .. }));
}

#[test]
fn await_precedence() {
    // '**' binds tighter than 'await' on its left: await (t ** 2).
    let expr = parse_first_expr("await t ** 2");
    let operand = await_operand(&expr);
    let (op, left, right) = as_binary(operand);
    assert_eq!(op, BinaryOp::Pow);
    assert_eq!(as_var(left), "t");
    assert!(matches!(right.kind, ExprKind::NumberLit(_)));
    // Unary binds tighter than '**' on its right: 2 ** (await t).
    let expr = parse_first_expr("2 ** await t");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Pow);
    assert!(matches!(left.kind, ExprKind::NumberLit(_)));
    assert_eq!(as_var(await_operand(right)), "t");
    // 'await' binds tighter than '+' and looser than postfix calls.
    let expr = parse_first_expr("await t + 1");
    let (op, left, _) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Add);
    assert_eq!(as_var(await_operand(left)), "t");
    let expr = parse_first_expr("await t.x()");
    assert!(matches!(await_operand(&expr).kind, ExprKind::Call(_, _)));
    // Nested unary operators compose on either side.
    let expr = parse_first_expr("-await t");
    assert!(matches!(expr.kind, ExprKind::Unary(UnaryOp::Neg, ref operand) if matches!(operand.kind, ExprKind::Unary(UnaryOp::Await, _))));
    let expr = parse_first_expr("await -t");
    assert!(matches!(await_operand(&expr).kind, ExprKind::Unary(UnaryOp::Neg, _)));
    let expr = parse_first_expr("await await t");
    assert!(matches!(await_operand(&expr).kind, ExprKind::Unary(UnaryOp::Await, _)));
}

#[test]
fn trailing_await_continues_to_next_line() {
    let stmts = parse_ok("x = await\nt\n");
    assert_eq!(stmts.len(), 1);
    assert_eq!(as_var(await_operand(assign_parts(&stmts[0]).2)), "t");
    parse_ok("async function f() {\n  x = await\n    t\n  return x\n}\n");
}

#[test]
fn await_is_allowed_at_top_level_and_in_async_callables() {
    parse_ok("await t\n");
    parse_ok("if true {\n  while true {\n    try { x = await t } catch e { y = await t } finally { z = await t }\n    for i in xs { await t }\n    break\n  }\n}\n");
    parse_ok("async function f() {\n  if true {\n    while true {\n      try { return await t } catch e { return await t } finally { x = await t }\n    }\n  }\n  return [await t, {\"k\": await t}, await t + 1, if true { await t } else { none }]\n}\n");
    parse_ok("f = async (a) => await a\n");
    parse_ok("x = f\"{await t}\"\n");
    parse_ok("async function f() { return match t { _ if await t => await t } }\n");
    // An async callable nested in a sync callable may await.
    parse_ok("function f() { return async () => await t }\n");
    parse_ok("function f() { return async function() { return await t } }\n");
    // An async lambda in a parameter default may await in its own body.
    parse_ok("function f(a = async () => await t) { return a }\n");
    // Context is restored after nested callables: top-level await
    // after a sync function, a sync arrow, and an async arrow.
    parse_ok("function f() { return 1 }\nawait t\n");
    parse_ok("f = x => x\nawait t\n");
    parse_ok("f = async x => await x\nawait t\n");
    parse_ok("async function f(a = 1) { return await a }\nawait t\n");
}

#[test]
fn await_in_sync_callables_is_a_parse_error() {
    const SYNC_MSG: &str = "'await' is only allowed inside an async function or at the top level";
    for src in [
        "function f() { return await t }\n",
        "f = x => await x\n",
        "f = () => await t\n",
        "async function f() { return x => await x }\n",
        "async function f() { return function() { return await t } }\n",
        "f = async () => function() { return await t }\n",
        "function f() { while true { try { await t } catch e { } } }\n",
        "function f() { return f\"{await t}\" }\n",
    ] {
        let err = parse_err(src);
        assert_eq!(err.msg, SYNC_MSG, "source: {src:?}");
    }
}

#[test]
fn await_in_parameter_defaults_is_a_parse_error() {
    const DEFAULT_MSG: &str = "'await' is not allowed in parameter default expressions";
    for src in [
        "function f(a = await t) { return a }\n",
        "async function f(a = await t) { return a }\n",
        "x = function(a = await t) { return a }\n",
        "x = async function(a = await t) { return a }\n",
        "f = (a = await t) => a\n",
        "f = async (a = await t) => await a\n",
        "async function f() { return async (a = await t) => a }\n",
        "async function f() { return function(a = await t) { return a } }\n",
        "function f(a = [await t]) { return a }\n",
        "function f(a = g(await t)) { return a }\n",
        "function f(a = (b = await t) => b) { return a }\n",
        "function f(a = async (b = await t) => b) { return a }\n",
    ] {
        let err = parse_err(src);
        assert_eq!(err.msg, DEFAULT_MSG, "source: {src:?}");
    }
}

#[test]
fn await_without_operand_is_a_parse_error() {
    for src in ["x = await", "x = await\n", "await;", "async function f() { return await }\n"] {
        let err = parse_err(src);
        assert!(err.msg.contains("expected expression"), "source: {src:?}, err: {err}");
    }
}

#[test]
fn invalid_async_usage_is_a_parse_error() {
    for src in [
        "x = async",
        "x = async + 1\n",
        "async + 1\n",
        "x = async y\n",
        "x = async (a)\n",
        "async\n",
        "async = 1\n",
    ] {
        let err = parse_err(src);
        assert!(
            err.msg.contains("expected 'function' or a lambda after 'async'"),
            "source: {src:?}, err: {err}"
        );
    }
    // A bare async function header with no parameter list is incomplete.
    let err = parse_err("async function");
    assert!(err.msg.contains("expected '('"), "{err}");
}

#[test]
fn async_and_await_cannot_be_used_as_identifiers() {
    assert!(parse_err("async = 1\n").msg.contains("expected 'function' or a lambda after 'async'"));
    assert!(parse_err("await = 1\n").msg.contains("expected expression"));
    assert!(parse_err("function f(async) { return 1 }\n").msg.contains("expected parameter name, found 'async'"));
    assert!(parse_err("function f(await) { return 1 }\n").msg.contains("expected parameter name, found 'await'"));
    assert!(parse_err("print(m.await)\n").msg.contains("expected name after '.', found 'await'"));
    assert!(parse_err("print(m.async)\n").msg.contains("expected name after '.', found 'async'"));
    assert!(parse_err("f = async => 1\n").msg.contains("expected 'function' or a lambda after 'async'"));
    // Identifiers containing the keywords keep working.
    let stmts = parse_ok("asyncx = 1\nawaitx = 2\nx = asyncx + awaitx\n");
    assert_eq!(stmts.len(), 3);
}
#[test]
fn formatted_string_newline_and_eof_errors() {
    let err = crate::lexer::lex("x = f\"abc\n").unwrap_err();
    assert_eq!(err.msg, "unterminated formatted string (newline in formatted string)");
    assert!(!err.is_eof);
    let err = crate::lexer::lex("x = f\"abc").unwrap_err();
    assert_eq!(err.msg, "unterminated formatted string");
    assert!(err.is_eof);
}

#[test]
fn duplicate_checks_report_first_duplicate() {
    // Enum variants: the first repeated name wins, and a duplicate
    // variant is reported before its fields are examined.
    let err = parse_err("enum E { A, B, B, A }\n");
    assert_eq!(err.msg, "duplicate variant 'B' in enum E");
    let err = parse_err("enum E { A, A { x, x } }\n");
    assert_eq!(err.msg, "duplicate variant 'A' in enum E");
    // Enum variant fields.
    let err = parse_err("enum E { V { x, y, x } }\n");
    assert_eq!(err.msg, "duplicate field 'x' in variant E.V");
    // Record fields report at the duplicate field token.
    let err = parse_err("record R { a, b, a, b }\n");
    assert_eq!(err.msg, "duplicate field 'a' in record R");
    assert_eq!((err.line, err.col), (1, 18));
    // Parameters: a duplicate wins over the required-after-default
    // rule and over parsing the duplicate's default expression.
    let err = parse_err("function f(a, b, b, a) { return b }\n");
    assert_eq!(err.msg, "duplicate parameter 'b'");
    assert_eq!((err.line, err.col), (1, 18));
    let err = parse_err("function f(a = 1, a) { return a }\n");
    assert_eq!(err.msg, "duplicate parameter 'a'");
    let err = parse_err("function f(a, a = ) { return a }\n");
    assert_eq!(err.msg, "duplicate parameter 'a'");
    // Keyword arguments: a duplicate wins over parsing its value.
    let err = parse_err("x = f(a = 1, b = 2, b = 3, a = 4)\n");
    assert_eq!(err.msg, "duplicate keyword argument 'b'");
    assert_eq!((err.line, err.col), (1, 21));
    let err = parse_err("x = f(a = 1, a = )\n");
    assert_eq!(err.msg, "duplicate keyword argument 'a'");
    assert_eq!((err.line, err.col), (1, 14));
    // Pattern fields: a duplicate field wins over a duplicate binding
    // in its subpattern, in both colon and shorthand forms.
    let err = parse_err("match v { E.V { f: x, f: x } => 0 }\n");
    assert_eq!(err.msg, "duplicate field 'f' in pattern");
    let err = parse_err("match v { E.V { f, f } => 0 }\n");
    assert_eq!(err.msg, "duplicate field 'f' in pattern");
    // Pattern bindings: duplicates are caught across fields and
    // across nested patterns sharing the arm's binding scope.
    let err = parse_err("match v { E.V { f: x, g: x } => 0 }\n");
    assert_eq!(err.msg, "duplicate binding 'x' in pattern");
    let err = parse_err("match v { E.V { f: E.W { g: x }, h: x } => 0 }\n");
    assert_eq!(err.msg, "duplicate binding 'x' in pattern");
}

#[test]
fn large_duplicate_scans_parse_all_items() {
    fn sources(n: usize) -> Vec<(&'static str, String)> {
        let names = |prefix: &str| {
            (0..n).map(|i| format!("{prefix}{i}")).collect::<Vec<_>>().join(", ")
        };
        let pairs = |field: &str, value: &dyn Fn(usize) -> String| {
            (0..n).map(|i| format!("{field}{i}: {}", value(i))).collect::<Vec<_>>().join(", ")
        };
        vec![
            ("record fields", format!("record R {{ {} }}\n", names("f"))),
            ("enum variants", format!("enum E {{ {} }}\n", names("V"))),
            ("enum variant fields", format!("enum E {{ V {{ {} }} }}\n", names("f"))),
            ("parameters", format!("function f({}) {{ return 1 }}\n", names("p"))),
            (
                "keyword arguments",
                format!(
                    "x = f({})\n",
                    (0..n).map(|i| format!("k{i} = {i}")).collect::<Vec<_>>().join(", ")
                ),
            ),
            (
                "pattern fields and bindings",
                format!("match v {{ E.V {{ {} }} => 0 }}\n", pairs("f", &|i| format!("b{i}"))),
            ),
        ]
    }
    let large_n = 8_000;
    let large = sources(large_n);
    // The large parses keep every item, in source order.
    for (label, src) in large.iter() {
        let stmts = parse_source(src).expect("parse large source");
        let last = large_n - 1;
        match *label {
            "record fields" => match &stmts[0].kind {
                StmtKind::RecordDecl { fields, .. } => {
                    assert_eq!(fields.len(), large_n);
                    assert_eq!(fields[0].name, "f0");
                    assert_eq!(fields[last].name, format!("f{last}"));
                }
                other => panic!("expected record decl, got {:?}", std::mem::discriminant(other)),
            },
            "enum variants" => match &stmts[0].kind {
                StmtKind::EnumDecl { variants, .. } => {
                    assert_eq!(variants.len(), large_n);
                    assert_eq!(variants[0].name, "V0");
                    assert_eq!(variants[last].name, format!("V{last}"));
                }
                other => panic!("expected enum decl, got {:?}", std::mem::discriminant(other)),
            },
            "enum variant fields" => match &stmts[0].kind {
                StmtKind::EnumDecl { variants, .. } => {
                    assert_eq!(variants.len(), 1);
                    assert_eq!(variants[0].fields.len(), large_n);
                    assert_eq!(variants[0].fields[0].name, "f0");
                    assert_eq!(variants[0].fields[last].name, format!("f{last}"));
                }
                other => panic!("expected enum decl, got {:?}", std::mem::discriminant(other)),
            },
            "parameters" => match &stmts[0].kind {
                StmtKind::FnDef { params, .. } => {
                    assert_eq!(params.len(), large_n);
                    assert_eq!(params[0].name, "p0");
                    assert_eq!(params[last].name, format!("p{last}"));
                }
                other => panic!("expected fn def, got {:?}", std::mem::discriminant(other)),
            },
            "keyword arguments" => match &stmts[0].kind {
                StmtKind::Assign { value, .. } => match &value.kind {
                    ExprKind::Call(_, args) => {
                        assert_eq!(args.len(), large_n);
                        assert_eq!(args[0].keyword.as_deref(), Some("k0"));
                        assert_eq!(args[last].keyword.as_deref(), Some(format!("k{last}").as_str()));
                    }
                    other => panic!("expected call, got {:?}", std::mem::discriminant(other)),
                },
                other => panic!("expected assignment, got {:?}", std::mem::discriminant(other)),
            },
            "pattern fields and bindings" => match &stmts[0].kind {
                StmtKind::Expr(expr) => match &expr.kind {
                    ExprKind::Match { arms, .. } => match &arms[0].pattern {
                        Pattern::Variant { fields, .. } => {
                            assert_eq!(fields.len(), large_n);
                            assert_eq!(fields[0].0, "f0");
                            assert_eq!(fields[last].0, format!("f{last}"));
                            assert!(matches!(&fields[0].1, Pattern::Binding(name) if name == "b0"));
                            assert!(matches!(&fields[last].1, Pattern::Binding(name) if name == &format!("b{last}")));
                        }
                        other => panic!("expected variant pattern, got {:?}", std::mem::discriminant(other)),
                    },
                    other => panic!("expected match, got {:?}", std::mem::discriminant(other)),
                },
                other => panic!("expected expression statement, got {:?}", std::mem::discriminant(other)),
            },
            other => panic!("unexpected source {other}"),
        }
    }
}

fn parser_for(tokens: Vec<Token>) -> Parser {
    Parser { tokens, pos: 0, header_start: false, allow_construct: true, guard_no_lambda: false, line_strict: false, suppress_newlines: 0, await_context: AwaitContext::Allowed, paren_matches: std::cell::OnceCell::new(), nesting_cost: 0 }
}

#[test]
fn arrow_ahead_queries_preserve_correctness_under_deep_nesting() {
    fn arrow_flags(n: usize, arrow: bool) -> Vec<bool> {
        let suffix = if arrow { " => y" } else { "" };
        let src = format!("{}x{}{suffix}\n", "(".repeat(n), ")".repeat(n));
        let tokens = lex(&src).expect("lex");
        let mut parser = parser_for(tokens);
        let mut flags = Vec::new();
        for i in 0..parser.tokens.len() {
            if matches!(parser.tokens[i].kind, TokenKind::LParen) {
                parser.pos = i;
                flags.push(parser.is_arrow_ahead());
            }
        }
        flags
    }
    // Correctness at every nesting level, with and without an arrow
    // after the outermost matching ')'.
    let flags = arrow_flags(2_000, true);
    assert_eq!(flags.len(), 2_000);
    assert!(flags[0] && flags[1..].iter().all(|f| !f));
    assert!(arrow_flags(2_000, false).iter().all(|f| !f));
}

#[test]
fn arrow_ahead_matches_forward_scan_at_every_paren() {
    // For each '(' in source order: does a matching ')' exist with an
    // Arrow token immediately after it? (The pre-cache forward scan's
    // semantics, including stopping at Eof and ignoring every other
    // token kind inside the parens.)
    let cases: &[(&str, &[bool])] = &[
        ("(((x)))", &[false, false, false]),
        ("(((x))) => y", &[true, false, false]),
        ("((x) => y)", &[false, true]),
        ("((x) => y", &[false, true]),
        ("(x", &[false]),
        ("(", &[false]),
        ("()", &[false]),
        ("() => y", &[true]),
        ("(x)) => y", &[false]),
        (") (x) => y", &[true]),
        ("(f(x)) => y", &[true, false]),
        ("([x]) => y", &[true]),
        ("([)] ) =>", &[false]),
        ("(\")\") => y", &[true]),
        ("(\" => \")", &[false]),
        ("(x)\n=> y", &[false]),
        ("(x) => (y) => y", &[true, true]),
        ("f((a) => a)", &[false, true]),
        ("async (a) => a", &[true]),
        ("x = (a)\n", &[false]),
    ];
    for &(src, expected) in cases {
        let tokens = lex(src).expect("lex");
        let mut parser = parser_for(tokens);
        let mut got = Vec::new();
        for i in 0..parser.tokens.len() {
            if matches!(parser.tokens[i].kind, TokenKind::LParen) {
                parser.pos = i;
                got.push(parser.is_arrow_ahead());
            }
        }
        assert_eq!(got, expected, "source: {src:?}");
    }
}

#[test]
fn arrow_ahead_stops_at_eof_tokens() {
    // The lexer only emits a trailing Eof, but the scan semantics stop
    // at any Eof: a '(' before it never matches across it, while a '('
    // after it matches within its own segment.
    let tok = |kind: TokenKind| Token { kind, line: 1, col: 1, span: Span::default() };
    let tokens = vec![
        tok(TokenKind::LParen),
        tok(TokenKind::Eof),
        tok(TokenKind::Ident("x".to_string())),
        tok(TokenKind::LParen),
        tok(TokenKind::RParen),
        tok(TokenKind::Arrow),
        tok(TokenKind::Eof),
    ];
    let mut parser = parser_for(tokens);
    parser.pos = 0;
    assert!(!parser.is_arrow_ahead(), "Eof before the match stops the scan");
    parser.pos = 3;
    assert!(parser.is_arrow_ahead(), "'(' after the Eof matches in its segment");
}

#[test]
fn arrow_heads_and_paren_exprs_keep_their_shapes() {
    let param_counts: &[(&str, usize)] = &[
        ("f = (a) => a + 1\n", 1),
        ("f = () => 1\n", 0),
        ("f = (a, b = 2) => a\n", 2),
        ("f = async (a) => await a\n", 1),
        ("f = (a) => (b) => a + b\n", 1),
    ];
    for &(src, expected) in param_counts {
        let stmts = parse_ok(src);
        assert_eq!(stmts.len(), 1, "{src}");
        match &assign_parts(&stmts[0]).2.kind {
            ExprKind::Function { params, .. } => assert_eq!(params.len(), expected, "{src}"),
            other => panic!("expected arrow function for {src:?}, got {:?}", std::mem::discriminant(other)),
        }
    }
    let stmts = parse_ok("f = (a, b = 2) => a\n");
    match &assign_parts(&stmts[0]).2.kind {
        ExprKind::Function { params, .. } => {
            assert!(params[0].default.is_none());
            assert!(params[1].default.is_some());
        }
        other => panic!("expected arrow function, got {:?}", std::mem::discriminant(other)),
    }
    // Parenthesized arrow: the outer parens group, they are not params.
    let stmts = parse_ok("f = ((a) => a)\n");
    let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!("expected assignment") };
    assert!(
        matches!(&value.kind, ExprKind::Paren(inner) if matches!(&inner.kind, ExprKind::Function { .. })),
        "expected Paren(Function), got {value:?}"
    );
    // Calling a parenthesized arrow.
    let stmts = parse_ok("((a) => a)(1)\n");
    assert!(
        matches!(&expr_stmt(&stmts[0]).kind, ExprKind::Call(callee, _) if matches!(&unwrap_paren(callee).kind, ExprKind::Function { .. })),
        "expected call of arrow, got {:?}",
        stmts[0]
    );
    // Arrows among call arguments and list items.
    let stmts = parse_ok("g(1, (a) => a, 2)\n");
    match &expr_stmt(&stmts[0]).kind {
        ExprKind::Call(_, args) => assert!(matches!(args[1].expr.kind, ExprKind::Function { .. })),
        other => panic!("expected call, got {:?}", std::mem::discriminant(other)),
    }
    let stmts = parse_ok("xs = [(a) => a, ((b))]\n");
    match &assign_parts(&stmts[0]).2.kind {
        ExprKind::List(items) => {
            assert!(matches!(items[0].kind, ExprKind::Function { .. }));
            assert_eq!(as_var(&items[1]), "b");
        }
        other => panic!("expected list, got {:?}", std::mem::discriminant(other)),
    }
    // Plain parenthesized expressions stay grouping parens.
    let stmts = parse_ok("x = ((a))\n");
    assert_eq!(as_var(assign_parts(&stmts[0]).2), "a");
    for src in ["x = (f((a)))\n", "x = ([1, (2)])\n", "m = ({ \"k\": (1) })\n", "x = (a + b) * c\n"] {
        parse_ok(src);
    }
    // Parens and arrows inside string literals are single tokens.
    let stmts = parse_ok("x = (\") => (\")\n");
    let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!("expected assignment") };
    match &value.kind {
        ExprKind::Paren(inner) => match &inner.kind {
            ExprKind::StrLit(s) => assert_eq!(s, ") => ("),
            other => panic!("expected string literal, got {:?}", std::mem::discriminant(other)),
        },
        other => panic!("expected parenthesized string, got {:?}", std::mem::discriminant(other)),
    }
    let stmts = parse_ok("f = (a) => \") => (\"\n");
    assert!(matches!(assign_parts(&stmts[0]).2.kind, ExprKind::Function { .. }));
    // Formatted-string interpolations sub-parse their own token streams.
    parse_ok("x = f\"{(a) => a}\"\n");
    parse_ok("x = (f\"{((1))}\")\n");
    // Match guards: a parenthesized guard expression before the arm
    // arrow is not a lambda, but delimiters inside the guard
    // re-enable lambdas.
    let stmts = parse_ok("r = match x {\n  _ if (ok) => 1\n  _ => 2\n}\n");
    match &assign_parts(&stmts[0]).2.kind {
        ExprKind::Match { arms, .. } => {
            assert_eq!(arms.len(), 2);
            let guard = arms[0].guard.as_ref().expect("guard");
            assert_eq!(as_var(guard), "ok");
            assert!(matches!(&arms[0].body, MatchBody::Expr(e) if matches!(e.kind, ExprKind::NumberLit(_))));
        }
        other => panic!("expected match, got {:?}", std::mem::discriminant(other)),
    }
    let stmts = parse_ok("r = match x {\n  _ if f((a) => a) => 1\n  _ => 2\n}\n");
    match &assign_parts(&stmts[0]).2.kind {
        ExprKind::Match { arms, .. } => {
            let guard = arms[0].guard.as_ref().expect("guard");
            match &unwrap_paren(guard).kind {
                ExprKind::Call(_, args) => assert!(matches!(args[0].expr.kind, ExprKind::Function { .. })),
                other => panic!("expected guard call, got {:?}", std::mem::discriminant(other)),
            }
        }
        other => panic!("expected match, got {:?}", std::mem::discriminant(other)),
    }
    // An async parenthesized lambda in a guard is not a lambda either.
    let err = parse_err("r = match x {\n  _ if async (a) => a => 1\n  _ => 2\n}\n");
    assert!(err.msg.contains("expected 'function' or a lambda after 'async'"), "{err}");
}

#[test]
fn arrow_detection_errors_keep_their_positions() {
    let cases: &[(&str, usize, usize, &str)] = &[
        ("x = (\n", 2, 1, "expected expression, found end of input"),
        ("x = (a", 1, 7, "expected ')', found end of input"),
        ("x = ((a)\n", 2, 1, "expected ')', found end of input"),
        ("x = (a))\n", 1, 8, "expected expression, found ')'"),
        ("x = (a, b)\n", 1, 7, "expected ')', found ','"),
        ("f = ((a)\n) => a\n", 1, 7, "expected parameter name, found '('"),
        ("x = (a)\n=> a\n", 2, 1, "expected expression, found '=>'"),
        ("f = (a) =>\n", 2, 1, "expected expression, found end of input"),
        ("x = ((a) => a\n", 2, 1, "expected ')', found end of input"),
    ];
    for &(src, line, col, msg) in cases {
        let err = parse_err(src);
        assert_eq!((err.line, err.col, err.msg.as_str()), (line, col, msg), "source: {src:?}");
    }
}

#[test]
fn deeply_nested_parens_parse_to_matching_depth() {
    // Parser recursion, not arrow lookahead, bounds the nesting depth
    // a test thread can parse; 32 levels keeps a wide margin under the
    // default test-thread stack even in unoptimized builds while still
    // exercising every nesting level's arrow check.
    let depth = 32;
    let src = format!("x = {}a{}\n", "(".repeat(depth), ")".repeat(depth));
    let stmts = parse_ok(&src);
    let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!("expected assignment") };
    let (mut layers, mut cur) = (0usize, value);
    while let ExprKind::Paren(inner) = &cur.kind {
        layers += 1;
        cur = inner;
    }
    assert_eq!(layers, depth);
    assert_eq!(as_var(cur), "a");
    // The same nesting around an arrow: 63 grouping parens, then the
    // arrow head at the bottom.
    let src = format!("x = {}(a) => a{}\n", "(".repeat(depth - 1), ")".repeat(depth - 1));
    let stmts = parse_ok(&src);
    let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!("expected assignment") };
    let (mut layers, mut cur) = (0usize, value);
    while let ExprKind::Paren(inner) = &cur.kind {
        layers += 1;
        cur = inner;
    }
    assert_eq!(layers, depth - 1);
    assert!(matches!(cur.kind, ExprKind::Function { .. }), "expected arrow at the bottom, got {cur:?}");
    // Nesting around a would-be parameter name is not a parameter
    // list, even though the outermost match is followed by '=>'.
    let src = format!("f = {}a{} => a\n", "(".repeat(depth), ")".repeat(depth));
    let err = parse_err(&src);
    assert!(err.msg.contains("expected parameter name, found '('"), "{err}");
}

#[test]
fn deeply_nested_expressions_report_a_normal_parse_error() {
    let depth = 5_000;
    let expected = "nesting is too deep";
    let cases = [
        ("parens", format!("x = {}a{}\n", "(".repeat(depth), ")".repeat(depth))),
        ("lists", format!("x = {}a{}\n", "[".repeat(depth), "]".repeat(depth))),
        ("unary minus", format!("x = {}1\n", "-".repeat(depth))),
        ("unary bit-not", format!("x = {}1\n", "~".repeat(depth))),
        ("unary not", format!("x = {}true\n", "not ".repeat(depth))),
        ("power chain", format!("x = 1{}\n", " ** 1".repeat(depth))),
        ("lambda chain", format!("f = {}0\n", "x => ".repeat(depth))),
    ];
    for (label, source) in cases {
        let err = parse_err(&source);
        assert_eq!(err.msg, expected, "{label}");
        assert!(!err.is_eof, "{label}");
    }
}

#[test]
fn deeply_nested_types_and_patterns_report_a_normal_parse_error() {
    let depth = 5_000;
    let expected = "nesting is too deep";
    let cases = [
        (
            "generic type",
            format!("x: {}int{} = 0\n", "list<".repeat(depth), ">".repeat(depth)),
        ),
        (
            "function type",
            format!("x: {}int = f\n", "(a: int) -> ".repeat(depth)),
        ),
        (
            "variant pattern",
            format!(
                "match x {{ {}value{} => 0 }}\n",
                "E.V { field: ".repeat(depth),
                " }".repeat(depth)
            ),
        ),
    ];
    for (label, source) in cases {
        let err = parse_err(&source);
        assert_eq!(err.msg, expected, "{label}");
        assert!(!err.is_eof, "{label}");
    }
}

#[test]
fn deeply_nested_statements_and_elif_chains_report_a_normal_parse_error() {
    let depth = 5_000;
    let expected = "nesting is too deep";
    let cases = [
        (
            "nested blocks",
            format!("{}x = 0{}", "if true { ".repeat(depth), " }".repeat(depth)),
        ),
        (
            "nested functions",
            format!("{}x = 0\n{}", "function f() {\n".repeat(depth), "}\n".repeat(depth)),
        ),
        (
            "elif statement",
            format!("if false {{ x = 0 }}{}\n", " elif false { x = 0 }".repeat(depth)),
        ),
        (
            "elif expression",
            format!("x = if false {{ 0 }}{}\n", " elif false { 0 }".repeat(depth)),
        ),
    ];
    for (label, source) in cases {
        let err = parse_err(&source);
        assert_eq!(err.msg, expected, "{label}");
        assert!(!err.is_eof, "{label}");
    }
}

#[test]
fn formatted_string_interpolation_shares_parser_depth_budget() {
    // Half the lexer's formatted-string budget plus parens that bring the
    // parser's shared expression cost over the limit: lexing succeeds, and
    // the interpolation sub-parsers must inherit the enclosing cost.
    let max_expr_entries = MAX_NESTING_BUDGET / EXPR_NESTING_COST;
    let fstring_depth = crate::MAX_FORMATTED_STRING_DEPTH / 2;
    let paren_depth = max_expr_entries - fstring_depth;
    let mut expr = format!("{}value{}", "(".repeat(paren_depth), ")".repeat(paren_depth));
    for _ in 0..fstring_depth {
        expr = format!("f\"{{{}}}\"", expr);
    }
    let source = format!("x = {}\n", expr);
    let err = parse_err(&source);
    assert_eq!(err.msg, "nesting is too deep");
    assert!(!err.is_eof);
}

#[test]
fn typed_bindings_preserve_annotations_and_spans() {
    let source = "x: list<map<string, int?>>? = []\nfunction f() {\n  y: Point? = none\n  return y\n}\n";
    let stmts = parse_source(source).expect("parse");
    let StmtKind::TypedBinding { name, ty, value } = &stmts[0].kind else {
        panic!("expected typed binding");
    };
    assert_eq!(name, "x");
    assert_eq!(ty.line, 1);
    assert_eq!(&source[ty.span.start..ty.span.end], "list<map<string, int?>>?");
    assert!(matches!(value.kind, ExprKind::List(_)));
    let TypeKind::Optional(list_ty) = &ty.kind else { panic!("expected outer optional") };
    let TypeKind::Named { path, args } = &list_ty.kind else { panic!("expected list type") };
    assert_eq!(path.join("."), "list");
    assert_eq!(args.len(), 1);
    let TypeKind::Named { path: map_path, args: map_args } = &args[0].kind else {
        panic!("expected map type");
    };
    assert_eq!(map_path.join("."), "map");
    assert_eq!(map_args.len(), 2);
    assert!(matches!(&map_args[0].kind, TypeKind::Named { path, args } if path.join(".") == "string" && args.is_empty()));
    let TypeKind::Optional(int_ty) = &map_args[1].kind else { panic!("expected optional int") };
    assert!(matches!(&int_ty.kind, TypeKind::Named { path, args } if path.join(".") == "int" && args.is_empty()));
    assert_eq!(&source[int_ty.span.start..int_ty.span.end], "int");

    let StmtKind::FnDef { body, .. } = &stmts[1].kind else { panic!("expected function") };
    let StmtKind::TypedBinding { name, ty, value } = &body[0].kind else {
        panic!("expected local typed binding");
    };
    assert_eq!(name, "y");
    assert_eq!(ty.line, 3);
    assert_eq!(&source[ty.span.start..ty.span.end], "Point?");
    assert!(matches!(value.kind, ExprKind::NoneLit));
}

#[test]
fn types_parse_builtins_qualified_names_any_never_and_function_types() {
    let named = [
        ("int", "int"),
        ("float", "float"),
        ("bool", "bool"),
        ("string", "string"),
        ("bytes", "bytes"),
        ("none", "none"),
        ("error", "error"),
        ("shapes.Point?", "shapes.Point"),
        ("never", "never"),
        ("any", "any"),
        ("list<T>", "list"),
        ("map<string, int>", "map"),
        ("cell<T>", "cell"),
        ("task<string>", "task"),
        ("channel<int>", "channel"),
        ("iterator<Point?>", "iterator"),
        ("list<none>", "list"),
    ];
    for (written, expected_path) in named {
        let source = format!("x: {written} = value\n");
        let stmts = parse_source(&source).unwrap_or_else(|e| panic!("parse {written}: {e}"));
        let StmtKind::TypedBinding { ty, .. } = &stmts[0].kind else { panic!("expected binding") };
        let inner = match &ty.kind {
            TypeKind::Optional(inner) => inner,
            _ => ty,
        };
        let TypeKind::Named { path, .. } = &inner.kind else { panic!("expected named for {written}") };
        assert_eq!(path.join("."), expected_path, "{written}");
    }

    let source = "cb: (x: int, y: string = ..., z: list<Point?>) -> map<string, any> = f\nasync_cb: async (x: int) -> task<string> = g\n";
    let stmts = parse_source(source).expect("parse");
    let StmtKind::TypedBinding { ty, .. } = &stmts[0].kind else { panic!("expected binding") };
    let TypeKind::Function { params, ret, is_async } = &ty.kind else { panic!("expected fn type") };
    assert!(!*is_async);
    assert_eq!(params.len(), 3);
    assert_eq!(params[0].name, "x");
    assert!(!params[0].optional);
    assert!(matches!(&params[0].ty.kind, TypeKind::Named { path, .. } if path.join(".") == "int"));
    assert_eq!(params[1].name, "y");
    assert!(params[1].optional);
    assert!(matches!(&params[1].ty.kind, TypeKind::Named { path, .. } if path.join(".") == "string"));
    assert_eq!(params[2].name, "z");
    assert!(!params[2].optional);
    let TypeKind::Named { path, args } = &params[2].ty.kind else { panic!("expected list") };
    assert_eq!(path.join("."), "list");
    assert!(matches!(&args[0].kind, TypeKind::Optional(inner) if matches!(&inner.kind, TypeKind::Named { path, .. } if path.join(".") == "Point")));
    let TypeKind::Named { path, args } = &ret.kind else { panic!("expected map") };
    assert_eq!(path.join("."), "map");
    assert_eq!(args.len(), 2);
    assert!(matches!(&args[0].kind, TypeKind::Named { path, .. } if path.join(".") == "string"));
    assert!(matches!(&args[1].kind, TypeKind::Named { path, .. } if path.join(".") == "any"));
    assert_eq!(params[0].ty.line, 1);

    let StmtKind::TypedBinding { ty, .. } = &stmts[1].kind else { panic!("expected binding") };
    let TypeKind::Function { params, ret, is_async } = &ty.kind else { panic!("expected async fn type") };
    assert!(*is_async);
    assert_eq!(params.len(), 1);
    let TypeKind::Named { path, args } = &ret.kind else { panic!("expected task") };
    assert_eq!(path.join("."), "task");
    assert!(matches!(&args[0].kind, TypeKind::Named { path, .. } if path.join(".") == "string"));
}

#[test]
fn generic_params_constraints_and_typed_record_enum_fields_are_preserved() {
    let source = "function f<T: Eq + Ord, U>(x: T, y: U) -> U { return y }\nrecord Pair<K: Key, V> { first: K, second: V }\nenum Tree<T: Eq, U> { Leaf { value: T }, Node { items: list<T>, meta: U? }, Empty }\nasync function fetch<T>(url: string) -> task<T> { return t }\n";
    let stmts = parse_source(source).expect("parse");
    let StmtKind::FnDef { type_params, params, return_type, is_async, .. } = &stmts[0].kind else {
        panic!("expected fn def");
    };
    assert!(!*is_async);
    assert_eq!(type_params.len(), 2);
    assert_eq!(type_params[0].name, "T");
    assert_eq!(type_params[0].constraints.iter().map(String::as_str).collect::<Vec<_>>(), vec!["Eq", "Ord"]);
    assert_eq!(&source[type_params[0].span.start..type_params[0].span.end], "T: Eq + Ord");
    assert_eq!(type_params[1].name, "U");
    assert!(type_params[1].constraints.is_empty());
    assert_eq!(params.len(), 2);
    assert_eq!(params[0].line, 1);
    assert!(matches!(params[0].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "T"));
    assert!(matches!(return_type.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "U"));

    let StmtKind::RecordDecl { name, type_params, fields, .. } = &stmts[1].kind else {
        panic!("expected record");
    };
    assert_eq!(name, "Pair");
    assert_eq!(type_params.len(), 2);
    assert_eq!(type_params[0].constraints.iter().map(String::as_str).collect::<Vec<_>>(), vec!["Key"]);
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0].name, "first");
    assert_eq!(fields[0].line, 2);
    assert!(matches!(fields[0].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "K"));
    assert_eq!(fields[1].name, "second");
    assert!(matches!(fields[1].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "V"));

    let StmtKind::EnumDecl { name, type_params, variants, .. } = &stmts[2].kind else {
        panic!("expected enum");
    };
    assert_eq!(name, "Tree");
    assert_eq!(type_params.len(), 2);
    assert_eq!(variants.len(), 3);
    assert_eq!(variants[0].name, "Leaf");
    assert_eq!(variants[0].fields[0].name, "value");
    assert!(matches!(variants[0].fields[0].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "T"));
    assert_eq!(variants[1].name, "Node");
    assert_eq!(variants[1].fields.len(), 2);
    assert_eq!(variants[1].fields[0].name, "items");
    assert!(matches!(variants[1].fields[0].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, args }) if path.join(".") == "list" && args.len() == 1));
    assert_eq!(variants[1].fields[1].name, "meta");
    assert!(matches!(variants[1].fields[1].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Optional(_))));
    assert_eq!(variants[2].name, "Empty");
    assert!(variants[2].fields.is_empty());

    let StmtKind::FnDef { type_params, is_async, return_type, .. } = &stmts[3].kind else {
        panic!("expected async fn def");
    };
    assert!(*is_async);
    assert_eq!(type_params[0].name, "T");
    assert!(matches!(return_type.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, args }) if path.join(".") == "task" && args.len() == 1));

    let expr_source = "f = function<T: Ord>(x: T) -> T { return x }\ng = function named<U>(x: U) -> list<U> { return [x] }\n";
    let stmts = parse_source(expr_source).expect("parse function expressions");
    for (stmt, expected_name) in [(&stmts[0], None), (&stmts[1], Some("named"))] {
        let StmtKind::Assign { value, .. } = &stmt.kind else { panic!("expected assignment") };
        let ExprKind::Function { name, type_params, params, return_type, .. } = &value.kind else {
            panic!("expected function expression");
        };
        assert_eq!(name.as_deref(), expected_name);
        assert_eq!(type_params.len(), 1);
        assert_eq!(type_params[0].line, if expected_name.is_some() { 2 } else { 1 });
        assert!(params[0].ty.is_some());
        assert!(return_type.is_some());
    }
}

#[test]
fn function_and_lambda_parameter_types_defaults_and_returns_parse() {
    let source = "function f(a: int, b: string = \"x\", cb: (x: int, y: int = ...) -> bool = cb) -> list<Point?> {\n  return []\n}\ng = (x: int, y: Point? = none) => x\nh = async (x: int) => await t\nsingle = x => x\n";
    let stmts = parse_source(source).expect("parse");
    let StmtKind::FnDef { params, return_type, .. } = &stmts[0].kind else { panic!("expected fn") };
    assert_eq!(params.len(), 3);
    assert_eq!(params[0].line, 1);
    assert!(matches!(params[0].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "int"));
    assert!(params[0].default.is_none());
    assert!(matches!(params[1].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "string"));
    assert!(matches!(&params[1].default.as_ref().expect("default").kind, ExprKind::StrLit(s) if s == "x"));
    let Some(cb_ty) = &params[2].ty else { panic!("cb type") };
    let TypeKind::Function { params: cb_params, ret, is_async } = &cb_ty.kind else { panic!("fn type") };
    assert!(!*is_async);
    assert_eq!(cb_params.len(), 2);
    assert_eq!(cb_params[0].name, "x");
    assert!(!cb_params[0].optional);
    assert_eq!(cb_params[1].name, "y");
    assert!(cb_params[1].optional);
    assert!(matches!(&ret.kind, TypeKind::Named { path, .. } if path.join(".") == "bool"));
    assert!(matches!(&params[2].default.as_ref().expect("default").kind, ExprKind::Var(v) if v == "cb"));
    let Some(ret_ty) = return_type else { panic!("return") };
    assert!(matches!(&ret_ty.kind, TypeKind::Named { path, args } if path.join(".") == "list" && args.len() == 1 && matches!(&args[0].kind, TypeKind::Optional(inner) if matches!(&inner.kind, TypeKind::Named { path, .. } if path.join(".") == "Point"))));

    let StmtKind::Assign { value, .. } = &stmts[1].kind else { panic!("expected assign") };
    let ExprKind::Function { params, return_type, is_async, type_params, .. } = &value.kind else { panic!("lambda") };
    assert!(!*is_async);
    assert!(type_params.is_empty());
    assert!(return_type.is_none());
    assert_eq!(params.len(), 2);
    assert!(matches!(params[0].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "int"));
    assert!(params[0].default.is_none());
    assert!(matches!(params[1].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Optional(_))));
    assert!(params[1].default.is_some());

    let StmtKind::Assign { value, .. } = &stmts[2].kind else { panic!("expected assign") };
    let ExprKind::Function { is_async, params, .. } = &value.kind else { panic!("lambda") };
    assert!(*is_async);
    assert!(matches!(params[0].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "int"));

    let StmtKind::Assign { value, .. } = &stmts[3].kind else { panic!("expected assign") };
    let ExprKind::Function { params, .. } = &value.kind else { panic!("lambda") };
    assert!(params[0].ty.is_none());
    assert!(params[0].default.is_none());
}

#[test]
fn typed_bindings_without_spaces_and_multiline_generics_parse() {
    let source = "a:list<int>=[]\nx: map<\n    string,\n    int\n> = {}\n";
    let stmts = parse_source(source).expect("parse");
    let StmtKind::TypedBinding { name, ty, .. } = &stmts[0].kind else { panic!("expected typed binding") };
    assert_eq!(name, "a");
    assert!(matches!(&ty.kind, TypeKind::Named { path, args } if path.join(".") == "list" && args.len() == 1));
    let StmtKind::TypedBinding { name, ty, .. } = &stmts[1].kind else { panic!("expected typed binding") };
    assert_eq!(name, "x");
    assert_eq!(ty.line, 2);
    assert!(matches!(&ty.kind, TypeKind::Named { path, args } if path.join(".") == "map" && args.len() == 2));
}

#[test]
fn typed_match_patterns_parse_with_nested_typed_bindings() {
    let source = "f = match v {\n  n: int => n\n  s: string? => s\n  p: list<Point?> => p\n  E.V { a: x: int, b } => x\n  _: bool => none\n}\n";
    let stmts = parse_source(source).expect("parse");
    let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!("expected assignment") };
    let ExprKind::Match { arms, .. } = &value.kind else { panic!("expected match") };
    assert_eq!(arms.len(), 5);
    let Pattern::TypedBinding { name, ty } = &arms[0].pattern else { panic!("expected typed binding") };
    assert_eq!(name, "n");
    assert!(matches!(&ty.kind, TypeKind::Named { path, .. } if path.join(".") == "int"));
    let Pattern::TypedBinding { name, ty } = &arms[1].pattern else { panic!("expected typed binding") };
    assert_eq!(name, "s");
    assert!(matches!(&ty.kind, TypeKind::Optional(_)));
    let Pattern::TypedBinding { name, ty } = &arms[2].pattern else { panic!("expected typed binding") };
    assert_eq!(name, "p");
    assert_eq!(&source[ty.span.start..ty.span.end], "list<Point?>");
    assert_eq!(ty.line, 4);
    let Pattern::Variant { fields, .. } = &arms[3].pattern else { panic!("expected variant pattern") };
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0].0, "a");
    let Pattern::TypedBinding { name, ty } = &fields[0].1 else { panic!("expected typed nested binding") };
    assert_eq!(name, "x");
    assert!(matches!(&ty.kind, TypeKind::Named { path, .. } if path.join(".") == "int"));
    assert!(matches!(fields[1].1, Pattern::Binding(ref name) if name == "b"));
    let Pattern::TypedBinding { name, ty } = &arms[4].pattern else { panic!("expected typed wildcard binding") };
    assert_eq!(name, "_");
    assert!(matches!(&ty.kind, TypeKind::Named { path, .. } if path.join(".") == "bool"));
}

#[test]
fn type_test_precedence_shapes_and_non_associativity() {
    let expr = parse_first_expr("x is int\n");
    let ExprKind::TypeTest { value, ty } = &expr.kind else { panic!("expected type test") };
    assert!(matches!(value.kind, ExprKind::Var(ref name) if name == "x"));
    assert!(matches!(&ty.kind, TypeKind::Named { path, .. } if path.join(".") == "int"));
    assert_eq!(expr.line, 1);
    assert_eq!(ty.line, 1);

    let expr = parse_first_expr("x is list<map<string, int?>>? and y is Point\n");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::And);
    assert!(matches!(&left.kind, ExprKind::TypeTest { ty, .. } if matches!(&ty.kind, TypeKind::Optional(_))));
    let ExprKind::TypeTest { ty, .. } = &right.kind else { panic!("expected type test rhs") };
    assert!(matches!(&ty.kind, TypeKind::Named { path, .. } if path.join(".") == "Point"));

    let expr = parse_first_expr("not x is int\n");
    let inner = as_not(&expr);
    assert!(matches!(inner.kind, ExprKind::TypeTest { .. }));

    let expr = parse_first_expr("(x is int) == true\n");
    let (op, left, right) = as_binary(&expr);
    assert_eq!(op, BinaryOp::Eq);
    assert!(matches!(&left.kind, ExprKind::Paren(inner) if matches!(inner.kind, ExprKind::TypeTest { .. })));
    assert!(matches!(right.kind, ExprKind::BoolLit(true)));

    let expr = parse_first_expr("x is async (a: int) -> task<int>\n");
    let ExprKind::TypeTest { ty, .. } = &expr.kind else { panic!("expected type test") };
    assert!(matches!(&ty.kind, TypeKind::Function { is_async: true, .. }));

    let stmts = parse_source("if x is int { print(1) }\nif y is list<int> { print(2) }\n").expect("parse if headers");
    for stmt in &stmts {
        let StmtKind::If { cond, .. } = &stmt.kind else { panic!("expected if") };
        assert!(matches!(cond.kind, ExprKind::TypeTest { .. }));
    }
    let stmts = parse_source("r = match x { v: int if v is int => v }\n").expect("match guard type test");
    let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!("expected assign") };
    let ExprKind::Match { arms, .. } = &value.kind else { panic!("expected match") };
    assert!(matches!(arms[0].guard.as_ref().map(|g| &g.kind), Some(ExprKind::TypeTest { .. })));

    for source in ["x is int is float", "x is int == true", "true == x is int", "x is int in ys", "x is int < 2"] {
        let err = parse_err(source);
        assert!(err.msg.contains("cannot be chained"), "{source}: {err}");
    }
}

#[test]
fn generic_trailing_commas_and_arrow_vs_return_type_ambiguity_parse() {
    let source = "function f<T: Eq + Ord,>(x: list<map<string, int,>,>) -> (a: int, b: string = ...,) -> bool { return g }\ng = (x: int,) => x\nfunction h() -> async (x: int) -> int { return g }\n";
    let stmts = parse_source(source).expect("parse");
    let StmtKind::FnDef { type_params, params, return_type, .. } = &stmts[0].kind else {
        panic!("expected fn def");
    };
    assert_eq!(type_params.len(), 1);
    assert_eq!(params.len(), 1);
    let Some(ret) = return_type else { panic!("expected return type") };
    let TypeKind::Function { params: ret_params, ret: ret_ret, is_async } = &ret.kind else {
        panic!("expected function return type");
    };
    assert!(!*is_async);
    assert_eq!(ret_params.len(), 2);
    assert_eq!(ret_params[0].name, "a");
    assert_eq!(ret_params[1].name, "b");
    assert!(ret_params[1].optional);
    assert!(matches!(&ret_ret.kind, TypeKind::Named { path, .. } if path.join(".") == "bool"));

    let StmtKind::Assign { value, .. } = &stmts[1].kind else { panic!("expected arrow assign") };
    let ExprKind::Function { params, return_type, type_params, .. } = &value.kind else {
        panic!("expected arrow lambda");
    };
    assert_eq!(params.len(), 1);
    assert!(params[0].ty.is_some());
    assert!(return_type.is_none());
    assert!(type_params.is_empty());

    let StmtKind::FnDef { return_type, .. } = &stmts[2].kind else { panic!("expected fn def") };
    let Some(ret) = return_type else { panic!("expected async fn return type") };
    let TypeKind::Function { is_async: ret_async, .. } = &ret.kind else { panic!("expected async fn type") };
    assert!(*ret_async);
}

#[test]
fn type_syntax_rejections_report_parse_errors() {
    let cases: &[(&str, &str)] = &[
        ("x: list<> = []", "expected type argument"),
        ("x: never<int> = f()", "does not take type arguments"),
        ("x: any<int> = f()", "does not take type arguments"),
        ("x: none<int> = f()", "does not take type arguments"),
        ("x: int?? = 1", "expected '='"),
        ("x: int", "expected '='"),
        ("x: int =", "expected expression"),
        ("x: int += 1", "expected '='"),
        ("function f<T:>() { return 1 }", "expected constraint name"),
        ("function f<>() { return 1 }", "expected type parameter name"),
        ("function f<T: Eq +>() { return 1 }", "expected constraint name"),
        ("record R<> { x: int }", "expected type parameter name"),
        ("function f(a: ) { return 1 }", "expected type"),
        ("function f(a: int) -> { return 1 }", "expected type"),
        ("cb: (x: int) = f", "expected '->' in function type"),
        ("cb: (x: int = ) -> int = f", "expected '...'"),
        ("x = (a: int) -> int", "expected ')'"),
        ("x = 1 -> 2", "expected"),
        ("x is", "expected type"),
        ("x is not int", "expected type"),
        ("x is list<>", "expected type argument"),
        ("x ? y", "expected expression"),
        ("x = ?", "expected expression"),
        ("match v { E.V { a: x: int, b: x: string } => 0 }", "duplicate binding 'x'"),
        ("enum E { V { x: int, x: string } }", "duplicate field 'x'"),
        ("record R { x: int, x: string }", "duplicate field 'x'"),
    ];
    for (source, expected) in cases {
        let err = parse_err(source);
        assert!(
            err.msg.contains(expected),
            "source {source:?}: expected {expected:?}, got {:?}",
            err.msg
        );
    }
}

#[test]
fn legacy_untyped_programs_still_parse_with_empty_annotations() {
    let source = "record Point { x, y }\nenum Box { Wrap { v }, Empty }\nfunction add(a, b = 2) { return a + b }\nf = (x, y = 1) => x + y\nmatch p { Box.Wrap { v } => v }\n";
    let stmts = parse_source(source).expect("legacy parse");
    let StmtKind::RecordDecl { name, type_params, fields, .. } = &stmts[0].kind else {
        panic!("expected record");
    };
    assert_eq!(name, "Point");
    assert!(type_params.is_empty());
    assert_eq!(fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), vec!["x", "y"]);
    assert!(fields.iter().all(|f| f.ty.is_none()));
    let StmtKind::EnumDecl { name, type_params, variants, .. } = &stmts[1].kind else {
        panic!("expected enum");
    };
    assert_eq!(name, "Box");
    assert!(type_params.is_empty());
    assert_eq!(variants[0].name, "Wrap");
    assert_eq!(variants[0].fields[0].name, "v");
    assert!(variants[0].fields[0].ty.is_none());
    assert!(variants[1].fields.is_empty());
    let StmtKind::FnDef { type_params, params, return_type, .. } = &stmts[2].kind else {
        panic!("expected fn def");
    };
    assert!(type_params.is_empty());
    assert!(return_type.is_none());
    assert!(params[0].ty.is_none());
    assert!(params[1].ty.is_none());
    assert!(params[1].default.is_some());
    let StmtKind::Assign { value, .. } = &stmts[3].kind else { panic!("expected assign") };
    let ExprKind::Function { type_params, params, return_type, .. } = &value.kind else {
        panic!("expected lambda");
    };
    assert!(type_params.is_empty());
    assert!(return_type.is_none());
    assert!(params.iter().all(|p| p.ty.is_none()));
    let StmtKind::Expr(expr) = &stmts[4].kind else { panic!("expected match expr") };
    let ExprKind::Match { arms, .. } = &expr.kind else { panic!("expected match") };
    let Pattern::Variant { fields, .. } = &arms[0].pattern else { panic!("expected variant pattern") };
    assert!(matches!(fields[0].1, Pattern::Binding(ref name) if name == "v"));
}

#[test]
fn multiline_type_syntax_and_named_function_expression_generics_parse() {
    let source = "x: list\n<int> = []\nx: int\n? = none\nx: shapes\n.Point = p\nf = function g\n<T: Eq>(x: T) -> T { return x }\n";
    let stmts = parse_source(source).expect("parse multiline type syntax");
    assert_eq!(stmts.len(), 4);

    let StmtKind::TypedBinding { name, ty, .. } = &stmts[0].kind else {
        panic!("expected multiline generic typed binding");
    };
    assert_eq!(name, "x");
    assert_eq!(ty.line, 1);
    let TypeKind::Named { path, args } = &ty.kind else { panic!("expected list type") };
    assert_eq!(path.join("."), "list");
    assert_eq!(args.len(), 1);
    assert!(matches!(&args[0].kind, TypeKind::Named { path, .. } if path.join(".") == "int"));

    let StmtKind::TypedBinding { name, ty, value } = &stmts[1].kind else {
        panic!("expected multiline optional typed binding");
    };
    assert_eq!(name, "x");
    assert_eq!(ty.line, 3);
    assert!(matches!(&ty.kind, TypeKind::Optional(inner) if matches!(&inner.kind, TypeKind::Named { path, .. } if path.join(".") == "int")));
    assert!(matches!(value.kind, ExprKind::NoneLit));

    let StmtKind::TypedBinding { name, ty, .. } = &stmts[2].kind else {
        panic!("expected multiline qualified typed binding");
    };
    assert_eq!(name, "x");
    let TypeKind::Named { path, args } = &ty.kind else { panic!("expected qualified type") };
    assert_eq!(path.join("."), "shapes.Point");
    assert!(args.is_empty());

    let StmtKind::Assign { value, .. } = &stmts[3].kind else { panic!("expected assignment") };
    let ExprKind::Function { name, type_params, params, return_type, .. } = &value.kind else {
        panic!("expected named function expression");
    };
    assert_eq!(name.as_deref(), Some("g"));
    assert_eq!(type_params.len(), 1);
    assert_eq!(type_params[0].name, "T");
    assert_eq!(params[0].name, "x");
    assert!(matches!(params[0].ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "T"));
    assert!(matches!(return_type.as_ref().map(|t| &t.kind), Some(TypeKind::Named { path, .. }) if path.join(".") == "T"));
}

#[test]
fn qualified_generic_types_preserve_paths_and_arguments() {
    let source = "x: mod.Box<list<mod.Point<int>>> = v\n";
    let stmts = parse_source(source).expect("parse qualified generic type");
    let StmtKind::TypedBinding { ty, .. } = &stmts[0].kind else { panic!("expected binding") };
    let TypeKind::Named { path, args } = &ty.kind else { panic!("expected named type") };
    assert_eq!(path.join("."), "mod.Box");
    assert_eq!(args.len(), 1);
    let TypeKind::Named { path: list_path, args: list_args } = &args[0].kind else {
        panic!("expected list argument");
    };
    assert_eq!(list_path.join("."), "list");
    assert_eq!(list_args.len(), 1);
    let TypeKind::Named { path: point_path, args: point_args } = &list_args[0].kind else {
        panic!("expected qualified Point argument");
    };
    assert_eq!(point_path.join("."), "mod.Point");
    assert_eq!(point_args.len(), 1);
    assert!(matches!(&point_args[0].kind, TypeKind::Named { path, .. } if path.join(".") == "int"));
}

#[test]
fn block_header_rejects_unparenthesized_typed_and_is_construction_literals() {
    let record = "record Point { x: int }\n";
    let cases: &[(&str, &str)] = &[
        ("if Point { x: 1 } { print(1) }", "expected expression"),
        ("while Point { x: 1 } { print(1) }", "expected expression"),
        ("for v in Point { x: 1 } { print(v) }", "expected expression"),
        ("y = if Point { x: 1 } { 1 } else { 2 }", "expected '}'"),
        ("if x is Point { x: 1 } { print(1) }", "expected expression"),
        ("while x is Point { x: 1 } { print(1) }", "expected expression"),
        ("match x is Point { x: 1 }", "expected '=>'"),
        ("match Point { x: 1 } { _ => 1 }", "expected '=>'"),
    ];
    for (body, expected) in cases {
        let source = format!("{record}{body}");
        let err = parse_err(&source);
        assert!(
            err.msg.contains(expected),
            "source {source:?}: expected {expected:?}, got {:?}",
            err.msg
        );
    }
    parse_source("record Point { x: int }\nif (Point { x: 1 }).x > 0 { print(1) }\nmatch (Point { x: 1 }) { _ => 1 }\n")
        .expect("parenthesized construction literals remain valid in headers");
}
