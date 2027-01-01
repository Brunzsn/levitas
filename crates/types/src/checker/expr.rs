use super::pattern::PatternSummary;
use super::{
    Checker, FlowState, GlobalKind, Site, VarLookup,
};
use crate::diag::TypeDiagnostic;
use crate::solve::{UnifyError};
use crate::ty::{
    Constraints, HostKind, Ty, TypeExport,
};
use levitas_core::ops::{BinaryOp, UnaryOp};
use levitas_core::Number;
use levitas_syntax::ast::{
    Expr, ExprKind, FormattedPart, MatchArm, MatchBody, Pattern as AstPattern,
};
use std::collections::HashSet;

#[derive(Debug, Clone)]
pub(crate) enum ConstructTarget {
    Record(u32, String, crate::ty::RecordDecl),
    EnumVariant(u32, String, crate::ty::EnumDecl, usize),
}

#[derive(Debug, Clone)]
pub(crate) struct ArmCheck {
    pub summary: PatternSummary,
    pub guarded: bool,
    pub arm_line: usize,
}

#[derive(Debug, Clone)]
enum MatchShape {
    Bool,
    Enum {
        id: u32,
        variants: Option<Vec<String>>,
    },
    OptionalBool,
    OptionalEnum {
        id: u32,
        variants: Option<Vec<String>>,
    },
    OptionalOther,
    NoneTy,
    Other,
}

#[derive(Debug, Default)]
struct MatchCoverage {
    all: bool,
    none: bool,
    present_all: bool,
    bool_true: bool,
    bool_false: bool,
    enum_variants: HashSet<String>,
}

fn enum_variants_complete(
    variants: &Option<Vec<String>>,
    covered: &HashSet<String>,
) -> bool {
    variants
        .as_ref()
        .is_some_and(|names| !names.is_empty() && names.iter().all(|n| covered.contains(n)))
}

impl MatchCoverage {
    fn add(&mut self, shape: &MatchShape, summary: &PatternSummary) {
        if summary.is_irrefutable {
            self.all = true;
            self.none = true;
            self.present_all = true;
            self.bool_true = true;
            self.bool_false = true;
            return;
        }
        match shape {
            MatchShape::Bool => {
                if let Some(b) = summary.bool_literal {
                    if b {
                        self.bool_true = true;
                    } else {
                        self.bool_false = true;
                    }
                }
            }
            MatchShape::Enum { id, .. } => {
                if let Some((vid, variant, true)) = &summary.enum_variant {
                    if vid == id {
                        self.enum_variants.insert(variant.clone());
                    }
                }
            }
            MatchShape::OptionalBool => {
                if summary.literal_none || summary.covers_none {
                    self.none = true;
                }
                if summary.covers_present {
                    self.present_all = true;
                }
                if let Some(b) = summary.bool_literal {
                    if b {
                        self.bool_true = true;
                    } else {
                        self.bool_false = true;
                    }
                }
            }
            MatchShape::OptionalEnum { id, .. } => {
                if summary.literal_none || summary.covers_none {
                    self.none = true;
                }
                if summary.covers_present {
                    self.present_all = true;
                }
                if let Some((vid, variant, true)) = &summary.enum_variant {
                    if vid == id {
                        self.enum_variants.insert(variant.clone());
                    }
                }
            }
            MatchShape::OptionalOther => {
                if summary.literal_none || summary.covers_none {
                    self.none = true;
                }
                if summary.covers_present {
                    self.present_all = true;
                }
            }
            MatchShape::NoneTy => {
                if summary.literal_none || summary.covers_none {
                    self.none = true;
                }
            }
            MatchShape::Other => {}
        }
    }

    fn total(&self, shape: &MatchShape) -> bool {
        if self.all {
            return true;
        }
        match shape {
            MatchShape::Bool => self.bool_true && self.bool_false,
            MatchShape::Enum { variants, .. } => {
                enum_variants_complete(variants, &self.enum_variants)
            }
            MatchShape::OptionalBool => {
                self.none && (self.present_all || (self.bool_true && self.bool_false))
            }
            MatchShape::OptionalEnum { variants, .. } => {
                self.none
                    && (self.present_all
                        || enum_variants_complete(variants, &self.enum_variants))
            }
            MatchShape::OptionalOther => self.none && self.present_all,
            MatchShape::NoneTy => self.none,
            MatchShape::Other => false,
        }
    }

    fn bool_present_covered(&self, shape: &MatchShape, value: bool) -> bool {
        if !matches!(shape, MatchShape::Bool | MatchShape::OptionalBool) {
            return false;
        }
        self.present_all || if value { self.bool_true } else { self.bool_false }
    }

    fn present_fully_covered(&self, shape: &MatchShape) -> bool {
        if self.all || self.present_all {
            return true;
        }
        match shape {
            MatchShape::Bool | MatchShape::OptionalBool => self.bool_true && self.bool_false,
            MatchShape::Enum { variants, .. } | MatchShape::OptionalEnum { variants, .. } => {
                enum_variants_complete(variants, &self.enum_variants)
            }
            _ => false,
        }
    }

    fn none_covered(&self, shape: &MatchShape) -> bool {
        self.all
            || match shape {
                MatchShape::OptionalBool
                | MatchShape::OptionalEnum { .. }
                | MatchShape::OptionalOther
                | MatchShape::NoneTy => self.none,
                _ => false,
            }
    }

    fn enum_variant_covered(&self, shape: &MatchShape, id: u32, variant: &str) -> bool {
        match shape {
            MatchShape::Enum { id: sid, .. } => {
                *sid == id && self.enum_variants.contains(variant)
            }
            MatchShape::OptionalEnum { id: sid, .. } => {
                *sid == id && (self.present_all || self.enum_variants.contains(variant))
            }
            _ => false,
        }
    }

    fn summary_covered(&self, shape: &MatchShape, summary: &PatternSummary) -> bool {
        if summary.is_irrefutable {
            return self.total(shape);
        }
        match shape {
            MatchShape::Bool => summary
                .bool_literal
                .is_some_and(|b| self.bool_present_covered(shape, b)),
            MatchShape::Enum { .. } => match &summary.enum_variant {
                Some((id, variant, _)) => self.enum_variant_covered(shape, *id, variant),
                None => false,
            },
            MatchShape::OptionalBool => {
                if let Some(b) = summary.bool_literal {
                    return self.bool_present_covered(shape, b);
                }
                if summary.covers_present {
                    return self.present_fully_covered(shape);
                }
                if summary.literal_none || summary.covers_none {
                    return self.none;
                }
                false
            }
            MatchShape::OptionalEnum { .. } => {
                if let Some((id, variant, _)) = &summary.enum_variant {
                    return self.enum_variant_covered(shape, *id, variant);
                }
                if summary.covers_present {
                    return self.present_fully_covered(shape);
                }
                if summary.literal_none || summary.covers_none {
                    return self.none;
                }
                false
            }
            MatchShape::OptionalOther => {
                if summary.covers_present {
                    return self.present_all;
                }
                if summary.literal_none || summary.covers_none {
                    return self.none;
                }
                false
            }
            MatchShape::NoneTy => self.none,
            MatchShape::Other => false,
        }
    }
}

fn pattern_pre_covered(
    shape: &MatchShape,
    coverage: &MatchCoverage,
    pattern: &AstPattern,
) -> bool {
    match pattern {
        AstPattern::BoolLit(value) => coverage.bool_present_covered(shape, *value),
        AstPattern::NoneLit => coverage.none_covered(shape),
        AstPattern::Variant { .. } => {
            matches!(
                shape,
                MatchShape::Enum { .. } | MatchShape::OptionalEnum { .. }
            ) && coverage.present_fully_covered(shape)
        }
        _ => false,
    }
}

impl<'w> Checker<'w> {
    pub(crate) fn check_expr(&mut self, expr: &Expr, expected: Option<&Ty>) -> Ty {
        let flow_before = self.current_flow();
        let ty = self.check_expr_inner(expr, expected);
        let site = Site::line(expr.line);
        if let Some(exp) = expected {
            // `check_expr_inner` already pushed expected types into most
            // constructs; the final assignability check is authoritative.
            self.require_assign(&ty, exp, site);
        }
        let resolved = self.resolve(&ty);
        if matches!(resolved, Ty::Never) {
            self.never_results += 1;
            // Every never-valued expression site may terminate by throwing;
            // record the pre-expression flow as a catchable entry point.
            self.record_never_completion_flow(flow_before);
        } else if expr_may_throw(expr, &resolved) {
            // Fallible operations/calls snapshot the flow at the point they
            // execute, so definite assignment in a catch body sees every
            // assignment completed before the throw site.
            self.record_throw_completion(flow_before);
        }
        resolved
    }

    fn check_expr_inner(&mut self, expr: &Expr, expected: Option<&Ty>) -> Ty {
        let site = Site::line(expr.line);
        match &expr.kind {
            ExprKind::NoneLit => Ty::None,
            ExprKind::BoolLit(_) => Ty::Bool,
            ExprKind::NumberLit(Number::Int(_)) => Ty::Int,
            ExprKind::NumberLit(Number::Float(_)) => Ty::Float,
            ExprKind::StrLit(_) => Ty::String,
            ExprKind::BytesLit(_) => Ty::Bytes,
            ExprKind::FormattedString(parts) => {
                let mut never = false;
                for part in parts {
                    if let FormattedPart::Expr(e) = part {
                        let t = self.check_expr(e, None);
                        if matches!(self.resolve(&t), Ty::Never) {
                            never = true;
                        }
                        self.reject_any(&t, Site::line(e.line), Some("string"));
                    }
                }
                if never { Ty::Never } else { Ty::String }
            }
            ExprKind::Paren(inner) => self.check_expr_inner(inner, expected),
            ExprKind::Var(name) => match self.resolve_var(name, site) {
                VarLookup::Value(v) => v.ty,
                VarLookup::TypeName { export } => {
                    let display = match export {
                        TypeExport::Record(_, n)
                        | TypeExport::Enum(_, n)
                        | TypeExport::Host { name: n, .. } => n,
                    };
                    self.error_at(
                        site,
                        format!("'{}' is a type name, not a value", display),
                    );
                    Ty::Never
                }
                VarLookup::NotFound => {
                    self.error_at(site, format!("undefined name '{}'", name));
                    Ty::Never
                }
            },
            ExprKind::List(items) => self.check_list(items, expr.line, expected),
            ExprKind::Map(pairs) => self.check_map(pairs, expr.line, expected),
            ExprKind::Unary(op, operand) => self.check_unary(*op, operand, expr.line, expected),
            ExprKind::Binary(op, left, right) => {
                self.check_binary(*op, left, right, expr.line, expected)
            }
            ExprKind::Call(callee, args) => {
                self.check_call_expr(callee, args, expr.line, expected)
            }
            ExprKind::Index(base, key) => self.check_index(base, key, expr.line),
            ExprKind::Slice { object, start, stop, step } => {
                self.check_slice(object, start.as_deref(), stop.as_deref(), step.as_deref(), expr.line)
            }
            ExprKind::Get(base, field) => self.check_get(base, field, expr.line),
            ExprKind::IfExpr { cond, then_expr, else_expr } => {
                self.check_if_expr(cond, then_expr, else_expr, expr.line, expected)
            }
            ExprKind::Function { name, type_params, params, return_type, body, is_async } => {
                self.check_function_literal(
                    name.as_deref(),
                    type_params,
                    params,
                    return_type.as_deref(),
                    body,
                    *is_async,
                    expr.line,
                    expected,
                    None,
                )
            }
            ExprKind::TypeTest { value, ty } => {
                let value_ty = self.check_expr(value, None);
                let target = self.resolve_type(ty, super::types::TypeMode::Boundary);
                let site_ty = self.site_type(ty);
                self.validate_type_test(&value_ty, &target, site_ty);
                if matches!(self.resolve(&value_ty), Ty::Never) {
                    return Ty::Never;
                }
                Ty::Bool
            }
            ExprKind::Construct { head, fields } => {
                self.check_construct(head, fields, expr.line)
            }
            ExprKind::Match { scrutinee, arms } => {
                self.check_match(scrutinee, arms, expr.line, expected)
            }
        }
    }

