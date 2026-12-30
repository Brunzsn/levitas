use super::interface::PendingFn;
use super::{
    CaptureFrame, Checker, FlowState, FunctionState, LocalInfo, Site,
};
use crate::bindings::{collect_expr_var_refs, collect_function_locals, collect_stmt_var_refs};
use crate::solve::{UnifyError, VarOrigin};
use crate::ty::{
    Constraints, FuncType, GenericFnInfo, ParamSig, TypeParamDef, Ty,
};
use levitas_syntax::ast::{Expr, Param, Stmt, Type as AstType, TypeParam};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

impl<'w> Checker<'w> {
    pub(crate) fn check_pending_function(&mut self, p: &PendingFn) {
        let never_saved = self.never_results;
        let locals = collect_function_locals(Some(&p.name), &p.params, &p.body);
        let mut local_map: HashMap<String, LocalInfo> = HashMap::new();
        for name in locals {
            if let Some(idx) = p.params.iter().position(|x| x.name == name) {
                local_map.insert(
                    name,
                    LocalInfo {
                        ty: p.param_tys[idx].clone(),
                        annotated: p.params[idx].ty.is_some(),
                        line: p.params[idx].line,
                        is_param: true,
                    },
                );
            } else if name == p.name {
                local_map.insert(
                    name,
                    LocalInfo {
                        ty: p.function_ty.clone(),
                        annotated: true,
                        line: p.line,
                        is_param: true,
                    },
                );
            } else {
                let site = Site::line(p.line);
                let var = self.fresh_var(
                    Constraints::NONE,
                    format!(
                        "cannot infer type of local variable '{}' in function '{}'; add a type annotation",
                        name, p.name
                    ),
                    site,
                );
                local_map.insert(
                    name,
                    LocalInfo { ty: var, annotated: false, line: p.line, is_param: false },
                );
            }
        }
        // Parameter default expressions are checked in the function frame
        // with earlier parameters already bound and later parameters/locals
        // still unassigned (SPEC §6.3/§6.4).
        self.module.type_scopes.push(p.type_param_map.clone());
        let mut def_scope = HashMap::new();
        for d in &p.type_param_defs {
            def_scope.insert(d.name.clone(), d.clone());
        }
        self.module.type_param_scopes.push(def_scope);
        let defaults = p.params.iter().enumerate().map(|(i, prm)| (i, prm.default.clone())).collect::<Vec<_>>();
        let mut state = FunctionState {
            name: Some(p.name.clone()),
            return_ty: p.ret_ty.clone(),
            return_inferred: !p.ret_annotated,
            return_var_id: match p.ret_ty {
                Ty::Var(id) => Some(id),
                _ => None,
            },
            is_async: p.is_async,
            locals: local_map,
            captures: Vec::new(),
            flow: FlowState::new(),
            loop_depth: 0,
            has_return: false,
            loop_breaks: Vec::new(),
            completion_frames: Vec::new(),
            allow_await: p.is_async,
            signature_annotated: p.all_params_annotated && p.ret_annotated,
            generic_params: p.type_param_map.clone(),
        };
        let self_assigned = |state: &mut FunctionState| {
            state.flow.assigned.insert(p.name.clone());
        };
        let _ = self_assigned;
        // Check defaults before installing the body flow.
        for (i, default) in defaults {
            if let Some(expr) = default {
                let mut dflow = FlowState::new();
                dflow.assigned.insert(p.name.clone());
                for earlier in &p.params[..i] {
                    dflow.assigned.insert(earlier.name.clone());
                }
                state.flow = dflow;
                self.funcs.push(state);
                let param_ty = p.param_tys[i].clone();
                self.check_expr(&expr, Some(&param_ty));
                state = self.funcs.pop().expect("function state");
            }
        }
        let mut flow = FlowState::new();
        flow.assigned.insert(p.name.clone());
        for prm in &p.params {
            flow.assigned.insert(prm.name.clone());
        }
        state.flow = flow;
        self.funcs.push(state);

        self.check_stmts(&p.body);
        self.finish_function_return();

        self.module.type_scopes.pop();
        self.module.type_param_scopes.pop();
        self.funcs.pop();
        self.never_results = never_saved;
    }

