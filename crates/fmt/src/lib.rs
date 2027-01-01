use levitas_diagnostics::{Diagnostic, Span};
use levitas_syntax::ast::{
    Expr, ExprKind, FormattedPart, MatchBody, Pattern, Stmt, StmtKind, Type, TypeKind, TypeParam,
};
use levitas_syntax::lexer::{Lexed, Token, TokenKind, TriviaKind};
use std::borrow::Cow;

/// Format one Levitas source file.
///
/// Formatting is a pure syntax consumer: it validates through the tooling
/// parse path and never runs the type checker, resolver, or evaluator. The
/// layout pass is deliberately conservative and semantics-preserving: it
/// normalizes line endings in layout text, trims trailing layout whitespace,
/// collapses blank-line runs, preserves token/comment spellings and line
/// structure, and applies canonical spacing to type syntax (annotations,
/// generics, `->`, `?`, `is`, typed patterns, and typed record/enum fields).
/// Formatting is deterministic and idempotent.
pub fn format_source(source: &str) -> Result<String, Diagnostic> {
    let parsed = levitas_syntax::parse_tool(source)
        .map_err(|e| Diagnostic::error(Some("syntax"), e.span, e.message))?;
    let marks = collect_type_marks(&parsed.stmts);
    Ok(format_tokens(source, &parsed.lexed, &marks))
}

/// Normalize a layout fragment (a gap, prefix, or indent between tokens and
/// comments) that is not part of a token or comment body.
///
/// `\r\n` is a source line ending and becomes `\n`. A bare `\r` is ordinary
/// whitespace to the lexer (only `\n` emits a newline token), so it becomes a
/// space rather than a newline; turning it into a line break could change
/// statement structure when the fragment is preserved around a comment.
fn normalize_layout(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    Cow::Owned(text.replace("\r\n", "\n").replace('\r', " "))
}