    pub(crate) fn resolve_var(&mut self, name: &str, site: Site) -> VarLookup {
        if let Some(func) = self.funcs.last() {
            if let Some(info) = func.locals.get(name) {
                if !func.flow.assigned.contains(name) {
                    self.error_at(
                        site,
                        format!("local variable '{}' is used before assignment", name),
                    );
                    return VarLookup::Value(super::ResolvedValue {
                        ty: Ty::Never,
                    });
                }
                let base = info.ty.clone();
                let ty = self.effective_ty(name, &base);
                return VarLookup::Value(super::ResolvedValue {
                    ty,
                });
            }
            for frame in &func.captures {
                if let Some(binding) = frame.bindings.get(name) {
                    if !binding.available {
                        self.error_at(
                            site,
                            format!("local variable '{}' is used before assignment", name),
                        );
                        return VarLookup::Value(super::ResolvedValue {
                            ty: Ty::Never,
                        });
                    }
                    let base = self.resolve(&binding.ty);
                    let ty = self.effective_ty(name, &base);
                    return VarLookup::Value(super::ResolvedValue {
                        ty,
                    });
                }
            }
        }
        if let Some(binding) = self.module.globals.get(name).cloned() {
            match binding.kind {
                GlobalKind::OwnValue | GlobalKind::OwnFunction | GlobalKind::OwnInferred => {
                    if self.funcs.is_empty() && !self.top_flow.assigned.contains(name) {
                        self.error_at(
                            site,
                            format!("global variable '{}' is used before assignment", name),
                        );
                        return VarLookup::Value(super::ResolvedValue {
                            ty: Ty::Never,
                        });
                    }
                    let ty = self.effective_ty(name, &binding.ty);
                    return VarLookup::Value(super::ResolvedValue {
                        ty,
                    });
                }
                GlobalKind::ImportValue => {
                    let ty = self.effective_ty(name, &binding.ty);
                    return VarLookup::Value(super::ResolvedValue {
                        ty,
                    });
                }
                GlobalKind::ImportNamespace => {
                    let ns_id = binding.namespace_id.unwrap_or(0);
                    let display = binding.namespace_display.clone().unwrap_or_default();
                    return VarLookup::Value(super::ResolvedValue {
                        ty: Ty::Module {
                            id: ns_id,
                            name: display,
                            boundary: binding.namespace_boundary,
                        },
                    });
                }
                GlobalKind::TypeName => {
                    if let Some(export) = binding.type_export.clone() {
                        return VarLookup::TypeName { export };
                    }
                }
                GlobalKind::ImportType => {
                    if let Some(export) = binding.type_export.clone() {
                        return VarLookup::TypeName { export };
                    }
                }
            }
        }
        if let Some(ty) = self.world.catalog.builtins.get(name).cloned() {
            return VarLookup::Value(super::ResolvedValue {
                ty,
            });
        }
        VarLookup::NotFound
    }

    fn expected_list_elem(&self, expected: Option<&Ty>) -> Option<Ty> {
        let exp = expected.map(|t| self.resolve(t))?;
        match exp {
            Ty::List(e) => Some(self.resolve(&e)),
            Ty::Optional(inner) => match self.resolve(&inner) {
                Ty::List(e) => Some(self.resolve(&e)),
                _ => None,
            },
            _ => None,
        }
    }

    fn check_list(&mut self, items: &[Expr], line: usize, expected: Option<&Ty>) -> Ty {
        let site = Site::line(line);
        let elem = if let Some(e) = self.expected_list_elem(expected) {
            e
        } else {
            self.fresh_var(
                Constraints::NONE,
                "cannot infer type of empty list or list element; add a type annotation",
                site,
            )
        };
        let mut never = false;
        for item in items {
            let it = self.check_expr(item, Some(&elem));
            if matches!(self.resolve(&it), Ty::Never) {
                never = true;
            }
            // The expected-type check already reported mismatches; when elem
            // is still a variable this binds it.
            let _ = it;
        }
        if never { Ty::Never } else { Ty::list(elem) }
    }

    fn expected_map_kv(&self, expected: Option<&Ty>) -> Option<(Ty, Ty)> {
        let exp = expected.map(|t| self.resolve(t))?;
        match exp {
            Ty::Map(k, v) => Some((self.resolve(&k), self.resolve(&v))),
            Ty::Optional(inner) => match self.resolve(&inner) {
                Ty::Map(k, v) => Some((self.resolve(&k), self.resolve(&v))),
                _ => None,
            },
            _ => None,
        }
    }

    fn check_map(&mut self, pairs: &[(Expr, Expr)], line: usize, expected: Option<&Ty>) -> Ty {
        let site = Site::line(line);
        let (k, v) = if let Some(kv) = self.expected_map_kv(expected) {
            kv
        } else {
            let k = self.fresh_var(
                Constraints::KEY,
                "cannot infer key type of empty map; add a type annotation",
                site,
            );
            let v = self.fresh_var(
                Constraints::NONE,
                "cannot infer value type of empty map; add a type annotation",
                site,
            );
            (k, v)
        };
        let mut never = false;
        for (key, value) in pairs {
            let kt = self.check_expr(key, Some(&k));
            let vt = self.check_expr(value, Some(&v));
            if matches!(self.resolve(&kt), Ty::Never)
                || matches!(self.resolve(&vt), Ty::Never)
            {
                never = true;
            }
        }
        self.check_constraints_at(&k, Constraints::KEY, site);
        if never { Ty::Never } else { Ty::map(k, v) }
    }

    fn check_unary(
        &mut self,
        op: UnaryOp,
        operand: &Expr,
        line: usize,
        expected: Option<&Ty>,
    ) -> Ty {
        let site = Site::line(line);
        match op {
            UnaryOp::Neg => {
                let t = self.check_expr(operand, None);
                let r = self.resolve(&t);
                if matches!(r, Ty::Never) {
                    return Ty::Never;
                }
                if self.reject_any(&r, site, Some("int or float")) {
                    return Ty::Never;
                }
                match r {
                    Ty::Never => Ty::Never,
                    Ty::Int => Ty::Int,
                    Ty::Float => Ty::Float,
                    Ty::Var(_) => {
                        let exp = expected.map(|e| self.resolve(e));
                        match exp {
                            Some(Ty::Int) => {
                                self.require_assign(&Ty::Int, &t, site);
                                Ty::Int
                            }
                            Some(Ty::Float) => {
                                self.require_assign(&Ty::Float, &t, site);
                                Ty::Float
                            }
                            _ => {
                                self.error_at(
                                    site,
                                    "cannot infer type of operand for unary '-'; add a type annotation",
                                );
                                Ty::Never
                            }
                        }
                    }
                    other => {
                        self.invalid_unary("-", &other, site);
                        Ty::Never
                    }
                }
            }
            UnaryOp::Not => {
                let t = self.check_expr(operand, Some(&Ty::Bool));
                let r = self.resolve(&t);
                if r == Ty::Any {
                    return Ty::Never;
                }
                if matches!(r, Ty::Never) {
                    return Ty::Never;
                }
                Ty::Bool
            }
            UnaryOp::BitNot => {
                let t = self.check_expr(operand, Some(&Ty::Int));
                let r = self.resolve(&t);
                if r == Ty::Any {
                    return Ty::Never;
                }
                if matches!(r, Ty::Never) {
                    return Ty::Never;
                }
                Ty::Int
            }
            UnaryOp::Await => {
                if self.in_function() && !self.allow_await() {
                    self.error_at(site, "'await' outside an async function");
                    return Ty::Never;
                }
                let t = self.check_expr(operand, None);
                let r = self.resolve(&t);
                if matches!(r, Ty::Never) {
                    return Ty::Never;
                }
                if self.reject_any(&r, site, Some("task")) {
                    return Ty::Never;
                }
                match r {
                    Ty::Task(inner) => self.resolve(&inner),
                    Ty::Var(_) => {
                        let inner = self.fresh_var(
                            Constraints::NONE,
                            "cannot infer awaited task result type; add a type annotation",
                            site,
                        );
                        if !self.require_assign(&Ty::task(inner.clone()), &t, site) {
                            return Ty::Never;
                        }
                        self.resolve(&inner)
                    }
                    other => {
                        self.error_at(site, format!("await expects a task, got {}", other));
                        Ty::Never
                    }
                }
            }
        }
    }

    fn invalid_unary(&mut self, op: &str, operand: &Ty, site: Site) {
        let path = self.path_string();
        let mut d = TypeDiagnostic::error(
            path,
            site.line,
            site.col,
            site.span,
            format!("operator '{}' cannot be applied to {}", op, operand),
        );
        d.notes.push(format!("operand type: {}", operand));
        self.diagnostics.push(d);
    }

    pub(crate) fn reject_any(&mut self, ty: &Ty, site: Site, expected: Option<&str>) -> bool {
        let r = self.resolve(ty);
        if r == Ty::Any {
            let path = self.path_string();
            let mut d = TypeDiagnostic::error(
                path,
                site.line,
                site.col,
                site.span,
                "cannot use value of type any here; narrow it first with 'is' or match",
            );
            d.notes.push("found type: any".to_string());
            if let Some(exp) = expected {
                d.notes.push(format!("expected type: {}", exp));
            }
            self.diagnostics.push(d);
            return true;
        }
        false
    }

