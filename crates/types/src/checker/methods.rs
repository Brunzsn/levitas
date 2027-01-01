use super::{Checker, GlobalKind, Site};
use crate::diag::TypeDiagnostic;
use crate::ty::{Constraints, FuncType, HostKind, ParamSig, Ty, TypeExport};
use levitas_syntax::ast::{CallArg, Expr, ExprKind};
use std::rc::Rc;

pub(super) struct MutationPathInfo {
    pub(super) ty: Option<Ty>,
    pub(super) module_access: Option<(String, String)>,
}

impl<'w> Checker<'w> {
    pub(crate) fn check_method_call(
        &mut self,
        receiver: &Expr,
        recv_ty_raw: Ty,
        method: &str,
        args: &[CallArg],
        line: usize,
        _expected: Option<&Ty>,
    ) -> Ty {
        let site = Site::line(line);
        let mut recv = self.resolve(&recv_ty_raw);
        if matches!(recv, Ty::Never) {
            for arg in args {
                self.check_expr(&arg.expr, None);
            }
            return Ty::Never;
        }
        if let Ty::Var(_) = recv {
            // Infer an otherwise-unannotated receiver when the method name
            // uniquely identifies its receiver type.
            let unique = match method {
                "upper" | "lower" | "strip" | "trim" | "lstrip" | "rstrip" | "split"
                | "join" | "replace" | "starts_with" | "ends_with" => Some(Ty::String),
                "hex" | "decode" | "to_list" | "reverse" => Some(Ty::Bytes),
                _ => None,
            };
            if let Some(target) = unique {
                let _ = crate::solve::assign(&target, &recv_ty_raw, &mut self.solver, self.world);
                recv = self.resolve(&recv_ty_raw);
            }
        }
        if self.reject_any(&recv, site, Some("concrete receiver type")) {
            for arg in args {
                self.check_expr(&arg.expr, None);
            }
            return Ty::Never;
        }
        if args.iter().any(|a| a.keyword.is_some()) {
            let path = self.path_string();
            let mut d = TypeDiagnostic::error(
                path,
                site.line,
                site.col,
                site.span,
                format!("{}() does not accept keyword arguments", method),
            );
            d.notes.push("methods are positional-only".to_string());
            self.diagnostics.push(d);
            for arg in args {
                self.check_expr(&arg.expr, None);
            }
            return Ty::Never;
        }
        if method == "copy" {
            if !args.is_empty() {
                self.method_arity_error(method, args.len(), &[0], site);
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                return Ty::Never;
            }
            return recv_ty_raw;
        }
        match &recv {
            Ty::List(elem) => self.list_method(receiver, elem, method, args, line),
            Ty::Map(k, v) => self.map_method(receiver, k, v, method, args, line),
            Ty::String => self.string_method(method, args, line),
            Ty::Bytes => self.bytes_method(receiver, method, args, line),
            Ty::Cell(inner) => self.cell_method(inner, method, args, line),
            Ty::Channel(inner) => self.channel_method(inner, method, args, line),
            Ty::Iterator(inner) => self.iterator_method(inner, method, args, line),
            Ty::Host(kind) => {
                if let Some(result) = self.host_method(kind.clone(), method, args, line) {
                    result
                } else {
                    self.error_at(site, format!("{} has no method '{}'", kind.name(), method));
                    for arg in args {
                        self.check_expr(&arg.expr, None);
                    }
                    Ty::Never
                }
            }
            Ty::Task(_) => self.only_copy_error(&recv, method, args, site),
            Ty::Record(_, _, _) | Ty::Enum(_, _, _) | Ty::Error => {
                self.only_copy_error(&recv, method, args, site)
            }
            Ty::None | Ty::Bool | Ty::Int | Ty::Float | Ty::Function(_) | Ty::GenericFn(_)
            | Ty::Overload(_) | Ty::Module { .. } | Ty::Never => {
                self.only_copy_error(&recv, method, args, site)
            }
            Ty::GenericParam { .. } => {
                self.error_at(site, format!("value of type {} has no method '{}'", recv, method));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
            Ty::Optional(_) => {
                self.error_at(
                    site,
                    format!("cannot call method '{}' on an optional value; narrow it first with 'is' or match", method),
                );
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
            Ty::Var(_) => {
                self.error_at(
                    site,
                    format!("cannot call method '{}' on a value of unresolved type; add a type annotation", method),
                );
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
            Ty::Any => Ty::Never,
        }
    }

    fn only_copy_error(&mut self, recv: &Ty, method: &str, args: &[CallArg], site: Site) -> Ty {
        self.error_at(
            site,
            format!("value of type {} has no method '{}' (only copy() is available)", recv, method),
        );
        for arg in args {
            self.check_expr(&arg.expr, None);
        }
        Ty::Never
    }

    fn method_arity_error(&mut self, method: &str, got: usize, allowed: &[usize], site: Site) {
        let path = self.path_string();
        let expected = allowed.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" or ");
        let mut d = TypeDiagnostic::error(
            path,
            site.line,
            site.col,
            site.span,
            format!("{}() expects {} argument(s), got {}", method, expected, got),
        );
        d.notes.push(format!("expected arity: {}", expected));
        d.notes.push(format!("found arguments: {}", got));
        self.diagnostics.push(d);
    }

    fn check_method_arity(
        &mut self,
        method: &str,
        args: &[CallArg],
        allowed: &[usize],
        line: usize,
    ) -> bool {
        let site = Site::line(line);
        if allowed.contains(&args.len()) {
            return true;
        }
        self.method_arity_error(method, args.len(), allowed, site);
        for arg in args {
            self.check_expr(&arg.expr, None);
        }
        false
    }

    fn check_arg(&mut self, arg: &CallArg, expected: &Ty) {
        self.check_expr(&arg.expr, Some(expected));
    }

    fn prelude_record(&self, name: &str, args: Vec<Ty>) -> Ty {
        match self.world.prelude_type(name) {
            Some(TypeExport::Record(id, nm)) => Ty::Record(id, nm, args),
            _ => Ty::Never,
        }
    }

    fn catalog_record(&self, name: &str) -> Ty {
        if let Some(decl) = self.world.records.iter().find(|r| r.name == name) {
            Ty::Record(decl.id, decl.name.clone(), Vec::new())
        } else {
            Ty::Never
        }
    }

    fn binding_type_for_name(&self, name: &str) -> Option<Ty> {
        if let Some(func) = self.funcs.last() {
            if let Some(info) = func.locals.get(name) {
                return Some(self.resolve(&info.ty));
            }
            for frame in &func.captures {
                if let Some(binding) = frame.bindings.get(name) {
                    return Some(self.resolve(&binding.ty));
                }
            }
        }
        self.module.globals.get(name).map(|b| self.resolve(&b.ty))
    }

    fn mutation_lookup_type(&self, name: &str) -> Option<Ty> {
        if let Some(func) = self.funcs.last() {
            if let Some(info) = func.locals.get(name) {
                return Some(self.resolve_deep(&info.ty));
            }
            for frame in &func.captures {
                if let Some(binding) = frame.bindings.get(name) {
                    return Some(self.resolve_deep(&binding.ty));
                }
            }
        }
        self.module.globals.get(name).map(|b| self.resolve_deep(&b.ty))
    }

    fn mutation_function_return(&self, sig: &FuncType) -> Ty {
        let ret = self.resolve_deep(&sig.ret);
        if sig.is_async {
            Ty::task(ret)
        } else {
            ret
        }
    }

    fn mutation_type_export(&self, expr: &Expr) -> Option<TypeExport> {
        match &expr.kind {
            ExprKind::Paren(inner) => self.mutation_type_export(inner),
            ExprKind::Var(name) => {
                if self.value_binding_shadow(name).is_some() {
                    return None;
                }
                self.module
                    .own_types
                    .get(name)
                    .cloned()
                    .or_else(|| self.module.imported_types.get(name).cloned())
                    .or_else(|| self.world.prelude_type(name))
            }
            ExprKind::Get(base, type_name) => {
                let ExprKind::Var(ns_name) = &base.kind else {
                    return None;
                };
                let ns = self.visible_namespace(ns_name)?;
                self.world
                    .interface(ns.namespace_id)
                    .and_then(|iface| iface.types.get(type_name))
                    .cloned()
            }
            _ => None,
        }
    }

    pub(super) fn mutation_path_info(&self, expr: &Expr) -> MutationPathInfo {
        match &expr.kind {
            ExprKind::Paren(inner) => self.mutation_path_info(inner),
            ExprKind::Var(name) => MutationPathInfo {
                ty: self.mutation_lookup_type(name),
                module_access: None,
            },
            ExprKind::Get(base, field) => {
                let info = self.mutation_path_info(base);
                let base_ty = info.ty.as_ref().map(|t| self.resolve_deep(t));
                let mut module_access = info.module_access;
                let ty = match base_ty {
                    Some(Ty::Module { id, name, .. }) => {
                        module_access = Some((name.clone(), field.clone()));
                        self.world
                            .interface(id)
                            .and_then(|iface| iface.exports.get(field))
                            .map(|t| self.resolve_deep(t))
                    }
                    Some(Ty::Map(k, v)) if matches!(self.resolve_deep(&k), Ty::String) => {
                        Some(self.resolve_deep(&v))
                    }
                    Some(Ty::Record(id, _, args)) => self
                        .world
                        .record_field_types(id, &args)
                        .and_then(|fields| {
                            fields
                                .into_iter()
                                .find(|f| f.name == *field)
                                .map(|f| self.resolve_deep(&f.ty))
                        }),
                    Some(Ty::Error) if field == "message" || field == "kind" => {
                        Some(Ty::String)
                    }
                    _ => None,
                };
                MutationPathInfo { ty, module_access }
            }
            ExprKind::Index(base, _) => {
                let info = self.mutation_path_info(base);
                let ty = match info.ty.as_ref().map(|t| self.resolve_deep(t)) {
                    Some(Ty::List(elem)) => Some(self.resolve_deep(&elem)),
                    Some(Ty::Map(_, value)) => Some(self.resolve_deep(&value)),
                    Some(Ty::String) => Some(Ty::String),
                    Some(Ty::Bytes) => Some(Ty::Int),
                    _ => None,
                };
                MutationPathInfo {
                    ty,
                    module_access: info.module_access,
                }
            }
            ExprKind::Slice { object, .. } => {
                let info = self.mutation_path_info(object);
                let ty = match info.ty.as_ref().map(|t| self.resolve_deep(t)) {
                    Some(Ty::List(_) | Ty::String | Ty::Bytes) => info.ty,
                    _ => None,
                };
                MutationPathInfo {
                    ty,
                    module_access: None,
                }
            }
            ExprKind::Call(callee, _) => {
                if let ExprKind::Get(base, method) = &callee.kind {
                    let base_info = self.mutation_path_info(base);
                    if method == "copy" {
                        return MutationPathInfo {
                            ty: base_info.ty,
                            module_access: None,
                        };
                    }
                    if let Some(Ty::Module { id, .. }) =
                        base_info.ty.as_ref().map(|t| self.resolve_deep(t))
                    {
                        let ty = self
                            .world
                            .interface(id)
                            .and_then(|iface| iface.exports.get(method))
                            .and_then(|t| match self.resolve_deep(t) {
                                Ty::Function(sig) => Some(self.mutation_function_return(&sig)),
                                _ => None,
                            });
                        return MutationPathInfo {
                            ty,
                            module_access: None,
                        };
                    }
                    return MutationPathInfo {
                        ty: None,
                        module_access: None,
                    };
                }
                let callee_info = self.mutation_path_info(callee);
                let ty = match callee_info.ty.as_ref().map(|t| self.resolve_deep(t)) {
                    Some(Ty::Function(sig)) => Some(self.mutation_function_return(&sig)),
                    Some(ty @ Ty::GenericFn(_)) => match ty {
                        Ty::GenericFn(g) if g.type_params.is_empty() => {
                            Some(self.mutation_function_return(&g.sig))
                        }
                        _ => None,
                    },
                    _ => None,
                };
                MutationPathInfo {
                    ty,
                    module_access: None,
                }
            }
            ExprKind::Construct { head, fields } => {
                let ty = match self.mutation_type_export(head) {
                    Some(TypeExport::Record(id, name)) => {
                        if let Some(decl) = self.world.record(id).cloned() {
                            let mut args = Vec::new();
                            for param in &decl.type_params {
                                let mut inferred = None;
                                for field in &decl.fields {
                                    if matches!(
                                        self.resolve_deep(&field.ty),
                                        Ty::GenericParam { id: pid, .. } if pid == param.id
                                    ) {
                                        if let Some((_, expr)) =
                                            fields.iter().find(|(n, _)| *n == field.name)
                                        {
                                            inferred = self.mutation_path_info(expr).ty;
                                        }
                                    }
                                }
                                args.push(inferred.unwrap_or(Ty::Any));
                            }
                            Some(Ty::Record(id, name, args))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                MutationPathInfo {
                    ty,
                    module_access: None,
                }
            }
            ExprKind::List(items) => {
                let elem = items
                    .first()
                    .and_then(|item| self.mutation_path_info(item).ty);
                MutationPathInfo {
                    ty: elem.map(Ty::list),
                    module_access: None,
                }
            }
            ExprKind::Map(pairs) => {
                let kv = pairs.first().and_then(|(k, v)| {
                    Some((self.mutation_path_info(k).ty?, self.mutation_path_info(v).ty?))
                });
                MutationPathInfo {
                    ty: kv.map(|(k, v)| Ty::map(k, v)),
                    module_access: None,
                }
            }
            _ => MutationPathInfo {
                ty: None,
                module_access: None,
            },
        }
    }

    fn check_cow_mutation(&mut self, receiver: &Expr, line: usize) {
        let site = Site::line(line);
        let path = self.mutation_path_info(receiver);
        if let Some((module, field)) = path.module_access {
            self.error_at(
                site,
                format!("module '{}' is read-only: cannot mutate '.{}'", module, field),
            );
            return;
        }
        let Some((root, first_field)) = place_root(receiver) else {
            return; // temporary receiver: mutation discarded
        };
        if let Some(ty) = self.binding_type_for_name(&root) {
            if let Ty::Module { name, .. } = ty {
                if let Some(field) = first_field {
                    self.error_at(
                        site,
                        format!("module '{}' is read-only: cannot mutate '.{}'", name, field),
                    );
                } else {
                    self.error_at(site, format!("module '{}' is read-only", name));
                }
                return;
            }
        }
        if let Some(func) = self.funcs.last() {
            if func.locals.contains_key(&root) {
                return;
            }
            for frame in &func.captures {
                if frame.bindings.contains_key(&root) {
                    self.error_at(
                        site,
                        format!(
                            "cannot mutate captured binding '{}' (captured by value; use a cell)",
                            root
                        ),
                    );
                    return;
                }
            }
        }
        if let Some(binding) = self.module.globals.get(&root).cloned() {
            match binding.kind {
                GlobalKind::OwnValue | GlobalKind::OwnFunction | GlobalKind::OwnInferred => {}
                GlobalKind::ImportValue => {
                    self.error_at(
                        site,
                        format!("cannot mutate imported binding '{}' (read-only)", root),
                    );
                }
                GlobalKind::ImportNamespace => {
                    let display = binding.namespace_display.unwrap_or_default();
                    if let Some(field) = first_field {
                        self.error_at(
                            site,
                            format!("module '{}' is read-only: cannot mutate '.{}'", display, field),
                        );
                    } else {
                        self.error_at(site, format!("module '{}' is read-only", display));
                    }
                }
                GlobalKind::TypeName | GlobalKind::ImportType => {
                    self.error_at(site, format!("cannot mutate type name '{}'", root));
                }
            }
            return;
        }
        if self.module.own_types.contains_key(&root)
            || self.module.imported_types.contains_key(&root)
            || self.world.prelude_type(&root).is_some()
        {
            self.error_at(site, format!("cannot mutate type name '{}'", root));
        } else if self.world.catalog.builtins.contains_key(&root) {
            self.error_at(site, format!("undefined name '{}'", root));
        } else {
            self.error_at(site, format!("undefined name '{}'", root));
        }
    }

    fn list_method(
        &mut self,
        receiver: &Expr,
        elem: &Ty,
        method: &str,
        args: &[CallArg],
        line: usize,
    ) -> Ty {
        let elem = self.resolve(elem);
        let site = Site::line(line);
        match method {
            "length" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::Int
            }
            "append" | "push" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &elem);
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "extend" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &Ty::list(elem.clone()));
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "pop" => {
                if !self.check_method_arity(method, args, &[0, 1], line) {
                    return Ty::Never;
                }
                if args.len() == 1 {
                    self.check_arg(&args[0], &Ty::Int);
                }
                self.check_cow_mutation(receiver, line);
                elem
            }
            "insert" => {
                if !self.check_method_arity(method, args, &[2], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &Ty::Int);
                self.check_arg(&args[1], &elem);
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "remove" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_constraints_at(&elem, Constraints::EQ, site);
                self.check_arg(&args[0], &elem);
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "index" | "count" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_constraints_at(&elem, Constraints::EQ, site);
                self.check_arg(&args[0], &elem);
                Ty::Int
            }
            "get" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &Ty::Int);
                elem
            }
            "clear" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "sort" => {
                if !self.check_method_arity(method, args, &[0, 1], line) {
                    return Ty::Never;
                }
                if args.is_empty() {
                    self.check_constraints_at(&elem, Constraints::ORD, site);
                } else {
                    let k_var = self.fresh_var(
                        Constraints::ORD,
                        "cannot infer type of sort() key result; add a type annotation",
                        site,
                    );
                    let key_sig = FuncType {
                        params: vec![ParamSig { name: None, ty: elem.clone(), optional: false }],
                        ret: k_var.clone(),
                        is_async: false,
                        variadic: None,
                        allow_keywords: true,
                        name: None,
                    };
                    let key_ty = Ty::Function(Rc::new(key_sig));
                    self.check_arg(&args[0], &key_ty);
                    self.check_constraints_at(&k_var, Constraints::ORD, site);
                }
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "copy" => Ty::list(elem),
            _ => {
                self.error_at(site, format!("list has no method '{}'", method));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
        }
    }

    fn map_method(
        &mut self,
        receiver: &Expr,
        k: &Ty,
        v: &Ty,
        method: &str,
        args: &[CallArg],
        line: usize,
    ) -> Ty {
        let k = self.resolve(k);
        let v = self.resolve(v);
        let site = Site::line(line);
        match method {
            "length" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::Int
            }
            "keys" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::list(k)
            }
            "values" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::list(v)
            }
            "items" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::list(self.prelude_record("Pair", vec![k, v]))
            }
            "get" => {
                if !self.check_method_arity(method, args, &[1, 2], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &k);
                if args.len() == 2 {
                    self.check_arg(&args[1], &v);
                    v
                } else {
                    Ty::optional(v)
                }
            }
            "contains" | "has" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &k);
                Ty::Bool
            }
            "pop" | "remove" => {
                if !self.check_method_arity(method, args, &[1, 2], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &k);
                if args.len() == 2 {
                    self.check_arg(&args[1], &v);
                }
                self.check_cow_mutation(receiver, line);
                v
            }
            "set" => {
                if !self.check_method_arity(method, args, &[2], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &k);
                self.check_arg(&args[1], &v);
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "clear" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "copy" => Ty::map(k, v),
            _ => {
                self.error_at(site, format!("map has no method '{}'", method));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
        }
    }

    fn string_method(&mut self, method: &str, args: &[CallArg], line: usize) -> Ty {
        let site = Site::line(line);
        match method {
            "upper" | "lower" | "strip" | "trim" | "lstrip" | "rstrip" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::String
            }
            "length" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::Int
            }
            "split" => {
                if !self.check_method_arity(method, args, &[0, 1], line) {
                    return Ty::Never;
                }
                if args.len() == 1 {
                    self.check_arg(&args[0], &Ty::String);
                }
                Ty::list(Ty::String)
            }
            "join" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                let u = self.fresh_var(
                    Constraints::NONE,
                    "cannot infer element type for join(); add a type annotation",
                    site,
                );
                self.check_arg(&args[0], &Ty::list(u.clone()));
                let resolved = self.resolve_deep(&u);
                if type_contains_any(&resolved) {
                    self.error_at(
                        site,
                        "join() requires elements of a statically known type; narrow any first",
                    );
                }
                Ty::String
            }
            "replace" => {
                if !self.check_method_arity(method, args, &[2], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &Ty::String);
                self.check_arg(&args[1], &Ty::String);
                Ty::String
            }
            "contains" | "starts_with" | "ends_with" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &Ty::String);
                Ty::Bool
            }
            "find" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &Ty::String);
                Ty::Int
            }
            "copy" => Ty::String,
            _ => {
                self.error_at(site, format!("string has no method '{}'", method));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
        }
    }

    fn bytes_method(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[CallArg],
        line: usize,
    ) -> Ty {
        let site = Site::line(line);
        match method {
            "length" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::Int
            }
            "get" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &Ty::Int);
                Ty::Int
            }
            "contains" | "find" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                let t = self.check_expr(&args[0].expr, None);
                let r = self.resolve(&t);
                if self.reject_any(&r, Site::line(args[0].expr.line), Some("int or bytes")) {
                    return Ty::Bool;
                }
                match r {
                    Ty::Int | Ty::Bytes => {}
                    Ty::Var(_) => {
                        self.error_at(
                            site,
                            format!("cannot infer overloaded {}() argument type; add a type annotation", method),
                        );
                    }
                    other => {
                        let path = self.path_string();
                        let d = TypeDiagnostic::error(
                            path,
                            site.line,
                            site.col,
                            site.span,
                            format!("{}() expects int or bytes, found {}", method, other),
                        )
                        .with_type_notes("int or bytes", &other.to_string());
                        self.diagnostics.push(d);
                    }
                }
                if method == "find" {
                    Ty::Int
                } else {
                    Ty::Bool
                }
            }
            "hex" | "decode" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::String
            }
            "to_list" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::list(Ty::Int)
            }
            "append" | "push" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &Ty::Int);
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "extend" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &Ty::Bytes);
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "pop" => {
                if !self.check_method_arity(method, args, &[0, 1], line) {
                    return Ty::Never;
                }
                if args.len() == 1 {
                    self.check_arg(&args[0], &Ty::Int);
                }
                self.check_cow_mutation(receiver, line);
                Ty::Int
            }
            "clear" | "reverse" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                self.check_cow_mutation(receiver, line);
                Ty::None
            }
            "copy" => Ty::Bytes,
            _ => {
                self.error_at(site, format!("bytes has no method '{}'", method));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
        }
    }

    fn cell_method(&mut self, inner: &Ty, method: &str, args: &[CallArg], line: usize) -> Ty {
        let inner = self.resolve(inner);
        let site = Site::line(line);
        match method {
            "get" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                inner
            }
            "set" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &inner);
                Ty::None
            }
            "copy" => Ty::cell(inner),
            _ => {
                self.error_at(site, format!("cell has no method '{}'", method));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
        }
    }

    fn channel_method(&mut self, inner: &Ty, method: &str, args: &[CallArg], line: usize) -> Ty {
        let inner = self.resolve(inner);
        let site = Site::line(line);
        match method {
            "send" => {
                if !self.check_method_arity(method, args, &[1], line) {
                    return Ty::Never;
                }
                self.check_arg(&args[0], &inner);
                Ty::task(Ty::None)
            }
            "receive" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::task(self.prelude_record("RecvResult", vec![inner]))
            }
            "close" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::None
            }
            "copy" => Ty::channel(inner),
            _ => {
                self.error_at(site, format!("channel has no method '{}'", method));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
        }
    }

    fn iterator_method(&mut self, inner: &Ty, method: &str, args: &[CallArg], line: usize) -> Ty {
        let inner = self.resolve(inner);
        let site = Site::line(line);
        match method {
            "next" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                self.prelude_record("IteratorStep", vec![inner])
            }
            "close" => {
                if !self.check_method_arity(method, args, &[0], line) {
                    return Ty::Never;
                }
                Ty::None
            }
            "copy" => Ty::iterator(inner),
            _ => {
                self.error_at(site, format!("iterator has no method '{}'", method));
                for arg in args {
                    self.check_expr(&arg.expr, None);
                }
                Ty::Never
            }
        }
    }

    fn host_method(
        &mut self,
        kind: HostKind,
        method: &str,
        args: &[CallArg],
        line: usize,
    ) -> Option<Ty> {
        let site = Site::line(line);
        match kind {
            HostKind::File => match method {
                "read" => {
                    if !self.check_method_arity(method, args, &[0, 1], line) { return Some(Ty::Never); }
                    if let Some(a) = args.first() { self.check_arg(a, &Ty::Int); }
                    Some(Ty::Bytes)
                }
                "read_text" | "read_bytes" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(if method == "read_text" { Ty::String } else { Ty::Bytes })
                }
                "read_line" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::optional(Ty::String))
                }
                "write_text" => {
                    if !self.check_method_arity(method, args, &[1], line) { return Some(Ty::Never); }
                    self.check_arg(&args[0], &Ty::String);
                    Some(Ty::None)
                }
                "write_bytes" => {
                    if !self.check_method_arity(method, args, &[1], line) { return Some(Ty::Never); }
                    self.check_arg(&args[0], &Ty::Bytes);
                    Some(Ty::None)
                }
                "flush" | "close" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::None)
                }
                "lines" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::iterator(Ty::String))
                }
                "chunks" => {
                    if !self.check_method_arity(method, args, &[1], line) { return Some(Ty::Never); }
                    self.check_arg(&args[0], &Ty::Int);
                    Some(Ty::iterator(Ty::Bytes))
                }
                "copy" => Some(Ty::Host(HostKind::File)),
                _ => None,
            },
            HostKind::Process => match method {
                "wait" => {
                    if !self.check_method_arity(method, args, &[0, 1], line) { return Some(Ty::Never); }
                    if let Some(a) = args.first() { self.check_arg(a, &Ty::Int); }
                    Some(self.catalog_record("ProcessStatus"))
                }
                "kill" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::None)
                }
                "wait_with_output" => {
                    if !self.check_method_arity(method, args, &[0, 1], line) { return Some(Ty::Never); }
                    if let Some(a) = args.first() { self.check_arg(a, &Ty::Int); }
                    Some(self.catalog_record("ProcessResult"))
                }
                "copy" => Some(Ty::Host(HostKind::Process)),
                _ => None,
            },
            HostKind::ProcessInput => match method {
                "write_text" => {
                    if !self.check_method_arity(method, args, &[1], line) { return Some(Ty::Never); }
                    self.check_arg(&args[0], &Ty::String);
                    Some(Ty::None)
                }
                "write_bytes" => {
                    if !self.check_method_arity(method, args, &[1], line) { return Some(Ty::Never); }
                    self.check_arg(&args[0], &Ty::Bytes);
                    Some(Ty::None)
                }
                "flush" | "close" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::None)
                }
                "copy" => Some(Ty::Host(HostKind::ProcessInput)),
                _ => None,
            },
            HostKind::ProcessOutput => match method {
                "read" => {
                    if !self.check_method_arity(method, args, &[0, 1], line) { return Some(Ty::Never); }
                    if let Some(a) = args.first() { self.check_arg(a, &Ty::Int); }
                    Some(Ty::Bytes)
                }
                "read_bytes" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::Bytes)
                }
                "read_text" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::String)
                }
                "read_line" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::optional(Ty::String))
                }
                "lines" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::iterator(Ty::String))
                }
                "chunks" => {
                    if !self.check_method_arity(method, args, &[1], line) { return Some(Ty::Never); }
                    self.check_arg(&args[0], &Ty::Int);
                    Some(Ty::iterator(Ty::Bytes))
                }
                "close" => {
                    if !self.check_method_arity(method, args, &[0], line) { return Some(Ty::Never); }
                    Some(Ty::None)
                }
                "copy" => Some(Ty::Host(HostKind::ProcessOutput)),
                _ => None,
            },
            HostKind::Plugin { module, name } => {
                let decl = self.world.host_type(&module, &name).cloned()?;
                // Runtime synchronous dispatch checks protocol hooks before
                // declared methods (core HostValue::dispatch_sync_method), so
                // the checker mirrors that order. NativeModule/plugin metadata
                // validation also rejects declared close/next methods that
                // collide with the corresponding protocol hooks.
                if method == "next" && decl.is_iterator {
                    if !self.check_method_arity(method, args, &[0], line) {
                        return Some(Ty::Never);
                    }
                    let item = decl.iterator_item.clone().unwrap_or(Ty::Any);
                    return Some(self.prelude_record("IteratorStep", vec![item]));
                }
                if method == "close" && decl.has_close {
                    if !self.check_method_arity(method, args, &[0], line) {
                        return Some(Ty::Never);
                    }
                    return Some(Ty::None);
                }
                if let Some(decl_method) = decl.methods.into_iter().find(|m| m.name == method) {
                    if !decl_method.arity.allows(args.len()) {
                        self.error_at(
                            site,
                            format!(
                                "{}() expects {} argument(s), got {}",
                                method,
                                decl_method.arity.describe(),
                                args.len()
                            ),
                        );
                        for arg in args {
                            self.check_expr(&arg.expr, None);
                        }
                        return Some(Ty::Never);
                    }
                    // Trusted native/plugin signatures may declare concrete
                    // parameter and return types; untyped ABI methods stay
                    // `any` boundaries.
                    if let Some(sig) = &decl_method.sig {
                        for (index, arg) in args.iter().enumerate() {
                            let expected = if let Some(param) = sig.params.get(index) {
                                param.ty.clone()
                            } else if let Some(variadic) = &sig.variadic {
                                variadic.ty.clone()
                            } else {
                                Ty::Any
                            };
                            self.check_arg(arg, &expected);
                        }
                        let ret = self.resolve(&sig.ret);
                        return Some(if decl_method.is_async || sig.is_async {
                            Ty::task(ret)
                        } else {
                            ret
                        });
                    }
                    for arg in args {
                        self.check_arg(arg, &Ty::Any);
                    }
                    // Mutating plugin host methods act through the shared handle
                    // (SPEC §7.1): allowed on locals, globals, captured/imported
                    // bindings, module namespaces, and temporaries alike.
                    return Some(if decl_method.is_async {
                        Ty::task(Ty::Any)
                    } else {
                        Ty::Any
                    });
                }
                None
            }
        }
    }
}

