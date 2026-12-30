use super::{Checker, GlobalBinding, GlobalKind, ImportSpecKind, NamespaceImport, Site};
use crate::solve::UnifyError;
use crate::ty::{
    Constraints, FuncType, ParamSig, Ty, TypeExport, TypeParamDef,
};
use levitas_syntax::ast::{FnTypeParam, Type as AstType, TypeKind};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypeMode {
    Annotation,
    Boundary,
}

impl<'w> Checker<'w> {
    pub fn resolve_type(&mut self, ty: &AstType, mode: TypeMode) -> Ty {
        self.resolve_type_ctx(ty, mode, false)
    }

    fn resolve_type_ctx(&mut self, ty: &AstType, mode: TypeMode, allow_any: bool) -> Ty {
        match &ty.kind {
            TypeKind::Optional(inner) => {
                let inner_ty = self.resolve_type_ctx(inner, mode, allow_any);
                Ty::optional(inner_ty)
            }
            TypeKind::Function { params, ret, is_async } => {
                let site = self.site_type(ty);
                let mut out = Vec::new();
                let mut seen = std::collections::HashSet::new();
                let mut seen_optional = false;
                for p in params {
                    let psite = self.site_fn_type_param(p);
                    if !seen.insert(p.name.clone()) {
                        self.error_at(psite, format!("duplicate parameter '{}'", p.name));
                    }
                    if p.optional {
                        seen_optional = true;
                    } else if seen_optional {
                        self.error_at(
                            psite,
                            format!("required parameter '{}' cannot follow optional parameter", p.name),
                        );
                    }
                    let pty = self.resolve_type_ctx(&p.ty, TypeMode::Annotation, false);
                    out.push(ParamSig {
                        name: Some(p.name.clone()),
                        ty: pty,
                        optional: p.optional,
                    });
                }
                let ret_ty = self.resolve_type_ctx(ret, TypeMode::Annotation, false);
                let _ = site;
                Ty::Function(std::rc::Rc::new(FuncType {
                    params: out,
                    ret: ret_ty,
                    is_async: *is_async,
                    variadic: None,
                    allow_keywords: true,
                    name: None,
                }))
            }
            TypeKind::Named { path, args } => self.resolve_named_type(path, args, mode, allow_any, ty),
        }
    }

    fn site_fn_type_param(&self, p: &FnTypeParam) -> Site {
        let line_col = self
            .module
            .line_map
            .line_col_with_source(&self.module.source, p.ty.span.start);
        Site { line: p.line.max(line_col.0), col: line_col.1, span: Some(p.ty.span) }
    }

