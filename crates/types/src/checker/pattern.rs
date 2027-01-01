use super::{Checker, FlowState, GlobalKind, Site};
use crate::ty::{
    Constraints, HostKind, Ty, TypeExport,
};
use levitas_core::Number;
use levitas_syntax::ast::Pattern;
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindingOrigin {
    Destructure,
    Loop,
    MatchPlain,
    MatchTyped,
    Catch,
}

#[derive(Debug, Clone)]
pub(crate) struct PatternSummary {
    pub narrow: Option<Ty>,
    pub is_irrefutable: bool,
    pub covers_none: bool,
    pub covers_present: bool,
    pub bool_literal: Option<bool>,
    pub literal_none: bool,
    pub enum_variant: Option<(u32, String, bool)>,
}

impl Default for PatternSummary {
    fn default() -> Self {
        PatternSummary {
            narrow: None,
            is_irrefutable: false,
            covers_none: false,
            covers_present: false,
            bool_literal: None,
            literal_none: false,
            enum_variant: None,
        }
    }
}

impl<'w> Checker<'w> {
    pub(crate) fn validate_type_test(
        &mut self,
        scrutinee: &Ty,
        target: &Ty,
        site: Site,
    ) -> bool {
        let s = self.resolve(scrutinee);
        let t = self.resolve(target);
        if let Some(name) = self.generic_type_param_name(&t) {
            self.error_at(
                site,
                format!(
                    "cannot perform runtime type test against generic type parameter '{}'; generic types are erased at runtime",
                    name
                ),
            );
            return false;
        }
        if self.type_test_scrutinee_is_dynamic(&s) && !self.runtime_type_test_precise(&t) {
            self.error_at(
                site,
                format!(
                    "cannot verify runtime type test against '{}'; generic type arguments/function signatures are erased and writable shared handles cannot be refined from a dynamic value",
                    t
                ),
            );
            return false;
        }
        if matches!(s, Ty::Any) || matches!(s, Ty::Var(_)) {
            return true;
        }
        if matches!(s, Ty::GenericParam { .. }) {
            return true;
        }
        if matches!(s, Ty::Never) {
            return true;
        }
        if matches!(t, Ty::Any) {
            return true;
        }
        if matches!(s, Ty::Optional(_)) {
            let Ty::Optional(inner) = &s else { unreachable!() };
            match &t {
                Ty::None => return true,
                Ty::Optional(inner2) => {
                    if self.types_compatible_for_test(inner, inner2) {
                        return true;
                    }
                }
                _ => {
                    if self.types_compatible_for_test(inner, &t) {
                        return true;
                    }
                }
            }
            self.error_at(
                site,
                format!("impossible type test: a value of type {} can never be {}", s, t),
            );
            return false;
        }
        if let Ty::None = t {
            if matches!(s, Ty::None) {
                return true;
            }
            self.error_at(
                site,
                format!("impossible type test: a value of type {} can never be {}", s, t),
            );
            return false;
        }
        if let Ty::Optional(inner) = &t {
            if self.types_compatible_for_test(&s, inner) || self.types_compatible_for_test(&s, &t) {
                return true;
            }
            self.error_at(
                site,
                format!("impossible type test: a value of type {} can never be {}", s, t),
            );
            return false;
        }
        if self.types_compatible_for_test(&s, &t) {
            return true;
        }
        self.error_at(
            site,
            format!("impossible type test: a value of type {} can never be {}", s, t),
        );
        false
    }