    fn check_binary(
        &mut self,
        op: BinaryOp,
        left: &Expr,
        right: &Expr,
        line: usize,
        expected: Option<&Ty>,
    ) -> Ty {
        let site = Site::line(line);
        match op {
            BinaryOp::And | BinaryOp::Or => {
                let never_before = self.never_results;
                let lty = self.check_expr(left, Some(&Ty::Bool));
                let lr = self.resolve(&lty);
                if lr == Ty::Any {
                    self.never_results = never_before;
                    return Ty::Never;
                }
                let left_never = matches!(lr, Ty::Never);
                let lhs_const = {
                    let mut e = left;
                    while let ExprKind::Paren(inner) = &e.kind {
                        e = inner;
                    }
                    match &e.kind {
                        ExprKind::BoolLit(b) => Some(*b),
                        _ => None,
                    }
                };
                let rhs_runs = match op {
                    BinaryOp::And => lhs_const != Some(false),
                    BinaryOp::Or => lhs_const != Some(true),
                    _ => true,
                };
                let rhs_reachable = !left_never && rhs_runs;
                let saved = self.current_flow();
                let rhs_flow = if op == BinaryOp::And {
                    self.refine_condition(left, true, &saved)
                } else {
                    self.refine_condition(left, false, &saved)
                };
                self.set_current_flow(rhs_flow);
                if !rhs_reachable {
                    self.suppress_completions_begin();
                }
                let rty = self.check_expr(right, Some(&Ty::Bool));
                if !rhs_reachable {
                    self.suppress_completions_end();
                }
                self.set_current_flow(saved);
                let rr = self.resolve(&rty);
                self.never_results = never_before;
                if rr == Ty::Any {
                    return Ty::Never;
                }
                // The whole expression is never only when the left always
                // evaluates the right (true and ..., false or ...) or the
                // left itself never returns. With a non-constant left the
                // short-circuit result is still a bool.
                let rhs_always = match op {
                    BinaryOp::And => lhs_const == Some(true),
                    BinaryOp::Or => lhs_const == Some(false),
                    _ => false,
                };
                if left_never || (rhs_always && matches!(rr, Ty::Never)) {
                    return Ty::Never;
                }
                Ty::Bool
            }
            BinaryOp::Eq | BinaryOp::NotEq => {
                // A variable declared `T?` may still be compared with
                // `none` after earlier flow narrowing has refined it to `T`.
                let none_left = matches!(left.kind, ExprKind::NoneLit);
                let none_right = matches!(right.kind, ExprKind::NoneLit);
                if none_left != none_right {
                    let other = if none_left { right } else { left };
                    if let Some(v) = simple_var_name(other) {
                        if let Some(decl) = self.binding_declared_type(v) {
                            if matches!(self.resolve(&decl), Ty::Optional(_)) {
                                let actual = self.check_expr(other, None);
                                if matches!(self.resolve(&actual), Ty::Never) {
                                    return Ty::Never;
                                }
                                if self.reject_any(&actual, site, None) {
                                    return Ty::Bool;
                                }
                                let eq_ty = match self.resolve(&actual) {
                                    Ty::Optional(inner) => self.resolve(&inner),
                                    t => t,
                                };
                                self.check_constraints_at(&eq_ty, Constraints::EQ, site);
                                return Ty::Bool;
                            }
                        }
                    }
                }
                let lty = self.check_expr(left, None);
                let rty = self.check_expr(right, None);
                if matches!(self.resolve(&lty), Ty::Never)
                    || matches!(self.resolve(&rty), Ty::Never)
                {
                    return Ty::Never;
                }
                self.check_equality(&lty, &rty, site, op);
                Ty::Bool
            }
            BinaryOp::Lt | BinaryOp::LtEq | BinaryOp::Gt | BinaryOp::GtEq => {
                let lty = self.check_expr(left, None);
                let rty = self.check_expr(right, None);
                if matches!(self.resolve(&lty), Ty::Never)
                    || matches!(self.resolve(&rty), Ty::Never)
                {
                    return Ty::Never;
                }
                self.check_ordering(&lty, &rty, site, op);
                Ty::Bool
            }
            BinaryOp::In => {
                let lty = self.check_expr(left, None);
                let rty = self.check_expr(right, None);
                if matches!(self.resolve(&lty), Ty::Never)
                    || matches!(self.resolve(&rty), Ty::Never)
                {
                    return Ty::Never;
                }
                self.check_membership(&lty, &rty, site)
            }
            _ => {
                let lty = self.check_expr(left, None);
                let rty = self.check_expr(right, None);
                if matches!(self.resolve(&lty), Ty::Never)
                    || matches!(self.resolve(&rty), Ty::Never)
                {
                    return Ty::Never;
                }
                self.binary_arith(op, &lty, &rty, site, expected)
            }
        }
    }

    fn check_equality(&mut self, lty: &Ty, rty: &Ty, site: Site, _op: BinaryOp) {
        let l = self.resolve(lty);
        let r = self.resolve(rty);
        if matches!(l, Ty::Never) || matches!(r, Ty::Never) {
            return;
        }
        if self.reject_any(&l, site, None) || self.reject_any(&r, site, None) {
            return;
        }
        if matches!(l, Ty::Var(_)) && matches!(r, Ty::Var(_)) {
            self.error_at(
                site,
                "cannot infer operand types for equality; add a type annotation",
            );
            return;
        }
        if l == r {
            self.check_constraints_at(&l, Constraints::EQ, site);
            return;
        }
        let cp = self.solver.checkpoint();
        match crate::solve::unify(&l, &r, &mut self.solver, self.world) {
            Ok(unified) => {
                self.solver.commit(cp);
                let unified = self.resolve(&unified);
                if unified == Ty::Any {
                    return;
                }
                self.check_constraints_at(&unified, Constraints::EQ, site);
                return;
            }
            Err(UnifyError::Constraint(bad, c)) => {
                self.solver.rollback(cp);
                self.emit_type_error(site, UnifyError::Constraint(bad, c));
                return;
            }
            Err(_) => {
                self.solver.rollback(cp);
            }
        }
        // Optional widening: `T` matches `T?` and `none` matches any optional.
        let widen = match (&l, &r) {
            (Ty::None, Ty::Optional(_)) | (Ty::Optional(_), Ty::None) => Some(if matches!(l, Ty::None) { r.clone() } else { l.clone() }),
            (Ty::None, _) | (_, Ty::None) => None,
            (Ty::Optional(_), _) => {
                let Ty::Optional(inner) = &l else { unreachable!() };
                let cp = self.solver.checkpoint();
                match crate::solve::unify(inner, &r, &mut self.solver, self.world) {
                    Ok(t) => {
                        self.solver.commit(cp);
                        Some(Ty::optional(t))
                    }
                    Err(e) => {
                        let _ = e;
                        self.solver.rollback(cp);
                        None
                    }
                }
            }
            (_, Ty::Optional(_)) => {
                let Ty::Optional(inner) = &r else { unreachable!() };
                let cp = self.solver.checkpoint();
                match crate::solve::unify(&l, inner, &mut self.solver, self.world) {
                    Ok(t) => {
                        self.solver.commit(cp);
                        Some(Ty::optional(t))
                    }
                    Err(_) => {
                        self.solver.rollback(cp);
                        None
                    }
                }
            }
            _ => None,
        };
        if let Some(t) = widen {
            let t = self.resolve(&t);
            self.check_constraints_at(&t, Constraints::EQ, site);
            return;
        }
        self.emit_type_error(site, UnifyError::Mismatch(r.clone(), l.clone()));
    }

    fn check_ordering(&mut self, lty: &Ty, rty: &Ty, site: Site, op: BinaryOp) {
        let l = self.resolve(lty);
        let r = self.resolve(rty);
        if self.reject_any(&l, site, None) || self.reject_any(&r, site, None) {
            return;
        }
        if l == r {
            self.check_constraints_at(&l, Constraints::ORD, site);
            return;
        }
        let cp = self.solver.checkpoint();
        match crate::solve::unify(&l, &r, &mut self.solver, self.world) {
            Ok(unified) => {
                self.solver.commit(cp);
                let unified = self.resolve(&unified);
                self.check_constraints_at(&unified, Constraints::ORD, site);
                return;
            }
            Err(UnifyError::Constraint(bad, c)) => {
                self.solver.rollback(cp);
                self.emit_type_error(site, UnifyError::Constraint(bad, c));
                return;
            }
            Err(_) => {
                self.solver.rollback(cp);
            }
        }
        if is_numeric_pair(&l, &r) {
            let path = self.path_string();
            let mut d = TypeDiagnostic::error(
                path,
                site.line,
                site.col,
                site.span,
                "cannot mix int and float; use float(...) or integer(...)",
            );
            d.notes.push(format!("expected type: {}", l));
            d.notes.push(format!("found type: {}", r));
            d.notes.push(format!("operator: {}", op_symbol(op)));
            self.diagnostics.push(d);
        } else {
            self.emit_type_error(site, UnifyError::Mismatch(r.clone(), l.clone()));
        }
    }

    fn check_membership(&mut self, lty: &Ty, rty: &Ty, site: Site) -> Ty {
        let l = self.resolve(lty);
        let r = self.resolve(rty);
        if self.reject_any(&l, site, Some("element or key")) || self.reject_any(&r, site, Some("container")) {
            return Ty::Bool;
        }
        match r {
            Ty::List(elem) => {
                let elem = self.resolve(&elem);
                self.check_constraints_at(&elem, Constraints::EQ, site);
                self.require_assign(&l, &elem, site);
            }
            Ty::Map(k, _) => {
                self.require_assign(&l, &k, site);
            }
            Ty::String => {
                self.require_assign(&l, &Ty::String, site);
            }
            Ty::Bytes => {
                if !matches!(l, Ty::Int | Ty::Bytes | Ty::Never) {
                    self.emit_type_error(site, UnifyError::Mismatch(Ty::Bytes, l));
                }
            }
            Ty::Var(_) => {
                self.error_at(
                    site,
                    "cannot infer type of right operand of 'in'; add a type annotation",
                );
            }
            other => {
                let path = self.path_string();
                let mut d = TypeDiagnostic::error(
                    path,
                    site.line,
                    site.col,
                    site.span,
                    format!("operator 'in' cannot be applied when right operand has type {}", other),
                );
                d.notes.push("right operand must be list, map, string, or bytes".to_string());
                self.diagnostics.push(d);
            }
        }
        Ty::Bool
    }

