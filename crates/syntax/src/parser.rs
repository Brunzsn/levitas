use crate::ast::*;
use crate::lexer::{describe, FStrPart, Token, TokenKind};
use crate::{EXPR_NESTING_COST, MAX_NESTING_BUDGET};
use levitas_core::Number;
use levitas_core::ops::{BinaryOp, UnaryOp};
use levitas_diagnostics::Span;
use std::collections::HashSet;
use std::fmt;
use std::mem::discriminant;

#[derive(Debug, Clone)]
pub struct ParseError {
    pub msg: String,
    pub line: usize,
    pub col: usize,
    pub span: Span,
    pub is_eof: bool,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.msg)
    }
}
impl std::error::Error for ParseError {}

type PResult<T> = Result<T, ParseError>;

/// Whether 'await' may appear at the current parse point (SPEC 6.7).
/// Entering a function/lambda replaces it with that callable's own
/// context; entering a parameter default replaces it with `ParamDefault`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AwaitContext {
    Allowed,
    SyncFunction,
    ParamDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokTag {
    Ident,
    Number,
    Str,
    Bytes,
    FStr,
    TrueLit,
    FalseLit,
    NoneLit,
    FunctionKw,
    AsyncKw,
    EnumKw,
    MatchKw,
    RecordKw,
    If,
    While,
    For,
    ImportKw,
    FromKw,
    ExportKw,
    Return,
    Break,
    Continue,
    Try,
    Throw,
    LParen,
    LBracket,
    LBrace,
    Other,
}

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    // True only at the very start of a block-header expression: a `{`
    // there opens the block, so a map literal at the start must be
    // parenthesized (spec 3.1). Cleared by the first primary.
    header_start: bool,
    // False inside block-header expressions (upstream discipline):
    // construction literals are not recognized there at all; delimited
    // interiors re-enable them. True everywhere else.
    allow_construct: bool,
    // True while parsing a match guard: an identifier there cannot start
    // a lambda, because the following arrow belongs to the arm. Reset
    // inside delimiters, where a lambda is unambiguous.
    guard_no_lambda: bool,
    // True while parsing a match arm body or guard: a binary/postfix
    // continuation starting on a later line ends the body (the next arm's
    // pattern, e.g. a negative literal, begins there). Reset inside
    // delimiters, where newlines are ignored. Load-bearing when a match
    // is nested inside a delimiter (suppress_newlines > 0).
    line_strict: bool,
    // Depth of contexts where real newlines are ignored whitespace:
    // inside parens, brackets, and expression brace map literals (SPEC 3.1).
    // Entering a statement block resets this to 0 (saved/restored), because
    // newlines inside block bodies separate statements normally.
    suppress_newlines: usize,
    // `await` is allowed at the top level and in async callables only;
    // see `AwaitContext`.
    await_context: AwaitContext,
    // Lazily built table mapping each '(' token index to its matching ')'
    // index (-1 when unmatched), built once by the first is_arrow_ahead
    // query. Programs without parenthesized expressions never pay for
    // it; when built it costs one i32 per token.
    paren_matches: std::cell::OnceCell<Vec<i32>>,
    // Shared stack-cost budget for recursive parse paths. Expression/type/
    // pattern nesting costs more than statement nesting because those frames
    // are larger; sub-parsers inherit the current cost so nested formatted
    // string interpolations share the same budget.
    nesting_cost: usize,
}

pub fn parse(tokens: Vec<Token>) -> PResult<Vec<Stmt>> {
    let mut parser = Parser { tokens, pos: 0, header_start: false, allow_construct: true, guard_no_lambda: false, line_strict: false, suppress_newlines: 0, await_context: AwaitContext::Allowed, paren_matches: std::cell::OnceCell::new(), nesting_cost: 0 };
    parser.parse_program()
}