/// Resolve a receiver place to its root variable name and the first field
/// segment (if any) for namespace read-only diagnostics.
fn place_root(expr: &Expr) -> Option<(String, Option<String>)> {
    #[derive(Clone)]
    enum Seg {
        Field(String),
        Index,
    }
    fn walk(expr: &Expr, segs: &mut Vec<Seg>) -> Option<String> {
        match &expr.kind {
            ExprKind::Var(name) => Some(name.clone()),
            ExprKind::Get(base, field) => {
                let root = walk(base, segs)?;
                segs.push(Seg::Field(field.clone()));
                Some(root)
            }
            ExprKind::Index(base, _) => {
                let root = walk(base, segs)?;
                segs.push(Seg::Index);
                Some(root)
            }
            _ => None,
        }
    }
    let mut segs = Vec::new();
    let root = walk(expr, &mut segs)?;
    let first_field = segs.iter().find_map(|s| match s {
        Seg::Field(f) => Some(f.clone()),
        Seg::Index => None,
    });
    Some((root, first_field))
}

fn type_contains_any(ty: &Ty) -> bool {
    match ty {
        Ty::Any => true,
        Ty::List(t)
        | Ty::Task(t)
        | Ty::Channel(t)
        | Ty::Cell(t)
        | Ty::Iterator(t)
        | Ty::Optional(t) => type_contains_any(t),
        Ty::Map(k, v) => type_contains_any(k) || type_contains_any(v),
        Ty::Record(_, _, args) | Ty::Enum(_, _, args) => args.iter().any(type_contains_any),
        Ty::Function(sig) => {
            sig.params.iter().any(|p| type_contains_any(&p.ty))
                || sig.variadic.as_ref().is_some_and(|r| type_contains_any(&r.ty))
                || type_contains_any(&sig.ret)
        }
        _ => false,
    }
}