    pub(crate) fn binary_arith(
        &mut self,
        op: BinaryOp,
        lty: &Ty,
        rty: &Ty,
        site: Site,
        expected: Option<&Ty>,
    ) -> Ty {
        let l = self.resolve(lty);
        let r = self.resolve(rty);
        if matches!(l, Ty::Never) || matches!(r, Ty::Never) {
            return Ty::Never;
        }
        if self.reject_any(&l, site, Some("concrete numeric/container type"))
            || self.reject_any(&r, site, Some("concrete numeric/container type"))
        {
            return Ty::Never;
        }
        match op {
            BinaryOp::Add => {
                let (l, r) = self.infer_add_operands(&l, &r, site, expected);
                match (&l, &r) {
                    (Ty::Never, _) | (_, Ty::Never) => Ty::Never,
                    (Ty::Int, Ty::Int) => Ty::Int,
                    (Ty::Float, Ty::Float) => Ty::Float,
                    (Ty::String, Ty::String) => Ty::String,
                    (Ty::Bytes, Ty::Bytes) => Ty::Bytes,
                    (Ty::List(a), Ty::List(b)) => {
                        let cp = self.solver.checkpoint();
                        match crate::solve::unify(a, b, &mut self.solver, self.world) {
                            Ok(t) => {
                                self.solver.commit(cp);
                                Ty::list(self.resolve(&t))
                            }
                            Err(err) => {
                                self.solver.rollback(cp);
                                self.emit_type_error(site, err);
                                Ty::list(self.resolve(a))
                            }
                        }
                    }
                    (Ty::Var(_), Ty::Var(_)) if l == r => l,
                    (Ty::Var(_), _) => {
                        // Supported same-type types inferred from the known side.
                        if is_addable(&r) || matches!(r, Ty::Var(_)) {
                            self.require_assign(&r, &l, site);
                            r
                        } else {
                            self.invalid_binary(op, &l, &r, site);
                            Ty::Never
                        }
                    }
                    (_, Ty::Var(_)) => {
                        if is_addable(&l) || matches!(l, Ty::Var(_)) {
                            self.require_assign(&l, &r, site);
                            l
                        } else {
                            self.invalid_binary(op, &l, &r, site);
                            Ty::Never
                        }
                    }
                    _ => {
                        self.numeric_or_invalid(op, &l, &r, site);
                        Ty::Never
                    }
                }
            }
            BinaryOp::Sub | BinaryOp::Rem => {
                let (l2, r2) = self.infer_numeric_operands(op, &l, &r, site, expected);
                match (&l2, &r2) {
                    (Ty::Never, _) | (_, Ty::Never) => Ty::Never,
                    (Ty::Int, Ty::Int) => Ty::Int,
                    (Ty::Float, Ty::Float) => Ty::Float,
                    (Ty::Var(_), Ty::Var(_)) => l2,
                    _ => {
                        self.numeric_or_invalid(op, &l2, &r2, site);
                        Ty::Never
                    }
                }
            }
            BinaryOp::Div | BinaryOp::Pow => {
                let (l2, r2) = self.infer_numeric_operands(op, &l, &r, site, expected);
                match (&l2, &r2) {
                    (Ty::Never, _) | (_, Ty::Never) => Ty::Never,
                    (Ty::Int, Ty::Int) | (Ty::Float, Ty::Float) => Ty::Float,
                    (Ty::Var(_), Ty::Var(_)) => Ty::Float,
                    _ => {
                        self.numeric_or_invalid(op, &l2, &r2, site);
                        Ty::Never
                    }
                }
            }
            BinaryOp::Mul => self.mul_result(&l, &r, site, expected),
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::Shl | BinaryOp::Shr => {
                if matches!(l, Ty::Var(_)) {
                    self.require_assign(&Ty::Int, &l, site);
                }
                if matches!(r, Ty::Var(_)) {
                    self.require_assign(&Ty::Int, &r, site);
                }
                let l2 = self.resolve(&l);
                let r2 = self.resolve(&r);
                match (&l2, &r2) {
                    (Ty::Int, Ty::Int) => Ty::Int,
                    (Ty::Var(_), _) | (_, Ty::Var(_)) => Ty::Int,
                    _ => {
                        self.invalid_binary(op, &l2, &r2, site);
                        Ty::Never
                    }
                }
            }
            _ => Ty::Never,
        }
    }

    fn infer_numeric_operands(
        &mut self,
        op: BinaryOp,
        l: &Ty,
        r: &Ty,
        site: Site,
        expected: Option<&Ty>,
    ) -> (Ty, Ty) {
        let a = self.resolve(l);
        let b = self.resolve(r);
        if matches!(a, Ty::Never) || matches!(b, Ty::Never) {
            return (Ty::Never, Ty::Never);
        }
        match (&a, &b) {
            (Ty::Var(_), Ty::Var(_)) => {
                if let Some(exp) = expected.map(|e| self.resolve(e)) {
                    if matches!(exp, Ty::Int | Ty::Float) {
                        self.require_assign(&exp, &a, site);
                        self.require_assign(&exp, &b, site);
                        return (self.resolve(&a), self.resolve(&b));
                    }
                }
                self.error_at(
                    site,
                    format!(
                        "cannot infer operand types for operator '{}'; add a type annotation",
                        op_symbol(op)
                    ),
                );
                (Ty::Never, Ty::Never)
            }
            (Ty::Var(_), Ty::Int | Ty::Float) => {
                self.require_assign(&b, &a, site);
                (self.resolve(&a), b.clone())
            }
            (Ty::Int | Ty::Float, Ty::Var(_)) => {
                self.require_assign(&a, &b, site);
                (a.clone(), self.resolve(&b))
            }
            _ => (a, b),
        }
    }

    fn infer_add_operands(
        &mut self,
        l: &Ty,
        r: &Ty,
        site: Site,
        expected: Option<&Ty>,
    ) -> (Ty, Ty) {
        if matches!(l, Ty::Never) || matches!(r, Ty::Never) {
            return (Ty::Never, Ty::Never);
        }
        match (l, r) {
            (Ty::Var(_), c) if is_addable(c) => {
                self.require_assign(c, l, site);
                (self.resolve(c), c.clone())
            }
            (c, Ty::Var(_)) if is_addable(c) => {
                self.require_assign(c, r, site);
                (c.clone(), self.resolve(c))
            }
            (Ty::Var(_), Ty::Var(_)) => {
                if let Some(exp) = expected.map(|e| self.resolve(e)) {
                    if is_addable(&exp) {
                        self.require_assign(&exp, l, site);
                        self.require_assign(&exp, r, site);
                        return (self.resolve(l), self.resolve(r));
                    }
                }
                self.error_at(
                    site,
                    "cannot infer operand types for operator '+'; add a type annotation",
                );
                (Ty::Never, Ty::Never)
            }
            (Ty::Var(_), other) => {
                if matches!(other, Ty::Never) {
                    (Ty::Never, Ty::Never)
                } else {
                    self.invalid_binary(BinaryOp::Add, l, other, site);
                    (Ty::Never, Ty::Never)
                }
            }
            (other, Ty::Var(_)) => {
                if matches!(other, Ty::Never) {
                    (Ty::Never, Ty::Never)
                } else {
                    self.invalid_binary(BinaryOp::Add, other, r, site);
                    (Ty::Never, Ty::Never)
                }
            }
            _ => (l.clone(), r.clone()),
        }
    }

    fn mul_result(&mut self, l: &Ty, r: &Ty, site: Site, expected: Option<&Ty>) -> Ty {
        let exp = expected.map(|e| self.resolve(e));
        match (l, r) {
            (Ty::Var(_), Ty::Var(_)) => {
                match exp {
                    Some(Ty::Int) => {
                        self.require_assign(&Ty::Int, l, site);
                        self.require_assign(&Ty::Int, r, site);
                        Ty::Int
                    }
                    Some(Ty::Float) => {
                        self.require_assign(&Ty::Float, l, site);
                        self.require_assign(&Ty::Float, r, site);
                        Ty::Float
                    }
                    _ => {
                        self.error_at(
                            site,
                            "cannot infer operand types for operator '*'; add a type annotation",
                        );
                        Ty::Never
                    }
                }
            }
            (Ty::Var(_), Ty::Int) => {
                // int * int, string/list/bytes * int, or int * int; expected
                // context can disambiguate the left operand.
                match exp {
                    Some(Ty::Int) => {
                        self.require_assign(&Ty::Int, l, site);
                        Ty::Int
                    }
                    Some(Ty::Float) => {
                        self.invalid_binary(BinaryOp::Mul, l, r, site);
                        Ty::Never
                    }
                    Some(Ty::String) => {
                        self.require_assign(&Ty::String, l, site);
                        Ty::String
                    }
                    Some(Ty::Bytes) => {
                        self.require_assign(&Ty::Bytes, l, site);
                        Ty::Bytes
                    }
                    Some(Ty::List(e)) => {
                        self.require_assign(&Ty::list(self.resolve(e.as_ref())), l, site);
                        self.resolve(e.as_ref())
                    }
                    _ => {
                        self.error_at(
                            site,
                            "cannot infer type of operand for operator '*'; add a type annotation",
                        );
                        Ty::Never
                    }
                }
            }
            (Ty::Var(_), Ty::Float) => {
                self.require_assign(&Ty::Float, l, site);
                Ty::Float
            }
            (Ty::Var(_), Ty::String) => {
                self.require_assign(&Ty::Int, l, site);
                Ty::String
            }
            (Ty::Var(_), Ty::Bytes) => {
                self.require_assign(&Ty::Int, l, site);
                Ty::Bytes
            }
            (Ty::Var(_), Ty::List(e)) => {
                self.require_assign(&Ty::Int, l, site);
                Ty::list(self.resolve(e))
            }
            (Ty::Int, Ty::Var(_)) => match exp {
                Some(Ty::Int) => {
                    self.require_assign(&Ty::Int, r, site);
                    Ty::Int
                }
                Some(Ty::Float) => {
                    self.invalid_binary(BinaryOp::Mul, l, r, site);
                    Ty::Never
                }
                Some(Ty::String) => {
                    self.require_assign(&Ty::String, r, site);
                    Ty::String
                }
                Some(Ty::Bytes) => {
                    self.require_assign(&Ty::Bytes, r, site);
                    Ty::Bytes
                }
                Some(Ty::List(e)) => {
                    self.require_assign(&Ty::list(self.resolve(e.as_ref())), r, site);
                    Ty::list(self.resolve(e.as_ref()))
                }
                _ => {
                    self.error_at(
                        site,
                        "cannot infer type of operand for operator '*'; add a type annotation",
                    );
                    Ty::Never
                }
            },
            (Ty::Float, Ty::Var(_)) => {
                self.require_assign(&Ty::Float, r, site);
                Ty::Float
            }
            (Ty::String, Ty::Var(_)) => {
                self.require_assign(&Ty::Int, r, site);
                Ty::String
            }
            (Ty::Bytes, Ty::Var(_)) => {
                self.require_assign(&Ty::Int, r, site);
                Ty::Bytes
            }
            (Ty::List(e), Ty::Var(_)) => {
                self.require_assign(&Ty::Int, r, site);
                Ty::list(self.resolve(e))
            }
            (Ty::Int, Ty::Int) => Ty::Int,
            (Ty::Float, Ty::Float) => Ty::Float,
            (Ty::String, Ty::Int) | (Ty::Int, Ty::String) => Ty::String,
            (Ty::Bytes, Ty::Int) | (Ty::Int, Ty::Bytes) => Ty::Bytes,
            (Ty::List(e), Ty::Int) | (Ty::Int, Ty::List(e)) => Ty::list(self.resolve(e)),
            (a, b) if is_numeric_pair(a, b) => {
                self.numeric_or_invalid(BinaryOp::Mul, a, b, site);
                Ty::Never
            }
            (a, b) => {
                self.invalid_binary(BinaryOp::Mul, a, b, site);
                Ty::Never
            }
        }
    }