impl Parser {
    fn peek(&self) -> &Token { &self.tokens[self.pos] }
    fn peek_tag(&self) -> TokTag {
        match &self.tokens[self.pos].kind {
            TokenKind::Ident(_) => TokTag::Ident,
            TokenKind::Number(_) => TokTag::Number,
            TokenKind::Str(_) => TokTag::Str,
            TokenKind::Bytes(_) => TokTag::Bytes,
            TokenKind::FStr(_) => TokTag::FStr,
            TokenKind::TrueLit => TokTag::TrueLit,
            TokenKind::FalseLit => TokTag::FalseLit,
            TokenKind::NoneLit => TokTag::NoneLit,
            TokenKind::FunctionKw => TokTag::FunctionKw,
            TokenKind::AsyncKw => TokTag::AsyncKw,
            TokenKind::EnumKw => TokTag::EnumKw,
            TokenKind::MatchKw => TokTag::MatchKw,
            TokenKind::RecordKw => TokTag::RecordKw,
            TokenKind::If => TokTag::If,
            TokenKind::While => TokTag::While,
            TokenKind::For => TokTag::For,
            TokenKind::ImportKw => TokTag::ImportKw,
            TokenKind::FromKw => TokTag::FromKw,
            TokenKind::ExportKw => TokTag::ExportKw,
            TokenKind::Return => TokTag::Return,
            TokenKind::Break => TokTag::Break,
            TokenKind::Continue => TokTag::Continue,
            TokenKind::Try => TokTag::Try,
            TokenKind::Throw => TokTag::Throw,
            TokenKind::LParen => TokTag::LParen,
            TokenKind::LBracket => TokTag::LBracket,
            TokenKind::LBrace => TokTag::LBrace,
            _ => TokTag::Other,
        }
    }
    /// Advance past the current token, moving its payload out instead of cloning.
    fn advance(&mut self) -> Token {
        let pos = self.pos;
        if self.pos < self.tokens.len() - 1 { self.pos += 1; }
        let slot = &mut self.tokens[pos];
        let kind = std::mem::replace(&mut slot.kind, TokenKind::Eof);
        Token { kind, line: slot.line, col: slot.col, span: slot.span }
    }
    /// Advance past the current token when its payload is not needed.
    #[inline]
    fn bump(&mut self) {
        if self.pos < self.tokens.len() - 1 { self.pos += 1; }
    }
    fn check(&self, kind: &TokenKind) -> bool { discriminant(&self.peek().kind) == discriminant(kind) }
    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.suppress_newlines > 0 { self.skip_newlines(); }
        if self.check(kind) { self.bump(); true } else { false }
    }
    fn at_newline(&self) -> bool { matches!(self.peek().kind, TokenKind::Newline) }
    fn skip_newlines(&mut self) { while self.check(&TokenKind::Newline) { self.bump(); } }
    fn skip_ignored_newlines(&mut self) {
        if self.suppress_newlines > 0 { self.skip_newlines(); }
    }
    /// True if the next non-newline token has the given discriminant.
    fn lookahead(&self, kind: &TokenKind) -> bool {
        let mut i = self.pos;
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) { i += 1; }
        matches!(self.tokens.get(i).map(|t| &t.kind), Some(k) if discriminant(k) == discriminant(kind))
    }
    /// Consume a keyword ('else', 'elif', 'catch', or 'finally') that may
    /// begin a new line after a closing brace. Newlines are only consumed
    /// when the keyword really follows.
    fn eat_after_newlines(&mut self, kind: &TokenKind) -> bool {
        if !self.lookahead(kind) { return false; }
        self.skip_newlines();
        self.bump();
        true
    }
    fn eat_else(&mut self) -> bool { self.eat_after_newlines(&TokenKind::Else) }
    /// Skip newlines only when the given keyword follows, leaving the keyword
    /// itself for the recursive parser that expects to consume it ('elif').
    fn probe_after_newlines(&mut self, kind: &TokenKind) -> bool {
        if !self.lookahead(kind) { return false; }
        self.skip_newlines();
        true
    }
    fn error(&self, msg: impl Into<String>) -> ParseError {
        let tok = self.peek();
        ParseError {
            msg: msg.into(),
            line: tok.line,
            col: tok.col,
            span: tok.span,
            is_eof: matches!(tok.kind, TokenKind::Eof),
        }
    }
    fn error_at(&self, tok: &Token, msg: impl Into<String>) -> ParseError {
        ParseError {
            msg: msg.into(),
            line: tok.line,
            col: tok.col,
            span: tok.span,
            is_eof: matches!(tok.kind, TokenKind::Eof),
        }
    }
    /// Charge `cost` units against the shared nesting budget, failing with a
    /// normal parse error when exceeded.
    fn enter_nesting(&mut self, cost: usize) -> PResult<()> {
        if self.nesting_cost + cost > MAX_NESTING_BUDGET {
            return Err(self.error("nesting is too deep"));
        }
        self.nesting_cost += cost;
        Ok(())
    }
    fn with_nesting<T>(&mut self, cost: usize, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        self.enter_nesting(cost)?;
        let result = f(self);
        self.nesting_cost -= cost;
        result
    }
    /// Run a recursive expression step one nesting level deeper. Formatted-
    /// string sub-parsers start from the enclosing parser's cost so nested
    /// interpolations share the same budget.
    fn with_depth<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        self.with_nesting(EXPR_NESTING_COST, f)
    }
    fn with_statement_depth<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        self.with_nesting(1, f)
    }
    fn prev_span(&self) -> Span {
        if self.pos == 0 {
            self.tokens.first().map(|t| t.span).unwrap_or_default()
        } else {
            self.tokens.get(self.pos - 1).map(|t| t.span).unwrap_or_default()
        }
    }
    fn expect(&mut self, kind: &TokenKind, what: &str) -> PResult<()> {
        if self.suppress_newlines > 0 { self.skip_newlines(); }
        if self.check(kind) { self.bump(); Ok(()) }
        else { Err(self.error(format!("expected {}, found {}", what, describe(&self.peek().kind)))) }
    }
    /// Semicolons and newlines separate statements and are skipped between them.
    fn skip_semis(&mut self) {
        while self.check(&TokenKind::Semi) || self.check(&TokenKind::Newline) { self.bump(); }
    }

    fn prev_token_line(&self) -> usize {
        if self.pos == 0 { self.peek().line } else { self.tokens[self.pos - 1].line }
    }

    // True when a continuation token at the peek position starts a new
    // line in line-strict mode (match arm body / guard).
    fn at_line_boundary(&self) -> bool {
        self.line_strict && self.peek().line != self.prev_token_line()
    }

    fn swap_modes(&mut self, header_start: bool, allow_construct: bool, line_strict: bool) -> (bool, bool, bool, bool) {
        let saved = (self.header_start, self.allow_construct, self.line_strict, self.guard_no_lambda);
        self.header_start = header_start;
        self.allow_construct = allow_construct;
        self.line_strict = line_strict;
        self.guard_no_lambda = false;
        saved
    }

    fn restore_modes(&mut self, saved: (bool, bool, bool, bool)) {
        self.header_start = saved.0;
        self.allow_construct = saved.1;
        self.line_strict = saved.2;
        self.guard_no_lambda = saved.3;
    }

    // Parse a block-header expression (if/while conditions, for iterable,
    // match scrutinee, if-expression conditions): construction literals
    // are not recognized anywhere in it (the upstream allow_construct
    // discipline), and a map literal at its very start opens the block
    // instead (parenthesize it, SPEC 3.1).
    fn parse_block_header_expr(&mut self) -> PResult<Expr> {
        let saved = self.swap_modes(true, false, self.line_strict);
        let expr = self.parse_expr();
        self.restore_modes(saved);
        expr
    }

    // Parse an expression inside a delimiter (parens, brackets, map or
    // construction braces, call arguments), where newlines are ignored and
    // construction literals are recognized.
    fn parse_delimited_expr(&mut self) -> PResult<Expr> {
        let saved = self.swap_modes(false, true, false);
        let expr = self.parse_expr();
        self.restore_modes(saved);
        expr
    }

    fn parse_program(&mut self) -> PResult<Vec<Stmt>> {
        let stmts = self.parse_block(&[], true)?;
        self.expect(&TokenKind::Eof, "end of input")?;
        Ok(stmts)
    }

    /// Parse statements until EOF or any terminator discriminant in `terminators`.
    fn parse_block(&mut self, terminators: &[TokenKind], top_level: bool) -> PResult<Vec<Stmt>> {
        let mut stmts = Vec::new();
        loop {
            self.skip_semis();
            if self.check(&TokenKind::Eof) { break; }
            if terminators.iter().any(|t| self.check(t)) { break; }
            stmts.push(self.parse_statement(top_level)?);
        }
        Ok(stmts)
    }

    fn parse_braced_block(&mut self) -> PResult<Vec<Stmt>> {
        // The opening brace may be on the line after the header.
        self.skip_newlines();
        self.expect(&TokenKind::LBrace, "'{'")?;
        // Statements inside a braced block are not a block-header
        // expression, and block bodies are statement contexts for
        // newlines (SPEC 3.1): reset both disciplines for the body.
        let saved_modes = self.swap_modes(false, true, false);
        let saved_suppress = std::mem::replace(&mut self.suppress_newlines, 0);
        let body = self.parse_block(&[TokenKind::RBrace], false);
        let result = self.expect(&TokenKind::RBrace, "'}'");
        self.suppress_newlines = saved_suppress;
        self.restore_modes(saved_modes);
        let body = body?;
        result?;

        Ok(body)
    }

    /// `if cond block (elif cond block)* (else if_stmt | else block)?`
    /// `elif` is `else if` sugar: an elif branch becomes a nested `if`
    /// statement in `else_body`, so mixed elif/else-if chains share one
    /// evaluation path (conditions run only while all previous were falsy).
    /// The current token must be `if` or `elif`.
    fn parse_if_statement(&mut self, top_level: bool) -> PResult<Stmt> {
        let line = self.peek().line;
        self.bump(); // 'if' or 'elif'
        self.skip_newlines();
        let cond = self.parse_block_header_expr()?;
        let then_body = self.parse_braced_block()?;
        let else_body = if self.probe_after_newlines(&TokenKind::Elif) {
            vec![self.with_statement_depth(|p| p.parse_if_statement(top_level))?]
        } else if self.eat_else() {
            self.skip_newlines();

            if self.check(&TokenKind::If) {
                vec![self.parse_statement(top_level)?]
            } else {
                self.parse_braced_block()?
            }
        } else {
            Vec::new()
        };
        Ok(Stmt { line, kind: StmtKind::If { cond, then_body, else_body } })
    }

    fn parse_statement(&mut self, top_level: bool) -> PResult<Stmt> {
        self.enter_nesting(1)?;
        let result = self.parse_statement_inner(top_level);
        self.nesting_cost -= 1;
        result
    }

    fn parse_statement_inner(&mut self, top_level: bool) -> PResult<Stmt> {
        let line = self.peek().line;
        match self.peek_tag() {
            TokTag::FunctionKw if self.is_named_function_start() => self.parse_fn_def(line, false),
            TokTag::AsyncKw if self.is_named_async_function_start() => self.parse_fn_def(line, true),
            TokTag::RecordKw => {
                if !top_level {
                    return Err(self.error_at(&self.tokens[self.pos], "record declarations are only allowed at the top level"));
                }
                self.parse_record_decl(line)
            }
            TokTag::EnumKw => {
                if !top_level {
                    return Err(self.error_at(&self.tokens[self.pos], "enum declarations are only allowed at the top level"));
                }
                self.parse_enum_decl(line)
            }
            TokTag::If => self.parse_if_statement(top_level),
            TokTag::While => self.parse_while_statement(line),
            TokTag::For => self.parse_for_statement(line),
            TokTag::ImportKw => self.parse_import_statement(line, top_level),
            TokTag::FromKw => self.parse_from_import_statement(line, top_level, false),
            TokTag::ExportKw => self.parse_export_from_statement(line, top_level),
            TokTag::Return => self.parse_return_statement(line),
            TokTag::Break => { self.bump(); Ok(Stmt { line, kind: StmtKind::Break }) }
            TokTag::Continue => { self.bump(); Ok(Stmt { line, kind: StmtKind::Continue }) }
            TokTag::Try => self.parse_try_statement(line),
            TokTag::Throw => self.parse_throw_statement(line),
            TokTag::Ident if self.is_typed_binding_ahead() => self.parse_typed_binding(line),
            _ => self.parse_expr_or_assign_stmt(line),
        }
    }

    fn parse_while_statement(&mut self, line: usize) -> PResult<Stmt> {
        self.bump();
        self.skip_newlines();
        let cond = self.parse_block_header_expr()?;
        let body = self.parse_braced_block()?;
        Ok(Stmt { line, kind: StmtKind::While { cond, body } })
    }

    fn parse_for_statement(&mut self, line: usize) -> PResult<Stmt> {
        self.bump();
        self.skip_newlines();
        let pat_line = self.peek().line;
        let pattern = if self.check(&TokenKind::LBracket) {
            // Parse just the list literal: a full expression would swallow the loop's `in` as membership.
            let parsed = self.parse_primary()?;
            if !Self::valid_pattern(&parsed) {
                return Err(ParseError {
                    msg: "invalid loop pattern (expected a name or [names])".to_string(),
                    line: pat_line,
                    col: 1,
                    span: self.prev_span(),
                    is_eof: false,
                });
            }
            Box::new(parsed)
        } else {
            let name = match self.advance().kind {
                TokenKind::Ident(name) => name,
                other => return Err(self.error(format!("expected loop variable after 'for', found {}", describe(&other)))),
            };
            Box::new(Expr { line: pat_line, kind: ExprKind::Var(name) })
        };
        self.skip_newlines();
        self.expect(&TokenKind::In, "'in'")?;
        self.skip_newlines();
        let iter = self.parse_block_header_expr()?;
        let body = self.parse_braced_block()?;
        Ok(Stmt { line, kind: StmtKind::For { pattern, iter, body } })
    }

    fn parse_import_statement(&mut self, line: usize, top_level: bool) -> PResult<Stmt> {
        if !top_level {
            return Err(self.error_at(&self.tokens[self.pos], "'import' is only allowed at the top level"));
        }
        self.bump();
        let module = self.parse_dotted_name()?;
        let alias = if self.eat(&TokenKind::AsKw) { Some(self.parse_import_ident("alias")?) } else { None };
        if self.check(&TokenKind::Comma) {
            return Err(self.error_at(&self.tokens[self.pos], "expected end of import declaration, found ','"));
        }
        Ok(Stmt { line, kind: StmtKind::Import { module, alias } })
    }

    fn parse_export_from_statement(&mut self, line: usize, top_level: bool) -> PResult<Stmt> {
        if !top_level {
            return Err(self.error_at(&self.tokens[self.pos], "'export' is only allowed at the top level"));
        }
        self.bump();
        if !self.check(&TokenKind::FromKw) {
            return Err(self.error_at(&self.tokens[self.pos], "expected 'from' after 'export'"));
        }
        self.parse_from_import_statement(line, true, true)
    }

    fn parse_from_import_statement(&mut self, line: usize, top_level: bool, exported: bool) -> PResult<Stmt> {
        if !top_level {
            return Err(self.error_at(&self.tokens[self.pos], "'from' is only allowed at the top level"));
        }
        self.bump();
        let module = self.parse_dotted_name()?;
        // The import clause is required: a newline here does not end
        // the (still incomplete) declaration.
        self.skip_newlines();
        self.expect(&TokenKind::ImportKw, "'import'")?;
        let mut items = Vec::new();
        loop {
            let name = self.parse_import_ident("imported name")?;
            let alias = if self.eat(&TokenKind::AsKw) { Some(self.parse_import_ident("alias")?) } else { None };
            items.push((name, alias));
            if !self.eat(&TokenKind::Comma) { break; }
            if !self.import_item_continues() { break; }
        }
        Ok(Stmt { line, kind: StmtKind::FromImport { module, items, exported } })
    }

    fn parse_return_statement(&mut self, line: usize) -> PResult<Stmt> {
        self.bump();
        // A value only counts when no real newline intervenes (same logical
        // line; newlines inside block comments emitted no token) and the
        // next token can start an expression.
        let value = if !self.at_newline() && self.can_start_expr() { Some(self.parse_expr()?) } else { None };
        Ok(Stmt { line, kind: StmtKind::Return(value) })
    }

    fn parse_try_statement(&mut self, line: usize) -> PResult<Stmt> {
        self.bump();
        let try_body = self.parse_braced_block()?;
        let mut catch_binding = None;
        let mut catch_body = None;
        let mut finally_body = None;
        if self.eat_after_newlines(&TokenKind::Catch) {
            self.skip_newlines();
            if matches!(self.peek().kind, TokenKind::Ident(_)) {
                let tok = self.advance();
                if let TokenKind::Ident(name) = tok.kind {
                    catch_binding = Some(name);
                }
            }
            catch_body = Some(self.parse_braced_block()?);
        }
        if self.eat_after_newlines(&TokenKind::Finally) {
            finally_body = Some(self.parse_braced_block()?);
        }
        if catch_body.is_none() && finally_body.is_none() {
            return Err(self.error("expected 'catch' or 'finally' after try block"));
        }
        Ok(Stmt { line, kind: StmtKind::Try { try_body, catch_binding, catch_body, finally_body } })
    }

    fn parse_throw_statement(&mut self, line: usize) -> PResult<Stmt> {
        self.bump();
        self.skip_newlines();
        let expr = self.parse_expr()?;
        Ok(Stmt { line, kind: StmtKind::Throw(expr) })
    }

    fn type_can_start_at(&self, mut i: usize) -> bool {
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) {
            i += 1;
        }
        matches!(
            self.tokens.get(i).map(|t| &t.kind),
            Some(TokenKind::Ident(_) | TokenKind::NoneLit | TokenKind::AsyncKw | TokenKind::LParen)
        )
    }

    fn is_typed_binding_ahead(&self) -> bool {
        matches!(self.tokens.get(self.pos).map(|t| &t.kind), Some(TokenKind::Ident(_)))
            && matches!(self.tokens.get(self.pos + 1).map(|t| &t.kind), Some(TokenKind::Colon))
            && self.type_can_start_at(self.pos + 2)
    }

    /// `IDENT ':' type '=' expr` (SPEC §3): explicit annotation on a local or
    /// top-level binding.
    fn parse_typed_binding(&mut self, line: usize) -> PResult<Stmt> {
        let name = match self.advance().kind {
            TokenKind::Ident(name) => name,
            _ => unreachable!(),
        };
        self.expect(&TokenKind::Colon, "':'")?;
        self.skip_newlines();
        let ty = self.parse_type()?;
        self.expect(&TokenKind::Assign, "'='")?;
        self.skip_newlines();
        let value = self.parse_expr()?;
        Ok(Stmt { line, kind: StmtKind::TypedBinding { name, ty: Box::new(ty), value } })
    }

    fn parse_expr_or_assign_stmt(&mut self, line: usize) -> PResult<Stmt> {
        let expr = self.parse_expr()?;
        let op = match self.peek().kind {
            TokenKind::Assign => Some(AssignOp::Set),
            TokenKind::PlusEq => Some(AssignOp::Add),
            TokenKind::MinusEq => Some(AssignOp::Sub),
            TokenKind::StarEq => Some(AssignOp::Mul),
            TokenKind::SlashEq => Some(AssignOp::Div),
            TokenKind::PercentEq => Some(AssignOp::Rem),
            TokenKind::StarStarEq => Some(AssignOp::Pow),
            _ => None,
        };
        if let Some(op) = op {
            let assign_line = self.peek().line;
            self.bump();
            match &expr.kind {
                ExprKind::Var(_) | ExprKind::Index(_, _) | ExprKind::Get(_, _) => {}
                ExprKind::List(_) if op == AssignOp::Set && Self::valid_pattern(&expr) => {}
                _ => return Err(ParseError {
                    msg: "invalid assignment target".to_string(),
                    line: assign_line,
                    col: 1,
                    span: self.peek().span,
                    is_eof: false,
                }),
            }
            self.skip_newlines();
            let value = self.parse_expr()?;
            Ok(Stmt { line, kind: StmtKind::Assign { target: Box::new(expr), op, value } })
        } else {
            Ok(Stmt { line, kind: StmtKind::Expr(expr) })
        }
    }

    fn parse_ident_type_name(&mut self, what: &str) -> PResult<Token> {
        if matches!(self.peek().kind, TokenKind::Ident(_)) {
            Ok(self.advance())
        } else {
            Err(self.error(format!("expected {}, found {}", what, describe(&self.peek().kind))))
        }
    }

    /// `type := type_atom '?'?` (SPEC §3). Type positions keep spans because
    /// the formatter uses them to tell generic angle brackets from comparisons.
    fn parse_type(&mut self) -> PResult<Type> {
        self.enter_nesting(EXPR_NESTING_COST)?;
        let result = self.parse_type_inner();
        self.nesting_cost -= EXPR_NESTING_COST;
        result
    }

    fn parse_type_inner(&mut self) -> PResult<Type> {
        self.skip_newlines();
        let start_line = self.peek().line;
        let start = self.peek().span.start;
        let mut ty = self.parse_type_atom()?;
        if self.lookahead(&TokenKind::Question) {
            self.skip_newlines();
            let question = self.advance();
            ty = Type {
                line: start_line,
                span: Span::new(start, question.span.end),
                kind: TypeKind::Optional(Box::new(ty)),
            };
        }
        Ok(ty)
    }

    fn parse_type_atom(&mut self) -> PResult<Type> {
        self.skip_newlines();
        match self.peek().kind {
            TokenKind::AsyncKw => {
                let async_tok = self.advance();
                self.skip_newlines();
                self.expect(&TokenKind::LParen, "'('")?;
                let (params, _) = self.parse_fn_type_params_after_lparen()?;
                self.skip_newlines();
                if !self.check(&TokenKind::TypeArrow) {
                    return Err(self.error(format!(
                        "expected '->' in function type, found {}",
                        describe(&self.peek().kind)
                    )));
                }
                self.bump(); // '->'
                self.skip_newlines();
                let ret = self.parse_type()?;
                let end = ret.span.end;
                Ok(Type {
                    line: async_tok.line,
                    span: Span::new(async_tok.span.start, end),
                    kind: TypeKind::Function { params, ret: Box::new(ret), is_async: true },
                })
            }
            TokenKind::LParen => {
                let open = self.advance();
                let (params, _) = self.parse_fn_type_params_after_lparen()?;
                self.skip_newlines();
                if !self.check(&TokenKind::TypeArrow) {
                    return Err(self.error(format!(
                        "expected '->' in function type, found {}",
                        describe(&self.peek().kind)
                    )));
                }
                self.bump(); // '->'
                self.skip_newlines();
                let ret = self.parse_type()?;
                let end = ret.span.end;
                Ok(Type {
                    line: open.line,
                    span: Span::new(open.span.start, end),
                    kind: TypeKind::Function { params, ret: Box::new(ret), is_async: false },
                })
            }
            TokenKind::Ident(_) | TokenKind::NoneLit => {
                let first = self.advance();
                let line = first.line;
                let start = first.span.start;
                let mut end = first.span.end;
                let mut path = vec![match first.kind {
                    TokenKind::Ident(name) => name,
                    TokenKind::NoneLit => "none".to_string(),
                    _ => unreachable!(),
                }];
                let bare_none = matches!(path[0].as_str(), "none");
                while self.lookahead(&TokenKind::Dot) {
                    self.skip_newlines();
                    self.bump(); // '.'
                    self.skip_newlines();
                    let seg = self.parse_ident_type_name("type name after '.'")?;
                    end = seg.span.end;
                    if let TokenKind::Ident(name) = seg.kind {
                        path.push(name);
                    }
                }
                let mut args = Vec::new();
                if self.type_args_follow() {
                    self.skip_newlines();
                    if path.len() == 1 && matches!(path[0].as_str(), "never" | "any") {
                        return Err(self.error(format!(
                            "built-in type '{}' does not take type arguments",
                            path[0]
                        )));
                    }
                    if path.len() == 1 && bare_none && path[0] == "none" {
                        return Err(self.error("built-in type 'none' does not take type arguments"));
                    }
                    let (parsed, args_end) = self.parse_type_args()?;
                    args = parsed;
                    end = args_end;
                }
                Ok(Type {
                    line,
                    span: Span::new(start, end),
                    kind: TypeKind::Named { path, args },
                })
            }
            _ => Err(self.error(format!("expected type, found {}", describe(&self.peek().kind)))),
        }
    }

    /// Whether a '<' (possibly on a later line) can start type arguments, and
    /// the token after that '<' can start a type argument (or immediately
    /// closes an empty list, which parse_type_args rejects). This keeps
    /// `x is int < 2` at comparison precedence instead of starting a malformed
    /// generic type argument list.
    fn type_args_follow(&self) -> bool {
        let mut i = self.pos;
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) {
            i += 1;
        }
        if !matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Lt)) {
            return false;
        }
        i += 1;
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) {
            i += 1;
        }
        matches!(
            self.tokens.get(i).map(|t| &t.kind),
            Some(
                TokenKind::Ident(_)
                    | TokenKind::NoneLit
                    | TokenKind::AsyncKw
                    | TokenKind::LParen
                    | TokenKind::Gt
                    | TokenKind::Shr
                    | TokenKind::GtEq
            )
        )
    }

    fn parse_type_args(&mut self) -> PResult<(Vec<Type>, usize)> {
        self.skip_newlines();
        self.expect(&TokenKind::Lt, "'<'")?;
        let mut args = Vec::new();
        self.skip_newlines();
        if self.at_type_gt() {
            return Err(self.error("expected type argument after '<'"));
        }
        loop {
            let ty = self.parse_type()?;
            args.push(ty);
            self.skip_newlines();
            if self.eat(&TokenKind::Comma) {
                self.skip_newlines();
                if self.at_type_gt() {
                    break;
                }
                continue;
            }
            break;
        }
        self.skip_newlines();
        let end = self.expect_type_gt()?;
        Ok((args, end))
    }

    /// Parse the parameter list of a function type after its opening '('.
    fn parse_fn_type_params_after_lparen(&mut self) -> PResult<(Vec<FnTypeParam>, usize)> {
        let mut params = Vec::new();
        self.skip_newlines();
        if !self.check(&TokenKind::RParen) {
            loop {
                self.skip_newlines();
                let name_tok = self.parse_ident_type_name("parameter name in function type")?;
                let line = name_tok.line;
                let name = match name_tok.kind {
                    TokenKind::Ident(name) => name,
                    _ => unreachable!(),
                };
                self.skip_newlines();
                self.expect(&TokenKind::Colon, "':'")?;
                self.skip_newlines();
                let ty = self.parse_type()?;
                self.skip_newlines();
                let optional = if self.eat(&TokenKind::Assign) {
                    self.skip_newlines();
                    if !self.check(&TokenKind::Ellipsis) {
                        return Err(self.error(format!(
                            "expected '...' after '=' in function type parameter, found {}",
                            describe(&self.peek().kind)
                        )));
                    }
                    self.bump();
                    true
                } else {
                    false
                };
                params.push(FnTypeParam { line, name, ty, optional });
                self.skip_newlines();
                if self.eat(&TokenKind::Comma) {
                    self.skip_newlines();
                    if self.check(&TokenKind::RParen) {
                        break;
                    }
                    continue;
                }
                break;
            }
        }
        self.skip_newlines();
        if !self.check(&TokenKind::RParen) {
            return Err(self.error(format!(
                "expected ')' in function type, found {}",
                describe(&self.peek().kind)
            )));
        }
        let close = self.advance();
        Ok((params, close.span.end))
    }

    /// Generic parameter list `<T: Eq + Ord, U>` on declarations (SPEC §3).
    fn parse_type_params(&mut self) -> PResult<Vec<TypeParam>> {
        self.skip_newlines();
        self.expect(&TokenKind::Lt, "'<'")?;
        let mut params = Vec::new();
        self.skip_newlines();
        if self.at_type_gt() {
            return Err(self.error("expected type parameter name after '<'"));
        }
        loop {
            self.skip_newlines();
            let name_tok = self.parse_ident_type_name("type parameter name")?;
            let line = name_tok.line;
            let start = name_tok.span.start;
            let mut end = name_tok.span.end;
            let name = match name_tok.kind {
                TokenKind::Ident(name) => name,
                _ => unreachable!(),
            };
            let mut constraints = Vec::new();
            if self.eat(&TokenKind::Colon) {
                self.skip_newlines();
                loop {
                    let constraint = self.parse_ident_type_name("constraint name")?;
                    end = constraint.span.end;
                    if let TokenKind::Ident(c) = constraint.kind {
                        constraints.push(c);
                    }
                    self.skip_newlines();
                    if self.eat(&TokenKind::Plus) {
                        self.skip_newlines();
                        continue;
                    }
                    break;
                }
            }
            params.push(TypeParam {
                line,
                span: Span::new(start, end),
                name,
                constraints,
            });
            self.skip_newlines();
            if self.eat(&TokenKind::Comma) {
                self.skip_newlines();
                if self.at_type_gt() {
                    break;
                }
                continue;
            }
            break;
        }
        self.skip_newlines();
        self.expect_type_gt()?;
        Ok(params)
    }

    fn at_type_gt(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Gt | TokenKind::Shr | TokenKind::GtEq)
    }

    /// Consume one type-closing '>'. A lexed '>>' or '>=' is split in place:
    /// the first '>' closes the current generic list and the remainder stays
    /// available as the next token for an enclosing list or following '='.
    fn expect_type_gt(&mut self) -> PResult<usize> {
        self.skip_newlines();
        match self.peek().kind {
            TokenKind::Gt => {
                let tok = self.advance();
                Ok(tok.span.end)
            }
            TokenKind::Shr | TokenKind::GtEq => {
                let tok = &mut self.tokens[self.pos];
                let consumed_end = tok.span.start + 1;
                let was_shr = matches!(&tok.kind, TokenKind::Shr);
                tok.kind = if was_shr { TokenKind::Gt } else { TokenKind::Assign };
                tok.col += 1;
                tok.span.start += 1;
                Ok(consumed_end)
            }
            _ => Err(self.error(format!(
                "expected '>', found {}",
                describe(&self.peek().kind)
            ))),
        }
    }

    /// Consume a lambda/arm `=>`. A preceding generic type ending in `>`
    /// immediately followed by `=>` lexes `>=` + `>`; splitting the `>=`
    /// leaves an adjacent `=` and `>`, which together are this arrow.
    fn expect_arrow(&mut self) -> PResult<()> {
        if self.suppress_newlines > 0 {
            self.skip_newlines();
        }
        if self.check(&TokenKind::Arrow) {
            self.bump();
            return Ok(());
        }
        if self.check(&TokenKind::Assign) {
            let assign_end = self.peek().span.end;
            if let Some(next) = self.tokens.get(self.pos + 1) {
                if matches!(next.kind, TokenKind::Gt) && next.span.start == assign_end {
                    self.bump();
                    self.bump();
                    return Ok(());
                }
            }
        }
        Err(self.error(format!("expected '=>', found {}", describe(&self.peek().kind))))
    }

    fn parse_optional_return_type(&mut self) -> PResult<Option<Type>> {
        if !self.lookahead(&TokenKind::TypeArrow) {
            return Ok(None);
        }
        self.skip_newlines();
        self.bump(); // '->'
        self.skip_newlines();
        Ok(Some(self.parse_type()?))
    }

    /// enum Name<T> { Variant { fields }, ... } — top level only
    /// (enforced by the caller via parse_statement's top_level flag).
    fn parse_enum_decl(&mut self, line: usize) -> PResult<Stmt> {
        self.bump(); // 'enum'
        self.skip_newlines();
        let name = match self.advance().kind {
            TokenKind::Ident(name) => name,
            other => return Err(self.error(format!("expected enum name after 'enum', found {}", describe(&other)))),
        };
        self.skip_newlines();
        let type_params = if self.check(&TokenKind::Lt) {
            self.parse_type_params()?
        } else {
            Vec::new()
        };
        self.skip_newlines();
        self.expect(&TokenKind::LBrace, "'{'")?;
        self.skip_newlines();
        if self.check(&TokenKind::RBrace) {
            return Err(self.error("enum declaration must declare at least one variant"));
        }
        let mut variants: Vec<EnumVariantDecl> = Vec::new();
        let mut seen_variants: HashSet<String> = HashSet::new();
        loop {
            self.skip_newlines();
            let vname = match self.advance().kind {
                TokenKind::Ident(name) => name,
                other => return Err(self.error(format!("expected variant name, found {}", describe(&other)))),
            };
            if !seen_variants.insert(vname.clone()) {
                return Err(self.error(format!("duplicate variant '{}' in enum {}", vname, name)));
            }
            let mut fields: Vec<TypedField> = Vec::new();
            let mut seen_fields: HashSet<String> = HashSet::new();
            self.skip_newlines();
            if self.eat(&TokenKind::LBrace) {
                self.skip_newlines();
                if !self.check(&TokenKind::RBrace) {
                    loop {
                        self.skip_newlines();
                        let field_line = self.peek().line;
                        let field = match self.advance().kind {
                            TokenKind::Ident(f) => f,
                            other => return Err(self.error(format!("expected field name, found {}", describe(&other)))),
                        };
                        if !seen_fields.insert(field.clone()) {
                            return Err(self.error(format!("duplicate field '{}' in variant {}.{}", field, name, vname)));
                        }
                        let ty = if self.eat(&TokenKind::Colon) {
                            self.skip_newlines();
                            Some(self.parse_type()?)
                        } else {
                            None
                        };
                        fields.push(TypedField { line: field_line, name: field, ty });
                        self.skip_newlines();
                        if !self.eat(&TokenKind::Comma) { break; }
                        self.skip_newlines();
                        if self.check(&TokenKind::RBrace) { break; }
                    }
                }
                self.skip_newlines();
                self.expect(&TokenKind::RBrace, "'}'")?;
            }
            variants.push(EnumVariantDecl { name: vname, fields });
            self.skip_newlines();
            if !self.eat(&TokenKind::Comma) { break; }
            self.skip_newlines();
            if self.check(&TokenKind::RBrace) { break; }
        }
        self.skip_newlines();
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Stmt { line, kind: StmtKind::EnumDecl { name, type_params, variants } })
    }

    fn parse_dotted_name(&mut self) -> PResult<Vec<String>> {
        let mut segments = vec![self.parse_import_ident("module name")?];
        while self.eat(&TokenKind::Dot) {
            segments.push(self.parse_import_ident("module name segment")?);
        }
        Ok(segments)
    }

    /// After a ',' in a from-import list, decide whether the next identifier
    /// is another import item or the start of the next statement (skipping
    /// newline tokens): a trailing comma followed by a call/assignment/
    /// postfix statement must not swallow that statement, while a following
    /// item (possibly on the next line, since ',' continues a statement)
    /// is still consumed.
    fn import_item_continues(&self) -> bool {
        let skip_newlines_from = |mut i: usize| {
            while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) { i += 1; }
            i
        };
        let item = skip_newlines_from(self.pos);
        if !matches!(self.tokens.get(item).map(|t| &t.kind), Some(TokenKind::Ident(_))) { return false; }
        let after = skip_newlines_from(item + 1);
        match self.tokens.get(after).map(|t| &t.kind) {
            Some(TokenKind::LParen)
            | Some(TokenKind::LBracket)
            | Some(TokenKind::Dot)
            | Some(TokenKind::Assign)
            | Some(TokenKind::PlusEq)
            | Some(TokenKind::MinusEq)
            | Some(TokenKind::StarEq)
            | Some(TokenKind::SlashEq)
            | Some(TokenKind::PercentEq)
            | Some(TokenKind::StarStarEq)
            | Some(TokenKind::Plus)
            | Some(TokenKind::Minus)
            | Some(TokenKind::Star)
            | Some(TokenKind::Slash)
            | Some(TokenKind::Percent)
            | Some(TokenKind::EqEq)
            | Some(TokenKind::NotEq)
            | Some(TokenKind::Lt)
            | Some(TokenKind::LtEq)
            | Some(TokenKind::Gt)
            | Some(TokenKind::GtEq)
            | Some(TokenKind::Arrow)
            | Some(TokenKind::Colon) => false,
            _ => true,
        }
    }

    fn parse_import_ident(&mut self, what: &str) -> PResult<String> {
        // Called only where a token is required (after 'import'/'from'/'as'/
        // '.'/','), so a newline here continues the incomplete declaration.
        self.skip_newlines();
        if matches!(self.peek().kind, TokenKind::Ident(_)) {
            if let TokenKind::Ident(name) = self.advance().kind {
                return Ok(name);
            }
        }
        let tok = self.peek();
        let msg = format!("expected {}, found {}", what, describe(&tok.kind));
        Err(ParseError {
            msg,
            line: tok.line,
            col: tok.col,
            span: tok.span,
            is_eof: matches!(tok.kind, TokenKind::Eof),
        })
    }



    fn parse_record_decl(&mut self, line: usize) -> PResult<Stmt> {
        self.bump(); // 'record'
        self.skip_newlines();
        if self.peek_tag() != TokTag::Ident {
            let other = describe(&self.peek().kind);
            return Err(self.error(format!("expected record name after 'record', found {}", other)));
        }
        let name = match self.advance().kind {
            TokenKind::Ident(name) => name,
            _ => unreachable!(),
        };
        self.skip_newlines();
        let type_params = if self.check(&TokenKind::Lt) {
            self.parse_type_params()?
        } else {
            Vec::new()
        };
        self.skip_newlines();
        self.expect(&TokenKind::LBrace, "'{'")?;
        self.suppress_newlines += 1;
        self.skip_newlines();
        let mut fields: Vec<TypedField> = Vec::new();
        let mut seen_fields: HashSet<String> = HashSet::new();
        if !self.check(&TokenKind::RBrace) {
            loop {
                self.skip_newlines();
                if self.peek_tag() != TokTag::Ident {
                    let other = describe(&self.peek().kind);
                    return Err(self.error(format!("expected field name in record {}, found {}", name, other)));
                }
                let field_line = self.peek().line;
                let field = match self.advance().kind {
                    TokenKind::Ident(name) => name,
                    _ => unreachable!(),
                };
                if !seen_fields.insert(field.clone()) {
                    return Err(self.error_at(&self.tokens[self.pos - 1], format!("duplicate field '{}' in record {}", field, name)));
                }
                let ty = if self.eat(&TokenKind::Colon) {
                    self.skip_newlines();
                    Some(self.parse_type()?)
                } else {
                    None
                };
                fields.push(TypedField { line: field_line, name: field, ty });
                if !self.eat(&TokenKind::Comma) { break; }
                self.skip_newlines();
                if self.check(&TokenKind::RBrace) { break; }
            }
        }
        self.skip_newlines();
        self.expect(&TokenKind::RBrace, "'}'")?;
        self.suppress_newlines -= 1;
        Ok(Stmt { line, kind: StmtKind::RecordDecl { name, type_params, fields } })
    }

    fn is_construct_ahead(&self) -> bool {
        let skip = |mut j: usize| {
            if self.suppress_newlines > 0 {
                while matches!(self.tokens.get(j).map(|t| &t.kind), Some(TokenKind::Newline)) { j += 1; }
            }
            j
        };
        let mut i = self.pos + 1;
        loop {
            i = skip(i);
            if matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Dot)) {
                let j = skip(i + 1);
                if matches!(self.tokens.get(j).map(|t| &t.kind), Some(TokenKind::Ident(_))) {
                    i = j + 1;
                    continue;
                }
            }
            break;
        }
        let i = skip(i);
        matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::LBrace))
    }

    fn parse_construct(&mut self, line: usize, first_name: String) -> PResult<Expr> {
        let mut head = Expr { line, kind: ExprKind::Var(first_name) };
        loop {
            self.skip_ignored_newlines();
            if !self.check(&TokenKind::Dot) { break; }
            let dot_line = self.peek().line;
            self.bump();
            self.skip_ignored_newlines();
            match self.advance().kind {
                TokenKind::Ident(seg) => {
                    head = Expr { line: dot_line, kind: ExprKind::Get(Box::new(head), seg) };
                }
                other => return Err(self.error(format!("expected name after '.', found {}", describe(&other)))),
            }
        }
        self.expect(&TokenKind::LBrace, "'{'")?;
        let saved_construct = self.allow_construct;
        self.allow_construct = true;
        self.suppress_newlines += 1;
        self.skip_newlines();
        let mut fields: Vec<(String, Expr)> = Vec::new();
        if !self.check(&TokenKind::RBrace) {
            loop {
                self.skip_newlines();
                if self.peek_tag() != TokTag::Ident {
                    let other = describe(&self.peek().kind);
                    return Err(self.error(format!("expected field name in record literal, found {}", other)));
                }
                let field = match self.advance().kind {
                    TokenKind::Ident(name) => name,
                    _ => unreachable!(),
                };
                self.expect(&TokenKind::Colon, "':'")?;
                self.skip_newlines();
                let value = self.parse_expr()?;
                fields.push((field, value));
                if !self.eat(&TokenKind::Comma) { break; }
                self.skip_newlines();
                if self.check(&TokenKind::RBrace) { break; }
            }
        }
        self.skip_newlines();
        self.expect(&TokenKind::RBrace, "'}'")?;
        self.suppress_newlines -= 1;
        self.allow_construct = saved_construct;
        Ok(Expr { line, kind: ExprKind::Construct { head: Box::new(head), fields } })
    }

    fn is_named_async_function_start(&self) -> bool {
        let mut i = self.pos + 1;
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) { i += 1; }
        if !matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::FunctionKw)) { return false; }
        i += 1;
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) { i += 1; }
        matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Ident(_)))
    }

    /// Function definition statement: '[async] function name(params) { body }'.
    /// The current token is 'async' (when `is_async`) or 'function'.
    fn parse_fn_def(&mut self, line: usize, is_async: bool) -> PResult<Stmt> {
        if is_async {
            self.bump(); // 'async'
            self.skip_newlines();
        }
        self.bump(); // 'function'
        self.skip_newlines();
        let name = match self.advance().kind {
            TokenKind::Ident(name) => name,
            other => return Err(self.error(format!("expected function name after 'function', found {}", describe(&other)))),
        };
        // Note: advance() already moved past; error line uses following token, acceptable.
        self.skip_newlines();
        let type_params = if self.check(&TokenKind::Lt) {
            self.parse_type_params()?
        } else {
            Vec::new()
        };
        let params = self.parse_params()?;
        let return_type = self.parse_optional_return_type()?.map(Box::new);
        let saved_await = self.await_context;
        self.await_context = if is_async { AwaitContext::Allowed } else { AwaitContext::SyncFunction };
        let parsed_body = self.parse_braced_block();
        self.await_context = saved_await;
        let body = parsed_body?;
        Ok(Stmt {
            line,
            kind: StmtKind::FnDef { name, type_params, params, return_type, body, is_async },
        })
    }

    fn is_named_function_start(&self) -> bool {
        let mut i = self.pos + 1;
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) { i += 1; }
        matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Ident(_)))
    }

    fn parse_params(&mut self) -> PResult<Vec<Param>> {
        self.skip_newlines();
        self.expect(&TokenKind::LParen, "'('")?;
        let saved_allow = self.allow_construct;
        self.allow_construct = true;
        self.suppress_newlines += 1;
        self.skip_newlines();
        let mut params: Vec<Param> = Vec::new();
        let mut seen_params: HashSet<String> = HashSet::new();
        let mut seen_default = false;
        if !self.check(&TokenKind::RParen) {
            loop {
                self.skip_newlines();
                let name_tok = self.advance();
                let name_line = name_tok.line;
                let name_col = name_tok.col;
                let name_span = name_tok.span;
                let name = match name_tok.kind {
                    TokenKind::Ident(name) => name,
                    other => return Err(self.error(format!("expected parameter name, found {}", describe(&other)))),
                };
                if !seen_params.insert(name.clone()) {
                    return Err(ParseError {
                        msg: format!("duplicate parameter '{}'", name),
                        line: name_line,
                        col: name_col,
                        span: name_span,
                        is_eof: false,
                    });
                }
                let ty = if self.eat(&TokenKind::Colon) {
                    self.skip_newlines();
                    Some(self.parse_type()?)
                } else {
                    None
                };
                let default = if self.eat(&TokenKind::Assign) {
                    seen_default = true;
                    self.skip_newlines();
                    // 'await' is never allowed in a parameter default (SPEC 6.7).
                    let saved_await = self.await_context;
                    self.await_context = AwaitContext::ParamDefault;
                    let parsed_default = self.parse_expr();
                    self.await_context = saved_await;
                    Some(Box::new(parsed_default?))
                } else {
                    if seen_default {
                        let prev = params.last().map(|p| p.name.as_str()).unwrap_or("");
                        return Err(ParseError {
                            msg: format!("required parameter '{}' cannot follow parameter '{}' with a default value", name, prev),
                            line: name_line,
                            col: name_col,
                            span: name_span,
                            is_eof: false,
                        });
                    }
                    None
                };
                params.push(Param { line: name_line, name, ty, default });
                if !self.eat(&TokenKind::Comma) { break; }
                self.skip_newlines();
                if self.check(&TokenKind::RParen) { break; }
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        self.suppress_newlines -= 1;
        self.allow_construct = saved_allow;
        Ok(params)
    }

    /// True when the '(' at the current position opens an arrow parameter
    /// list: its matching ')' is immediately followed by '=>'. Matching
    /// considers parentheses only (every other token kind is inert) and
    /// stops at Eof, exactly like the forward scan this replaced; the
    /// table is built in one stack pass over the suffix starting at the
    /// first queried '(' (pos never moves backward, and tokens at or
    /// after pos are unmutated when first queried).
    fn is_arrow_ahead(&self) -> bool {
        if !self.check(&TokenKind::LParen) { return false; }
        let open = self.pos;
        let matches = self.paren_matches.get_or_init(|| Self::matching_parens(&self.tokens, open));
        let close = matches[open];
        close >= 0 && matches!(self.tokens.get(close as usize + 1).map(|t| &t.kind), Some(TokenKind::Arrow))
    }

    /// For every '(' at or after `from`, the index of its matching ')' or
    /// -1. One stack pass; an Eof token clears the stack so a '(' never
    /// matches across it (and a later '(' matches in its own segment).
    fn matching_parens(tokens: &[Token], from: usize) -> Vec<i32> {
        let mut table = vec![-1; tokens.len()];
        let mut stack: Vec<usize> = Vec::new();
        for (i, tok) in tokens.iter().enumerate().skip(from) {
            match tok.kind {
                TokenKind::LParen => stack.push(i),
                TokenKind::RParen => {
                    if let Some(open) = stack.pop() {
                        table[open] = i as i32;
                    }
                }
                TokenKind::Eof => stack.clear(),
                _ => {}
            }
        }
        table
    }

    /// After `=>`: the body is a single expression, desugared to `return expr`.
    fn parse_arrow_function(&mut self, line: usize, params: Vec<Param>, is_async: bool) -> PResult<Expr> {
        let saved = self.allow_construct;
        let saved_await = self.await_context;
        self.allow_construct = true;
        self.await_context = if is_async { AwaitContext::Allowed } else { AwaitContext::SyncFunction };
        self.skip_newlines();
        let parsed_body = self.parse_delimited_expr();
        self.allow_construct = saved;
        self.await_context = saved_await;
        let body_expr = parsed_body?;
        let body = vec![Stmt { line, kind: StmtKind::Return(Some(body_expr)) }];
        Ok(Expr {
            line,
            kind: ExprKind::Function {
                name: None,
                type_params: Vec::new(),
                params,
                return_type: None,
                body,
                is_async,
            },
        })
    }

    /// Function expression: `function [name]<type_params>(params) -> R { body }`
    /// (name/type params/return type optional; SPEC §3).
    fn parse_function_expr(&mut self, line: usize, is_async: bool) -> PResult<Expr> {
        self.bump(); // 'function'
        self.skip_newlines();
        let name = if matches!(self.peek().kind, TokenKind::Ident(_)) {
            match self.advance().kind {
                TokenKind::Ident(name) => Some(name),
                _ => unreachable!(),
            }
        } else {
            None
        };
        self.skip_newlines();
        let type_params = if self.check(&TokenKind::Lt) {
            self.parse_type_params()?
        } else {
            Vec::new()
        };
        let params = self.parse_params()?;
        let return_type = self.parse_optional_return_type()?.map(Box::new);
        let saved_await = self.await_context;
        self.await_context = if is_async { AwaitContext::Allowed } else { AwaitContext::SyncFunction };
        let parsed_body = self.parse_braced_block();
        self.await_context = saved_await;
        let body = parsed_body?;
        Ok(Expr {
            line,
            kind: ExprKind::Function { name, type_params, params, return_type, body, is_async },
        })
    }

    /// Async primary: 'async function ...' or an async arrow lambda.
    /// 'async' is only valid before 'function' or a lambda (SPEC 3.2/6.7);
    /// anything else is a parse error, never an identifier.
    fn parse_async_expr(&mut self, line: usize) -> PResult<Expr> {
        self.bump(); // 'async'
        self.skip_newlines();
        match self.peek_tag() {
            TokTag::FunctionKw => self.parse_function_expr(line, true),
            TokTag::Ident
                if !self.guard_no_lambda
                    && matches!(self.tokens.get(self.pos + 1).map(|t| &t.kind), Some(TokenKind::Arrow)) =>
            {
                let param_line = self.peek().line;
                let name = match self.advance().kind {
                    TokenKind::Ident(name) => name,
                    _ => unreachable!(),
                };
                self.bump(); // =>
                self.parse_arrow_function(line, vec![Param { line: param_line, name, ty: None, default: None }], true)
            }
            TokTag::LParen if !self.guard_no_lambda && self.is_arrow_ahead() => {
                let params = self.parse_params()?;
                self.expect_arrow()?;
                self.parse_arrow_function(line, params, true)
            }
            _ => {
                let msg = format!("expected 'function' or a lambda after 'async', found {}", describe(&self.peek().kind));
                Err(self.error(msg))
            }
        }
    }

    fn valid_pattern(expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Var(_) => true,
            ExprKind::List(items) => items.iter().all(Self::valid_pattern),
            _ => false,
        }
    }

    fn can_start_expr(&self) -> bool {
        match &self.peek().kind {
            TokenKind::Eof | TokenKind::RBrace | TokenKind::Else | TokenKind::Elif | TokenKind::Semi | TokenKind::Newline => false,
            // `if` and `function` are allowed here: `return if cond { a } else { b }`
            // is an if-expression and `return function() { ... }` a function value.
            TokenKind::While | TokenKind::For | TokenKind::Return | TokenKind::Break | TokenKind::Continue | TokenKind::Try | TokenKind::Catch | TokenKind::Finally | TokenKind::Throw | TokenKind::ImportKw | TokenKind::FromKw | TokenKind::AsKw | TokenKind::IsKw => false,

            _ => true,
        }
    }

    pub fn parse_expr(&mut self) -> PResult<Expr> {
        self.enter_nesting(EXPR_NESTING_COST)?;
        self.skip_ignored_newlines();
        let result = self.parse_or();
        self.nesting_cost -= EXPR_NESTING_COST;
        result
    }

    fn binary<F>(&mut self, ops: &[(TokenKind, BinaryOp)], next: F) -> PResult<Expr>
    where
        F: Fn(&mut Self) -> PResult<Expr>,
    {
        let mut left = next(self)?;
        loop {
            if self.suppress_newlines > 0 {
                self.skip_newlines();
            } else if self.at_newline() {
                // An operator at the start of a new line does not continue.
                return Ok(left);
            }
            let mut matched = None;
            for (tok, op) in ops {
                if self.check(tok) { matched = Some(*op); break; }
            }
            let Some(op) = matched else { return Ok(left) };
            // In a match arm body/guard, an operator starting a new line
            // does not continue the expression (the next arm begins).
            if self.at_line_boundary() { return Ok(left); }
            let line = self.peek().line;
            self.bump();
            // A trailing operator continues onto the next line.
            self.skip_newlines();
            let right = next(self)?;
            left = Expr { line, kind: ExprKind::Binary(op, Box::new(left), Box::new(right)) };
        }
    }

    fn parse_or(&mut self) -> PResult<Expr> { self.binary(&[(TokenKind::OrKw, BinaryOp::Or)], Self::parse_and) }
    fn parse_and(&mut self) -> PResult<Expr> { self.binary(&[(TokenKind::AndKw, BinaryOp::And)], Self::parse_not) }
    // `not` binds looser than comparisons (Python-style): `not a == b` means `not (a == b)`.
    fn parse_not(&mut self) -> PResult<Expr> {
        if self.check(&TokenKind::NotKw) {
            let line = self.peek().line;
            self.bump();
            self.skip_newlines();
            let operand = self.with_depth(|p| p.parse_not())?;
            return Ok(Expr { line, kind: ExprKind::Unary(UnaryOp::Not, Box::new(operand)) });
        }
        self.parse_comparison()
    }
    /// Comparisons, equality and membership share one precedence level and
    /// are non-associative (SPEC 3.3, 4.5, 5.3): after one such operator
    /// and its right operand, a second such operator without parentheses is
    /// a parse error (no chaining, e.g. 1 < 2 < 3 or x in ys in zs).
    fn parse_comparison(&mut self) -> PResult<Expr> {
        let left = self.parse_bitor()?;
        if self.suppress_newlines > 0 {
            self.skip_newlines();
        } else if self.at_newline() {
            // A comparison operator at the start of a new line does not continue.
            return Ok(left);
        }
        if self.check(&TokenKind::IsKw) {
            let line = self.peek().line;
            self.bump();
            self.skip_newlines();
            let ty = self.parse_type()?;
            if self.chained_comparison_ahead() {
                return Err(self.error(
                    "comparison operators cannot be chained; use parentheses to group comparisons",
                ));
            }
            return Ok(Expr { line, kind: ExprKind::TypeTest { value: Box::new(left), ty: Box::new(ty) } });
        }
        let Some(op) = self.comparison_op() else { return Ok(left) };
        let line = self.peek().line;
        self.bump();
        self.skip_newlines();
        let right = self.parse_bitor()?;
        if self.chained_comparison_ahead() {
            return Err(self.error(
                "comparison operators cannot be chained; use parentheses to group comparisons",
            ));
        }
        Ok(Expr { line, kind: ExprKind::Binary(op, Box::new(left), Box::new(right)) })
    }
    /// True when another comparison operator follows, skipping newlines.
    /// Consumes intervening newlines (landing on the operator) only when one
    /// is found, so the chained error points at the second operator even
    /// across lines, while a non-operator next line still ends the statement.
    fn is_comparison_token(kind: &TokenKind) -> bool {
        matches!(
            kind,
            TokenKind::EqEq
                | TokenKind::NotEq
                | TokenKind::Lt
                | TokenKind::LtEq
                | TokenKind::Gt
                | TokenKind::GtEq
                | TokenKind::In
                | TokenKind::IsKw
        )
    }
    fn chained_comparison_ahead(&mut self) -> bool {
        if self.suppress_newlines > 0 {
            self.skip_newlines();
            return Self::is_comparison_token(&self.peek().kind);
        }
        let mut i = self.pos;
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) { i += 1; }
        let found = self.tokens.get(i).map(|t| Self::is_comparison_token(&t.kind)).unwrap_or(false);
        if found { self.pos = i; }
        found
    }
    fn comparison_op(&self) -> Option<BinaryOp> {
        Some(match &self.peek().kind {
            TokenKind::EqEq => BinaryOp::Eq,
            TokenKind::NotEq => BinaryOp::NotEq,
            TokenKind::Lt => BinaryOp::Lt,
            TokenKind::LtEq => BinaryOp::LtEq,
            TokenKind::Gt => BinaryOp::Gt,
            TokenKind::GtEq => BinaryOp::GtEq,
            TokenKind::In => BinaryOp::In,
            _ => return None,
        })
    }
    fn parse_bitor(&mut self) -> PResult<Expr> {
        self.binary(&[(TokenKind::Pipe, BinaryOp::BitOr)], Self::parse_bitxor)
    }
    fn parse_bitxor(&mut self) -> PResult<Expr> {
        self.binary(&[(TokenKind::Caret, BinaryOp::BitXor)], Self::parse_bitand)
    }
    fn parse_bitand(&mut self) -> PResult<Expr> {
        self.binary(&[(TokenKind::Amp, BinaryOp::BitAnd)], Self::parse_shift)
    }
    fn parse_shift(&mut self) -> PResult<Expr> {
        self.binary(&[(TokenKind::Shl, BinaryOp::Shl), (TokenKind::Shr, BinaryOp::Shr)], Self::parse_term)
    }
    fn parse_term(&mut self) -> PResult<Expr> {
        self.binary(&[(TokenKind::Plus, BinaryOp::Add), (TokenKind::Minus, BinaryOp::Sub)], Self::parse_factor)
    }
    fn parse_factor(&mut self) -> PResult<Expr> {
        self.binary(&[(TokenKind::Star, BinaryOp::Mul), (TokenKind::Slash, BinaryOp::Div), (TokenKind::Percent, BinaryOp::Rem)], Self::parse_unary)
    }

    fn parse_unary(&mut self) -> PResult<Expr> {
        match self.peek().kind {
            TokenKind::Minus => {
                let line = self.peek().line;
                self.bump();
                self.skip_newlines();
                let operand = self.with_depth(|p| p.parse_unary())?;
                Ok(Expr { line, kind: ExprKind::Unary(UnaryOp::Neg, Box::new(operand)) })
            }
            TokenKind::Tilde => {
                let line = self.peek().line;
                self.bump();
                self.skip_newlines();
                let operand = self.with_depth(|p| p.parse_unary())?;
                Ok(Expr { line, kind: ExprKind::Unary(UnaryOp::BitNot, Box::new(operand)) })
            }
            TokenKind::AwaitKw => {
                match self.await_context {
                    AwaitContext::SyncFunction => {
                        return Err(self.error("'await' is only allowed inside an async function or at the top level"));
                    }
                    AwaitContext::ParamDefault => {
                        return Err(self.error("'await' is not allowed in parameter default expressions"));
                    }
                    AwaitContext::Allowed => {}
                }
                let line = self.peek().line;
                self.bump();
                // A trailing 'await' continues onto the next line, like 'not'.
                self.skip_newlines();
                let operand = self.with_depth(|p| p.parse_unary())?;
                Ok(Expr { line, kind: ExprKind::Unary(UnaryOp::Await, Box::new(operand)) })
            }

            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> PResult<Expr> {
        let left = self.parse_postfix()?;
        if self.suppress_newlines > 0 {
            self.skip_newlines();
        } else if self.at_newline() {
            return Ok(left);
        }
        if self.check(&TokenKind::StarStar) && !self.at_line_boundary() {
            let line = self.peek().line;
            self.bump();
            self.skip_newlines();
            // Right-associative; parse_unary on the right allows `2 ** -1`.
            let right = self.with_depth(|p| p.parse_unary())?;
            return Ok(Expr { line, kind: ExprKind::Binary(BinaryOp::Pow, Box::new(left), Box::new(right)) });
        }
        Ok(left)
    }

    fn parse_postfix(&mut self) -> PResult<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.suppress_newlines > 0 {
                self.skip_newlines();
            } else if self.at_newline() {
                // Only a fluent '.name' on a new line continues the expression.
                // '(' or '[' on a new line starts a new statement.
                if self.lookahead(&TokenKind::Dot) {
                    self.skip_newlines();
                } else {
                    return Ok(expr);
                }
            }
            let line = self.peek().line;
            // A call/index opener on a new line does not continue the
            // expression in line-strict contexts; a `.name` fluent chain
            // on a new line still does.
            if self.at_line_boundary()
                && matches!(self.peek().kind, TokenKind::LParen | TokenKind::LBracket)
            {
                return Ok(expr);
            }
            match self.peek_tag() {
                TokTag::LParen => {
                    expr = self.parse_call_postfix(line, expr)?;
                }
                TokTag::LBracket => {
                    expr = self.parse_index_or_slice_postfix(line, expr)?;
                }
                TokTag::Other if self.check(&TokenKind::Dot) => {
                    self.bump();
                    self.skip_newlines();
                    match self.advance().kind {
                        TokenKind::Ident(name) => { expr = Expr { line, kind: ExprKind::Get(Box::new(expr), name) }; }
                        other => return Err(self.error(format!("expected name after '.', found {}", describe(&other)))),
                    }
                }
                _ => return Ok(expr),
            }
        }
    }

    fn parse_call_postfix(&mut self, line: usize, callee: Expr) -> PResult<Expr> {
        self.bump();
        let saved = self.allow_construct;
        self.allow_construct = true;
        self.suppress_newlines += 1;
        self.skip_newlines();
        let mut args: Vec<CallArg> = Vec::new();
        let mut keyword_names: HashSet<String> = HashSet::new();
        let mut seen_keyword = false;
        if !self.check(&TokenKind::RParen) {
            loop {
                // Keyword argument: IDENT '=' expr. Only the single
                // '=' token counts, so `f(a == 1)` stays positional.
                let is_keyword = if matches!(self.peek().kind, TokenKind::Ident(_)) {
                    let mut next = self.pos + 1;
                    while matches!(self.tokens.get(next).map(|t| &t.kind), Some(TokenKind::Newline)) { next += 1; }
                    matches!(self.tokens.get(next).map(|t| &t.kind), Some(TokenKind::Assign))
                } else {
                    false
                };
                if is_keyword {
                    let name_line = self.peek().line;
                    let name_col = self.peek().col;
                    let name_span = self.peek().span;
                    let name = match self.advance().kind {
                        TokenKind::Ident(name) => name,
                        _ => unreachable!(),
                    };
                    self.skip_newlines();
                    self.bump(); // '='
                    self.skip_newlines();
                    if !keyword_names.insert(name.clone()) {
                        return Err(ParseError {
                            msg: format!("duplicate keyword argument '{}'", name),
                            line: name_line,
                            col: name_col,
                            span: name_span,
                            is_eof: false,
                        });
                    }
                    seen_keyword = true;
                    let value = self.parse_delimited_expr()?;
                    args.push(CallArg { keyword: Some(name), expr: value });
                } else {
                    if seen_keyword {
                        return Err(self.error("positional argument follows keyword argument"));
                    }
                    let value = self.parse_delimited_expr()?;
                    args.push(CallArg { keyword: None, expr: value });
                }
                if !self.eat(&TokenKind::Comma) { break; }
                self.skip_newlines();
                if self.check(&TokenKind::RParen) { break; }
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        self.allow_construct = saved;
        self.suppress_newlines -= 1;
        Ok(Expr { line, kind: ExprKind::Call(Box::new(callee), args) })
    }

    fn parse_index_or_slice_postfix(&mut self, line: usize, object: Expr) -> PResult<Expr> {
        self.bump();
        let saved = self.allow_construct;
        self.allow_construct = true;
        self.suppress_newlines += 1;
        self.skip_newlines();
        let start = if self.check(&TokenKind::Colon) { None } else { Some(Box::new(self.parse_delimited_expr()?)) };
        if self.eat(&TokenKind::Colon) {
            self.skip_newlines();
            let stop = if self.check(&TokenKind::Colon) || self.check(&TokenKind::RBracket) { None } else { Some(Box::new(self.parse_delimited_expr()?)) };
            let step = if self.eat(&TokenKind::Colon) {
                self.skip_newlines();
                if self.check(&TokenKind::RBracket) { None } else { Some(Box::new(self.parse_delimited_expr()?)) }
            } else { None };
            self.expect(&TokenKind::RBracket, "']'")?;
            self.allow_construct = saved;
            self.suppress_newlines -= 1;
            Ok(Expr { line, kind: ExprKind::Slice { object: Box::new(object), start, stop, step } })
        } else {
            self.expect(&TokenKind::RBracket, "']'")?;
            self.allow_construct = saved;
            self.suppress_newlines -= 1;
            let index = start.expect("index checked above");
            Ok(Expr { line, kind: ExprKind::Index(Box::new(object), index) })
        }
    }
    /// if-expression: `if cond { expr } (elif cond { expr })* (else if_expr | else { expr })?`
    /// `elif` is `else if` sugar: an elif branch becomes a nested if-expression
    /// in `else_expr` (the `else` part is optional and yields `none` when absent).
    /// The current token must be `if` or `elif`; each branch is exactly one
    /// expression (a following token other than `}` is a parse error).
    fn parse_if_expr(&mut self, line: usize) -> PResult<Expr> {
        self.bump(); // 'if' or 'elif'
        // The condition is a block-header expression; branch expressions
        // sit inside braces, where construction literals are recognized
        // but keep block-like line sensitivity.
        self.skip_newlines();
        let cond = self.parse_block_header_expr()?;
        let saved_allow = self.allow_construct;
        self.skip_newlines();
        self.expect(&TokenKind::LBrace, "'{'")?;
        // A branch holds exactly one expression: treat its braces like a
        // block body for line sensitivity (restore any outer suppression),
        // and construction literals are recognized inside the branch.
        let saved = std::mem::replace(&mut self.suppress_newlines, 0);
        self.allow_construct = true;
        self.skip_newlines();
        let then_expr = self.parse_delimited_expr()?;
        self.skip_newlines();
        self.allow_construct = saved_allow;
        let then_end = self.expect(&TokenKind::RBrace, "'}'");
        self.suppress_newlines = saved;
        then_end?;
        let else_expr = if self.probe_after_newlines(&TokenKind::Elif) {
            let elif_line = self.peek().line;
            self.with_depth(|p| p.parse_if_expr(elif_line))?
        } else if self.eat_else() {
            self.skip_newlines();
            if self.check(&TokenKind::If) {
                let if_line = self.peek().line;
                self.with_depth(|p| p.parse_if_expr(if_line))?
            } else {
                self.skip_newlines();
                self.expect(&TokenKind::LBrace, "'{'")?;
                let saved = std::mem::replace(&mut self.suppress_newlines, 0);
                self.allow_construct = true;
                self.skip_newlines();
                let expr = self.parse_delimited_expr()?;
                self.skip_newlines();
                self.allow_construct = saved_allow;
                let else_end = self.expect(&TokenKind::RBrace, "'}'");
                self.suppress_newlines = saved;
                else_end?;
                expr
            }
        } else {
            Expr { line, kind: ExprKind::NoneLit }
        };
        Ok(Expr { line, kind: ExprKind::IfExpr { cond: Box::new(cond), then_expr: Box::new(then_expr), else_expr: Box::new(else_expr) } })
    }

    /// match scrutinee { pattern [if guard] => body, ... } (spec 6.6).
    fn parse_match_expr(&mut self, line: usize) -> PResult<Expr> {
        self.bump(); // 'match'
        self.skip_newlines();
        // The scrutinee is a block-header expression: a construction
        // literal at its start must be parenthesized.
        let scrutinee = self.parse_block_header_expr()?;
        self.skip_newlines();
        self.expect(&TokenKind::LBrace, "'{'")?;
        self.skip_semis();
        if self.check(&TokenKind::RBrace) {
            return Err(self.error("match requires at least one arm"));
        }
        let mut arms: Vec<MatchArm> = Vec::new();
        loop {
            self.skip_semis();
            if self.check(&TokenKind::RBrace) { break; }
            let mut bindings: HashSet<String> = HashSet::new();
            let pattern = self.parse_pattern(&mut bindings)?;
            self.skip_newlines();
            let guard = if self.eat(&TokenKind::If) {
                self.skip_newlines();
                let saved = self.swap_modes(false, true, true);
                self.guard_no_lambda = true;
                let guard = self.parse_expr();
                self.restore_modes(saved);
                Some(guard?)
            } else { None };
            self.skip_newlines();
            self.expect_arrow()?;
            self.skip_newlines();
            // A brace immediately after the arrow opens a block arm body,
            // not a map literal; parenthesize a map arm body.
            let body = if self.check(&TokenKind::LBrace) {
                MatchBody::Block(self.parse_braced_block()?)
            } else {
                let saved = self.swap_modes(false, true, true);
                let body = self.parse_expr();
                self.restore_modes(saved);
                MatchBody::Expr(body?)
            };
            arms.push(MatchArm { pattern, guard, body });
            self.skip_semis();
            if self.check(&TokenKind::RBrace) { break; }
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Expr { line, kind: ExprKind::Match { scrutinee: Box::new(scrutinee), arms } })
    }

    fn register_pattern_binding(&self, bindings: &mut HashSet<String>, name: &str) -> PResult<()> {
        if !bindings.insert(name.to_string()) {
            return Err(self.error(format!("duplicate binding '{}' in pattern", name)));
        }
        Ok(())
    }

    fn parse_pattern(&mut self, bindings: &mut HashSet<String>) -> PResult<Pattern> {
        self.enter_nesting(EXPR_NESTING_COST)?;
        let result = self.parse_pattern_inner(bindings);
        self.nesting_cost -= EXPR_NESTING_COST;
        result
    }

    fn parse_pattern_inner(&mut self, bindings: &mut HashSet<String>) -> PResult<Pattern> {
        match self.peek_tag() {
            TokTag::Ident => {
                let first = match self.advance().kind {
                    TokenKind::Ident(name) => name,
                    _ => unreachable!(),
                };
                // Collect any dotted continuation (variant pattern heads).
                // A dot on the next line continues the head here: patterns
                // are terminated by `if`/`=>`/`,`/`}`, never by a dot.
                let mut segs: Vec<String> = vec![first];
                loop {
                    self.skip_newlines();
                    let next_is_name = {
                        let mut i = self.pos + 1;
                        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) { i += 1; }
                        matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Ident(_)))
                    };
                    if !self.check(&TokenKind::Dot) || !next_is_name { break; }
                    self.bump(); // '.'
                    self.skip_newlines();
                    match self.advance().kind {
                        TokenKind::Ident(n) => segs.push(n),
                        other => return Err(self.error(format!("expected name after '.', found {}", describe(&other)))),
                    }
                }
                if segs.len() == 1
                    && self.check(&TokenKind::Colon)
                    && self.type_can_start_at(self.pos + 1)
                {
                    let name = segs.pop().expect("single segment");
                    self.bump(); // ':'
                    self.skip_newlines();
                    let ty = self.parse_type()?;
                    if name != "_" {
                        self.register_pattern_binding(bindings, &name)?;
                    }
                    return Ok(Pattern::TypedBinding { name, ty });
                }
                if segs.len() == 1 && segs[0] == "_" {
                    return Ok(Pattern::Wildcard);
                }
                if segs.len() >= 2 {
                    let variant = segs.pop().expect("at least two segments");
                    let mut fields: Vec<(String, Pattern)> = Vec::new();
                    self.skip_newlines();
                    if self.eat(&TokenKind::LBrace) {
                        let mut seen_fields: HashSet<String> = HashSet::new();
                        self.suppress_newlines += 1;
                        self.skip_newlines();
                        if !self.check(&TokenKind::RBrace) {
                            loop {
                                self.skip_newlines();
                                let fname = match self.advance().kind {
                                    TokenKind::Ident(f) => f,
                                    other => return Err(self.error(format!("expected field name in pattern, found {}", describe(&other)))),
                                };
                                if !seen_fields.insert(fname.clone()) {
                                    return Err(self.error(format!("duplicate field '{}' in pattern", fname)));
                                }
                                self.skip_newlines();
                                let sub = if self.eat(&TokenKind::Colon) {
                                    self.skip_newlines();
                                    self.parse_pattern(bindings)?
                                } else {
                                    self.register_pattern_binding(bindings, &fname)?;
                                    Pattern::Binding(fname.clone())
                                };
                                fields.push((fname, sub));
                                self.skip_newlines();
                                if !self.eat(&TokenKind::Comma) { break; }
                                self.skip_newlines();
                                if self.check(&TokenKind::RBrace) { break; }
                            }
                        }
                        self.skip_newlines();
                        self.expect(&TokenKind::RBrace, "'}'")?;
                        self.suppress_newlines -= 1;
                    }
                    return Ok(Pattern::Variant { head: segs, variant, fields });
                }
                let name = segs.pop().expect("single segment");
                self.register_pattern_binding(bindings, &name)?;
                Ok(Pattern::Binding(name))
            }
            TokTag::TrueLit => { self.bump(); Ok(Pattern::BoolLit(true)) }
            TokTag::FalseLit => { self.bump(); Ok(Pattern::BoolLit(false)) }
            TokTag::NoneLit => { self.bump(); Ok(Pattern::NoneLit) }
            TokTag::Number => {
                let n = match self.advance().kind {
                    TokenKind::Number(n) => n,
                    _ => unreachable!(),
                };
                Ok(Pattern::NumberLit(n))
            }
            TokTag::Other if self.check(&TokenKind::Minus) => {
                self.bump();
                self.skip_newlines();
                match self.advance().kind {
                    TokenKind::Number(n) => Ok(Pattern::NumberLit(match n {
                        Number::Int(i) => Number::Int(-i),
                        Number::Float(f) => Number::Float(-f),
                    })),
                    other => Err(self.error(format!("expected number after '-' in pattern, found {}", describe(&other)))),
                }
            }
            TokTag::Str => {
                let s = match self.advance().kind {
                    TokenKind::Str(s) => s,
                    _ => unreachable!(),
                };
                Ok(Pattern::StrLit(s))
            }
            TokTag::Bytes => {
                let data = match self.advance().kind {
                    TokenKind::Bytes(data) => data,
                    _ => unreachable!(),
                };
                Ok(Pattern::BytesLit(data))
            }
            _ => {
                let msg = format!("expected pattern, found {}", describe(&self.peek().kind));
                Err(self.error(msg))
            }
        }
    }
    /// Convert a lexed formatted string token into an AST node: literal
    /// text stays text, and each interpolation body is sub-parsed as one
    /// complete expression.
    fn parse_formatted_string(&mut self, parts: Vec<FStrPart>, line: usize) -> PResult<Expr> {
        let mut out: Vec<FormattedPart> = Vec::new();
        for part in parts {
            match part {
                FStrPart::Text(s) => out.push(FormattedPart::Text(s)),
                FStrPart::UnmatchedBrace { line, col, span } => {
                    return Err(ParseError {
                        msg: "unmatched '}' in formatted string (use '}}' for a literal brace)".to_string(),
                        line,
                        col,
                        span,
                        is_eof: false,
                    });
                }
                FStrPart::Unterminated { line, col, span, is_eof } => {
                    return Err(ParseError {
                        msg: "unterminated interpolation in formatted string".to_string(),
                        line,
                        col,
                        span,
                        is_eof,
                    });
                }
                FStrPart::Expr { tokens, line, col, end_line, end_col, span } => {
                    if tokens.is_empty() {
                        return Err(ParseError {
                            msg: "empty interpolation in formatted string".to_string(),
                            line,
                            col,
                            span,
                            is_eof: false,
                        });
                    }
                    let mut sub_tokens = tokens;
                    let eof_span = sub_tokens.last().map(|t| Span::point(t.span.end)).unwrap_or(span);
                    sub_tokens.push(Token { kind: TokenKind::Eof, line: end_line, col: end_col, span: eof_span });
                    let mut sub = Parser { tokens: sub_tokens, pos: 0, header_start: false, allow_construct: true, guard_no_lambda: false, line_strict: false, suppress_newlines: 0, await_context: self.await_context, paren_matches: std::cell::OnceCell::new(), nesting_cost: self.nesting_cost };
                    // The interpolation is closed by the lexer, so any parse
                    // error here is definite even if it points at the
                    // synthetic EOF token: it must not ask the REPL to keep
                    // reading continuation lines for a completed f-string.
                    let expr = sub.parse_expr().map_err(|mut error| {
                        error.is_eof = false;
                        error
                    })?;
                    sub.expect(&TokenKind::Eof, "end of input").map_err(|mut error| {
                        error.is_eof = false;
                        error
                    })?;
                    out.push(FormattedPart::Expr(expr));
                }
            }
        }
        Ok(Expr { line, kind: ExprKind::FormattedString(out) })
    }

    fn parse_primary(&mut self) -> PResult<Expr> {
        // In a block-header expression allow_construct is false for the
        // whole header; delimited interiors (parens, calls, brackets,
        // maps, blocks) re-enable construction literals for their contents.
        let suppressed = !self.allow_construct;
        self.parse_primary_inner(suppressed)
    }

    fn parse_primary_inner(&mut self, suppressed: bool) -> PResult<Expr> {
        let line = self.peek().line;
        // Only the first primary of a header expression is at its start.
        let at_header_start = self.header_start;
        self.header_start = false;
        match self.peek_tag() {
            TokTag::Number => {
                let n = match self.advance().kind { TokenKind::Number(n) => n, _ => unreachable!() };
                Ok(Expr { line, kind: ExprKind::NumberLit(n) })
            }
            TokTag::Str => {
                let s = match self.advance().kind { TokenKind::Str(s) => s, _ => unreachable!() };
                Ok(Expr { line, kind: ExprKind::StrLit(s) })
            }
            TokTag::Bytes => {
                let data = match self.advance().kind { TokenKind::Bytes(data) => data, _ => unreachable!() };
                Ok(Expr { line, kind: ExprKind::BytesLit(data) })
            }
            TokTag::FStr => {
                let parts = match self.advance().kind { TokenKind::FStr(parts) => parts, _ => unreachable!() };
                self.parse_formatted_string(parts, line)
            }
            TokTag::TrueLit => { self.bump(); Ok(Expr { line, kind: ExprKind::BoolLit(true) }) }
            TokTag::FalseLit => { self.bump(); Ok(Expr { line, kind: ExprKind::BoolLit(false) }) }
            TokTag::NoneLit => { self.bump(); Ok(Expr { line, kind: ExprKind::NoneLit }) }
            TokTag::FunctionKw => self.parse_function_expr(line, false),
            TokTag::AsyncKw => self.parse_async_expr(line),
            TokTag::Ident => {
                if !self.guard_no_lambda && matches!(self.tokens.get(self.pos + 1).map(|t| &t.kind), Some(TokenKind::Arrow)) {
                    let name = match self.advance().kind { TokenKind::Ident(name) => name, _ => unreachable!() };
                    self.bump(); // =>
                    self.parse_arrow_function(line, vec![Param { line, name, ty: None, default: None }], false)
                } else if !suppressed && self.is_construct_ahead() {
                    let name = match self.advance().kind { TokenKind::Ident(name) => name, _ => unreachable!() };
                    self.parse_construct(line, name)
                } else {
                    let name = match self.advance().kind { TokenKind::Ident(name) => name, _ => unreachable!() };
                    Ok(Expr { line, kind: ExprKind::Var(name) })
                }
            }
            TokTag::MatchKw => self.parse_match_expr(line),
            TokTag::LParen => self.parse_paren_primary(line),
            TokTag::LBracket => self.parse_list_primary(line),
            TokTag::LBrace => self.parse_map_primary(line, at_header_start),
            TokTag::If => self.parse_if_expr(line),
            _ => {
                let msg = format!("expected expression, found {}", describe(&self.peek().kind));
                Err(self.error(msg))
            }
        }
    }

    fn parse_paren_primary(&mut self, line: usize) -> PResult<Expr> {
        // In a guard, a parenthesized expression followed by the
        // arm's arrow is not a lambda parameter list (D1).
        if !self.guard_no_lambda && self.is_arrow_ahead() {
            let params = self.parse_params()?;
            self.expect_arrow()?;
            self.parse_arrow_function(line, params, false)
        } else {
            self.bump();
            let saved = self.allow_construct;
            self.allow_construct = true;
            self.suppress_newlines += 1;
            let inner = self.parse_delimited_expr()?;
            self.expect(&TokenKind::RParen, "')'")?;
            self.allow_construct = saved;
            self.suppress_newlines -= 1;
            Ok(Expr { line, kind: ExprKind::Paren(Box::new(inner)) })
        }
    }

    fn parse_list_primary(&mut self, line: usize) -> PResult<Expr> {
        self.bump();
        let saved = self.allow_construct;
        self.allow_construct = true;
        self.suppress_newlines += 1;
        self.skip_newlines();
        let mut items = Vec::new();
        if !self.check(&TokenKind::RBracket) {
            loop {
                items.push(self.parse_delimited_expr()?);
                if !self.eat(&TokenKind::Comma) { break; }
                self.skip_newlines();
                if self.check(&TokenKind::RBracket) { break; }
            }
        }
        self.expect(&TokenKind::RBracket, "']'")?;
        self.allow_construct = saved;
        self.suppress_newlines -= 1;
        Ok(Expr { line, kind: ExprKind::List(items) })
    }

    fn parse_map_primary(&mut self, line: usize, at_header_start: bool) -> PResult<Expr> {
        // A map literal at the very start of a block-header
        // expression opens the block instead; parenthesize it.
        if at_header_start {
            return Err(self.error("expected expression, found '{'"));
        }
        self.bump();
        let saved = self.allow_construct;
        self.allow_construct = true;
        self.suppress_newlines += 1;
        self.skip_newlines();
        let mut pairs = Vec::new();
        if !self.check(&TokenKind::RBrace) {
            loop {
                let key = self.parse_delimited_expr()?;
                self.expect(&TokenKind::Colon, "':'")?;
                self.skip_newlines();
                let value = self.parse_delimited_expr()?;
                pairs.push((key, value));
                if !self.eat(&TokenKind::Comma) { break; }
                self.skip_newlines();
                if self.check(&TokenKind::RBrace) { break; }
            }
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        self.allow_construct = saved;
        self.suppress_newlines -= 1;
        Ok(Expr { line, kind: ExprKind::Map(pairs) })
    }
}
#[cfg(test)]
mod tests;