    /// Check a function expression / lambda / local function definition.
    pub(crate) fn check_function_literal(
        &mut self,
        name: Option<&str>,
        type_params: &[TypeParam],
        params: &[Param],
        return_type: Option<&AstType>,
        body: &[Stmt],
        is_async: bool,
        line: usize,
        expected: Option<&Ty>,
        context_return: Option<&Ty>,
    ) -> Ty {
        let never_saved = self.never_results;
        let expected_resolved = expected.map(|t| self.resolve(t));
        let expected_fn: Option<FuncType> = match &expected_resolved {
            Some(Ty::Function(sig)) if sig.is_async == is_async => Some((**sig).clone()),
            _ => None,
        };
        let defs = self.push_type_params(type_params, line);
        let type_param_map = self.module.type_scopes.last().cloned().unwrap_or_default();
        let mut param_tys = Vec::new();
        let mut all_annotated = true;
        for (idx, p) in params.iter().enumerate() {
            let pty = match &p.ty {
                Some(t) => self.resolve_type(t, super::types::TypeMode::Annotation),
                None => {
                    all_annotated = false;
                    if let Some(sig) = &expected_fn {
                        if let Some(ep) = sig.params.get(idx) {
                            ep.ty.clone()
                        } else {
                            let site = Site::line(p.line);
                            self.fresh_var(
                                Constraints::NONE,
                                format!(
                                    "cannot infer type of parameter '{}'; add a type annotation",
                                    p.name
                                ),
                                site,
                            )
                        }
                    } else {
                        let site = Site::line(p.line);
                        let subject = match name {
                            Some(n) => format!("parameter '{}' in function '{}'", p.name, n),
                            None => format!("lambda parameter '{}'", p.name),
                        };
                        self.fresh_var(
                            Constraints::NONE,
                            format!("cannot infer type of {}; add a type annotation", subject),
                            site,
                        )
                    }
                }
            };
            param_tys.push(pty);
        }
        let ret_annotated = return_type.is_some();
        let ret_ty = match return_type {
            Some(t) => self.resolve_type(t, super::types::TypeMode::Annotation),
            None => {
                if let Some(sig) = &expected_fn {
                    all_annotated = false;
                    sig.ret.clone()
                } else if let Some(ctx_ret) = context_return {
                    self.resolve(ctx_ret)
                } else {
                    let site = Site::line(line);
                    let subject = match name {
                        Some(n) => format!("return type of function '{}'", n),
                        None => "return type of lambda".to_string(),
                    };
                    self.fresh_var(
                        Constraints::NONE,
                        format!("cannot infer {}; add a type annotation", subject),
                        site,
                    )
                }
            }
        };
        let param_sigs: Vec<ParamSig> = params
            .iter()
            .zip(param_tys.iter())
            .map(|(p, ty)| ParamSig {
                name: Some(p.name.clone()),
                ty: ty.clone(),
                optional: p.default.is_some(),
            })
            .collect();
        let sig = FuncType {
            params: param_sigs,
            ret: ret_ty.clone(),
            is_async,
            variadic: None,
            allow_keywords: true,
            name: name.map(|s| s.to_string()),
        };
        let function_ty = if defs.is_empty() {
            Ty::Function(Rc::new(sig))
        } else {
            let id = self.world.alloc_fn_id();
            Ty::GenericFn(Rc::new(GenericFnInfo {
                id,
                name: name.unwrap_or("<lambda>").to_string(),
                type_params: defs.clone(),
                sig,
                special: None,
            }))
        };

        // Recursive unannotated local/named functions require annotations.
        if let Some(n) = name {
            if !(all_annotated && ret_annotated) {
                let mut refs = HashSet::new();
                for p in params {
                    if let Some(d) = &p.default {
                        collect_expr_var_refs(d, &mut refs);
                    }
                }
                collect_stmt_var_refs(body, &mut refs);
                let locals = collect_function_locals(Some(n), params, body);
                let references_self = refs.iter().any(|r| r == n);
                if references_self {
                    let _ = locals;
                    self.error_at(
                        Site::line(line),
                        format!(
                            "recursive function '{}' requires explicit type annotations for all parameters and return type",
                            n
                        ),
                    );
                }
            }
        }

        let capture_frames = self.make_capture_frames();
        let locals = collect_function_locals(name, params, body);
        let mut local_map: HashMap<String, LocalInfo> = HashMap::new();
        for local in locals {
            if let Some(idx) = params.iter().position(|x| x.name == local) {
                local_map.insert(
                    local,
                    LocalInfo {
                        ty: param_tys[idx].clone(),
                        annotated: params[idx].ty.is_some(),
                        line: params[idx].line,
                        is_param: true,
                    },
                );
            } else if name == Some(local.as_str()) {
                local_map.insert(
                    local,
                    LocalInfo {
                        ty: function_ty.clone(),
                        annotated: true,
                        line,
                        is_param: true,
                    },
                );
            } else {
                let site = Site::line(line);
                let subject = match name {
                    Some(n) => format!("local variable '{}' in function '{}'", local, n),
                    None => format!("local variable '{}' in lambda", local),
                };
                let var = self.fresh_var(
                    Constraints::NONE,
                    format!("cannot infer type of {}; add a type annotation", subject),
                    site,
                );
                local_map.insert(
                    local,
                    LocalInfo { ty: var, annotated: false, line, is_param: false },
                );
            }
        }
        let mut state = FunctionState {
            name: name.map(|s| s.to_string()),
            return_ty: ret_ty.clone(),
            return_inferred: return_type.is_none()
                && expected_fn.is_none()
                && context_return.is_none(),
            return_var_id: match ret_ty {
                Ty::Var(id) => Some(id),
                _ => None,
            },
            is_async,
            locals: local_map,
            captures: capture_frames,
            flow: FlowState::new(),
            loop_depth: 0,
            has_return: false,
            loop_breaks: Vec::new(),
            completion_frames: Vec::new(),
            allow_await: is_async,
            signature_annotated: all_annotated && ret_annotated,
            generic_params: type_param_map.clone(),
        };
        for (i, prm) in params.iter().enumerate() {
            if let Some(expr) = &prm.default {
                let mut dflow = FlowState::new();
                if let Some(n) = name {
                    dflow.assigned.insert(n.to_string());
                }
                for earlier in &params[..i] {
                    dflow.assigned.insert(earlier.name.clone());
                }
                state.flow = dflow;
                self.funcs.push(state);
                let pty = param_tys[i].clone();
                self.check_expr(expr, Some(&pty));
                state = self.funcs.pop().expect("function state");
            }
        }
        let mut flow = FlowState::new();
        if let Some(n) = name {
            flow.assigned.insert(n.to_string());
        }
        for prm in params {
            flow.assigned.insert(prm.name.clone());
        }
        state.flow = flow;
        self.funcs.push(state);
        self.check_stmts(body);
        self.finish_function_return();
        self.module.type_scopes.pop();
        self.module.type_param_scopes.pop();
        self.funcs.pop();
        self.never_results = never_saved;
        let _ = type_param_map;
        function_ty
    }