    fn numeric_or_invalid(&mut self, op: BinaryOp, l: &Ty, r: &Ty, site: Site) {
        if is_numeric_pair(l, r) {
            let path = self.path_string();
            let mut d = TypeDiagnostic::error(
                path,
                site.line,
                site.col,
                site.span,
                "cannot mix int and float; use float(...) or integer(...)",
            );
            d.notes.push(format!("expected type: {}", l));
            d.notes.push(format!("found type: {}", r));
            d.notes.push(format!("operator: {}", op_symbol(op)));
            self.diagnostics.push(d);
        } else if matches!(l, Ty::Var(_) | Ty::Float | Ty::Int)
            && matches!(r, Ty::Var(_) | Ty::Float | Ty::Int)
        {
            // Unresolved variable paired with an integer for Div/Pow etc.
            if matches!(l, Ty::Var(_)) {
                self.require_assign(r, l, site);
            } else if matches!(r, Ty::Var(_)) {
                self.require_assign(l, r, site);
            }
        } else {
            self.invalid_binary(op, l, r, site);
        }
    }

    fn invalid_binary(&mut self, op: BinaryOp, l: &Ty, r: &Ty, site: Site) {
        let path = self.path_string();
        let mut d = TypeDiagnostic::error(
            path,
            site.line,
            site.col,
            site.span,
            format!(
                "operator '{}' cannot be applied to {} and {}",
                op_symbol(op),
                l,
                r
            ),
        );
        d.notes.push(format!("left operand type: {}", l));
        d.notes.push(format!("right operand type: {}", r));
        self.diagnostics.push(d);
    }

    fn check_index(&mut self, base: &Expr, key: &Expr, line: usize) -> Ty {
        let site = Site::line(line);
        let base_ty = self.check_expr(base, None);
        let b = self.resolve(&base_ty);
        if matches!(b, Ty::Never) {
            self.check_expr(key, None);
            return Ty::Never;
        }
        if self.reject_any(&b, site, Some("list, map, string, or bytes")) {
            return Ty::Never;
        }
        match b {
            Ty::List(elem) => {
                let k = self.check_expr(key, Some(&Ty::Int));
                if matches!(self.resolve(&k), Ty::Never) { return Ty::Never; }
                self.resolve(&elem)
            }
            Ty::String => {
                let k = self.check_expr(key, Some(&Ty::Int));
                if matches!(self.resolve(&k), Ty::Never) { return Ty::Never; }
                Ty::String
            }
            Ty::Bytes => {
                let k = self.check_expr(key, Some(&Ty::Int));
                if matches!(self.resolve(&k), Ty::Never) { return Ty::Never; }
                Ty::Int
            }
            Ty::Map(k, v) => {
                let kt = self.check_expr(key, Some(&k));
                if matches!(self.resolve(&kt), Ty::Never) { return Ty::Never; }
                self.resolve(&v)
            }
            Ty::Var(_) => {
                self.error_at(
                    site,
                    "cannot infer type of indexed value; add a type annotation",
                );
                self.check_expr(key, None);
                Ty::Never
            }
            other => {
                self.error_at(
                    site,
                    format!("cannot index value of type {}", other),
                );
                let _ = self.check_expr(key, None);
                Ty::Never
            }
        }
    }

    fn check_slice(
        &mut self,
        object: &Expr,
        start: Option<&Expr>,
        stop: Option<&Expr>,
        step: Option<&Expr>,
        line: usize,
    ) -> Ty {
        let site = Site::line(line);
        let obj_ty = self.check_expr(object, None);
        let o = self.resolve(&obj_ty);
        if matches!(o, Ty::Never) {
            for part in [start, stop, step].into_iter().flatten() {
                self.check_expr(part, None);
            }
            return Ty::Never;
        }
        if self.reject_any(&o, site, Some("list, string, or bytes")) {
            return Ty::Never;
        }
        let result = match &o {
            Ty::List(_) | Ty::String | Ty::Bytes => o.clone(),
            Ty::Var(_) => {
                self.error_at(
                    site,
                    "cannot infer type of sliced value; add a type annotation",
                );
                Ty::Never
            }
            other => {
                self.error_at(site, format!("cannot slice value of type {}", other));
                Ty::Never
            }
        };
        let mut any_never = false;
        for part in [start, stop, step].into_iter().flatten() {
            let pty = self.check_expr(part, Some(&Ty::Int));
            if matches!(self.resolve(&pty), Ty::Never) {
                any_never = true;
            }
        }
        if any_never { Ty::Never } else { result }
    }

    pub(crate) fn check_get(&mut self, base: &Expr, field: &str, line: usize) -> Ty {
        let site = Site::line(line);
        let flow_before = self.current_flow();
        // Enum variant path: `Color.Red` or `ns.Color.Red`.
        if let Some(export) = self.try_expr_as_type_export(base, false) {
            return self.enum_path_value(export, field, site);
        }
        let base_ty = self.check_expr(base, None);
        let resolved_base = self.resolve(&base_ty);
        let result = self.get_attr_on_ty(&base_ty, field, site);
        if matches!(
            resolved_base,
            Ty::Map(_, _) | Ty::Host(_) | Ty::Module { boundary: true, .. }
        ) && !matches!(self.resolve(&result), Ty::Never)
        {
            self.record_throw_completion(flow_before);
        }
        result
    }

    pub(crate) fn get_attr_on_ty(&mut self, base_ty: &Ty, field: &str, site: Site) -> Ty {
        let b = self.resolve(base_ty);
        if matches!(b, Ty::Never) {
            return Ty::Never;
        }
        if self.reject_any(&b, site, Some("record, map, host, error, or module")) {
            return Ty::Never;
        }
        match b {
            Ty::Module { id, name, boundary } => {
                if boundary {
                    return Ty::Any;
                }
                let Some(interface) = self.world.interface(id).cloned() else {
                    self.error_at(site, format!("module '{}' has no exported name '{}'", name, field));
                    return Ty::Never;
                };
                if let Some(ty) = interface.exports.get(field) {
                    return ty.clone();
                }
                if field.starts_with('_') {
                    self.error_at(site, format!("name '{}' in module '{}' is private", field, name));
                } else if interface.types.contains_key(field) {
                    self.error_at(site, format!("'{}' in module '{}' is a type, not a value", field, name));
                } else {
                    self.error_at(site, format!("module '{}' has no exported name '{}'", name, field));
                }
                Ty::Never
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
                self.error_at(
                    site,
                    format!(
                        "cannot access '.{}' on enum {} (match the value to extract its fields)",
                        field, name
                    ),
                );
                Ty::Never
            }
            Ty::Error => match field {
                "message" | "kind" => Ty::String,
                _ => {
                    self.error_at(site, format!("error has no property '{}'", field));
                    Ty::Never
                }
            },
            Ty::Host(kind) => self.host_property(&kind, field, site),
            Ty::Optional(_) => {
                self.error_at(
                    site,
                    format!("cannot access attribute '.{}' on optional value; narrow it first with 'is' or match", field),
                );
                Ty::Never
            }
            other => {
                self.error_at(site, format!("value of type {} has no attribute '{}'", other, field));
                Ty::Never
            }
        }
    }

    pub(crate) fn host_property(&mut self, kind: &HostKind, field: &str, site: Site) -> Ty {
        match kind {
            HostKind::File => match field {
                "path" => Ty::String,
                _ => {
                    self.error_at(site, format!("file has no property '{}'", field));
                    Ty::Never
                }
            },
            HostKind::Process => match field {
                "pid" => Ty::Int,
                "stdin" => Ty::optional(Ty::Host(HostKind::ProcessInput)),
                "stdout" | "stderr" => Ty::optional(Ty::Host(HostKind::ProcessOutput)),
                _ => {
                    self.error_at(site, format!("process has no property '{}'", field));
                    Ty::Never
                }
            },
            HostKind::ProcessInput | HostKind::ProcessOutput => {
                self.error_at(site, format!("{} has no property '{}'", kind.name(), field));
                Ty::Never
            }
            HostKind::Plugin { module, name } => {
                let decl = self.world.host_type(module, name).cloned();
                let Some(decl) = decl else {
                    self.error_at(site, format!("{} has no property '{}'", name, field));
                    return Ty::Never;
                };
                if decl.properties.iter().any(|p| p == field) {
                    decl.property_types.get(field).cloned().unwrap_or(Ty::Any)
                } else {
                    self.error_at(site, format!("{} has no property '{}'", name, field));
                    Ty::Never
                }
            }
        }
    }

    pub(crate) fn enum_path_value(&mut self, export: TypeExport, field: &str, site: Site) -> Ty {
        match export {
            TypeExport::Record(_, name) => {
                self.error_at(site, format!("record type '{}' has no variant '{}'", name, field));
                Ty::Never
            }
            TypeExport::Host { name, .. } => {
                self.error_at(site, format!("host type '{}' has no variant '{}'", name, field));
                Ty::Never
            }
            TypeExport::Enum(id, name) => {
                let Some(decl) = self.world.enum_decl(id).cloned() else {
                    self.error_at(site, format!("unknown enum type '{}'", name));
                    return Ty::Never;
                };
                let Some(variant) = decl.variants.iter().find(|v| v.name == field) else {
                    self.error_at(site, format!("enum '{}' has no variant '{}'", name, field));
                    return Ty::Never;
                };
                if !variant.fields.is_empty() {
                    self.error_at(
                        site,
                        format!(
                            "variant '{}.{}' has payload fields and must be constructed with '{{ ... }}'",
                            name, field
                        ),
                    );
                    return Ty::Never;
                }
                let args = decl
                    .type_params
                    .iter()
                    .map(|p| {
                        self.fresh_var(
                            p.constraints,
                            format!(
                                "cannot infer type argument '{}' for enum '{}'; add a type annotation",
                                p.name, name
                            ),
                            site,
                        )
                    })
                    .collect::<Vec<_>>();
                Ty::Enum(id, name, args)
            }
        }
    }