    fn generic_type_param_name(&self, ty: &Ty) -> Option<String> {
        match self.resolve(ty) {
            Ty::GenericParam { name, .. } => Some(name),
            Ty::List(t)
            | Ty::Task(t)
            | Ty::Channel(t)
            | Ty::Cell(t)
            | Ty::Iterator(t)
            | Ty::Optional(t) => self.generic_type_param_name(&t),
            Ty::Map(k, v) => self
                .generic_type_param_name(&k)
                .or_else(|| self.generic_type_param_name(&v)),
            Ty::Record(_, _, args) | Ty::Enum(_, _, args) => {
                args.iter().find_map(|a| self.generic_type_param_name(a))
            }
            Ty::Function(sig) => {
                for p in &sig.params {
                    if let Some(name) = self.generic_type_param_name(&p.ty) {
                        return Some(name);
                    }
                }
                if let Some(rest) = &sig.variadic {
                    if let Some(name) = self.generic_type_param_name(&rest.ty) {
                        return Some(name);
                    }
                }
                self.generic_type_param_name(&sig.ret)
            }
            _ => None,
        }
    }

    /// Whether a type test's scrutinee has no static shape that could make
    /// the tested target statically known: `any`, an unresolved variable, a
    /// generic parameter, or an optional wrapping one of those. Only such
    /// dynamic scrutinees rely on the runtime descriptor to verify erased
    /// generic arguments and function signatures.
    fn type_test_scrutinee_is_dynamic(&self, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Any | Ty::Var(_) | Ty::GenericParam { .. } => true,
            Ty::Optional(inner) => self.type_test_scrutinee_is_dynamic(&inner),
            Ty::Module { boundary: true, .. } => true,
            _ => false,
        }
    }

    /// Whether the runtime type-test descriptor can verify every claim made
    /// by `ty`. Primitive values and `list`/`map`/`optional` elements are
    /// checked recursively at runtime, and `task` checks its result type, so
    /// those are precise when their inner descriptor is precise.
    /// `iterator` only verifies the outer handle shape, so it is precise only
    /// for the boundary-shape `any` argument. `cell` and `channel` are
    /// writable shared handles: a write through an `any`-parameterized alias
    /// mutates the same concrete handle visible through another alias, so no
    /// dynamic `cell`/`channel` test is a safe refinement target. Non-generic
    /// records/enums and host types verify their nominal identity; generic
    /// record/enum arguments and function signatures are erased and cannot be
    /// verified from a dynamic value.
    fn runtime_type_test_precise(&self, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Any
            | Ty::None
            | Ty::Bool
            | Ty::Int
            | Ty::Float
            | Ty::String
            | Ty::Bytes
            | Ty::Error
            | Ty::Never
            | Ty::Host(_) => true,
            Ty::List(inner) | Ty::Task(inner) | Ty::Optional(inner) => {
                self.runtime_type_test_precise(&inner)
            }
            Ty::Map(key, value) => {
                self.runtime_type_test_precise(&key) && self.runtime_type_test_precise(&value)
            }
            Ty::Iterator(inner) => matches!(self.resolve(&inner), Ty::Any),
            Ty::Cell(_) | Ty::Channel(_) => false,
            Ty::Record(_, _, args) | Ty::Enum(_, _, args) => args.is_empty(),
            Ty::Function(_)
            | Ty::GenericParam { .. }
            | Ty::Var(_)
            | Ty::Module { .. }
            | Ty::GenericFn(_)
            | Ty::Overload(_) => false,
        }
    }

    fn host_iterator_compatible(&mut self, host: &Ty, iterator: &Ty) -> bool {
        let Ty::Host(HostKind::Plugin { module, name }) = host else {
            return false;
        };
        let Ty::Iterator(item) = iterator else {
            return false;
        };
        let Some(decl) = self.world.host_type(module, name).cloned() else {
            return false;
        };
        if !decl.is_iterator {
            return false;
        }
        let declared_item = decl.iterator_item.unwrap_or(Ty::Any);
        self.iterator_item_may_match(&declared_item, item)
    }

    /// Whether an iterator's declared element type can ever pass a test for
    /// the target element type. This only establishes possibility; coverage
    /// decisions must use `type_always_matches`.
    fn iterator_item_may_match(&mut self, declared: &Ty, tested: &Ty) -> bool {
        let d = self.resolve(declared);
        let t = self.resolve(tested);
        if self.type_always_matches(&d, &t) {
            return true;
        }
        if let Ty::Optional(ti) = &t {
            if self.iterator_item_may_match(&d, ti) {
                return true;
            }
        }
        if let Ty::Optional(di) = &d {
            return self.iterator_item_may_match(di, &t);
        }
        self.types_compatible_for_test(&d, &t)
    }

    fn types_compatible_for_test(&mut self, a: &Ty, b: &Ty) -> bool {
        let a = self.resolve(a);
        let b = self.resolve(b);
        if matches!(a, Ty::Any) || matches!(b, Ty::Any) {
            return true;
        }
        if self.host_iterator_compatible(&a, &b) || self.host_iterator_compatible(&b, &a) {
            return true;
        }
        if matches!(a, Ty::Var(_)) || matches!(b, Ty::Var(_)) {
            let cp = self.solver.checkpoint();
            let ok = crate::solve::unify(&a, &b, &mut self.solver, self.world).is_ok();
            self.solver.rollback(cp);
            return ok;
        }
        if matches!(a, Ty::GenericParam { .. }) || matches!(b, Ty::GenericParam { .. }) {
            return matches!((&a, &b), (Ty::GenericParam { id: i, .. }, Ty::GenericParam { id: j, .. }) if i == j);
        }
        // Boundary-shape target: same outer container with `any` arguments
        // tests only the outer shape.
        if target_has_any(&b) {
            if let Some(same_outer) = same_container_outer(&a, &b) {
                if same_outer {
                    if let Some(true) = args_compatible_boundary(&a, &b) {
                        return true;
                    }
                }
            }
        }
        let cp = self.solver.checkpoint();
        let ok = crate::solve::unify(&a, &b, &mut self.solver, self.world).is_ok();
        self.solver.rollback(cp);
        ok
    }

    /// Assign a pattern/destructuring/loop binding, following function-wide
    /// local typing or top-level module-global rules.
    pub(crate) fn bind_pattern_name(
        &mut self,
        name: &str,
        ty: &Ty,
        flow: &mut FlowState,
        site: Site,
        origin: BindingOrigin,
    ) -> bool {
        if name == "_" {
            return true;
        }
        if self.in_function() {
            let existing = self
                .funcs
                .last()
                .and_then(|f| f.locals.get(name).map(|l| (l.ty.clone(), l.annotated)));
            if let Some((old_ty, annotated)) = existing {
                let ok = self.require_assign(ty, &old_ty, site);
                let resolved_old = self.resolve(&old_ty);
                if let Some(f) = self.funcs.last_mut() {
                    if let Some(info) = f.locals.get_mut(name) {
                        if !annotated && !matches!(resolved_old, Ty::Var(_)) {
                            info.ty = resolved_old;
                        }
                    }
                }
                flow.assigned.insert(name.to_string());
                flow.refined.remove(name);
                return ok;
            }
            let t = self.resolve(ty);
            if let Some(f) = self.funcs.last_mut() {
                f.locals.insert(
                    name.to_string(),
                    super::LocalInfo {
                        ty: t,
                        annotated: false,
                        line: site.line,
                    },
                );
            }
            flow.assigned.insert(name.to_string());
            flow.refined.remove(name);
            return true;
        }
        // Top-level binding.
        if let Some(existing) = self.module.globals.get(name).cloned() {
            match existing.kind {
                super::GlobalKind::ImportValue
                | super::GlobalKind::ImportNamespace
                | super::GlobalKind::ImportType => {
                    self.error_at(site, format!("cannot assign to imported binding '{}'", name));
                    return false;
                }
                super::GlobalKind::TypeName => {
                    self.error_at(site, format!("cannot assign to type name '{}'", name));
                    return false;
                }
                super::GlobalKind::OwnValue
                | super::GlobalKind::OwnFunction
                | super::GlobalKind::OwnInferred => {
                    let ok = self.require_assign(ty, &existing.ty, site);
                    if existing.kind == super::GlobalKind::OwnInferred {
                        let resolved = self.resolve(&existing.ty);
                        if !matches!(resolved, Ty::Var(_)) {
                            if let Some(b) = self.module.globals.get_mut(name) {
                                b.ty = resolved;
                                if origin == BindingOrigin::MatchTyped {
                                    b.kind = super::GlobalKind::OwnValue;
                                    b.annotated = true;
                                }
                            }
                        }
                    }
                    flow.assigned.insert(name.to_string());
                    flow.refined.remove(name);
                    return ok;
                }
            }
        }
        let resolved = self.resolve(ty);
        if origin == BindingOrigin::MatchTyped {
            self.module.globals.insert(
                name.to_string(),
                super::GlobalBinding {
                    ty: resolved,
                    kind: super::GlobalKind::OwnValue,
                    type_export: None,
                    namespace_id: None,
                    namespace_display: None,
                    namespace_boundary: false,
                    annotated: true,
                },
            );
        } else {
            if !name.starts_with('_')
                && matches!(origin, BindingOrigin::MatchPlain | BindingOrigin::Catch)
            {
                self.error_at(
                    site,
                    format!(
                        "exported top-level binding '{}' from {} requires an explicit type annotation",
                        name,
                        if origin == BindingOrigin::Catch {
                            "catch pattern"
                        } else {
                            "match pattern"
                        }
                    ),
                );
            }
            self.module.globals.insert(
                name.to_string(),
                super::GlobalBinding {
                    ty: resolved,
                    kind: super::GlobalKind::OwnInferred,
                    type_export: None,
                    namespace_id: None,
                    namespace_display: None,
                    namespace_boundary: false,
                    annotated: false,
                },
            );
        }
        flow.assigned.insert(name.to_string());
        flow.refined.remove(name);
        true
    }

    /// Destructure an RHS value into a list-literal/Var pattern (assignment
    /// and `for` loop patterns).
    pub(crate) fn bind_expr_pattern(
        &mut self,
        pattern: &levitas_syntax::ast::Expr,
        value_ty: &Ty,
        flow: &mut FlowState,
        site: Site,
        origin: BindingOrigin,
    ) -> bool {
        use levitas_syntax::ast::ExprKind;
        match &pattern.kind {
            ExprKind::Paren(inner) => self.bind_expr_pattern(inner, value_ty, flow, site, origin),
            ExprKind::Var(name) => self.bind_pattern_name(name, value_ty, flow, site, origin),
            ExprKind::List(items) => {
                let list_elem = self.list_element_for_pattern(value_ty, site);
                let Some(elem) = list_elem else { return false };
                let mut ok = true;
                for item in items {
                    match &item.kind {
                        ExprKind::Var(_) | ExprKind::Paren(_) => {
                            ok &= self.bind_expr_pattern(item, &elem, flow, Site::line(item.line), origin);
                        }
                        ExprKind::List(_) => {
                            ok &= self.bind_expr_pattern(item, &elem, flow, Site::line(item.line), origin);
                        }
                        _ => {
                            self.error_at(Site::line(item.line), "invalid destructuring pattern");
                            ok = false;
                        }
                    }
                }
                ok
            }
            _ => {
                self.error_at(site, "invalid destructuring pattern");
                false
            }
        }
    }

    fn list_element_for_pattern(&mut self, value_ty: &Ty, site: Site) -> Option<Ty> {
        let v = self.resolve(value_ty);
        match v {
            Ty::List(elem) => Some(self.resolve(&elem)),
            Ty::Any => {
                self.error_at(site, "cannot destructure a value of type any; narrow it first with 'is' or match");
                None
            }
            Ty::Var(_) => {
                let elem = self.fresh_var(
                    Constraints::NONE,
                    "cannot infer type of destructured list elements; add a type annotation",
                    site,
                );
                if !self.require_assign(&Ty::list(elem.clone()), value_ty, site) {
                    return None;
                }
                Some(self.resolve(&elem))
            }
            other => {
                self.error_at(site, format!("cannot destructure value of type {} as a list", other));
                None
            }
        }
    }

    pub(crate) fn bind_match_pattern(
        &mut self,
        pattern: &Pattern,
        scrutinee_ty: &Ty,
        flow: &mut FlowState,
        site: Site,
    ) -> PatternSummary {
        let s = self.resolve(scrutinee_ty);
        let mut summary = PatternSummary::default();
        match pattern {
            Pattern::Wildcard => {
                summary.is_irrefutable = true;
                summary.covers_none = true;
                summary.covers_present = true;
                summary.narrow = Some(s);
            }
            Pattern::Binding(name) => {
                summary.is_irrefutable = true;
                summary.covers_none = true;
                summary.covers_present = true;
                summary.narrow = Some(s.clone());
                self.bind_pattern_name(name, &s, flow, site, BindingOrigin::MatchPlain);
            }
            Pattern::TypedBinding { name, ty } => {
                let target = self.resolve_type(ty, super::types::TypeMode::Boundary);
                return self.bind_typed_match_pattern(name, ty, &target, &s, flow, site);
            }
            Pattern::NoneLit => {
                let compatible = match &s {
                    Ty::None | Ty::Any | Ty::Optional(_) | Ty::Var(_) | Ty::Never => true,
                    _ => false,
                };
                if !compatible {
                    self.error_at(
                        site,
                        format!("pattern 'none' cannot match a value of type {}", s),
                    );
                }
                summary.literal_none = true;
                summary.narrow = Some(Ty::None);
                summary.covers_none = true;
                if matches!(s, Ty::None) {
                    summary.is_irrefutable = true;
                }
            }
            Pattern::BoolLit(b) => {
                let inner_ok = match &s {
                    Ty::Bool | Ty::Any | Ty::Var(_) | Ty::Never => true,
                    Ty::Optional(inner) => matches!(self.resolve(inner), Ty::Bool | Ty::Any),
                    _ => false,
                };
                if !inner_ok {
                    self.error_at(site, format!("pattern '{}' cannot match a value of type {}", b, s));
                }
                summary.bool_literal = Some(*b);
                summary.narrow = Some(Ty::Bool);
                if matches!(s, Ty::Bool) {
                    // Covered when both true and false arms appear.
                }
            }
            Pattern::NumberLit(n) => {
                let is_float = matches!(n, Number::Float(_));
                let want = if is_float { Ty::Float } else { Ty::Int };
                let target_ok = match &s {
                    Ty::Any | Ty::Var(_) | Ty::Never => true,
                    Ty::Optional(inner) => self.types_compatible_for_test(inner, &want),
                    _ => self.types_compatible_for_test(&s, &want),
                };
                if !target_ok {
                    self.error_at(
                        site,
                        format!("pattern {} cannot match a value of type {}", n, s),
                    );
                }
                summary.narrow = Some(want);
            }
            Pattern::StrLit(_) => {
                let inner_ok = match &s {
                    Ty::String | Ty::Any | Ty::Var(_) | Ty::Never => true,
                    Ty::Optional(inner) => matches!(self.resolve(inner), Ty::String | Ty::Any),
                    _ => false,
                };
                if !inner_ok {
                    self.error_at(site, format!("string pattern cannot match a value of type {}", s));
                }
                summary.narrow = Some(Ty::String);
            }
            Pattern::BytesLit(_) => {
                let inner_ok = match &s {
                    Ty::Bytes | Ty::Any | Ty::Var(_) | Ty::Never => true,
                    Ty::Optional(inner) => matches!(self.resolve(inner), Ty::Bytes | Ty::Any),
                    _ => false,
                };
                if !inner_ok {
                    self.error_at(site, format!("bytes pattern cannot match a value of type {}", s));
                }
                summary.narrow = Some(Ty::Bytes);
            }
            Pattern::Variant { head, variant, fields } => {
                let Some((enum_id, enum_name, decl)) = self.resolve_pattern_enum_head(head, site) else {
                    summary.is_irrefutable = false;
                    return summary;
                };
                // Resolve/infer enum type arguments.
                let args = match &s {
                    Ty::Enum(id, _, args) if *id == enum_id => args.clone(),
                    Ty::Optional(inner) => match self.resolve(inner) {
                        Ty::Enum(id, _, args) if id == enum_id => args,
                        Ty::Any => self.fresh_enum_args(&decl.type_params, site, &enum_name),
                        _ => {
                            self.error_at(
                                site,
                                format!(
                                    "pattern {}.{} cannot match a value of type {}",
                                    enum_name, variant, s
                                ),
                            );
                            Vec::new()
                        }
                    },
                    Ty::Any | Ty::Never => {
                        self.fresh_enum_args(&decl.type_params, site, &enum_name)
                    }
                    Ty::Enum(_id, _, _) => {
                        self.error_at(
                            site,
                            format!(
                                "pattern {}.{} cannot match a value of type {}",
                                enum_name, variant, s
                            ),
                        );
                        Vec::new()
                    }
                    _ => {
                        self.error_at(
                            site,
                            format!(
                                "pattern {}.{} cannot match a value of type {}",
                                enum_name, variant, s
                            ),
                        );
                        Vec::new()
                    }
                };
                let Some(variant_def) = decl.variants.iter().find(|v| &v.name == variant).cloned() else {
                    self.error_at(
                        site,
                        format!("enum '{}' has no variant '{}'", enum_name, variant),
                    );
                    return summary;
                };
                let enum_ty = Ty::Enum(enum_id, enum_name.clone(), args.clone());
                summary.narrow = Some(enum_ty);
                let mut variant_irrefutable = true;
                let mut seen_fields = HashSet::new();
                for (fname, sub) in fields {
                    if !seen_fields.insert(fname.clone()) {
                        self.error_at(site, format!("duplicate field '{}' in pattern", fname));
                    }
                    let Some(field_def) = variant_def.fields.iter().find(|f| &f.name == fname) else {
                        self.error_at(
                            site,
                            format!(
                                "enum '{}' variant '{}' has no field '{}'",
                                enum_name, variant, fname
                            ),
                        );
                        variant_irrefutable = false;
                        continue;
                    };
                    let field_ty = crate::world::subst_ty(&field_def.ty, &decl.type_params, &args);
                    let sub_summary = self.bind_match_pattern(sub, &field_ty, flow, site);
                    if !sub_summary.is_irrefutable {
                        variant_irrefutable = false;
                    }
                }
                summary.enum_variant = Some((enum_id, variant.clone(), variant_irrefutable));
                let single_variant_enum = decl.variants.len() == 1;
                if matches!(s, Ty::Enum(..) | Ty::Never) && single_variant_enum && variant_irrefutable {
                    summary.is_irrefutable = true;
                    summary.covers_present = true;
                } else if matches!(s, Ty::Optional(_)) && variant_irrefutable && single_variant_enum {
                    // Covers only the present-value case; never is_irrefutable
                    // and never covers the `none` case.
                    summary.covers_present = true;
                }
            }
        }
        summary
    }

    /// Coverage summary a typed binding with resolved `target` would have
    /// against `scrutinee_ty`, without emitting diagnostics or bindings.
    pub(crate) fn typed_binding_summary(
        &mut self,
        scrutinee_ty: &Ty,
        target: &Ty,
    ) -> PatternSummary {
        let s = self.resolve(scrutinee_ty);
        let mut summary = PatternSummary::default();
        summary.narrow = Some(target.clone());
        // A typed binding only covers a case when the runtime type test is
        // guaranteed to succeed for every value of the scrutinee type; mere
        // compatibility (a test that could succeed) is not coverage.
        if let Ty::Optional(inner) = &s {
            summary.covers_none = self.type_always_matches(&Ty::None, target);
            summary.covers_present = self.type_always_matches(inner, target);
            summary.is_irrefutable = summary.covers_none && summary.covers_present;
        } else if self.type_always_matches(&s, target) {
            summary.is_irrefutable = true;
            summary.covers_none = true;
            summary.covers_present = true;
        }
        summary
    }

    pub(crate) fn bind_typed_match_pattern(
        &mut self,
        name: &str,
        ty: &levitas_syntax::ast::Type,
        target: &Ty,
        scrutinee_ty: &Ty,
        flow: &mut FlowState,
        site: Site,
    ) -> PatternSummary {
        let s = self.resolve(scrutinee_ty);
        let site_t = self.site_type(ty);
        self.validate_type_test(&s, target, site_t);
        let summary = self.typed_binding_summary(&s, target);
        if name != "_" {
            self.bind_pattern_name(name, target, flow, site, BindingOrigin::MatchTyped);
            flow.refined.insert(name.to_string(), target.clone());
        }
        summary
    }

    /// Test whether a runtime type test would be accepted without committing
    /// any diagnostics.
    pub(crate) fn type_test_valid(&mut self, scrutinee: &Ty, target: &Ty, site: Site) -> bool {
        let before = self.diagnostics.len();
        let ok = self.validate_type_test(scrutinee, target, site);
        self.diagnostics.truncate(before);
        ok
    }

    fn fresh_enum_args(
        &mut self,
        params: &[crate::ty::TypeParamDef],
        site: Site,
        enum_name: &str,
    ) -> Vec<Ty> {
        params
            .iter()
            .map(|p| {
                self.fresh_var(
                    p.constraints,
                    format!(
                        "cannot infer type argument '{}' for enum '{}'; add a type annotation",
                        p.name, enum_name
                    ),
                    site,
                )
            })
            .collect()
    }

    fn resolve_pattern_enum_head(
        &mut self,
        head: &[String],
        site: Site,
    ) -> Option<(u32, String, crate::ty::EnumDecl)> {
        let export = if head.len() == 1 {
            let name = &head[0];
            if let Some(t) = self.lookup_type_param(name) {
                let _ = t;
                self.error_at(site, format!("type parameter '{}' is not an enum declaration", name));
                return None;
            }
            if let Some(shadow) = self.value_binding_shadow(name) {
                let type_exists = self.module.own_types.contains_key(name)
                    || self.module.imported_types.contains_key(name)
                    || self.world.prelude_type(name).is_some();
                if type_exists {
                    self.error_at(
                        site,
                        format!(
                            "variant pattern head '{}' is shadowed by a {} binding, not an enum type",
                            name, shadow
                        ),
                    );
                    return None;
                }
            }
            self.module
                .own_types
                .get(name)
                .cloned()
                .or_else(|| self.module.imported_types.get(name).cloned())
                .or_else(|| self.world.prelude_type(name))
        } else if head.len() == 2 {
            let ns_name = &head[0];
            let type_name = &head[1];
            let Some(ns) = self.visible_namespace(ns_name) else {
                if let Some(shadow) = self.value_binding_shadow(ns_name) {
                    let shadows_import = self
                        .module
                        .globals
                        .get(ns_name)
                        .is_some_and(|b| b.kind == GlobalKind::ImportNamespace);
                    if shadows_import {
                        self.error_at(
                            site,
                            format!(
                                "variant pattern head '{}' is shadowed by a {} binding, not a module namespace",
                                ns_name, shadow
                            ),
                        );
                        return None;
                    }
                }
                self.error_at(site, format!("unknown type namespace '{}'", ns_name));
                return None;
            };
            if let Some(interface) = self.world.interface(ns.namespace_id) {
                if interface.boundary_any {
                    self.error_at(
                        site,
                        format!("module '{}' is an untyped dynamic plugin boundary and has no enum '{}'", ns.display, type_name),
                    );
                    return None;
                }
                if let Some(t) = interface.types.get(type_name).cloned() {
                    Some(t)
                } else if type_name.starts_with('_') {
                    self.error_at(site, format!("name '{}' in module '{}' is private", type_name, ns.display));
                    None
                } else {
                    self.error_at(site, format!("module '{}' has no exported name '{}'", ns.display, type_name));
                    None
                }
            } else {
                self.error_at(site, format!("module '{}' has no exported name '{}'", ns.display, type_name));
                None
            }
        } else {
            self.error_at(site, format!("unknown enum type '{}'", head.join(".")));
            None
        };
        let Some(export) = export else {
            if head.len() == 1 && !self.module.own_types.contains_key(&head[0]) && !self.module.imported_types.contains_key(&head[0]) && self.world.prelude_type(&head[0]).is_none() {
                self.error_at(site, format!("unknown enum type '{}'", head[0]));
            }
            return None;
        };
        match export {
            TypeExport::Enum(id, name) => {
                let Some(decl) = self.world.enum_decl(id).cloned() else {
                    self.error_at(site, format!("unknown enum type '{}'", name));
                    return None;
                };
                Some((id, name, decl))
            }
            TypeExport::Record(_, name) => {
                self.error_at(site, format!("record '{}' cannot be used in a variant pattern", name));
                None
            }
            TypeExport::Host { name, .. } => {
                self.error_at(site, format!("host type '{}' cannot be used in a variant pattern", name));
                None
            }
        }
    }
}

