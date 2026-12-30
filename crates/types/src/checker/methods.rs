use super::{Checker, GlobalKind, Site};
use crate::diag::TypeDiagnostic;
use crate::ty::{Constraints, FuncType, HostKind, ParamSig, Ty, TypeExport};
use levitas_syntax::ast::{CallArg, Expr, ExprKind};
use std::rc::Rc;

impl<'w> Checker<'w> {
    pub(crate) fn check_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[CallArg],
        line: usize,
        _expected: Option<&Ty>,
    ) -> Ty {
        let site = Site::line(line);
        let recv_ty_raw = self.check_expr(receiver, None);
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
                if let Some(result) = self.host_method(*kind, method, args, line) {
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

    fn check_cow_mutation(&mut self, receiver: &Expr, line: usize) {
        let Some((root, first_field)) = place_root(receiver) else {
            return; // temporary receiver: mutation discarded
        };
        let site = Site::line(line);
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
