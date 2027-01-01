use super::{Checker, GlobalKind, Site};
use crate::diag::TypeDiagnostic;
use crate::solve::{assign, Solver, UnifyError, VarOrigin};
use crate::ty::{
    BuiltinKind, FuncType, GenericFnInfo, OverloadCandidate, OverloadFn,
    SpecialFn, Ty,
};
use levitas_syntax::ast::{CallArg, Expr, ExprKind};
use std::collections::HashSet;

/// Missing variadic placeholders are enumerated up to this many entries in a
/// diagnostic; larger declared minimums summarize the remainder so metadata
/// cannot force unbounded message construction.
const MAX_ENUMERATED_VARIADIC_MISSING: usize = 8;

impl<'w> Checker<'w> {
    pub(crate) fn check_call_expr(
        &mut self,
        callee: &Expr,
        args: &[CallArg],
        line: usize,
        expected: Option<&Ty>,
    ) -> Ty {
        let never_before = self.never_results;
        let result = self.check_call_expr_inner(callee, args, line, expected);
        if self.never_results > never_before {
            Ty::Never
        } else {
            result
        }
    }

    fn check_call_expr_inner(
        &mut self,
        callee: &Expr,
        args: &[CallArg],
        line: usize,
        expected: Option<&Ty>,
    ) -> Ty {
        let _site = Site::line(line);
        if let ExprKind::Get(base, method) = &callee.kind {
            let recv_ty_raw = self.check_expr(base, None);
            let recv = self.resolve(&recv_ty_raw);
            if let Ty::Module { id, name, boundary } = recv {
                return self.check_namespace_attr_call(
                    id, &name, boundary, method, args, line, expected,
                );
            }
            return self.check_method_call(base, recv_ty_raw, method, args, line, expected);
        }
        let callee_ty = self.check_expr(callee, None);
        let label = callable_label(callee);
        self.check_call_value(&callee_ty, args, line, expected, label.as_deref())
    }

    pub(crate) fn visible_namespace(&self, name: &str) -> Option<super::NamespaceImport> {
        if let Some(func) = self.funcs.last() {
            if func.locals.contains_key(name) {
                return None;
            }
            for frame in &func.captures {
                if frame.bindings.contains_key(name) {
                    return None;
                }
            }
        }
        match self.module.globals.get(name) {
            Some(binding) if binding.kind == GlobalKind::ImportNamespace => {
                self.module.namespaces.get(name).cloned()
            }
            _ => None,
        }
    }

    fn check_namespace_attr_call(
        &mut self,
        namespace_id: u32,
        display: &str,
        boundary: bool,
        method: &str,
        args: &[CallArg],
        line: usize,
        expected: Option<&Ty>,
    ) -> Ty {
        let site = Site::line(line);
        let Some(interface) = self.world.interface(namespace_id).cloned() else {
            self.error_at(site, format!("module '{}' has no exported name '{}'", display, method));
            return Ty::Never;
        };
        if interface.boundary_any || boundary {
            if method == "copy" {
                if !args.is_empty() {
                    self.error_at(site, format!("copy() expects 0 argument(s), got {}", args.len()));
                    for arg in args {
                        self.check_expr(&arg.expr, None);
                    }
                    return Ty::Never;
                }
                return Ty::Module {
                    id: namespace_id,
                    name: display.to_string(),
                    boundary: true,
                };
            }
            self.error_at(
                site,
                "cannot call a value of type any from an untyped plugin boundary; narrow it or supply typed declarations",
            );
            for arg in args {
                self.check_expr(&arg.expr, None);
            }
            return Ty::Never;
        }
        if let Some(ty) = interface.exports.get(method).cloned() {
            return self.check_call_value(&ty, args, line, expected, Some(method));
        }
        if method == "copy" {
            if !args.is_empty() {
                self.error_at(site, format!("copy() expects 0 argument(s), got {}", args.len()));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                return Ty::Never;
            }
            return Ty::Module {
                id: namespace_id,
                name: display.to_string(),
                boundary: false,
            };
        }
        if method.starts_with('_') {
            self.error_at(site, format!("name '{}' in module '{}' is private", method, display));
        } else if interface.types.contains_key(method) {
            self.error_at(
                site,
                format!("'{}' in module '{}' is a type, not a callable value", method, display),
            );
        } else {
            self.error_at(site, format!("module '{}' has no exported name '{}'", display, method));
        }
        for arg in args {
            self.check_expr(&arg.expr, None);
        }
        Ty::Never
    }