fn target_has_any(ty: &Ty) -> bool {
    match ty {
        Ty::Any => true,
        Ty::List(t)
        | Ty::Task(t)
        | Ty::Channel(t)
        | Ty::Cell(t)
        | Ty::Iterator(t)
        | Ty::Optional(t) => target_has_any(t) || matches!(**t, Ty::Any),
        Ty::Map(k, v) => target_has_any(k) || target_has_any(v) || matches!(**k, Ty::Any) || matches!(**v, Ty::Any),
        Ty::Record(_, _, args) | Ty::Enum(_, _, args) => args.iter().any(target_has_any),
        _ => false,
    }
}

fn same_container_outer(a: &Ty, b: &Ty) -> Option<bool> {
    let s = match (a, b) {
        (Ty::List(_), Ty::List(_)) => true,
        (Ty::Map(_, _), Ty::Map(_, _)) => true,
        (Ty::Task(_), Ty::Task(_)) => true,
        (Ty::Channel(_), Ty::Channel(_)) => true,
        (Ty::Cell(_), Ty::Cell(_)) => true,
        (Ty::Iterator(_), Ty::Iterator(_)) => true,
        (Ty::Optional(_), Ty::Optional(_)) => true,
        _ => false,
    };
    Some(s)
}

fn args_compatible_boundary(a: &Ty, b: &Ty) -> Option<bool> {
    match (a, b) {
        (Ty::List(x), Ty::List(y)) => Some(matches!(**y, Ty::Any) || x == y),
        (Ty::Map(k1, v1), Ty::Map(k2, v2)) => Some(
            (matches!(**k2, Ty::Any) || k1 == k2) && (matches!(**v2, Ty::Any) || v1 == v2),
        ),
        (Ty::Task(x), Ty::Task(y))
        | (Ty::Channel(x), Ty::Channel(y))
        | (Ty::Cell(x), Ty::Cell(y))
        | (Ty::Iterator(x), Ty::Iterator(y))
        | (Ty::Optional(x), Ty::Optional(y)) => Some(matches!(**y, Ty::Any) || x == y),
        _ => Some(false),
    }
}