/// Normalize the source line endings of preserved block-comment text without
/// rewriting raw CR that is part of the comment's content.
///
/// A block comment can span lines, so a run of `\r` characters immediately
/// followed by `\n` is a source line ending: drop the run and keep the `\n`.
/// Any other raw `\r` inside the comment is preserved verbatim. Dropping the
/// whole run keeps reformatting idempotent even for `\r\r\n`.
fn normalize_block_comment(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            let mut end = i + 1;
            while end < bytes.len() && bytes[end] == b'\r' {
                end += 1;
            }
            if bytes.get(end) == Some(&b'\n') {
                out.push_str(&text[copied..i]);
                copied = end;
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// Normalize the source line ending of a preserved line comment.
///
/// A line comment ends at `\n` (which the lexer leaves out of the trivia
/// span), so trailing `\r` characters are the carriage-return half of a CRLF
/// line ending (or a trailing CR at end of input) and are removed. Raw CR
/// characters earlier in the comment are content and are preserved verbatim.
fn normalize_line_comment(text: &str) -> &str {
    text.trim_end_matches('\r')
}

fn normalize_comment(kind: TriviaKind, text: &str) -> Cow<'_, str> {
    match kind {
        TriviaKind::LineComment => Cow::Borrowed(normalize_line_comment(text)),
        TriviaKind::BlockComment => normalize_block_comment(text),
        TriviaKind::Whitespace => Cow::Borrowed(text),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenRole {
    Normal,
    GenericOpen,
    GenericClose,
    UnarySymbol,
    ColonSlice,
    /// A lexed `>=` whose `>` closes a generic list and whose `=` starts
    /// the following assignment/typed binding; the formatter splits it.
    SplitGtEq,
}

#[derive(Default)]
struct TypeMarks {
    /// Spans of every type annotation and nested type node.
    types: Vec<Span>,
    /// One group per generic declaration parameter list.
    param_groups: Vec<Vec<Span>>,
}

fn collect_type_spans(ty: &Type, marks: &mut TypeMarks) {
    marks.types.push(ty.span);
    match &ty.kind {
        TypeKind::Named { args, .. } => {
            for arg in args {
                collect_type_spans(arg, marks);
            }
        }
        TypeKind::Optional(inner) => collect_type_spans(inner, marks),
        TypeKind::Function { params, ret, .. } => {
            for param in params {
                collect_type_spans(&param.ty, marks);
            }
            collect_type_spans(ret, marks);
        }
    }
}

fn collect_type_params(params: &[TypeParam], marks: &mut TypeMarks) {
    if !params.is_empty() {
        marks
            .param_groups
            .push(params.iter().map(|param| param.span).collect());
    }
}

fn collect_type_marks(stmts: &[Stmt]) -> TypeMarks {
    let mut marks = TypeMarks::default();
    collect_stmt_marks(stmts, &mut marks);
    marks
}

fn collect_stmt_marks(stmts: &[Stmt], marks: &mut TypeMarks) {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Expr(expr) => collect_expr_marks(expr, marks),
            StmtKind::Assign { target, value, .. } => {
                collect_expr_marks(target, marks);
                collect_expr_marks(value, marks);
            }
            StmtKind::TypedBinding { ty, value, .. } => {
                collect_type_spans(ty, marks);
                collect_expr_marks(value, marks);
            }
            StmtKind::If { cond, then_body, else_body } => {
                collect_expr_marks(cond, marks);
                collect_stmt_marks(then_body, marks);
                collect_stmt_marks(else_body, marks);
            }
            StmtKind::While { cond, body } => {
                collect_expr_marks(cond, marks);
                collect_stmt_marks(body, marks);
            }
            StmtKind::For { pattern, iter, body } => {
                collect_expr_marks(pattern, marks);
                collect_expr_marks(iter, marks);
                collect_stmt_marks(body, marks);
            }
            StmtKind::FnDef { type_params, params, return_type, body, .. } => {
                collect_type_params(type_params, marks);
                for param in params {
                    if let Some(ty) = &param.ty {
                        collect_type_spans(ty, marks);
                    }
                    if let Some(default) = &param.default {
                        collect_expr_marks(default, marks);
                    }
                }
                if let Some(ty) = return_type {
                    collect_type_spans(ty, marks);
                }
                collect_stmt_marks(body, marks);
            }
            StmtKind::EnumDecl { type_params, variants, .. } => {
                collect_type_params(type_params, marks);
                for variant in variants {
                    for field in &variant.fields {
                        if let Some(ty) = &field.ty {
                            collect_type_spans(ty, marks);
                        }
                    }
                }
            }
            StmtKind::RecordDecl { type_params, fields, .. } => {
                collect_type_params(type_params, marks);
                for field in fields {
                    if let Some(ty) = &field.ty {
                        collect_type_spans(ty, marks);
                    }
                }
            }
            StmtKind::Return(Some(expr)) | StmtKind::Throw(expr) => collect_expr_marks(expr, marks),
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Try { try_body, catch_body, finally_body, .. } => {
                collect_stmt_marks(try_body, marks);
                if let Some(body) = catch_body {
                    collect_stmt_marks(body, marks);
                }
                if let Some(body) = finally_body {
                    collect_stmt_marks(body, marks);
                }
            }
            StmtKind::Import { .. } | StmtKind::FromImport { .. } => {}
        }
    }
}

fn collect_expr_marks(expr: &Expr, marks: &mut TypeMarks) {
    match &expr.kind {
        ExprKind::NoneLit
        | ExprKind::BoolLit(_)
        | ExprKind::NumberLit(_)
        | ExprKind::StrLit(_)
        | ExprKind::BytesLit(_)
        | ExprKind::Var(_) => {}
        ExprKind::FormattedString(parts) => {
            for part in parts {
                if let FormattedPart::Expr(inner) = part {
                    collect_expr_marks(inner, marks);
                }
            }
        }
        ExprKind::List(items) => {
            for item in items {
                collect_expr_marks(item, marks);
            }
        }
        ExprKind::Map(pairs) => {
            for (key, value) in pairs {
                collect_expr_marks(key, marks);
                collect_expr_marks(value, marks);
            }
        }
        ExprKind::Unary(_, operand) | ExprKind::Paren(operand) | ExprKind::Get(operand, _) => {
            collect_expr_marks(operand, marks);
        }
        ExprKind::Binary(_, left, right) => {
            collect_expr_marks(left, marks);
            collect_expr_marks(right, marks);
        }
        ExprKind::Call(callee, args) => {
            collect_expr_marks(callee, marks);
            for arg in args {
                collect_expr_marks(&arg.expr, marks);
            }
        }
        ExprKind::Index(object, index) => {
            collect_expr_marks(object, marks);
            collect_expr_marks(index, marks);
        }
        ExprKind::Slice { object, start, stop, step } => {
            collect_expr_marks(object, marks);
            for part in [start, stop, step].into_iter().flatten() {
                collect_expr_marks(part, marks);
            }
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            collect_expr_marks(cond, marks);
            collect_expr_marks(then_expr, marks);
            collect_expr_marks(else_expr, marks);
        }
        ExprKind::Function { type_params, params, return_type, body, .. } => {
            collect_type_params(type_params, marks);
            for param in params {
                if let Some(ty) = &param.ty {
                    collect_type_spans(ty, marks);
                }
                if let Some(default) = &param.default {
                    collect_expr_marks(default, marks);
                }
            }
            if let Some(ty) = return_type {
                collect_type_spans(ty, marks);
            }
            collect_stmt_marks(body, marks);
        }
        ExprKind::Construct { head, fields } => {
            collect_expr_marks(head, marks);
            for (_, value) in fields {
                collect_expr_marks(value, marks);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_expr_marks(scrutinee, marks);
            for arm in arms {
                collect_pattern_marks(&arm.pattern, marks);
                if let Some(guard) = &arm.guard {
                    collect_expr_marks(guard, marks);
                }
                match &arm.body {
                    MatchBody::Expr(inner) => collect_expr_marks(inner, marks),
                    MatchBody::Block(stmts) => collect_stmt_marks(stmts, marks),
                }
            }
        }
        ExprKind::TypeTest { value, ty } => {
            collect_type_spans(ty, marks);
            collect_expr_marks(value, marks);
        }
    }
}

fn collect_pattern_marks(pattern: &Pattern, marks: &mut TypeMarks) {
    match pattern {
        Pattern::TypedBinding { ty, .. } => collect_type_spans(ty, marks),
        Pattern::Variant { fields, .. } => {
            for (_, sub) in fields {
                collect_pattern_marks(sub, marks);
            }
        }
        _ => {}
    }
}

fn classify_tokens(tokens: &[Token], marks: &TypeMarks) -> Vec<TokenRole> {
    let mut roles = vec![TokenRole::Normal; tokens.len()];
    for (i, tok) in tokens.iter().enumerate() {
        if tok.span.is_empty() {
            continue;
        }
        // A lexed `>=` that straddles the end of any (including a nested)
        // type span is one generic close followed by `=`, even when an outer
        // type span contains the whole token (e.g. a function type param).
        let straddles_type_end = matches!(tok.kind, TokenKind::GtEq)
            && marks.types.iter().any(|span| {
                span.start <= tok.span.start && tok.span.start < span.end && span.end < tok.span.end
            });
        if straddles_type_end {
            roles[i] = TokenRole::SplitGtEq;
            continue;
        }
        let in_type = marks
            .types
            .iter()
            .any(|span| span.start <= tok.span.start && tok.span.end <= span.end);
        if in_type {
            match tok.kind {
                TokenKind::Lt => roles[i] = TokenRole::GenericOpen,
                TokenKind::Gt | TokenKind::Shr => roles[i] = TokenRole::GenericClose,
                _ => {}
            }
        }
    }
    for group in &marks.param_groups {
        let Some(first) = group.first() else { continue };
        if let Some(idx) = tokens.iter().position(|tok| tok.span.start == first.start) {
            if let Some(prev) = prev_significant(tokens, idx) {
                if matches!(tokens[prev].kind, TokenKind::Lt) {
                    roles[prev] = TokenRole::GenericOpen;
                }
            }
        }
        let last = group.last().expect("non-empty param group");
        if let Some(idx) = tokens
            .iter()
            .position(|tok| tok.span.end == last.end && tok.span.start >= last.start)
        {
            let mut next = next_significant(tokens, idx + 1);
            if let Some(comma) = next {
                if matches!(tokens[comma].kind, TokenKind::Comma) {
                    next = next_significant(tokens, comma + 1);
                }
            }
            if let Some(close) = next {
                if matches!(tokens[close].kind, TokenKind::Gt | TokenKind::Shr | TokenKind::GtEq) {
                    roles[close] = TokenRole::GenericClose;
                }
            }
        }
    }

    let mut stack: Vec<u8> = Vec::new();
    let mut prev_operand = false;
    let mut prev_line = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        if tok.line != prev_line {
            prev_operand = false;
            prev_line = tok.line;
        }
        match &tok.kind {
            TokenKind::Newline | TokenKind::Eof => {
                prev_operand = false;
                continue;
            }
            TokenKind::Minus => {
                if !prev_operand {
                    roles[i] = TokenRole::UnarySymbol;
                }
            }
            TokenKind::Tilde => roles[i] = TokenRole::UnarySymbol,
            _ => {}
        }
        match &tok.kind {
            TokenKind::LParen => stack.push(b'('),
            TokenKind::LBracket => stack.push(b'['),
            TokenKind::LBrace => stack.push(b'{'),
            TokenKind::RParen => {
                if stack.last() == Some(&b'(') {
                    stack.pop();
                }
            }
            TokenKind::RBracket => {
                if stack.last() == Some(&b'[') {
                    stack.pop();
                }
            }
            TokenKind::RBrace => {
                if stack.last() == Some(&b'{') {
                    stack.pop();
                }
            }
            TokenKind::Colon => {
                if stack.last() == Some(&b'[') {
                    roles[i] = TokenRole::ColonSlice;
                }
            }
            _ => {}
        }
        prev_operand = matches!(
            tok.kind,
            TokenKind::Ident(_)
                | TokenKind::Number(_)
                | TokenKind::Str(_)
                | TokenKind::Bytes(_)
                | TokenKind::FStr(_)
                | TokenKind::TrueLit
                | TokenKind::FalseLit
                | TokenKind::NoneLit
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::RBrace
                | TokenKind::Question
        );
    }
    roles
}

fn prev_significant(tokens: &[Token], mut idx: usize) -> Option<usize> {
    while idx > 0 {
        idx -= 1;
        if !matches!(tokens[idx].kind, TokenKind::Newline | TokenKind::Eof) {
            return Some(idx);
        }
    }
    None
}

fn next_significant(tokens: &[Token], mut idx: usize) -> Option<usize> {
    while idx < tokens.len() {
        if !matches!(tokens[idx].kind, TokenKind::Newline | TokenKind::Eof) {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

#[derive(Clone, Copy)]
enum ItemBody {
    Token(usize),
    Comment(TriviaKind),
}

struct Item<'a> {
    span: Span,
    text: &'a str,
    body: ItemBody,
}

impl Item<'_> {
    fn token_index(&self) -> Option<usize> {
        match self.body {
            ItemBody::Token(idx) => Some(idx),
            ItemBody::Comment(_) => None,
        }
    }
}

fn build_items<'a>(source: &'a str, lexed: &'a Lexed) -> Vec<Item<'a>> {
    let mut items = Vec::new();
    for (idx, tok) in lexed.tokens.iter().enumerate() {
        if matches!(tok.kind, TokenKind::Newline | TokenKind::Eof) {
            continue;
        }
        items.push(Item {
            span: tok.span,
            text: &source[tok.span.start..tok.span.end],
            body: ItemBody::Token(idx),
        });
    }
    for trivia in &lexed.trivia {
        if matches!(trivia.kind, TriviaKind::Whitespace) {
            continue;
        }
        items.push(Item {
            span: trivia.span,
            text: &source[trivia.span.start..trivia.span.end],
            body: ItemBody::Comment(trivia.kind),
        });
    }
    items.sort_by_key(|item| item.span.start);
    items
}

fn format_tokens(source: &str, lexed: &Lexed, marks: &TypeMarks) -> String {
    let roles = classify_tokens(&lexed.tokens, marks);
    let items = build_items(source, lexed);
    let mut out = String::with_capacity(source.len() + 16);
    let mut prev: Option<&Item<'_>> = None;
    for item in &items {
        if let Some(prev) = prev {
            let gap = &source[prev.span.end..item.span.start];
            let newlines = gap.bytes().filter(|&b| b == b'\n').count();
            if newlines > 0 {
                for _ in 0..newlines.min(2) {
                    out.push('\n');
                }
                if let Some(pos) = gap.rfind('\n') {
                    out.push_str(&normalize_layout(&gap[pos + 1..]));
                }
            } else if prev.token_index().is_none() || item.token_index().is_none() {
                // Keep comments and their immediately surrounding spacing,
                // normalizing only layout line endings in the gap.
                out.push_str(&normalize_layout(gap));
            } else {
                let prev_idx = prev.token_index().expect("checked above");
                let curr_idx = item.token_index().expect("checked above");
                let space = needs_space(
                    &lexed.tokens[prev_idx].kind,
                    roles[prev_idx],
                    &lexed.tokens[curr_idx].kind,
                    roles[curr_idx],
                );
                if space {
                    out.push(' ');
                }
            }
        } else {
            let prefix = &source[..item.span.start];
            if let Some(pos) = prefix.rfind('\n') {
                out.push_str(&normalize_layout(&prefix[pos + 1..]));
            } else {
                out.push_str(&normalize_layout(prefix));
            }
        }
        match item.body {
            ItemBody::Token(token_idx) => {
                if roles[token_idx] == TokenRole::SplitGtEq {
                    out.push_str("> =");
                } else {
                    out.push_str(item.text);
                }
            }
            ItemBody::Comment(kind) => out.push_str(&normalize_comment(kind, item.text)),
        }
        prev = Some(item);
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn is_binary_op(kind: &TokenKind, role: TokenRole) -> bool {
    use TokenKind::*;
    match kind {
        Assign
        | PlusEq
        | MinusEq
        | StarEq
        | SlashEq
        | PercentEq
        | StarStarEq
        | EqEq
        | NotEq
        | LtEq
        | GtEq
        | Plus
        | Star
        | StarStar
        | Slash
        | Percent
        | Amp
        | Pipe
        | Caret
        | Shl
        | Arrow
        | TypeArrow
        | AndKw
        | OrKw
        | In
        | IsKw => true,
        Lt | Gt | Shr | Minus => role == TokenRole::Normal,
        _ => false,
    }
}

fn needs_space(
    prev_kind: &TokenKind,
    prev_role: TokenRole,
    curr_kind: &TokenKind,
    curr_role: TokenRole,
) -> bool {
    use TokenKind::*;
    if curr_role == TokenRole::GenericOpen
        || curr_role == TokenRole::GenericClose
        || curr_role == TokenRole::SplitGtEq
    {
        return false;
    }
    if prev_role == TokenRole::GenericOpen {
        return false;
    }
    if prev_role == TokenRole::SplitGtEq && matches!(curr_kind, Gt) {
        return false;
    }
    if matches!(curr_kind, Question | Comma | Semi | Dot | Colon | RParen | RBracket) {
        return false;
    }
    if matches!(curr_kind, RBrace) {
        return !matches!(prev_kind, LBrace);
    }
    if matches!(prev_kind, Dot | LParen | LBracket) {
        return false;
    }
    if matches!(prev_kind, LBrace) {
        return !matches!(curr_kind, RBrace);
    }
    if matches!(prev_kind, Colon) {
        return prev_role != TokenRole::ColonSlice;
    }
    if matches!(prev_kind, Comma | Semi) {
        return true;
    }
    if matches!(curr_kind, LParen) {
        let tight = matches!(
            prev_kind,
            Ident(_)
                | RParen
                | RBracket
                | RBrace
                | Number(_)
                | Str(_)
                | Bytes(_)
                | FStr(_)
                | TrueLit
                | FalseLit
                | NoneLit
                | FunctionKw
        ) || prev_role == TokenRole::GenericClose;
        return !tight;
    }
    if matches!(curr_kind, LBracket) {
        let expr_ending = matches!(
            prev_kind,
            Ident(_)
                | RParen
                | RBracket
                | RBrace
                | Number(_)
                | Str(_)
                | Bytes(_)
                | FStr(_)
                | TrueLit
                | FalseLit
                | NoneLit
        ) || prev_role == TokenRole::GenericClose;
        return !expr_ending;
    }
    if matches!(curr_kind, LBrace) {
        return true;
    }
    if prev_role == TokenRole::UnarySymbol {
        return false;
    }
    if matches!(prev_kind, NotKw | AwaitKw) {
        return true;
    }
    if prev_role == TokenRole::GenericClose || prev_role == TokenRole::SplitGtEq {
        return true;
    }
    if is_binary_op(prev_kind, prev_role) || is_binary_op(curr_kind, curr_role) {
        return true;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_whitespace_and_is_idempotent() {
        let source = "\r\n\r\nx = 1   \r\n\r\n\r\nprint(x)\t\r\n\r\n";
        let formatted = format_source(source).expect("format");
        assert_eq!(formatted, "x = 1\n\nprint(x)\n");
        assert_eq!(format_source(&formatted).expect("format again"), formatted);
    }

    #[test]
    fn rejects_invalid_syntax() {
        assert!(format_source("function {").is_err());
    }

    #[test]
    fn accepts_and_preserves_async_syntax() {
        for source in [
            "async function f() { return await t }\n",
            "f = async (a, b = 1) => await a\n",
            "async x => await x\n",
            "x = await\nt\n",
        ] {
            assert_eq!(format_source(source).expect("format"), source, "{source:?}");
        }
        assert!(format_source("function f() { return await t }").is_err());
        assert!(format_source("async = 1").is_err());
    }

    #[test]
    fn accepts_formatted_strings() {
        let source = "name = \"ada\"\nprint(f\"Hello, {name}!\")\n";
        assert_eq!(format_source(source).expect("format"), source);
        assert!(format_source("x = f\"{}\"").is_err());
    }

    #[test]
    fn formats_type_syntax_canonically_and_idempotently() {
        let cases = [
            (
                "record Point{x:int,y:int}\n",
                "record Point { x: int, y: int }\n",
            ),
            (
                "enum Shape{Circle{radius:float},Empty}\n",
                "enum Shape { Circle { radius: float }, Empty }\n",
            ),
            (
                "function f<T:Eq+Ord,U>(x:list<map<string,int>>,y:int=0)->list<Point?>{\n return [x]\n}\n",
                "function f<T: Eq + Ord, U>(x: list<map<string, int>>, y: int = 0) -> list<Point?> {\n return [x]\n}\n",
            ),
            (
                "function g()->(x:int,y:string=...)->bool{return true}\n",
                "function g() -> (x: int, y: string = ...) -> bool { return true }\n",
            ),
            (
                "function h()->async (x:int)->int{return 1}\n",
                "function h() -> async (x: int) -> int { return 1 }\n",
            ),
            (
                "x:list<int>=[]\nprint(x is list<int>)\n",
                "x: list<int> = []\nprint(x is list<int>)\n",
            ),
            (
                "y=match v{v:int=>v\n v:list<Point?>=>[]\n}\n",
                "y = match v { v: int => v\n v: list<Point?> => []\n}\n",
            ),
            (
                "r=(x:int,y:Point?=none)=>x is Point?\n",
                "r = (x: int, y: Point? = none) => x is Point?\n",
            ),
            (
                "function f<T : Eq+Ord >(x : list< map<string,int > > ) -> ( a : int , b : string=... ) -> bool{return true}\n",
                "function f<T: Eq + Ord>(x: list<map<string, int>>) -> (a: int, b: string = ...) -> bool { return true }\n",
            ),
            (
                "cb:(x:list<int>=...)->bool=f\n",
                "cb: (x: list<int> = ...) -> bool = f\n",
            ),
            (
                "x:list<list<int>>=[]\n",
                "x: list<list<int>> = []\n",
            ),
            (
                "if x is (a:list<int>=...)->bool { print(1) }\n",
                "if x is (a: list<int> = ...) -> bool { print(1) }\n",
            ),
            (
                "match v { v:list<int>=>v }\n",
                "match v { v: list<int> => v }\n",
            ),
            (
                "f = function g\n<T>(x: T) -> T { return x }\n",
                "f = function g\n<T>(x: T) -> T { return x }\n",
            ),
        ];
        for (input, expected) in cases {
            let formatted = format_source(input).expect("format");
            assert_eq!(formatted, expected, "input: {input:?}");
            assert_eq!(
                format_source(&formatted).expect("format again"),
                formatted,
                "not idempotent for {input:?}"
            );
        }
    }

    #[test]
    fn formatting_does_not_typecheck() {
        let source = "x:int=\"definitely not an int\"\nprint(x is UnknownType)\n";
        let formatted = format_source(source).expect("format");
        assert_eq!(formatted, "x: int = \"definitely not an int\"\nprint(x is UnknownType)\n");
        assert_eq!(format_source(&formatted).expect("format again"), formatted);
    }

    #[test]
    fn formatting_preserves_comments_slices_and_literal_spellings() {
        let source = "x = 'hi'  // keep me\nprint(x[1:2], {\"k\":1})\n";
        let formatted = format_source(source).expect("format");
        assert!(formatted.contains("// keep me"), "{formatted}");
        assert!(formatted.contains("'hi'"), "{formatted}");
        assert!(formatted.contains("x[1:2]"), "{formatted}");
        assert!(formatted.contains("\"k\": 1"), "{formatted}");
        assert_eq!(format_source(&formatted).expect("format again"), formatted);
    }

    #[test]
    fn preserves_raw_cr_inside_string_and_formatted_string_literals() {
        for source in [
            "x = \"a\rb\"\n",
            "x = 'a\rb'\n",
            "x = \"a\r\"\n",
            "x = f\"a\rb\"\n",
            "x = f\"{'a\rb'}\"\n",
        ] {
            let formatted = format_source(source).unwrap_or_else(|e| panic!("format {source:?}: {e:?}"));
            assert_eq!(
                formatted, source,
                "raw CR inside a string literal must be preserved verbatim: {source:?}"
            );
            assert_eq!(
                format_source(&formatted).expect("format again"),
                formatted,
                "not idempotent for {source:?}"
            );
            // A raw CR turned into a newline would terminate the string and
            // make the formatted output invalid.
            levitas_syntax::parse_source(&formatted)
                .unwrap_or_else(|e| panic!("formatted output invalid for {source:?}: {e}"));
        }
        // Exact issue example without a trailing source newline.
        assert_eq!(
            format_source("x = \"a\rb\"").expect("format"),
            "x = \"a\rb\"\n"
        );
    }

    #[test]
    fn preserves_raw_cr_inside_line_comments() {
        // From issue #244: the CR inside the comment is content to the lexer;
        // turning it into a newline would expose `print(2)` as a statement.
        for source in [
            "_x = 1 // c\rprint(2)\n",
            "x = 1 // c\r\rprint(2)\n",
            "// trailing\r   \n",
        ] {
            let formatted = format_source(source).expect("format");
            assert_eq!(formatted, source, "raw CR inside a line comment must be preserved: {source:?}");
            assert_eq!(
                format_source(&formatted).expect("format again"),
                formatted,
                "not idempotent for {source:?}"
            );
            levitas_syntax::parse_source(&formatted)
                .unwrap_or_else(|e| panic!("formatted output invalid for {source:?}: {e}"));
        }
        // Exact issue example without a trailing source newline.
        assert_eq!(
            format_source("_x = 1 // c\rprint(2)").expect("format"),
            "_x = 1 // c\rprint(2)\n"
        );
    }

    #[test]
    fn preserves_raw_cr_inside_block_comments() {
        let source = "/* a\rb */\nx = 1\n";
        let formatted = format_source(source).expect("format");
        assert_eq!(formatted, source);
        assert_eq!(format_source(&formatted).expect("format again"), formatted);
        levitas_syntax::parse_source(&formatted).expect("formatted output parses");
    }

    #[test]
    fn normalizes_actual_crlf_line_endings_but_not_raw_cr_content() {
        let cases = [
            ("x = 1 // note\r\ny = 2\r\n", "x = 1 // note\ny = 2\n"),
            ("// note\r\n", "// note\n"),
            ("// note\r\r\n", "// note\n"),
            ("/* a\r\nb */\nx = 1\r\n", "/* a\nb */\nx = 1\n"),
            ("x = \"a\rb\" // c\r\n", "x = \"a\rb\" // c\n"),
        ];
        for (input, expected) in cases {
            let formatted = format_source(input).expect("format");
            assert_eq!(formatted, expected, "input: {input:?}");
            assert_eq!(
                format_source(&formatted).expect("format again"),
                formatted,
                "not idempotent for {input:?}"
            );
        }
    }

    #[test]
    fn lone_cr_in_layout_is_whitespace_not_a_line_break() {
        let source = "x = 1\r/* c */ + 2\n";
        let formatted = format_source(source).expect("format");
        assert_eq!(formatted, "x = 1 /* c */ + 2\n");
        assert_eq!(format_source(&formatted).expect("format again"), formatted);
        levitas_syntax::parse_source(&formatted).expect("formatted output parses");
    }
}