    pub(crate) fn check_call_value(
        &mut self,
        callee_ty: &Ty,
        args: &[CallArg],
        line: usize,
        expected: Option<&Ty>,
        label: Option<&str>,
    ) -> Ty {
        let site = Site::line(line);
        let ty = self.resolve(callee_ty);
        match &ty {
            Ty::Function(sig) => self.call_function_sig(sig, args, line, label),
            Ty::GenericFn(g) => {
                if let Some(special) = g.special {
                    return self.check_special_call(special, g, args, line, expected, label);
                }
                let (sig, _) = self.instantiate_func_type(&g.type_params, &g.sig, site, &g.name);
                self.call_function_sig(&sig, args, line, label.or(Some(&g.name)))
            }
            Ty::Overload(o) => {
                if let Some(SpecialFn::Builtin(kind)) = o.special {
                    return self.check_builtin_call(kind, o, args, line, expected);
                }
                self.resolve_overload_call(o, args, line, expected, label)
            }
            Ty::Never => {
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
            Ty::Any => {
                self.reject_any(&ty, site, Some("callable function"));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
            Ty::Var(_) => {
                self.error_at(site, "cannot call value of an unresolved type; add a type annotation");
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
            other => {
                self.error_at(site, format!("cannot call value of type {}", other));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
        }
    }

    fn call_function_sig(
        &mut self,
        sig: &FuncType,
        args: &[CallArg],
        line: usize,
        label: Option<&str>,
    ) -> Ty {
        let site = Site::line(line);
        let display = sig
            .name
            .as_deref()
            .or(label)
            .unwrap_or("<function>");
        let has_kw = args.iter().any(|a| a.keyword.is_some());
        if has_kw && !sig.allow_keywords {
            let path = self.path_string();
            let mut d = TypeDiagnostic::error(
                path,
                site.line,
                site.col,
                site.span,
                format!("{}() does not accept keyword arguments", display),
            );
            d.notes.push("this callable is positional-only".to_string());
            self.diagnostics.push(d);
            for arg in args {
                self.check_expr(&arg.expr, None);
            }
            return self.call_result_type(sig);
        }
        let mut bound = vec![false; sig.params.len()];
        let mut pos_idx = 0usize;
        let mut extra_variadic = 0usize;
        let mut too_many_positional: Option<usize> = None;
        let mut kw_seen: HashSet<String> = HashSet::new();
        for arg in args {
            if let Some(kw) = &arg.keyword {
                if !sig.allow_keywords {
                    self.check_expr(&arg.expr, None);
                    continue;
                }
                if !kw_seen.insert(kw.clone()) {
                    self.error_at(
                        Site::line(arg.expr.line),
                        format!("{}() got multiple values for argument '{}'", display, kw),
                    );
                    self.check_expr(&arg.expr, None);
                    continue;
                }
                let target = sig
                    .params
                    .iter()
                    .position(|p| p.name.as_deref() == Some(kw.as_str()));
                match target {
                    Some(idx) => {
                        if bound[idx] {
                            self.error_at(
                                Site::line(arg.expr.line),
                                format!("{}() got multiple values for argument '{}'", display, kw),
                            );
                            self.check_expr(&arg.expr, None);
                        } else {
                            let expected = sig.params[idx].ty.clone();
                            self.check_call_arg(arg, &expected);
                            bound[idx] = true;
                        }
                    }
                    None => {
                        self.error_at(
                            Site::line(arg.expr.line),
                            format!("{}() got an unexpected keyword argument '{}'", display, kw),
                        );
                        self.check_expr(&arg.expr, None);
                    }
                }
            } else {
                if pos_idx < sig.params.len() {
                    let expected = sig.params[pos_idx].ty.clone();
                    self.check_call_arg(arg, &expected);
                    bound[pos_idx] = true;
                } else if let Some(rest) = &sig.variadic {
                    let expected = rest.ty.clone();
                    if display == "stderr" {
                        self.check_call_arg_strict(arg, &expected);
                    } else {
                        self.check_call_arg(arg, &expected);
                    }
                    extra_variadic += 1;
                } else {
                    let n = args.iter().filter(|a| a.keyword.is_none()).count();
                    too_many_positional = Some(n);
                    self.check_expr(&arg.expr, None);
                }
                pos_idx += 1;
            }
        }
        if let Some(n) = too_many_positional {
            let path = self.path_string();
            let mut d = TypeDiagnostic::error(
                path,
                site.line,
                site.col,
                site.span,
                format!(
                    "function '{}' expects at most {} argument(s), got {}",
                    display,
                    sig.params.len(),
                    n
                ),
            );
            d.notes.push(format!("expected arity: {}", sig.params.len()));
            d.notes.push(format!("found arguments: {}", n));
            self.diagnostics.push(d);
        }
        let mut missing: Vec<String> = Vec::new();
        for (idx, p) in sig.params.iter().enumerate() {
            if !bound[idx] && !p.optional {
                missing.push(p.name.clone().unwrap_or_else(|| format!("#{}", idx + 1)));
            }
        }
        let mut extra_variadic_missing = 0usize;
        if let Some(rest) = &sig.variadic {
            if extra_variadic < rest.min {
                let need = rest.min - extra_variadic;
                let shown = need.min(MAX_ENUMERATED_VARIADIC_MISSING);
                for i in 0..shown {
                    missing.push(format!("...{}", i + 1));
                }
                extra_variadic_missing = need - shown;
            }
        }
        if !missing.is_empty() {
            let path = self.path_string();
            let suffix = if extra_variadic_missing > 0 {
                format!(" (and {} more variadic argument(s))", extra_variadic_missing)
            } else {
                String::new()
            };
            let mut d = TypeDiagnostic::error(
                path,
                site.line,
                site.col,
                site.span,
                format!(
                    "function '{}' missing required argument(s): {}{}",
                    display,
                    missing
                        .iter()
                        .map(|m| format!("'{}'", m))
                        .collect::<Vec<_>>()
                        .join(", "),
                    suffix
                ),
            );
            d.notes.push(format!("missing: {}{}", missing.join(", "), suffix));
            self.diagnostics.push(d);
        }
        self.call_result_type(sig)
    }

    pub(crate) fn check_call_arg(&mut self, arg: &CallArg, expected: &Ty) {
        let exp_resolved = self.resolve(expected);
        let allow_any = matches!(exp_resolved, Ty::Any);
        self.check_call_arg_inner(arg, expected, allow_any);
    }

    pub(crate) fn check_call_arg_strict(&mut self, arg: &CallArg, expected: &Ty) {
        self.check_call_arg_inner(arg, expected, false);
    }

    fn check_call_arg_inner(&mut self, arg: &CallArg, expected: &Ty, allow_any: bool) {
        let diag_before = self.diagnostics.len();
        let actual = self.check_expr(&arg.expr, Some(expected));
        let actual_resolved = self.resolve(&actual);
        if !allow_any
            && matches!(actual_resolved, Ty::Any)
            && self.diagnostics.len() == diag_before
        {
            let exp_resolved = self.resolve(expected);
            self.reject_any(
                &actual_resolved,
                Site::line(arg.expr.line),
                Some(&exp_resolved.to_string()),
            );
        }
    }

    fn call_result_type(&self, sig: &FuncType) -> Ty {
        if sig.is_async {
            Ty::task(sig.ret.clone())
        } else {
            sig.ret.clone()
        }
    }

    fn check_builtin_call(
        &mut self,
        kind: BuiltinKind,
        overload: &OverloadFn,
        args: &[CallArg],
        line: usize,
        expected: Option<&Ty>,
    ) -> Ty {
        let site = Site::line(line);
        if args.iter().any(|a| a.keyword.is_some()) {
            let path = self.path_string();
            let mut d = TypeDiagnostic::error(
                path,
                site.line,
                site.col,
                site.span,
                format!("{}() does not accept keyword arguments", kind.name()),
            );
            d.notes.push("builtins are positional-only".to_string());
            self.diagnostics.push(d);
            for arg in args {
                self.check_expr(&arg.expr, None);
            }
            return Ty::Never;
        }
        if kind == BuiltinKind::Print {
            for arg in args {
                let t = self.check_expr(&arg.expr, None);
                self.reject_any(&t, Site::line(arg.expr.line), Some("statically known value"));
            }
            return Ty::None;
        }
        self.resolve_overload_call(overload, args, line, expected, Some(kind.name()))
    }

    fn shape_ok(sig: &FuncType, args: &[CallArg]) -> bool {
        let pos_count = args.iter().filter(|a| a.keyword.is_none()).count();
        let max_fixed = sig.params.len();
        if sig.variadic.is_none() && pos_count > max_fixed {
            return false;
        }
        if let Some(rest) = &sig.variadic {
            let extra = pos_count.saturating_sub(max_fixed);
            if extra < rest.min {
                return false;
            }
        }
        let mut bound: Vec<bool> = (0..sig.params.len()).map(|i| i < pos_count).collect();
        let mut kw_seen = HashSet::new();
        for arg in args {
            let Some(kw) = &arg.keyword else { continue };
            if !kw_seen.insert(kw.clone()) {
                return false;
            }
            let Some(idx) = sig.params.iter().position(|p| p.name.as_deref() == Some(kw.as_str())) else {
                return false;
            };
            if bound[idx] {
                return false;
            }
            bound[idx] = true;
        }
        for (idx, p) in sig.params.iter().enumerate() {
            if !bound[idx] && !p.optional {
                return false;
            }
        }
        true
    }

    fn filter_shape_by_literal_kinds(
        &self,
        args: &[CallArg],
        shape: &mut Vec<&OverloadCandidate>,
    ) {
        use levitas_syntax::ast::ExprKind;
        let mut pos_idx = 0usize;
        for arg in args {
            let kind_filter: Option<fn(&Ty) -> bool> = match &arg.expr.kind {
                ExprKind::Map(_) => Some(|t: &Ty| matches!(t, Ty::Map(_, _) | Ty::Any | Ty::Var(_))),
                ExprKind::List(_) => Some(|t: &Ty| matches!(t, Ty::List(_) | Ty::Any | Ty::Var(_))),
                ExprKind::Function { .. } => Some(|t: &Ty| matches!(t, Ty::Function(_) | Ty::GenericFn(_) | Ty::Overload(_) | Ty::Any | Ty::Var(_))),
                _ => None,
            };
            if let Some(pred) = kind_filter {
                let mut kept: Vec<&OverloadCandidate> = Vec::new();
                for cand in shape.iter() {
                    let param_ty = if let Some(kw) = &arg.keyword {
                        cand.sig
                            .params
                            .iter()
                            .find(|p| p.name.as_deref() == Some(kw.as_str()))
                            .map(|p| p.ty.clone())
                    } else if pos_idx < cand.sig.params.len() {
                        Some(cand.sig.params[pos_idx].ty.clone())
                    } else {
                        cand.sig.variadic.as_ref().map(|r| r.ty.clone())
                    };
                    if let Some(t) = param_ty {
                        if pred(&t) {
                            kept.push(*cand);
                        }
                    }
                }
                if !kept.is_empty() {
                    *shape = kept;
                }
            }
            if arg.keyword.is_none() {
                pos_idx += 1;
            }
            if shape.len() == 1 {
                return;
            }
        }
    }

    fn filter_shape_by_resolved_args<'a>(
        &self,
        shape: &[&'a OverloadCandidate],
        args: &[CallArg],
        resolved_arg_tys: &[Ty],
        site: Site,
    ) -> Vec<&'a OverloadCandidate> {
        if resolved_arg_tys.iter().any(ty_contains_solver_var) {
            return shape.to_vec();
        }
        let mut kept: Vec<&OverloadCandidate> = Vec::new();
        for cand in shape {
            let mut scratch = Solver::default();
            let sig = instantiate_candidate_in_solver_raw(
                self.checking_module_id,
                &self.module.path,
                cand,
                &mut scratch,
                site,
            );
            let mut ok = true;
            let mut pos_idx = 0usize;
            for (ai, arg) in args.iter().enumerate() {
                let target = if let Some(kw) = &arg.keyword {
                    sig.params
                        .iter()
                        .find(|p| p.name.as_deref() == Some(kw.as_str()))
                        .map(|p| p.ty.clone())
                } else if pos_idx < sig.params.len() {
                    Some(sig.params[pos_idx].ty.clone())
                } else {
                    sig.variadic.as_ref().map(|r| r.ty.clone())
                };
                if arg.keyword.is_none() {
                    pos_idx += 1;
                }
                let Some(target) = target else {
                    ok = false;
                    break;
                };
                if assign(&resolved_arg_tys[ai], &target, &mut scratch, self.world).is_err() {
                    ok = false;
                    break;
                }
            }
            if ok {
                kept.push(*cand);
            }
        }
        if kept.is_empty() {
            shape.to_vec()
        } else {
            kept
        }
    }

    fn resolve_overload_call(
        &mut self,
        overload: &OverloadFn,
        args: &[CallArg],
        line: usize,
        expected: Option<&Ty>,
        label: Option<&str>,
    ) -> Ty {
        let site = Site::line(line);
        let name = label.unwrap_or(&overload.name);
        let has_kw = args.iter().any(|a| a.keyword.is_some());
        if has_kw && !overload.candidates.iter().any(|c| c.sig.allow_keywords) {
            for arg in args {
                self.check_expr(&arg.expr, None);
            }
            self.error_at(site, format!("{}() does not accept keyword arguments", name));
            return Ty::Never;
        }
        let mut shape: Vec<&OverloadCandidate> = overload
            .candidates
            .iter()
            .filter(|c| Self::shape_ok(&c.sig, args))
            .collect();
        if shape.len() > 1 {
            self.filter_shape_by_literal_kinds(args, &mut shape);
        }
        if shape.is_empty() {
            // Re-run the closest/first candidate's normal call checking to
            // produce detailed arity/keyword diagnostics.
            if let Some(first) = overload.candidates.first() {
                let (sig, _) = self.instantiate_func_type(&first.type_params, &first.sig, site, name);
                return self.call_function_sig(&sig, args, line, Some(name));
            }
            self.error_at(site, format!("cannot call overloaded function {}", name));
            return Ty::Never;
        }
        if shape.len() == 1 {
            let cand = shape[0];
            let (sig, _) = self.instantiate_func_type(&cand.type_params, &cand.sig, site, name);
            return self.call_function_sig(&sig, args, line, Some(name));
        }
        // Multiple shape-compatible overloads: evaluate arguments once
        // without expected context, then match against candidate signatures.
        let mut arg_tys: Vec<Ty> = Vec::with_capacity(args.len());
        for arg in args {
            arg_tys.push(self.check_expr(&arg.expr, None));
        }
        let expected_res = expected.map(|e| self.resolve(e));
        let resolved_arg_tys: Vec<Ty> = arg_tys.iter().map(|t| self.resolve(t)).collect();
        let filtered = self.filter_shape_by_resolved_args(&shape, args, &resolved_arg_tys, site);
        if !filtered.is_empty() {
            shape = filtered;
        }
        if shape.len() == 1 && expected_res.is_none() {
            let cand = shape[0];
            return self.commit_overload(cand, args, &arg_tys, site, name);
        }
        let mut compatible: Vec<(usize, Ty)> = Vec::new();
        for (ci, cand) in shape.iter().enumerate() {
            let cp = self.solver.checkpoint();
            let sig = instantiate_candidate_in_solver_raw(
                self.checking_module_id,
                &self.module.path,
                cand,
                &mut self.solver,
                site,
            );
            let mut ok = true;
            let mut pos_idx = 0usize;
            for (ai, arg) in args.iter().enumerate() {
                let actual = resolved_arg_tys[ai].clone();
                let target = if let Some(kw) = &arg.keyword {
                    sig.params
                        .iter()
                        .find(|p| p.name.as_deref() == Some(kw.as_str()))
                        .map(|p| p.ty.clone())
                } else if pos_idx < sig.params.len() {
                    Some(sig.params[pos_idx].ty.clone())
                } else {
                    sig.variadic.as_ref().map(|r| r.ty.clone())
                };
                if arg.keyword.is_none() {
                    pos_idx += 1;
                }
                let Some(target) = target else {
                    ok = false;
                    break;
                };
                if assign(&actual, &target, &mut self.solver, self.world).is_err() {
                    ok = false;
                    break;
                }
            }
            let mut result_for_commit = None;
            if ok {
                let result = if sig.is_async { Ty::task(sig.ret.clone()) } else { sig.ret.clone() };
                if let Some(exp) = &expected_res {
                    if assign(&result, exp, &mut self.solver, self.world).is_err() {
                        ok = false;
                    }
                }
                if ok {
                    result_for_commit = Some(result);
                }
            }
            self.solver.rollback(cp);
            if let Some(result) = result_for_commit {
                compatible.push((ci, self.resolve(&result)));
            }
        }
        if compatible.len() == 1 {
            let (ci, _) = compatible[0];
            let cand = shape[ci];
            return self.commit_overload(cand, args, &arg_tys, site, name);
        }
        if compatible.len() > 1 {
            let first_ty = compatible[0].1.clone();
            let all_same = compatible.iter().all(|(_, t)| *t == first_ty);
            if all_same {
                // Prefer the candidate with the fewest declared parameters.
                let ci = compatible
                    .iter()
                    .min_by_key(|(ci, _)| shape[*ci].sig.params.len())
                    .map(|(ci, _)| *ci)
                    .unwrap_or(compatible[0].0);
                let cand = shape[ci];
                return self.commit_overload(cand, args, &arg_tys, site, name);
            }
            let path = self.path_string();
            let mut d = TypeDiagnostic::error(
                path,
                site.line,
                site.col,
                site.span,
                format!("ambiguous call to overloaded function '{}': arguments match multiple signatures", name),
            );
            for (ci, t) in &compatible {
                let cand = shape[*ci];
                d.notes.push(format!("candidate returns {}", t));
                d.notes.push(format!("candidate signature: {}", Ty::Function(std::rc::Rc::new(cand.sig.clone()))));
            }
            self.diagnostics.push(d);
            return first_ty;
        }
        // No compatible overload: report per-argument expected/found notes
        // against each shape-compatible candidate.
        let mut emitted = false;
        for cand in &shape {
            let cp = self.solver.checkpoint();
            let sig = instantiate_candidate_in_solver_raw(
                self.checking_module_id,
                &self.module.path,
                cand,
                &mut self.solver,
                site,
            );
            let mut pos_idx = 0usize;
            let mut failures: Vec<(usize, UnifyError, Ty)> = Vec::new();
            for (ai, arg) in args.iter().enumerate() {
                let actual = resolved_arg_tys[ai].clone();
                let target = if let Some(kw) = &arg.keyword {
                    sig.params
                        .iter()
                        .find(|p| p.name.as_deref() == Some(kw.as_str()))
                        .map(|p| p.ty.clone())
                } else if pos_idx < sig.params.len() {
                    Some(sig.params[pos_idx].ty.clone())
                } else {
                    sig.variadic.as_ref().map(|r| r.ty.clone())
                };
                if arg.keyword.is_none() {
                    pos_idx += 1;
                }
                let Some(target) = target else { continue };
                if let Err(err) = assign(&actual, &target, &mut self.solver, self.world) {
                    failures.push((ai, err, target.clone()));
                }
            }
            self.solver.rollback(cp);
            for (ai, err, target) in failures {
                let arg = &args[ai];
                let site_arg = Site::line(arg.expr.line);
                let actual = resolved_arg_tys[ai].clone();
                match err {
                    UnifyError::Constraint(bad, c) => {
                        self.emit_type_error(site_arg, UnifyError::Constraint(bad, c));
                    }
                    _ => {
                        let path = self.path_string();
                        let d = TypeDiagnostic::error(
                            path,
                            site_arg.line,
                            site_arg.col,
                            site_arg.span,
                            format!(
                                "no overload of '{}' matches argument: expected {}, found {}",
                                name, target, actual
                            ),
                        )
                        .with_type_notes(&target.to_string(), &actual.to_string());
                        self.diagnostics.push(d);
                    }
                }
                emitted = true;
            }
        }
        if !emitted {
            self.error_at(site, format!("no overload of '{}' matches these arguments", name));
        }
        Ty::Never
    }

    fn commit_overload(
        &mut self,
        cand: &OverloadCandidate,
        args: &[CallArg],
        arg_tys: &[Ty],
        site: Site,
        name: &str,
    ) -> Ty {
        let (sig, _) = self.instantiate_func_type(&cand.type_params, &cand.sig, site, name);
        let mut pos_idx = 0usize;
        for (ai, arg) in args.iter().enumerate() {
            let actual = arg_tys[ai].clone();
            let target = if let Some(kw) = &arg.keyword {
                sig.params
                    .iter()
                    .find(|p| p.name.as_deref() == Some(kw.as_str()))
                    .map(|p| p.ty.clone())
            } else if pos_idx < sig.params.len() {
                Some(sig.params[pos_idx].ty.clone())
            } else {
                sig.variadic.as_ref().map(|r| r.ty.clone())
            };
            if !arg.keyword.is_some() {
                pos_idx += 1;
            }
            if let Some(target) = target {
                let arg_site = Site::line(arg.expr.line);
                if let Err(err) = assign(&actual, &target, &mut self.solver, self.world) {
                    self.emit_type_error(arg_site, err);
                }
            }
        }
        self.call_result_type(&sig)
    }

    fn check_special_call(
        &mut self,
        special: SpecialFn,
        g: &GenericFnInfo,
        args: &[CallArg],
        line: usize,
        expected: Option<&Ty>,
        label: Option<&str>,
    ) -> Ty {
        let site = Site::line(line);
        let name = label.unwrap_or(&g.name);
        let expected_task_inner: Option<Ty> = expected.and_then(|e| match self.resolve(e) {
            Ty::Task(inner) => Some(self.resolve(&inner)),
            _ => None,
        });
        if args.iter().any(|a| a.keyword.is_some()) {
            for arg in args {
                self.check_expr(&arg.expr, None);
            }
            self.error_at(site, format!("{}() does not accept keyword arguments", name));
            return Ty::Never;
        }
        if args.is_empty() {
            self.error_at(site, format!("{}() requires a callable argument", name));
            return Ty::Never;
        }
        let first_expr = strip_parens_expr(&args[0].expr);
        let first_ty = if let ExprKind::Function {
            name,
            type_params,
            params,
            return_type,
            body,
            is_async,
        } = &first_expr.kind
        {
            self.check_function_literal(
                name.as_deref(),
                type_params,
                params,
                return_type.as_deref(),
                body,
                *is_async,
                first_expr.line,
                None,
                expected_task_inner.as_ref(),
            )
        } else {
            self.check_expr(&args[0].expr, None)
        };
        let first = self.resolve(&first_ty);
        if matches!(first, Ty::Never) {
            for arg in args.iter().skip(1) {
                self.check_expr(&arg.expr, None);
            }
            return Ty::Never;
        }
        if self.reject_any(&first, Site::line(args[0].expr.line), Some("callable")) {
            for arg in args.iter().skip(1) {
                self.check_expr(&arg.expr, None);
            }
            return Ty::Never;
        }
        if let Ty::Overload(o) = &first {
            let o = o.clone();
            let result = if let Some(SpecialFn::Builtin(kind)) = o.special {
                self.check_builtin_call(kind, &o, &args[1..], line, None)
            } else {
                self.resolve_overload_call(&o, &args[1..], line, None, Some(&o.name))
            };
            let r = self.resolve(&result);
            if matches!(r, Ty::Task(_)) {
                return r;
            }
            return Ty::task(r);
        }
        let sig: FuncType = match &first {
            Ty::Function(f) => (**f).clone(),
            Ty::GenericFn(inner) => {
                if inner.special.is_some() {
                    self.error_at(
                        site,
                        format!("{}() requires a concrete callable; '{}' has a compiler-known special signature", name, inner.name),
                    );
                    return Ty::Never;
                }
                let (sig, _) = self.instantiate_func_type(&inner.type_params, &inner.sig, site, &inner.name);
                sig
            }
            Ty::Overload(o) => {
                // Try to resolve an overloaded callable value from its first
                // remaining argument types; ambiguous overloads are rejected.
                if let Some(SpecialFn::Builtin(kind)) = o.special {
                    self.error_at(
                        site,
                        format!("{}() requires a concrete callable; builtin '{}' is overloaded", name, kind.name()),
                    );
                    for arg in args.iter().skip(1) {
                        self.check_expr(&arg.expr, None);
                    }
                    return Ty::Never;
                }
                self.error_at(
                    site,
                    format!("{}() requires a concrete callable; '{}' is overloaded", name, o.name),
                );
                for arg in args.iter().skip(1) {
                    self.check_expr(&arg.expr, None);
                }
                return Ty::Never;
            }
            other => {
                let kind_name = match special {
                    SpecialFn::TaskScope => "std.task.scope",
                    SpecialFn::TaskShield => "std.task.shield",
                    SpecialFn::IsolateSpawn => "std.isolate.spawn",
                    _ => name,
                };
                self.error_at(
                    site,
                    format!("{}() first argument must be callable, got {}", kind_name, other),
                );
                for arg in args.iter().skip(1) {
                    self.check_expr(&arg.expr, None);
                }
                return Ty::Never;
            }
        };
        let remaining = &args[1..];
        let mut pos_idx = 0usize;
        let mut provided = 0usize;
        for arg in remaining {
            if pos_idx < sig.params.len() {
                let expected = sig.params[pos_idx].ty.clone();
                self.check_call_arg(arg, &expected);
            } else if let Some(rest) = &sig.variadic {
                let expected = rest.ty.clone();
                self.check_call_arg(arg, &expected);
            } else {
                self.error_at(
                    Site::line(arg.expr.line),
                    format!(
                        "{}() callable expects at most {} argument(s), got {}",
                        name,
                        sig.params.len(),
                        remaining.len()
                    ),
                );
                self.check_expr(&arg.expr, None);
            }
            pos_idx += 1;
            provided += 1;
        }
        let required = sig.params.iter().filter(|p| !p.optional).count();
        if provided < required {
            let missing: Vec<String> = sig
                .params
                .iter()
                .skip(provided)
                .filter(|p| !p.optional)
                .map(|p| p.name.clone().unwrap_or_else(|| "?".to_string()))
                .collect();
            self.error_at(
                site,
                format!(
                    "{}() callable is missing required argument(s): {}",
                    name,
                    missing
                        .iter()
                        .map(|m| format!("'{}'", m))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
        let ret = self.resolve(&sig.ret);
        match special {
            SpecialFn::TaskScope | SpecialFn::TaskShield | SpecialFn::IsolateSpawn => {
                if sig.is_async {
                    Ty::task(ret)
                } else if matches!(ret, Ty::Task(_)) {
                    ret
                } else {
                    Ty::task(ret)
                }
            }
            SpecialFn::Builtin(_) => Ty::task(ret),
        }
    }
}

fn instantiate_candidate_in_solver_raw(
    checking_module_id: usize,
    module_path: &Option<String>,
    cand: &OverloadCandidate,
    solver: &mut Solver,
    site: Site,
) -> FuncType {
    let mut map = std::collections::HashMap::new();
    for p in &cand.type_params {
        let id = solver.vars.len() as u32;
        solver.vars.push(crate::solve::VarInfo {
            binding: None,
            constraints: p.constraints,
            origin: VarOrigin {
                module_id: checking_module_id,
                path: module_path.clone(),
                line: site.line,
                col: site.col,
                span: site.span,
                message: String::new(),
            },
            reported: true,
            bottom_only: false,
        });
        map.insert(p.id, Ty::Var(id));
    }
    let mut sig = cand.sig.clone();
    for p in &mut sig.params {
        p.ty = crate::world::subst(&p.ty, &map);
    }
    if let Some(r) = &mut sig.variadic {
        r.ty = crate::world::subst(&r.ty, &map);
    }
    sig.ret = crate::world::subst(&sig.ret, &map);
    sig
}

fn ty_contains_solver_var(ty: &Ty) -> bool {
    match ty {
        Ty::Var(_) => true,
        Ty::List(t)
        | Ty::Task(t)
        | Ty::Channel(t)
        | Ty::Cell(t)
        | Ty::Iterator(t)
        | Ty::Optional(t) => ty_contains_solver_var(t),
        Ty::Map(k, v) => ty_contains_solver_var(k) || ty_contains_solver_var(v),
        Ty::Record(_, _, args) | Ty::Enum(_, _, args) => args.iter().any(ty_contains_solver_var),
        Ty::Function(sig) => sig_contains_solver_var(sig),
        Ty::GenericFn(info) => sig_contains_solver_var(&info.sig),
        Ty::Overload(info) => info.candidates.iter().any(|c| sig_contains_solver_var(&c.sig)),
        Ty::None
        | Ty::Bool
        | Ty::Int
        | Ty::Float
        | Ty::String
        | Ty::Bytes
        | Ty::Error
        | Ty::Never
        | Ty::Any
        | Ty::Host(_)
        | Ty::GenericParam { .. }
        | Ty::Module { .. } => false,
    }
}

fn sig_contains_solver_var(sig: &FuncType) -> bool {
    sig.params.iter().any(|p| ty_contains_solver_var(&p.ty))
        || sig
            .variadic
            .as_ref()
            .is_some_and(|rest| ty_contains_solver_var(&rest.ty))
        || ty_contains_solver_var(&sig.ret)
}

fn strip_parens_expr(mut expr: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &expr.kind {
        expr = inner;
    }
    expr
}

fn callable_label(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Var(name) => Some(name.clone()),
        ExprKind::Get(_, name) => Some(name.clone()),
        ExprKind::Paren(inner) => callable_label(inner),
        _ => None,
    }
}