    fn resolve_named_type(
        &mut self,
        path: &[String],
        args: &[AstType],
        mode: TypeMode,
        allow_any: bool,
        ast_ty: &AstType,
    ) -> Ty {
        let site = self.site_type(ast_ty);
        if path.is_empty() {
            self.error_at(site, "expected type name");
            return Ty::Any;
        }
        if path.len() == 1 {
            let name = path[0].as_str();
            if name == "any" {
                if allow_any && mode == TypeMode::Boundary {
                    if !args.is_empty() {
                        self.error_at(site, "built-in type 'any' does not take type arguments");
                    }
                    return Ty::Any;
                }
                self.error_at(
                    site,
                    "cannot use 'any' as a type annotation; only boundary narrowing tests may name container shapes with 'any'",
                );
                return Ty::Any;
            }
            // Primitive / builtin types.
            let builtin = match name {
                "none" | "bool" | "int" | "float" | "string" | "bytes" | "error" | "never" => {
                    Some(match name {
                        "none" => Ty::None,
                        "bool" => Ty::Bool,
                        "int" => Ty::Int,
                        "float" => Ty::Float,
                        "string" => Ty::String,
                        "bytes" => Ty::Bytes,
                        "error" => Ty::Error,
                        "never" => Ty::Never,
                        _ => unreachable!(),
                    })
                }
                _ => None,
            };
            if let Some(ty) = builtin {
                if !args.is_empty() {
                    self.error_at(site, format!("built-in type '{}' does not take type arguments", name));
                }
                return ty;
            }
            if let Some(host) = crate::ty::HostKind::from_name(name) {
                if !args.is_empty() {
                    self.error_at(site, format!("host type '{}' does not take type arguments", name));
                }
                return Ty::Host(host);
            }
            // Generic type parameter in scope.
            if let Some(t) = self.lookup_type_param(name) {
                if !args.is_empty() {
                    self.error_at(site, format!("type parameter '{}' does not take type arguments", name));
                }
                return t;
            }
            // Builtin generic containers and prelude records.
            match name {
                "list" | "cell" | "task" | "channel" | "iterator" => {
                    if args.len() != 1 {
                        self.error_at(site, format!("'{}' expects 1 type argument, found {}", name, args.len()));
                        return Ty::Any;
                    }
                    let allow_arg_any = mode == TypeMode::Boundary;
                    let inner = self.resolve_type_ctx(&args[0], mode, allow_arg_any);
                    return match name {
                        "list" => Ty::list(inner),
                        "cell" => Ty::cell(inner),
                        "task" => Ty::task(inner),
                        "channel" => Ty::channel(inner),
                        "iterator" => Ty::iterator(inner),
                        _ => unreachable!(),
                    };
                }
                "map" => {
                    if args.len() != 2 {
                        self.error_at(site, format!("'map' expects 2 type arguments, found {}", args.len()));
                        return Ty::Any;
                    }
                    let allow_arg_any = mode == TypeMode::Boundary;
                    let k = self.resolve_type_ctx(&args[0], mode, allow_arg_any);
                    let v = self.resolve_type_ctx(&args[1], mode, allow_arg_any);
                    if !(mode == TypeMode::Boundary && matches!(self.resolve(&k), Ty::Any)) {
                        self.check_constraints_at(&k, Constraints::KEY, site);
                    }
                    return Ty::map(k, v);
                }
                _ => {}
            }
            // Prelude generic records.
            if let Some(export) = self.world.prelude_type(name) {
                let resolved = self.resolve_type_args(args, mode, site, false);
                return self.instantiate_type_export(export, resolved, site, name);
            }
            // Own or from-imported nominal type names.
            if let Some(export) = self
                .module
                .own_types
                .get(name)
                .cloned()
                .or_else(|| self.module.imported_types.get(name).cloned())
            {
                let resolved = self.resolve_type_args(args, mode, site, false);
                return self.instantiate_type_export(export, resolved, site, name);
            }
            self.error_at(site, format!("unknown type '{}'", name));
            return Ty::Any;
        }

        if path.len() == 2 {
            let ns_name = &path[0];
            let type_name = &path[1];
            let Some(ns) = self.module.namespaces.get(ns_name).cloned() else {
                self.error_at(site, format!("unknown type namespace '{}'", ns_name));
                return Ty::Any;
            };
            let Some(interface) = self.world.interface(ns.namespace_id).cloned() else {
                self.error_at(site, format!("module '{}' has no exported type '{}'", ns.display, type_name));
                return Ty::Any;
            };
            if interface.boundary_any {
                self.error_at(
                    site,
                    format!("module '{}' is an untyped dynamic plugin boundary and has no declared type '{}'", ns.display, type_name),
                );
                return Ty::Any;
            }
            let Some(export) = interface.types.get(type_name).cloned() else {
                if type_name.starts_with('_') {
                    self.error_at(site, format!("name '{}' in module '{}' is private", type_name, ns.display));
                } else if interface.exports.contains_key(type_name) {
                    self.error_at(site, format!("'{}' in module '{}' is a value, not a type", type_name, ns.display));
                } else {
                    self.error_at(site, format!("module '{}' has no exported name '{}'", ns.display, type_name));
                }
                return Ty::Any;
            };
            let resolved = self.resolve_type_args(args, mode, site, false);
            return self.instantiate_type_export(export, resolved, site, type_name);
        }

        self.error_at(site, format!("unknown type '{}'", path.join(".")));
        Ty::Any
    }

    fn resolve_type_args(&mut self, args: &[AstType], mode: TypeMode, _site: Site, allow_any: bool) -> Vec<Ty> {
        args.iter().map(|a| self.resolve_type_ctx(a, mode, allow_any)).collect()
    }

    pub fn instantiate_type_export(
        &mut self,
        export: TypeExport,
        args: Vec<Ty>,
        site: Site,
        display_name: &str,
    ) -> Ty {
        match export {
            TypeExport::Record(id, name) => {
                let Some(decl) = self.world.record(id).cloned() else {
                    self.error_at(site, format!("unknown record type '{}'", display_name));
                    return Ty::Any;
                };
                let expected = decl.type_params.len();
                if args.len() != expected {
                    self.error_at(
                        site,
                        format!(
                            "record '{}' expects {} type argument(s), found {}",
                            name, expected, args.len()
                        ),
                    );
                    return Ty::Any;
                }
                for (p, arg) in decl.type_params.iter().zip(args.iter()) {
                    if !p.constraints.is_empty() {
                        if let Err(err) = crate::solve::check_constraints(
                            arg,
                            p.constraints,
                            &mut self.solver,
                            self.world,
                        ) {
                            self.emit_type_error(site, UnifyError::Constraint(err.0, err.1));
                        }
                    }
                }
                Ty::Record(id, name, args)
            }
            TypeExport::Host { module, name } => {
                if !args.is_empty() {
                    self.error_at(
                        site,
                        format!("host type '{}' does not take type arguments", name),
                    );
                }
                return Ty::Host(crate::ty::HostKind::Plugin { module, name });
            }
            TypeExport::Enum(id, name) => {
                let Some(decl) = self.world.enum_decl(id).cloned() else {
                    self.error_at(site, format!("unknown enum type '{}'", display_name));
                    return Ty::Any;
                };
                let expected = decl.type_params.len();
                if args.len() != expected {
                    self.error_at(
                        site,
                        format!(
                            "enum '{}' expects {} type argument(s), found {}",
                            name, expected, args.len()
                        ),
                    );
                    return Ty::Any;
                }
                for (p, arg) in decl.type_params.iter().zip(args.iter()) {
                    if !p.constraints.is_empty() {
                        if let Err(err) = crate::solve::check_constraints(
                            arg,
                            p.constraints,
                            &mut self.solver,
                            self.world,
                        ) {
                            self.emit_type_error(site, UnifyError::Constraint(err.0, err.1));
                        }
                    }
                }
                Ty::Enum(id, name, args)
            }
        }
    }