    /// Returns the kind label of a value binding that shadows `name` in the
    /// current expression scope, matching runtime scope resolution: locals,
    /// then captured bindings, then module-level value bindings. Type-name
    /// globals (`TypeName`/`ImportType`) do not shadow type paths.
    pub(crate) fn value_binding_shadow(&self, name: &str) -> Option<&'static str> {
        if let Some(func) = self.funcs.last() {
            if func.locals.contains_key(name) {
                return Some("local");
            }
            for frame in &func.captures {
                if frame.bindings.contains_key(name) {
                    return Some("captured");
                }
            }
        }
        match self.module.globals.get(name) {
            Some(binding)
                if !matches!(binding.kind, GlobalKind::TypeName | GlobalKind::ImportType) =>
            {
                Some("module")
            }
            _ => None,
        }
    }

    pub(crate) fn try_expr_as_type_export(
        &mut self,
        expr: &Expr,
        emit: bool,
    ) -> Option<TypeExport> {
        match &expr.kind {
            ExprKind::Paren(inner) => self.try_expr_as_type_export(inner, emit),
            ExprKind::Var(name) => {
                if self.value_binding_shadow(name).is_some() {
                    return None;
                }
                if let Some(t) = self.module.own_types.get(name).cloned() {
                    return Some(t);
                }
                if let Some(t) = self.module.imported_types.get(name).cloned() {
                    return Some(t);
                }
                self.world.prelude_type(name)
            }
            ExprKind::Get(base, name) => {
                let ExprKind::Var(ns_binding) = &base.kind else { return None };
                let Some(ns) = self.visible_namespace(ns_binding) else { return None };
                let Some(interface) = self.world.interface(ns.namespace_id).cloned() else { return None };
                if interface.boundary_any {
                    if emit {
                        self.error_at(
                            Site::line(expr.line),
                            format!("module '{}' is an untyped dynamic plugin boundary", ns.display),
                        );
                    }
                    return None;
                }
                if let Some(t) = interface.types.get(name).cloned() {
                    return Some(t);
                }
                if emit {
                    if name.starts_with('_') {
                        self.error_at(
                            Site::line(expr.line),
                            format!("name '{}' in module '{}' is private", name, ns.display),
                        );
                    } else if interface.exports.contains_key(name) {
                        self.error_at(
                            Site::line(expr.line),
                            format!("'{}' in module '{}' is a value, not a type", name, ns.display),
                        );
                    } else {
                        self.error_at(
                            Site::line(expr.line),
                            format!("module '{}' has no exported name '{}'", ns.display, name),
                        );
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub(crate) fn resolve_construct_target(&mut self, head: &Expr, site: Site) -> Option<ConstructTarget> {
        match &head.kind {
            ExprKind::Paren(inner) => self.resolve_construct_target(inner, site),
            ExprKind::Var(_) => {
                let Some(export) = self.try_expr_as_type_export(head, true) else {
                    self.error_at(site, "construction head must name a record or enum type");
                    return None;
                };
                match export {
                    TypeExport::Record(id, name) => {
                        let decl = self.world.record(id).cloned()?;
                        Some(ConstructTarget::Record(id, name, decl))
                    }
                    TypeExport::Enum(_id, name) => {
                        self.error_at(site, format!("enum '{}' requires a variant name in construction", name));
                        None
                    }
                    TypeExport::Host { name, .. } => {
                        self.error_at(site, format!("host type '{}' cannot be constructed", name));
                        None
                    }
                }
            }
            ExprKind::Get(base, name) => {
                if let Some(export) = self.try_expr_as_type_export(base, false) {
                    match export {
                        TypeExport::Enum(id, enum_name) => {
                            let decl = self.world.enum_decl(id).cloned()?;
                            let Some(idx) = decl.variants.iter().position(|v| &v.name == name) else {
                                self.error_at(
                                    site,
                                    format!("enum '{}' has no variant '{}'", enum_name, name),
                                );
                                return None;
                            };
                            return Some(ConstructTarget::EnumVariant(id, enum_name, decl, idx));
                        }
                        TypeExport::Record(_, rec_name) => {
                            self.error_at(site, format!("record '{}' cannot be constructed with a variant", rec_name));
                            return None;
                        }
                        TypeExport::Host { name, .. } => {
                            self.error_at(site, format!("host type '{}' cannot be constructed", name));
                            return None;
                        }
                    }
                }
                if let ExprKind::Var(ns_binding) = &base.kind {
                    if let Some(ns) = self.visible_namespace(ns_binding) {
                        if let Some(interface) = self.world.interface(ns.namespace_id).cloned() {
                            if interface.boundary_any {
                                self.error_at(site, format!("module '{}' is an untyped dynamic plugin boundary", ns.display));
                                return None;
                            }
                            if let Some(export) = interface.types.get(name).cloned() {
                                match export {
                                    TypeExport::Record(id, rec_name) => {
                                        let decl = self.world.record(id).cloned()?;
                                        return Some(ConstructTarget::Record(id, rec_name, decl));
                                    }
                                    TypeExport::Enum(_, enum_name) => {
                                        self.error_at(site, format!("enum '{}' requires a variant name in construction", enum_name));
                                        return None;
                                    }
                                    TypeExport::Host { name, .. } => {
                                        self.error_at(site, format!("host type '{}' cannot be constructed", name));
                                        return None;
                                    }
                                }
                            }
                            if name.starts_with('_') {
                                self.error_at(site, format!("name '{}' in module '{}' is private", name, ns.display));
                            } else if interface.exports.contains_key(name) {
                                self.error_at(site, format!("'{}' in module '{}' is a value, not a type", name, ns.display));
                            } else {
                                self.error_at(site, format!("module '{}' has no exported name '{}'", ns.display, name));
                            }
                            return None;
                        }
                    }
                }
                self.error_at(site, "unknown record or enum type in construction");
                None
            }
            _ => {
                self.error_at(site, "invalid construction head");
                None
            }
        }
    }

    fn check_construct(
        &mut self,
        head: &Expr,
        fields: &[(String, Expr)],
        line: usize,
    ) -> Ty {
        let site = Site::line(line);
        let Some(target) = self.resolve_construct_target(head, site) else {
            for (_, value) in fields {
                self.check_expr(value, None);
            }
            return Ty::Never;
        };
        match target {
            ConstructTarget::Record(id, name, decl) => {
                let args = decl
                    .type_params
                    .iter()
                    .map(|p| {
                        self.fresh_var(
                            p.constraints,
                            format!(
                                "cannot infer type argument '{}' for record '{}'; add a type annotation",
                                p.name, name
                            ),
                            site,
                        )
                    })
                    .collect::<Vec<_>>();
                let field_defs = crate::world::substitute_fields(&decl.type_params, &decl.fields, &args);
                let mut seen = HashSet::new();
                let mut value_never = false;
                for (fname, value) in fields {
                    if !seen.insert(fname.clone()) {
                        self.error_at(site, format!("duplicate field '{}' in construction of record '{}'", fname, name));
                    }
                    let vt = if let Some(def) = field_defs.iter().find(|f| &f.name == fname) {
                        self.check_expr(value, Some(&def.ty))
                    } else {
                        self.error_at(site, format!("record '{}' has no field '{}'", name, fname));
                        self.check_expr(value, None)
                    };
                    if matches!(self.resolve(&vt), Ty::Never) { value_never = true; }
                }
                for def in &field_defs {
                    if !seen.contains(&def.name) {
                        self.error_at(
                            site,
                            format!("missing field '{}' in construction of record '{}'", def.name, name),
                        );
                    }
                }
                if value_never { Ty::Never } else { Ty::Record(id, name, args) }
            }
            ConstructTarget::EnumVariant(id, name, decl, idx) => {
                let args = decl
                    .type_params
                    .iter()
                    .map(|p| {
                        self.fresh_var(
                            p.constraints,
                            format!(
                                "cannot infer type argument '{}' for enum '{}'; add a type annotation",
                                p.name, name
                            ),
                            site,
                        )
                    })
                    .collect::<Vec<_>>();
                let variant = &decl.variants[idx];
                let field_defs = crate::world::substitute_fields(&decl.type_params, &variant.fields, &args);
                let mut seen = HashSet::new();
                let mut value_never = false;
                for (fname, value) in fields {
                    if !seen.insert(fname.clone()) {
                        self.error_at(
                            site,
                            format!(
                                "duplicate field '{}' in construction of variant '{}.{}'",
                                fname, name, variant.name
                            ),
                        );
                    }
                    let vt = if let Some(def) = field_defs.iter().find(|f| &f.name == fname) {
                        self.check_expr(value, Some(&def.ty))
                    } else {
                        self.error_at(
                            site,
                            format!("variant '{}.{}' has no field '{}'", name, variant.name, fname),
                        );
                        self.check_expr(value, None)
                    };
                    if matches!(self.resolve(&vt), Ty::Never) { value_never = true; }
                }
                for def in &field_defs {
                    if !seen.contains(&def.name) {
                        self.error_at(
                            site,
                            format!(
                                "missing field '{}' in construction of variant '{}.{}'",
                                def.name, name, variant.name
                            ),
                        );
                    }
                }
                if value_never { Ty::Never } else { Ty::Enum(id, name, args) }
            }
        }
    }

    fn check_if_expr(
        &mut self,
        cond: &Expr,
        then_expr: &Expr,
        else_expr: &Expr,
        line: usize,
        expected: Option<&Ty>,
    ) -> Ty {
        let never_before = self.never_results;
        let site = Site::line(line);
        let cond_ty = self.check_expr(cond, None);
        self.require_bool_condition(&cond_ty, Site::line(cond.line), "if condition");
        if matches!(self.resolve(&cond_ty), Ty::Never) {
            self.suppress_completions_begin();
            let _ = self.check_expr(then_expr, None);
            let _ = self.check_expr(else_expr, None);
            self.suppress_completions_end();
            self.never_results = never_before;
            return Ty::Never;
        }
        // If the expected type is still an unbound inference variable, do not
        // push it into both branch expressions: the first branch would bind
        // the shared variable and reject the second branch before branch
        // unification can join the two branch types.
        let branch_expected = match expected {
            Some(e) if !matches!(self.resolve(e), Ty::Var(_)) => expected,
            _ => None,
        };
        let saved = self.current_flow();
        let true_flow = self.refine_condition(cond, true, &saved);
        self.set_current_flow(true_flow);
        let then_ty = self.check_expr(then_expr, branch_expected);
        let then_exit = self.current_flow();
        let else_flow = self.refine_condition(cond, false, &saved);
        self.set_current_flow(else_flow);
        let else_ty = self.check_expr(else_expr, branch_expected);
        let else_exit = self.current_flow();
        let merged = self.merge_flows(&then_exit, &else_exit);
        self.set_current_flow(merged);
        let result = self.join(&then_ty, &else_ty, site);
        let resolved = self.resolve(&result);
        self.never_results = never_before;
        resolved
    }

    fn match_shape(&self, scrutinee: &Ty) -> MatchShape {
        let enum_variants = |id: u32| {
            self.world
                .enum_decl(id)
                .map(|decl| decl.variants.iter().map(|v| v.name.clone()).collect())
        };
        match self.resolve(scrutinee) {
            Ty::Bool => MatchShape::Bool,
            Ty::Enum(id, _, _) => MatchShape::Enum {
                id,
                variants: enum_variants(id),
            },
            Ty::Optional(inner) => match self.resolve(&inner) {
                Ty::Bool => MatchShape::OptionalBool,
                Ty::Enum(id, _, _) => MatchShape::OptionalEnum {
                    id,
                    variants: enum_variants(id),
                },
                _ => MatchShape::OptionalOther,
            },
            Ty::None => MatchShape::NoneTy,
            _ => MatchShape::Other,
        }
    }

    pub(crate) fn check_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        line: usize,
        expected: Option<&Ty>,
    ) -> Ty {
        let never_before = self.never_results;
        let site = Site::line(line);
        let scrutinee_ty = self.check_expr(scrutinee, None);
        let s = self.resolve(&scrutinee_ty);
        let scrutinee_never = matches!(s, Ty::Never);
        let base_flow = self.current_flow();
        let arm_expected = match expected {
            Some(e) if !matches!(self.resolve(e), Ty::Var(_)) => expected,
            _ => None,
        };
        let scrutinee_var = simple_var_name(scrutinee).map(|s| s.to_string());
        let mut results: Vec<Ty> = Vec::new();
        let mut arm_checks: Vec<ArmCheck> = Vec::new();
        let mut arm_exits: Vec<FlowState> = Vec::new();
        let mut remaining = s.clone();
        let shape = self.match_shape(&s);
        let mut coverage = MatchCoverage::default();
        let mut total_covered = false;
        if arms.is_empty() {
            self.error_at(site, "match expression must have at least one arm");
            self.never_results = never_before;
            return Ty::Never;
        }
        for arm in arms {
            let arm_line = match_body_line(&arm.body).unwrap_or(line);
            let arm_site = Site::line(arm_line);
            let pre_covered = !scrutinee_never
                && !total_covered
                && pattern_pre_covered(&shape, &coverage, &arm.pattern);
            let typed_binding = match &arm.pattern {
                AstPattern::TypedBinding { name, ty } => {
                    let target = self.resolve_type(ty, super::types::TypeMode::Boundary);
                    Some((name.clone(), ty.clone(), target))
                }
                _ => None,
            };
            let bind_scrutinee = if let Some((_, ty, target)) = &typed_binding {
                let typed_summary = self.typed_binding_summary(&s, target);
                let typed_covered =
                    pre_covered || coverage.summary_covered(&shape, &typed_summary);
                let already_covered = scrutinee_never || total_covered || typed_covered;
                if !already_covered {
                    // Reachable typed arms must be validated against the
                    // narrowed remainder (e.g. nested optional scrutinees).
                    remaining.clone()
                } else {
                    let site_t = self.site_type(ty);
                    if self.type_test_valid(&remaining, target, site_t) {
                        // Prefer the narrowed remainder when it still accepts
                        // the arm's type test (duplicate nested-optional arms).
                        remaining.clone()
                    } else if remaining != s && self.type_test_valid(&s, target, site_t) {
                        // An already-covered arm may only be expressible
                        // against the original scrutinee (e.g. present values
                        // covered, remainder narrowed to none).
                        s.clone()
                    } else {
                        remaining.clone()
                    }
                }
            } else {
                let use_original_scrutinee = (total_covered || pre_covered)
                    && matches!(
                        &arm.pattern,
                        AstPattern::NoneLit
                            | AstPattern::BoolLit(_)
                            | AstPattern::Variant { .. }
                    );
                if use_original_scrutinee {
                    // Already-covered arms still get their patterns checked for
                    // diagnostics, but validate them against the original
                    // scrutinee type rather than a narrowed remainder.
                    s.clone()
                } else {
                    remaining.clone()
                }
            };
            let mut flow = base_flow.clone();
            let summary = match &typed_binding {
                Some((name, ty, target)) => self.bind_typed_match_pattern(
                    name,
                    ty,
                    target,
                    &bind_scrutinee,
                    &mut flow,
                    arm_site,
                ),
                None => self.bind_match_pattern(
                    &arm.pattern,
                    &bind_scrutinee,
                    &mut flow,
                    arm_site,
                ),
            };
            let arm_covered = pre_covered || coverage.summary_covered(&shape, &summary);
            let unreachable_arm = scrutinee_never || total_covered || arm_covered;
            if total_covered || (!scrutinee_never && arm_covered) {
                self.warning_at(arm_site, "unreachable match arm");
            }
            if unreachable_arm {
                self.suppress_completions_begin();
            } else if pattern_has_match_throw(&arm.pattern) {
                // Pattern/head tests execute at the match entry flow; record
                // only reachable arms (unreachable arms after covered patterns
                // must not add catch-entry flows).
                self.record_throw_completion(base_flow.clone());
            }
            let narrowed = summary.narrow.clone().unwrap_or_else(|| remaining.clone());
            if let Some(name) = &scrutinee_var {
                flow.refined.insert(name.clone(), narrowed.clone());
            }
            self.set_current_flow(flow);
            if let Some(guard) = &arm.guard {
                let guard_ty = self.check_expr(guard, None);
                self.require_bool_condition(&guard_ty, Site::line(guard.line), "match guard");
            }
            let arm_ty = match &arm.body {
                MatchBody::Expr(e) => self.check_expr(e, arm_expected),
                MatchBody::Block(stmts) => {
                    self.check_stmts(stmts);
                    Ty::None
                }
            };
            let exit_flow = self.current_flow();
            let guarded = arm.guard.is_some();
            if !guarded {
                if remaining.is_optional() && !total_covered {
                    let is_total = summary.is_irrefutable
                        || (summary.covers_none && summary.covers_present);
                    if !is_total {
                        if summary.covers_none && !summary.covers_present {
                            if let Ty::Optional(inner) = self.resolve(&remaining) {
                                remaining = self.resolve(&inner);
                            }
                        } else if summary.covers_present && !summary.covers_none {
                            remaining = Ty::None;
                        }
                    }
                }
                coverage.add(&shape, &summary);
                total_covered = coverage.total(&shape);
            }
            if unreachable_arm {
                self.suppress_completions_end();
            }
            let arm_type_resolved = self.resolve(&arm_ty);
            results.push(arm_type_resolved);
            arm_checks.push(ArmCheck { summary, guarded, arm_line });
            if !unreachable_arm || scrutinee_never {
                // A never scrutinee marks every arm unreachable, but the
                // existing flow assignments still have to survive into the
                // unreachable continuation (mark_flow_unreachable preserves
                // assigned variables).
                arm_exits.push(exit_flow);
            }
        }
        self.check_match_exhaustiveness(&s, &arm_checks, site);
        let mut merged = match arm_exits.first() {
            Some(first) => first.clone(),
            None => FlowState::unreachable(),
        };
        for exit in arm_exits.iter().skip(1) {
            merged = self.merge_flows(&merged, exit);
        }
        self.set_current_flow(merged);
        let mut result = results[0].clone();
        for (i, t) in results.iter().enumerate().skip(1) {
            result = self.join(&result, t, Site::line(arm_checks[i].arm_line));
        }
        if scrutinee_never {
            let mut flow = self.current_flow();
            flow.reachable = false;
            self.set_current_flow(flow);
            self.never_results = never_before;
            return Ty::Never;
        }
        let resolved = self.resolve(&result);
        self.never_results = never_before;
        resolved
    }

    fn check_match_exhaustiveness(
        &mut self,
        scrutinee_ty: &Ty,
        arms: &[ArmCheck],
        site: Site,
    ) {
        let s = self.resolve(scrutinee_ty);
        let mut covered_all = false;
        let mut covered_none = false;
        let mut covered_present = false;
        let mut bool_true = false;
        let mut bool_false = false;
        let mut enum_variants: HashSet<String> = HashSet::new();
        let mut inner_enum_variants: HashSet<String> = HashSet::new();
        let mut all_id: Option<u32> = None;
        for arm in arms {
            if arm.guarded {
                continue;
            }
            let summary = &arm.summary;
            if summary.is_irrefutable {
                covered_all = true;
                covered_none = true;
                covered_present = true;
                bool_true = true;
                bool_false = true;
                break;
            }
            if summary.literal_none || summary.covers_none {
                covered_none = true;
            }
            if summary.covers_present {
                covered_present = true;
            }
            if let Some(b) = summary.bool_literal {
                if b {
                    bool_true = true;
                } else {
                    bool_false = true;
                }
            }
            if let Some((id, variant, irrefutable)) = &summary.enum_variant {
                if *irrefutable {
                    if let Ty::Enum(outer, _, _) = &s {
                        if outer == id {
                            enum_variants.insert(variant.clone());
                            all_id = Some(*id);
                        }
                    }
                    if let Ty::Optional(inner) = &s {
                        if let Ty::Enum(outer, _, _) = self.resolve(inner) {
                            if outer == *id {
                                inner_enum_variants.insert(variant.clone());
                            }
                        }
                    }
                }
            }
        }
        let _ = all_id;
        match s {
            Ty::Any => {
                if !covered_all {
                    self.error_at(
                        site,
                        "non-exhaustive match on value of type any: add a wildcard or binding arm",
                    );
                }
            }
            Ty::Enum(id, name, _) => {
                if !covered_all {
                    if let Some(decl) = self.world.enum_decl(id).cloned() {
                        let missing: Vec<String> = decl
                            .variants
                            .iter()
                            .filter(|v| !enum_variants.contains(&v.name))
                            .map(|v| v.name.clone())
                            .collect();
                        if !missing.is_empty() {
                            let path = self.path_string();
                            let mut d = TypeDiagnostic::error(
                                path,
                                site.line,
                                site.col,
                                site.span,
                                format!(
                                    "non-exhaustive match on enum {}: missing variant(s) {}",
                                    name,
                                    missing.join(", ")
                                ),
                            );
                            for m in &missing {
                                d.notes.push(format!("missing: {}.{}", name, m));
                            }
                            self.diagnostics.push(d);
                        }
                    }
                }
            }
            Ty::Optional(inner) => {
                let inner = self.resolve(&inner);
                if !covered_all {
                    let bool_covered = matches!(inner, Ty::Bool) && bool_true && bool_false;
                    let enum_covered = match &inner {
                        Ty::Enum(id, _, _) => self
                            .world
                            .enum_decl(*id)
                            .map(|d| {
                                d.variants
                                    .iter()
                                    .all(|v| inner_enum_variants.contains(&v.name))
                            })
                            .unwrap_or(false),
                        _ => false,
                    };
                    let present = covered_present || bool_covered || enum_covered;
                    if !(covered_none && present) {
                        let mut missing = Vec::new();
                        if !covered_none {
                            missing.push("none");
                        }
                        if !present {
                            missing.push("present value");
                        }
                        self.error_at(
                            site,
                            format!(
                                "non-exhaustive match on optional type {}: missing {}",
                                self.resolve(scrutinee_ty),
                                missing.join(" and ")
                            ),
                        );
                    }
                }
            }
            Ty::Bool => {
                if !covered_all && !(bool_true && bool_false) {
                    self.error_at(site, "non-exhaustive match on bool: missing true/false case");
                }
            }
            Ty::None => {
                if !covered_all && !covered_none {
                    self.error_at(site, "non-exhaustive match on none");
                }
            }
            Ty::Never => {
                if !covered_all {
                    self.error_at(
                        site,
                        "non-exhaustive match on value of type never: add a wildcard or binding arm",
                    );
                }
            }
            other => {
                if !covered_all {
                    self.error_at(
                        site,
                        format!(
                            "non-exhaustive match on value of type {}: add a wildcard or binding arm",
                            other
                        ),
                    );
                }
            }
        }
    }

    pub(crate) fn merge_flows(&self, a: &FlowState, b: &FlowState) -> FlowState {
        if !a.reachable && !b.reachable {
            let mut out = FlowState::unreachable();
            out.assigned = a.assigned.intersection(&b.assigned).cloned().collect();
            return out;
        }
        if !a.reachable {
            return b.clone();
        }
        if !b.reachable {
            return a.clone();
        }
        let mut out = FlowState::new();
        out.assigned = a.assigned.intersection(&b.assigned).cloned().collect();
        for (k, v) in &a.refined {
            if let Some(v2) = b.refined.get(k) {
                let r1 = self.resolve(v);
                let r2 = self.resolve(v2);
                if r1 == r2 {
                    out.refined.insert(k.clone(), r1);
                }
            }
        }
        out
    }

    pub(crate) fn binding_declared_type(&self, name: &str) -> Option<Ty> {
        if let Some(func) = self.funcs.last() {
            if let Some(info) = func.locals.get(name) {
                return Some(self.resolve(&info.ty));
            }
            for frame in &func.captures {
                if let Some(binding) = frame.bindings.get(name) {
                    if binding.available {
                        return Some(self.resolve(&binding.ty));
                    }
                }
            }
        }
        let binding = self.module.globals.get(name)?;
        match binding.kind {
            GlobalKind::OwnValue
            | GlobalKind::OwnFunction
            | GlobalKind::OwnInferred
            | GlobalKind::ImportValue => Some(self.resolve(&binding.ty)),
            _ => None,
        }
    }

    pub(crate) fn binding_type_under(&self, name: &str, base: &FlowState) -> Option<Ty> {
        if let Some(func) = self.funcs.last() {
            if let Some(info) = func.locals.get(name) {
                if !base.assigned.contains(name) {
                    return None;
                }
                let base_ty = base.refined.get(name).cloned().unwrap_or_else(|| info.ty.clone());
                return Some(self.resolve(&base_ty));
            }
            for frame in &func.captures {
                if let Some(binding) = frame.bindings.get(name) {
                    if !binding.available {
                        return None;
                    }
                    let base_ty = base.refined.get(name).cloned().unwrap_or_else(|| binding.ty.clone());
                    return Some(self.resolve(&base_ty));
                }
            }
        }
        let binding = self.module.globals.get(name)?;
        match binding.kind {
            GlobalKind::OwnValue
            | GlobalKind::OwnFunction
            | GlobalKind::OwnInferred
            | GlobalKind::ImportValue => {
                let base_ty = base.refined.get(name).cloned().unwrap_or_else(|| binding.ty.clone());
                Some(self.resolve(&base_ty))
            }
            _ => None,
        }
    }

    pub(crate) fn refine_condition(&mut self, cond: &Expr, truth: bool, base: &FlowState) -> FlowState {
        let mut flow = base.clone();
        match &cond.kind {
            ExprKind::Paren(inner) => self.refine_condition(inner, truth, base),
            ExprKind::BoolLit(value) => {
                if *value != truth {
                    flow.reachable = false;
                }
                flow
            }
            ExprKind::Unary(UnaryOp::Not, inner) => self.refine_condition(inner, !truth, base),
            ExprKind::Binary(BinaryOp::And, l, r) => {
                if truth {
                    let f1 = self.refine_condition(l, true, base);
                    self.refine_condition(r, true, &f1)
                } else {
                    flow
                }
            }
            ExprKind::Binary(BinaryOp::Or, l, r) => {
                if !truth {
                    let f1 = self.refine_condition(l, false, base);
                    self.refine_condition(r, false, &f1)
                } else {
                    flow
                }
            }
            ExprKind::Binary(BinaryOp::Eq | BinaryOp::NotEq, l, r) => {
                let is_eq = matches!(cond.kind, ExprKind::Binary(BinaryOp::Eq, _, _));
                let var_and_none: Option<String> = if let (Some(v), Some(is_none)) = (simple_var_name(l), is_none_lit(r)) {
                    if is_none { Some(v.to_string()) } else { None }
                } else if let (Some(v), Some(is_none)) = (simple_var_name(r), is_none_lit(l)) {
                    if is_none { Some(v.to_string()) } else { None }
                } else {
                    None
                };
                if let Some(var) = var_and_none {
                    let is_none_branch = truth == is_eq;
                    if let Some(eff) = self.binding_type_under(&var, base) {
                        match eff {
                            Ty::Optional(inner) => {
                                if is_none_branch {
                                    flow.refined.insert(var, Ty::None);
                                } else {
                                    flow.refined.insert(var, self.resolve(&inner));
                                }
                            }
                            Ty::None => {
                                if !is_none_branch {
                                    flow.reachable = false;
                                }
                            }
                            Ty::Any => {}
                            _ => {}
                        }
                    }
                }
                flow
            }
            ExprKind::TypeTest { value, ty } => {
                let Some(var) = simple_var_name(value).map(|s| s.to_string()) else {
                    return flow;
                };
                let before = self.diagnostics.len();
                let target = self.resolve_type(ty, super::types::TypeMode::Boundary);
                self.diagnostics.truncate(before);
                let target = self.resolve(&target);
                let Some(eff) = self.binding_type_under(&var, base) else {
                    return flow;
                };
                let eff = self.resolve(&eff);
                let always_true = self.type_always_matches(&eff, &target);
                if truth {
                    if always_true {
                        flow.refined.insert(var, eff);
                    } else {
                        flow.refined.insert(var, target);
                    }
                } else if always_true {
                    flow.reachable = false;
                } else {
                    match &eff {
                        Ty::Optional(inner) => {
                            if matches!(target, Ty::None) {
                                flow.refined.insert(var, self.resolve(inner));
                            } else if !matches!(target, Ty::Optional(_))
                                && self.types_compatible_public(inner, &target)
                            {
                                flow.refined.insert(var, Ty::None);
                            }
                        }
                        Ty::None => {}
                        Ty::Any => {}
                        _ => {}
                    }
                }
                flow
            }
            ExprKind::Var(name) => {
                // Condition must already be bool; no variable truthiness.
                let _ = name;
                flow
            }
            _ => flow,
        }
    }

    pub(super) fn type_always_matches(&self, s: &Ty, t: &Ty) -> bool {
        let s = self.resolve(s);
        let t = self.resolve(t);
        if matches!(t, Ty::Any) {
            return true;
        }
        if matches!(s, Ty::Never) {
            return true;
        }
        if let Ty::Optional(ti) = &t {
            return match &s {
                Ty::None => true,
                Ty::Optional(si) => self.type_always_matches(si, &t),
                _ => self.type_always_matches(&s, ti),
            };
        }
        if let Ty::Host(HostKind::Plugin { module, name }) = &s {
            if let Ty::Iterator(ti) = &t {
                let Some(decl) = self.world.host_type(module, name) else {
                    return false;
                };
                if !decl.is_iterator {
                    return false;
                }
                let item = decl.iterator_item.clone().unwrap_or(Ty::Any);
                return self.type_always_matches(&item, ti);
            }
        }
        if let Ty::Host(HostKind::Plugin { module: m1, name: n1 }) = &s {
            if let Ty::Host(HostKind::Plugin { module: m2, name: n2 }) = &t {
                return m1 == m2 && n1 == n2;
            }
        }
        match (&s, &t) {
            (Ty::None, Ty::None)
            | (Ty::Bool, Ty::Bool)
            | (Ty::Int, Ty::Int)
            | (Ty::Float, Ty::Float)
            | (Ty::String, Ty::String)
            | (Ty::Bytes, Ty::Bytes)
            | (Ty::Error, Ty::Error) => true,
            (Ty::Function(sig_s), Ty::Function(sig_t)) => sig_s.is_async == sig_t.is_async,
            (Ty::List(si), Ty::List(ti)) => self.type_always_matches(si, ti),
            (Ty::Map(sk, sv), Ty::Map(tk, tv)) => {
                self.type_always_matches(sk, tk) && self.type_always_matches(sv, tv)
            }
            (Ty::Task(si), Ty::Task(ti))
            | (Ty::Channel(si), Ty::Channel(ti))
            | (Ty::Cell(si), Ty::Cell(ti))
            | (Ty::Iterator(si), Ty::Iterator(ti)) => self.type_always_matches(si, ti),
            (Ty::Record(i1, _, _), Ty::Record(i2, _, _)) => i1 == i2,
            (Ty::Enum(i1, _, _), Ty::Enum(i2, _, _)) => i1 == i2,
            (Ty::Host(h1), Ty::Host(h2)) => h1 == h2,
            (Ty::GenericParam { id: i1, .. }, Ty::GenericParam { id: i2, .. }) => i1 == i2,
            (Ty::Optional(_), _) => false,
            _ => false,
        }
    }

    fn types_compatible_public(&mut self, a: &Ty, b: &Ty) -> bool {
        let a = self.resolve(a);
        let b = self.resolve(b);
        if a == b {
            return true;
        }
        let cp = self.solver.checkpoint();
        let ok = crate::solve::unify(&a, &b, &mut self.solver, self.world).is_ok();
        self.solver.rollback(cp);
        ok
    }
}


fn is_numeric_pair(a: &Ty, b: &Ty) -> bool {
    matches!((a, b), (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int))
}

fn is_addable(t: &Ty) -> bool {
    matches!(t, Ty::Int | Ty::Float | Ty::String | Ty::Bytes | Ty::List(_))
}

fn op_symbol(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Rem => "%",
        BinaryOp::Pow => "**",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
        BinaryOp::Eq => "==",
        BinaryOp::NotEq => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::LtEq => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::GtEq => ">=",
        BinaryOp::In => "in",
        BinaryOp::And => "and",
        BinaryOp::Or => "or",
    }
}

fn pattern_has_match_throw(pattern: &AstPattern) -> bool {
    matches!(
        pattern,
        AstPattern::TypedBinding { .. } | AstPattern::Variant { .. }
    )
}

fn expr_may_throw(expr: &Expr, result_ty: &Ty) -> bool {
    match &expr.kind {
        ExprKind::Paren(inner) => expr_may_throw(inner, result_ty),
        ExprKind::Call(_, _) | ExprKind::Index(_, _) | ExprKind::Slice { .. } => true,
        ExprKind::TypeTest { .. } => true,
        ExprKind::Unary(UnaryOp::Await, _) => true,
        ExprKind::Unary(UnaryOp::Neg, _) => matches!(result_ty, Ty::Int | Ty::Float),
        ExprKind::Binary(op, _, _) => match op {
            BinaryOp::Add
            | BinaryOp::Sub
            | BinaryOp::Mul
            | BinaryOp::Div
            | BinaryOp::Rem
            | BinaryOp::Pow
            | BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
            | BinaryOp::Shl
            | BinaryOp::Shr => {
                matches!(result_ty, Ty::Int | Ty::Float)
                    || matches!(op, BinaryOp::Div | BinaryOp::Rem | BinaryOp::Pow)
            }
            _ => false,
        },
        _ => false,
    }
}

pub(crate) fn simple_var_name(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::Var(name) if name != "_" => Some(name),
        ExprKind::Paren(inner) => simple_var_name(inner),
        _ => None,
    }
}

fn is_none_lit(expr: &Expr) -> Option<bool> {
    match &expr.kind {
        ExprKind::NoneLit => Some(true),
        ExprKind::Paren(inner) => is_none_lit(inner),
        _ => Some(false),
    }
}

fn match_body_line(body: &MatchBody) -> Option<usize> {
    match body {
        MatchBody::Expr(e) => Some(e.line),
        MatchBody::Block(stmts) => stmts.first().map(|s| s.line),
    }
}