    pub(crate) fn finish_function_return(&mut self) {
        let Some(f) = self.funcs.last() else { return };
        let reachable = f.flow.reachable;
        let return_ty = f.return_ty.clone();
        let return_inferred = f.return_inferred;
        let return_var_id = f.return_var_id;
        let has_return = f.has_return;
        let fname = f.name.clone();
        let Some(end_line) = self.function_end_line() else { return };
        let site = Site::line(end_line);
        if !reachable {
            if return_inferred && !has_return {
                if let Some(id) = return_var_id {
                    if matches!(self.resolve(&Ty::Var(id)), Ty::Var(_)) {
                        let _ = self.require_assign(&Ty::Never, &return_ty, site);
                    }
                }
            }
            return;
        }
        let resolved = self.resolve(&return_ty);
        match &resolved {
            Ty::None | Ty::Optional(_) | Ty::Any => {}
            Ty::Var(_) => {
                let _ = self.require_assign(&Ty::None, &return_ty, site);
            }
            Ty::Never => {
                if let Some(id) = return_var_id {
                    if return_inferred {
                        let _ = self.rebind_var_checked(id, &Ty::None, site);
                    } else {
                        self.error_at(
                            site,
                            format!(
                                "missing return on a path in function '{}' (expected never)",
                                fname.as_deref().unwrap_or("<function>")
                            ),
                        );
                    }
                } else {
                    self.error_at(
                        site,
                        format!(
                            "missing return on a path in function '{}' (expected never)",
                            fname.as_deref().unwrap_or("<function>")
                        ),
                    );
                }
            }
            _ => {
                if return_inferred {
                    if let Some(id) = return_var_id {
                        let _ = self.rebind_var_checked(
                            id,
                            &Ty::optional(resolved.clone()),
                            site,
                        );
                    } else {
                        let _ = self.require_assign(&Ty::None, &return_ty, site);
                    }
                } else {
                    self.error_at(
                        site,
                        format!(
                            "missing return on a path in function '{}': expected {}",
                            fname.as_deref().unwrap_or("<function>"),
                            resolved
                        ),
                    );
                }
            }
        }
    }

    fn check_assign_silent(&mut self, actual: &Ty, expected: &Ty) -> bool {
        crate::solve::assign(actual, expected, &mut self.solver, self.world).is_ok()
    }

    fn function_end_line(&self) -> Option<usize> {
        // Use the latest known line in the function state; approximate end
        // with the function's line if no better source line is tracked.
        self.funcs.last().map(|f| {
            f.locals
                .values()
                .map(|l| l.line)
                .max()
                .unwrap_or(1)
                .max(1)
        })
    }
}