    pub fn register_import_bindings(&mut self, imports: &[super::ImportDeclSpec]) {
        for decl in imports {
            let Some(interface) = self.world.interface(decl.dep_namespace_id).cloned() else {
                self.error_at(Site::line(decl.line), format!("module '{}' not found", decl.dotted));
                continue;
            };
            match &decl.kind {
                ImportSpecKind::Namespace { binding } => {
                    let boundary = interface.boundary_any;
                    self.module.import_bindings.push(binding.clone());
                    let ns = NamespaceImport {
                        dep_graph_id: decl.dep_graph_id,
                        namespace_id: decl.dep_namespace_id,
                        display: decl.dep_display.clone(),
                        boundary,
                    };
                    self.module.namespaces.insert(binding.clone(), ns.clone());
                    self.module.globals.insert(
                        binding.clone(),
                        GlobalBinding {
                            ty: Ty::Module {
                                id: ns.namespace_id,
                                name: ns.display.clone(),
                                boundary,
                            },
                            kind: GlobalKind::ImportNamespace,
                            type_export: None,
                            namespace_id: Some(ns.namespace_id),
                            namespace_display: Some(ns.display.clone()),
                            namespace_boundary: boundary,
                            annotated: true,
                            line: decl.line,
                        },
                    );
                }
                ImportSpecKind::From { items } => {
                    for (export_name, binding) in items {
                        if let Some(ty) = interface.exports.get(export_name).cloned() {
                            self.module.import_bindings.push(binding.clone());
                            self.module.globals.insert(
                                binding.clone(),
                                GlobalBinding {
                                    ty,
                                    kind: GlobalKind::ImportValue,
                                    type_export: None,
                                    namespace_id: None,
                                    namespace_display: None,
                                    namespace_boundary: false,
                                    annotated: true,
                                    line: decl.line,
                                },
                            );
                        } else if let Some(export) = interface.types.get(export_name).cloned() {
                            self.module.import_bindings.push(binding.clone());
                            self.module.imported_types.insert(binding.clone(), export.clone());
                            self.module.globals.insert(
                                binding.clone(),
                                GlobalBinding {
                                    ty: Ty::Any,
                                    kind: GlobalKind::ImportType,
                                    type_export: Some(export),
                                    namespace_id: None,
                                    namespace_display: None,
                                    namespace_boundary: false,
                                    annotated: true,
                                    line: decl.line,
                                },
                            );
                        } else if interface.boundary_any {
                            // Untyped dynamic plugin boundary: import binds an
                            // `any` value that must be narrowed before use.
                            self.module.import_bindings.push(binding.clone());
                            self.module.globals.insert(
                                binding.clone(),
                                GlobalBinding {
                                    ty: Ty::Any,
                                    kind: GlobalKind::ImportValue,
                                    type_export: None,
                                    namespace_id: None,
                                    namespace_display: None,
                                    namespace_boundary: false,
                                    annotated: true,
                                    line: decl.line,
                                },
                            );
                        } else if export_name.starts_with('_') {
                            self.error_at(
                                Site::line(decl.line),
                                format!("name '{}' in module '{}' is private", export_name, decl.dep_display),
                            );
                        } else {
                            self.error_at(
                                Site::line(decl.line),
                                format!(
                                    "module '{}' has no exported name '{}'",
                                    decl.dep_display, export_name
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}

pub(crate) fn map_type_param_names(
    defs: &[TypeParamDef],
) -> HashMap<String, TypeParamDef> {
    let mut map = HashMap::new();
    for d in defs {
        map.insert(d.name.clone(), d.clone());
    }
    map
}
