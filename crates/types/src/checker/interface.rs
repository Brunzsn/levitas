use super::{Checker, FlowState, GlobalKind, ImportDeclSpec, ModuleInput, Site};
use crate::bindings::{collect_bindings, collect_expr_var_refs, collect_function_locals, collect_stmt_var_refs};
use crate::solve::{assign, Solver, UnifyError};
use crate::ty::{
    Constraints, EnumDecl, FieldDef, FuncType, GenericFnInfo, ModuleInterface, ParamSig,
    RecordDecl, TypeExport, TypeParamDef, Ty, VariantDef,
};
use crate::world::subst;
use levitas_syntax::ast::{
    EnumVariantDecl, Expr, ExprKind, FormattedPart, MatchBody, Param, Stmt, StmtKind,
    TypeParam, TypedField,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

#[derive(Debug, Clone)]
pub(crate) struct PendingFn {
    pub name: String,
    pub type_param_defs: Vec<TypeParamDef>,
    pub type_param_map: HashMap<String, Ty>,
    pub params: Vec<Param>,
    pub param_tys: Vec<Ty>,
    pub ret_ty: Ty,
    pub all_params_annotated: bool,
    pub ret_annotated: bool,
    pub is_async: bool,
    pub body: Vec<Stmt>,
    pub line: usize,
    pub function_ty: Ty,
    pub missing_annotation_reported: bool,
    pub redeclared_old: Option<Ty>,
}

#[derive(Debug, Clone)]
enum PendingTypeDecl {
    Record {
        name: String,
        line: usize,
        type_param_defs: Vec<TypeParamDef>,
        fields: Vec<TypedField>,
    },
    Enum {
        name: String,
        line: usize,
        type_param_defs: Vec<TypeParamDef>,
        variants: Vec<EnumVariantDecl>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct ModuleCheckOutput {
    pub interface: ModuleInterface,
    pub own_bindings: Vec<String>,
    pub import_bindings: Vec<String>,
    pub namespace_imports: Vec<(String, usize)>,
    pub export_names: Vec<String>,
}

impl<'w> Checker<'w> {
    pub fn check_source_module(&mut self, input: ModuleInput) -> ModuleCheckOutput {
        let stmts = input.stmts.clone();
        let imports = input.imports.clone();
        self.set_module(input);
        self.register_import_bindings(&imports);
        self.module.own_names = collect_bindings(&stmts);
        let mut pending_types: Vec<PendingTypeDecl> = Vec::new();
        for stmt in &stmts {
            match &stmt.kind {
                StmtKind::RecordDecl { name, type_params, fields } => {
                    let defs = self.parse_type_params_defs(type_params);
                    self.collect_type_placeholder(
                        PendingTypeDecl::Record {
                            name: name.clone(),
                            line: stmt.line,
                            type_param_defs: defs,
                            fields: fields.clone(),
                        },
                        &mut pending_types,
                    );
                }
                StmtKind::EnumDecl { name, type_params, variants } => {
                    let defs = self.parse_type_params_defs(type_params);
                    self.collect_type_placeholder(
                        PendingTypeDecl::Enum {
                            name: name.clone(),
                            line: stmt.line,
                            type_param_defs: defs,
                            variants: variants.clone(),
                        },
                        &mut pending_types,
                    );
                }
                _ => {}
            }
        }
        self.resolve_pending_types(&pending_types);
        let mut pending: Vec<PendingFn> = Vec::new();
        self.predeclare_top_stmts(&stmts, true, &mut pending);
        self.detect_recursive_unannotated(&pending);
        self.check_stmts(&stmts);
        for p in &pending {
            self.check_pending_function(p);
        }
        self.report_unresolved_vars();
        self.finalize_module(&stmts, &imports)
    }

    fn finalize_module(
        &mut self,
        stmts: &[Stmt],
        imports: &[ImportDeclSpec],
    ) -> ModuleCheckOutput {
        let import_set: HashSet<String> = self.module.import_bindings.iter().cloned().collect();
        let mut own_bindings: Vec<String> = collect_bindings(stmts)
            .into_iter()
            .filter(|n| !import_set.contains(n))
            .collect();
        own_bindings.sort();
        let mut import_bindings = Vec::new();
        let mut import_seen = HashSet::new();
        for b in &self.module.import_bindings {
            if import_seen.insert(b.clone()) {
                import_bindings.push(b.clone());
            }
        }
        let mut namespace_imports: Vec<(String, usize)> = self
            .module
            .namespaces
            .iter()
            .map(|(binding, ns)| (binding.clone(), ns.dep_graph_id))
            .collect();
        namespace_imports.sort_by(|a, b| a.0.cmp(&b.0));

        let interface = self.build_module_interface();
        let mut export_names: Vec<String> = interface
            .exports
            .keys()
            .chain(interface.types.keys())
            .cloned()
            .collect();
        export_names.sort();
        export_names.dedup();
        self.module.interface = interface.clone();
        self.world.register_interface(self.module.namespace_id, interface.clone());
        let _ = imports;
        ModuleCheckOutput {
            interface,
            own_bindings,
            import_bindings,
            namespace_imports,
            export_names,
        }
    }

    fn build_module_interface(&mut self) -> ModuleInterface {
        let mut interface = ModuleInterface {
            name: self.module.display.clone(),
            exports: Default::default(),
            types: Default::default(),
            boundary_any: false,
        };
        let mut global_names: Vec<String> = self.module.globals.keys().cloned().collect();
        global_names.sort();
        for name in global_names {
            if name.starts_with('_') {
                continue;
            }
            let Some(binding) = self.module.globals.get(&name).cloned() else {
                continue;
            };
            match binding.kind {
                GlobalKind::OwnValue | GlobalKind::OwnFunction | GlobalKind::OwnInferred => {
                    let ty = self.resolve_deep(&binding.ty);
                    interface.exports.insert(name, ty);
                }
                GlobalKind::ImportValue
                | GlobalKind::ImportNamespace
                | GlobalKind::ImportType
                | GlobalKind::TypeName => {}
            }
        }
        let mut type_names: Vec<String> = self.module.own_types.keys().cloned().collect();
        type_names.sort();
        for name in type_names {
            if name.starts_with('_') {
                continue;
            }
            if let Some(export) = self.module.own_types.get(&name).cloned() {
                interface.types.insert(name, export);
            }
        }
        let mut reexports: Vec<String> = self.module.reexports.iter().cloned().collect();
        reexports.sort();
        for name in reexports {
            if name.starts_with('_') {
                continue;
            }
            let Some(binding) = self.module.globals.get(&name).cloned() else {
                continue;
            };
            match binding.kind {
                GlobalKind::ImportValue => {
                    let ty = self.resolve_deep(&binding.ty);
                    interface.exports.insert(name, ty);
                }
                GlobalKind::ImportType => {
                    if let Some(export) = binding.type_export {
                        interface.types.insert(name, export);
                    }
                }
                _ => {}
            }
        }
        interface
    }

    /// Refresh the persistent root module interface from its accumulated
    /// globals and type declarations and publish it in the world registry.
    fn finish_repl_interface(&mut self) -> ModuleInterface {
        let interface = self.build_module_interface();
        self.module.interface = interface.clone();
        self.world.register_interface(self.module.namespace_id, interface.clone());
        interface
    }

    /// Check one REPL input incrementally against an already-populated module
    /// context (accumulated globals, functions, types, and imports). Only the
    /// new statements are predeclared and checked; existing bindings remain.
    pub(crate) fn check_repl_input(&mut self, stmts: &[Stmt], imports: &[ImportDeclSpec]) {
        self.repl_declared.clear();
        // Bindings persisted from earlier REPL inputs are already initialized;
        // only bindings introduced by this input start unassigned.
        self.top_flow = FlowState::new();
        for (name, binding) in &self.module.globals {
            if matches!(
                binding.kind,
                GlobalKind::OwnValue
                    | GlobalKind::OwnFunction
                    | GlobalKind::OwnInferred
                    | GlobalKind::ImportValue
                    | GlobalKind::ImportNamespace
                    | GlobalKind::ImportType
            ) {
                self.top_flow.assigned.insert(name.clone());
            }
        }
        self.register_import_bindings(imports);
        self.module.own_names.extend(collect_bindings(stmts));
        let mut pending_types: Vec<PendingTypeDecl> = Vec::new();
        for stmt in stmts {
            match &stmt.kind {
                StmtKind::RecordDecl { name, type_params, fields } => {
                    let defs = self.parse_type_params_defs(type_params);
                    self.collect_type_placeholder(
                        PendingTypeDecl::Record {
                            name: name.clone(),
                            line: stmt.line,
                            type_param_defs: defs,
                            fields: fields.clone(),
                        },
                        &mut pending_types,
                    );
                }
                StmtKind::EnumDecl { name, type_params, variants } => {
                    let defs = self.parse_type_params_defs(type_params);
                    self.collect_type_placeholder(
                        PendingTypeDecl::Enum {
                            name: name.clone(),
                            line: stmt.line,
                            type_param_defs: defs,
                            variants: variants.clone(),
                        },
                        &mut pending_types,
                    );
                }
                _ => {}
            }
        }
        self.resolve_pending_types(&pending_types);
        let mut pending: Vec<PendingFn> = Vec::new();
        self.predeclare_top_stmts(stmts, true, &mut pending);
        self.detect_recursive_unannotated(&pending);
        self.check_stmts(stmts);
        for p in &pending {
            self.check_pending_function(p);
        }
        for p in &pending {
            if let Some(old_ty) = &p.redeclared_old {
                let _ = self.function_redeclaration_compatible(
                    &p.name,
                    old_ty,
                    &p.function_ty,
                    Site::line(p.line),
                );
            }
        }
        self.report_unresolved_vars();
        // Resolve every persisted binding before publishing the interface so
        // no solver-local type variables escape the input's solver.
        self.resolve_module_globals_deep();
        let _ = self.finish_repl_interface();
    }

    pub(crate) fn resolve_module_globals_deep(&mut self) {
        let keys: Vec<String> = self.module.globals.keys().cloned().collect();
        for key in keys {
            let Some(ty) = self.module.globals.get(&key).map(|binding| binding.ty.clone()) else {
                continue;
            };
            let resolved = self.resolve_deep(&ty);
            if let Some(binding) = self.module.globals.get_mut(&key) {
                binding.ty = resolved;
            }
        }
    }

    /// Rebuild and publish the module interface from the current globals and
    /// type declarations (used after runtime-error binding reconciliation).
    pub(crate) fn refresh_repl_interface(&mut self) {
        let _ = self.finish_repl_interface();
    }

    /// True if any persisted global or exported interface type still contains
    /// a solver-local type variable.
    pub(crate) fn persisted_types_have_var(&self) -> bool {
        self.module
            .globals
            .values()
            .any(|binding| ty_contains_var(&binding.ty))
            || self
                .module
                .interface
                .exports
                .values()
                .any(ty_contains_var)
    }

    fn function_redeclaration_compatible(
        &mut self,
        name: &str,
        old_ty: &Ty,
        new_ty: &Ty,
        site: Site,
    ) -> bool {
        let old_resolved = self.resolve_deep(old_ty);
        let new_resolved = self.resolve_deep(new_ty);
        if old_resolved == new_resolved {
            return true;
        }
        match (&old_resolved, &new_resolved) {
            (Ty::GenericFn(old_g), Ty::GenericFn(new_g)) => {
                self.generic_redeclaration_compatible(name, old_g, new_g, site)
            }
            (Ty::GenericFn(_), _) | (_, Ty::GenericFn(_)) => {
                self.emit_redeclaration_mismatch(&old_resolved, &new_resolved, site);
                false
            }
            _ => self.require_assign(&new_resolved, &old_resolved, site),
        }
    }

    fn emit_redeclaration_mismatch(&mut self, old_ty: &Ty, new_ty: &Ty, site: Site) {
        let (expected, found) = match (old_ty, new_ty) {
            (Ty::GenericFn(old_g), Ty::GenericFn(new_g)) => (
                Ty::Function(Rc::new(old_g.sig.clone())),
                Ty::Function(Rc::new(new_g.sig.clone())),
            ),
            (Ty::GenericFn(old_g), _) => (
                Ty::Function(Rc::new(old_g.sig.clone())),
                new_ty.clone(),
            ),
            (_, Ty::GenericFn(new_g)) => (
                old_ty.clone(),
                Ty::Function(Rc::new(new_g.sig.clone())),
            ),
            _ => (old_ty.clone(), new_ty.clone()),
        };
        self.emit_type_error(site, UnifyError::Mismatch(expected, found));
    }

    fn generic_redeclaration_compatible(
        &mut self,
        name: &str,
        old: &GenericFnInfo,
        new: &GenericFnInfo,
        site: Site,
    ) -> bool {
        if old.sig.is_async != new.sig.is_async
            || old.sig.allow_keywords != new.sig.allow_keywords
            || old.sig.params.len() != new.sig.params.len()
            || old.sig.variadic.is_some() != new.sig.variadic.is_some()
            || old.type_params.len() != new.type_params.len()
        {
            self.emit_redeclaration_mismatch(
                &Ty::GenericFn(Rc::new(old.clone())),
                &Ty::GenericFn(Rc::new(new.clone())),
                site,
            );
            return false;
        }
        for (old_p, new_p) in old.sig.params.iter().zip(new.sig.params.iter()) {
            if old_p.optional != new_p.optional {
                self.emit_redeclaration_mismatch(
                    &Ty::GenericFn(Rc::new(old.clone())),
                    &Ty::GenericFn(Rc::new(new.clone())),
                    site,
                );
                return false;
            }
        }
        if old.special != new.special {
            self.emit_redeclaration_mismatch(
                &Ty::GenericFn(Rc::new(old.clone())),
                &Ty::GenericFn(Rc::new(new.clone())),
                site,
            );
            return false;
        }
        for (old_tp, new_tp) in old.type_params.iter().zip(new.type_params.iter()) {
            // New declaration must accept at least every type argument the
            // persisted declaration accepted, so its constraints must be a
            // subset of the old constraints.
            if !old_tp.constraints.contains(new_tp.constraints) {
                let old_desc = if old_tp.constraints.is_empty() {
                    "no constraints".to_string()
                } else {
                    old_tp.constraints.describe()
                };
                let new_desc = if new_tp.constraints.is_empty() {
                    "no constraints".to_string()
                } else {
                    new_tp.constraints.describe()
                };
                self.error_at(
                    site,
                    format!(
                        "generic function '{}' redeclaration strengthens constraints on type parameter '{}': persisted declaration guaranteed {}, new declaration requires {}",
                        name,
                        old_tp.name,
                        old_desc,
                        new_desc
                    ),
                );
                return false;
            }
        }
        let old_map: HashMap<u32, Ty> = old
            .type_params
            .iter()
            .map(|p| {
                (
                    p.id,
                    Ty::GenericParam {
                        id: p.id,
                        name: p.name.clone(),
                        constraints: p.constraints,
                    },
                )
            })
            .collect();
        let new_map: HashMap<u32, Ty> = old
            .type_params
            .iter()
            .zip(new.type_params.iter())
            .map(|(old_p, new_p)| {
                (
                    new_p.id,
                    Ty::GenericParam {
                        id: old_p.id,
                        name: old_p.name.clone(),
                        constraints: old_p.constraints,
                    },
                )
            })
            .collect();
        let old_sig = normalize_generic_sig(&old.sig, &old_map);
        let new_sig = normalize_generic_sig(&new.sig, &new_map);
        let mut trial = Solver::default();
        let check = assign(
            &Ty::Function(Rc::new(new_sig)),
            &Ty::Function(Rc::new(old_sig)),
            &mut trial,
            &*self.world,
        );
        if check.is_err() {
            self.emit_redeclaration_mismatch(
                &Ty::GenericFn(Rc::new(old.clone())),
                &Ty::GenericFn(Rc::new(new.clone())),
                site,
            );
            return false;
        }
        true
    }

    fn parse_type_params_defs(&mut self, params: &[TypeParam]) -> Vec<TypeParamDef> {
        let mut defs = Vec::new();
        let mut seen = HashSet::new();
        for p in params {
            let site = self.site_type_param(p);
            if !seen.insert(p.name.clone()) {
                self.error_at(site, format!("duplicate type parameter '{}'", p.name));
                continue;
            }
            let mut constraints = Constraints::NONE;
            for c in &p.constraints {
                match c.as_str() {
                    "Eq" => constraints = constraints.union(Constraints::EQ),
                    "Ord" => constraints = constraints.union(Constraints::ORD),
                    "Key" => constraints = constraints.union(Constraints::KEY),
                    other => {
                        self.error_at(
                            site,
                            format!(
                                "unknown generic constraint '{}' (expected Eq, Ord, or Key)",
                                other
                            ),
                        );
                    }
                }
            }
            defs.push(self.world.alloc_type_param(&p.name, constraints));
        }
        defs
    }

    fn collect_type_placeholder(&mut self, decl: PendingTypeDecl, pending: &mut Vec<PendingTypeDecl>) {
        let (name, line) = match &decl {
            PendingTypeDecl::Record { name, line, .. } => (name.clone(), *line),
            PendingTypeDecl::Enum { name, line, .. } => (name.clone(), *line),
        };
        if self.module.own_types.contains_key(&name)
            || self.is_reserved_type_name(&name)
            || self.module.globals.get(&name).is_some_and(|g| {
                matches!(
                    g.kind,
                    GlobalKind::OwnValue
                        | GlobalKind::OwnFunction
                        | GlobalKind::OwnInferred
                        | GlobalKind::ImportValue
                        | GlobalKind::ImportNamespace
                        | GlobalKind::ImportType
                )
            })
        {
            self.error_at(Site::line(line), format!("duplicate type declaration '{}'", name));
            return;
        }
        let export = match &decl {
            PendingTypeDecl::Record { type_param_defs, .. } => {
                let id = self.world.add_record(RecordDecl {
                    id: 0,
                    name: name.clone(),
                    type_params: type_param_defs.clone(),
                    fields: Vec::new(),
                });
                TypeExport::Record(id, name.clone())
            }
            PendingTypeDecl::Enum { type_param_defs, .. } => {
                let id = self.world.add_enum(EnumDecl {
                    id: 0,
                    name: name.clone(),
                    type_params: type_param_defs.clone(),
                    variants: Vec::new(),
                });
                TypeExport::Enum(id, name.clone())
            }
        };
        self.module.own_types.insert(name.clone(), export.clone());
        self.module.globals.insert(
            name.clone(),
            super::GlobalBinding {
                ty: Ty::Any,
                kind: GlobalKind::TypeName,
                type_export: Some(export),
                namespace_id: None,
                namespace_display: None,
                namespace_boundary: false,
                annotated: true,
            },
        );
        pending.push(decl);
    }

    fn resolve_pending_types(&mut self, pending: &[PendingTypeDecl]) {
        for decl in pending {
            match decl {
                PendingTypeDecl::Record { name, line, type_param_defs, fields } => {
                    let mut scope = HashMap::new();
                    let mut def_scope = HashMap::new();
                    for d in type_param_defs {
                        scope.insert(
                            d.name.clone(),
                            Ty::GenericParam {
                                id: d.id,
                                name: d.name.clone(),
                                constraints: d.constraints,
                            },
                        );
                        def_scope.insert(d.name.clone(), d.clone());
                    }
                    self.module.type_scopes.push(scope);
                    self.module.type_param_scopes.push(def_scope);
                    let Some(TypeExport::Record(id, _)) = self.module.own_types.get(name).cloned()
                    else {
                        self.module.type_scopes.pop();
                        self.module.type_param_scopes.pop();
                        continue;
                    };
                    let mut seen = HashSet::new();
                    let mut resolved = Vec::new();
                    for f in fields {
                        let site = self.site_line(f.line);
                        if !seen.insert(f.name.clone()) {
                            self.error_at(
                                site,
                                format!("duplicate field '{}' in record {}", f.name, name),
                            );
                        }
                        let ty = match &f.ty {
                            Some(t) => {
                                self.resolve_type(t, super::types::TypeMode::Annotation)
                            }
                            None => {
                                self.error_at(
                                    site,
                                    format!(
                                        "record field '{}' must have an explicit type annotation",
                                        f.name
                                    ),
                                );
                                Ty::Any
                            }
                        };
                        resolved.push(FieldDef { name: f.name.clone(), ty, line: f.line });
                    }
                    self.world.records[id as usize].fields = resolved;
                    let _ = line;
                    self.module.type_scopes.pop();
                    self.module.type_param_scopes.pop();
                }
                PendingTypeDecl::Enum { name, line, type_param_defs, variants } => {
                    let mut scope = HashMap::new();
                    let mut def_scope = HashMap::new();
                    for d in type_param_defs {
                        scope.insert(
                            d.name.clone(),
                            Ty::GenericParam {
                                id: d.id,
                                name: d.name.clone(),
                                constraints: d.constraints,
                            },
                        );
                        def_scope.insert(d.name.clone(), d.clone());
                    }
                    self.module.type_scopes.push(scope);
                    self.module.type_param_scopes.push(def_scope);
                    let Some(TypeExport::Enum(id, _)) = self.module.own_types.get(name).cloned()
                    else {
                        self.module.type_scopes.pop();
                        self.module.type_param_scopes.pop();
                        continue;
                    };
                    if variants.is_empty() {
                        self.error_at(
                            Site::line(*line),
                            "enum declaration must declare at least one variant",
                        );
                    }
                    let mut seen_variants = HashSet::new();
                    let mut resolved_variants = Vec::new();
                    for v in variants {
                        if !seen_variants.insert(v.name.clone()) {
                            self.error_at(
                                Site::line(*line),
                                format!("duplicate variant '{}' in enum {}", v.name, name),
                            );
                        }
                        let mut seen_fields = HashSet::new();
                        let mut fields = Vec::new();
                        for f in &v.fields {
                            let site = self.site_line(f.line);
                            if !seen_fields.insert(f.name.clone()) {
                                self.error_at(
                                    site,
                                    format!(
                                        "duplicate field '{}' in variant '{}'",
                                        f.name, v.name
                                    ),
                                );
                            }
                            let ty = match &f.ty {
                                Some(t) => {
                                    self.resolve_type(t, super::types::TypeMode::Annotation)
                                }
                                None => {
                                    self.error_at(
                                        site,
                                        format!(
                                            "enum payload field '{}' must have an explicit type annotation",
                                            f.name
                                        ),
                                    );
                                    Ty::Any
                                }
                            };
                            fields.push(FieldDef { name: f.name.clone(), ty, line: f.line });
                        }
                        resolved_variants.push(VariantDef {
                            name: v.name.clone(),
                            fields,
                            line: v.fields.first().map(|f| f.line).unwrap_or(*line),
                        });
                    }
                    self.world.enums[id as usize].variants = resolved_variants;
                    self.module.type_scopes.pop();
                    self.module.type_param_scopes.pop();
                }
            }
        }
    }

    fn predeclare_top_stmts(&mut self, stmts: &[Stmt], direct_top: bool, pending: &mut Vec<PendingFn>) {
        for stmt in stmts {
            match &stmt.kind {
                StmtKind::RecordDecl { name, .. } => {
                    if !direct_top {
                        self.error_at(
                            Site::line(stmt.line),
                            format!("record '{}' must be declared at module top level", name),
                        );
                    }
                }
                StmtKind::EnumDecl { name, .. } => {
                    if !direct_top {
                        self.error_at(
                            Site::line(stmt.line),
                            format!("enum '{}' must be declared at module top level", name),
                        );
                    }
                }
                StmtKind::FnDef { name, type_params, params, return_type, body, is_async, .. } => {
                    self.predeclare_top_fn(
                        name,
                        type_params,
                        params,
                        return_type.as_deref(),
                        body,
                        *is_async,
                        stmt.line,
                        pending,
                    );
                }
                StmtKind::TypedBinding { name, ty, value } => {
                    let resolved = self.resolve_type(ty, super::types::TypeMode::Annotation);
                    self.predeclare_top_typed(name, resolved, stmt.line);
                    self.scan_top_expr(value, pending);
                }
                StmtKind::If { cond, then_body, else_body } => {
                    self.scan_top_expr(cond, pending);
                    self.predeclare_top_stmts(then_body, false, pending);
                    self.predeclare_top_stmts(else_body, false, pending);
                }
                StmtKind::While { cond, body } => {
                    self.scan_top_expr(cond, pending);
                    self.predeclare_top_stmts(body, false, pending);
                }
                StmtKind::For { iter, body, .. } => {
                    self.scan_top_expr(iter, pending);
                    self.predeclare_top_stmts(body, false, pending);
                }
                StmtKind::Try { try_body, catch_body, finally_body, .. } => {
                    self.predeclare_top_stmts(try_body, false, pending);
                    if let Some(b) = catch_body {
                        self.predeclare_top_stmts(b, false, pending);
                    }
                    if let Some(b) = finally_body {
                        self.predeclare_top_stmts(b, false, pending);
                    }
                }
                StmtKind::Assign { value, .. } => self.scan_top_expr(value, pending),
                StmtKind::Expr(e) => self.scan_top_expr(e, pending),
                StmtKind::Return(Some(e)) => self.scan_top_expr(e, pending),
                StmtKind::Throw(e) => self.scan_top_expr(e, pending),
                StmtKind::Import { .. }
                | StmtKind::FromImport { .. }
                | StmtKind::Return(None)
                | StmtKind::Break
                | StmtKind::Continue => {}
            }
        }
    }

    fn scan_top_expr(&mut self, expr: &Expr, pending: &mut Vec<PendingFn>) {
        match &expr.kind {
            ExprKind::Match { scrutinee, arms } => {
                self.scan_top_expr(scrutinee, pending);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.scan_top_expr(g, pending);
                    }
                    match &arm.body {
                        MatchBody::Expr(e) => self.scan_top_expr(e, pending),
                        MatchBody::Block(stmts) => self.predeclare_top_stmts(stmts, false, pending),
                    }
                }
            }
            ExprKind::IfExpr { cond, then_expr, else_expr } => {
                self.scan_top_expr(cond, pending);
                self.scan_top_expr(then_expr, pending);
                self.scan_top_expr(else_expr, pending);
            }
            ExprKind::List(items) => {
                for e in items {
                    self.scan_top_expr(e, pending);
                }
            }
            ExprKind::Map(pairs) => {
                for (k, v) in pairs {
                    self.scan_top_expr(k, pending);
                    self.scan_top_expr(v, pending);
                }
            }
            ExprKind::Unary(_, e) | ExprKind::Paren(e) | ExprKind::TypeTest { value: e, .. } => {
                self.scan_top_expr(e, pending);
            }
            ExprKind::Binary(_, l, r) => {
                self.scan_top_expr(l, pending);
                self.scan_top_expr(r, pending);
            }
            ExprKind::Call(callee, args) => {
                self.scan_top_expr(callee, pending);
                for a in args {
                    self.scan_top_expr(&a.expr, pending);
                }
            }
            ExprKind::Index(base, key) => {
                self.scan_top_expr(base, pending);
                self.scan_top_expr(key, pending);
            }
            ExprKind::Slice { object, start, stop, step } => {
                self.scan_top_expr(object, pending);
                for part in [start, stop, step].into_iter().flatten() {
                    self.scan_top_expr(part, pending);
                }
            }
            ExprKind::Get(base, _) => self.scan_top_expr(base, pending),
            ExprKind::Construct { head, fields } => {
                self.scan_top_expr(head, pending);
                for (_, v) in fields {
                    self.scan_top_expr(v, pending);
                }
            }
            ExprKind::FormattedString(parts) => {
                for p in parts {
                    if let FormattedPart::Expr(e) = p {
                        self.scan_top_expr(e, pending);
                    }
                }
            }
            ExprKind::Function { .. }
            | ExprKind::Var(_)
            | ExprKind::NoneLit
            | ExprKind::BoolLit(_)
            | ExprKind::NumberLit(_)
            | ExprKind::StrLit(_)
            | ExprKind::BytesLit(_) => {}
        }
    }

    fn is_reserved_type_name(&self, name: &str) -> bool {
        matches!(
            name,
            "none" | "bool" | "int" | "float" | "string" | "bytes" | "error" | "never" | "any"
                | "list" | "map" | "cell" | "task" | "channel" | "iterator" | "file"
                | "process" | "process_input" | "process_output"
        ) || self.world.prelude.contains_key(name)
    }

    fn predeclare_top_typed(&mut self, name: &str, ty: Ty, line: usize) {
        if let Some(existing) = self.module.globals.get(name).cloned() {
            match existing.kind {
                GlobalKind::ImportValue
                | GlobalKind::ImportNamespace
                | GlobalKind::ImportType => {
                    self.error_at(
                        Site::line(line),
                        format!("cannot bind '{}': already bound by an import", name),
                    );
                    return;
                }
                GlobalKind::TypeName => {
                    self.error_at(Site::line(line), format!("duplicate declaration '{}' in this module", name));
                    return;
                }
                GlobalKind::OwnValue | GlobalKind::OwnInferred => {
                    let site = Site::line(line);
                    if !self.try_assign(&ty, &existing.ty) {
                        self.error_at(
                            site,
                            format!("type mismatch for binding '{}': expected {}, found {}", name, existing.ty, ty),
                        );
                    }
                    if let Some(binding) = self.module.globals.get_mut(name) {
                        binding.annotated = true;
                    }
                    return;
                }
                GlobalKind::OwnFunction => {
                    self.error_at(Site::line(line), format!("duplicate declaration '{}' in this module", name));
                    return;
                }
            }
        }
        self.module.globals.insert(
            name.to_string(),
            super::GlobalBinding {
                ty,
                kind: GlobalKind::OwnValue,
                type_export: None,
                namespace_id: None,
                namespace_display: None,
                namespace_boundary: false,
                annotated: true,
            },
        );
    }

    fn predeclare_top_fn(
        &mut self,
        name: &str,
        type_params: &[TypeParam],
        params: &[Param],
        return_type: Option<&levitas_syntax::ast::Type>,
        body: &[Stmt],
        is_async: bool,
        line: usize,
        pending: &mut Vec<PendingFn>,
    ) {
        let exported = !name.starts_with('_');
        let mut repl_redeclared: Option<Ty> = None;
        let already_declared_in_input = self.repl_mode && self.repl_declared.contains(name);
        if self.repl_mode {
            self.repl_declared.insert(name.to_string());
        }
        if let Some(existing) = self.module.globals.get(name).cloned() {
            if matches!(
                existing.kind,
                GlobalKind::ImportValue | GlobalKind::ImportNamespace | GlobalKind::ImportType
            ) {
                self.error_at(
                    Site::line(line),
                    format!("cannot bind '{}': already bound by an import", name),
                );
            } else if self.repl_mode
                && !already_declared_in_input
                && existing.kind == GlobalKind::OwnFunction
            {
                // REPL root functions may be redeclared in a later input when
                // the new signature is compatible with the persisted one.
                repl_redeclared = Some(existing.ty);
            } else {
                self.error_at(
                    Site::line(line),
                    format!("duplicate declaration '{}' in this module", name),
                );
            }
        }
        if self.module.own_types.contains_key(name) {
            self.error_at(Site::line(line), format!("duplicate declaration '{}' in this module", name));
        }
        let defs = self.push_type_params(type_params, line);
        let type_param_map = self.module.type_scopes.last().cloned().unwrap_or_default();
        let mut param_tys = Vec::new();
        let mut all_params_annotated = true;
        let mut missing_reported = false;
        for p in params {
            match &p.ty {
                Some(t) => {
                    let ty = self.resolve_type(t, super::types::TypeMode::Annotation);
                    param_tys.push(ty);
                }
                None => {
                    all_params_annotated = false;
                    let site = Site::line(p.line);
                    if exported {
                        self.error_at(
                            site,
                            format!(
                                "exported function '{}' requires an explicit type annotation for parameter '{}'",
                                name, p.name
                            ),
                        );
                        missing_reported = true;
                    }
                    let v = self.fresh_var(
                        Constraints::NONE,
                        format!(
                            "cannot infer type of parameter '{}' in function '{}'; add a type annotation",
                            p.name, name
                        ),
                        site,
                    );
                    param_tys.push(v);
                }
            }
        }
        let ret_ty = match return_type {
            Some(t) => self.resolve_type(t, super::types::TypeMode::Annotation),
            None => {
                let site = Site::line(line);
                if exported {
                    self.error_at(
                        site,
                        format!("exported function '{}' requires an explicit return type annotation", name),
                    );
                    missing_reported = true;
                }
                self.fresh_var(
                    Constraints::NONE,
                    format!(
                        "cannot infer return type of function '{}'; add a type annotation",
                        name
                    ),
                    site,
                )
            }
        };
        let ret_annotated = return_type.is_some();
        self.pop_type_params();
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
            name: Some(name.to_string()),
        };
        let function_ty = if defs.is_empty() {
            Ty::Function(Rc::new(sig))
        } else {
            let id = self.world.alloc_fn_id();
            Ty::GenericFn(Rc::new(GenericFnInfo {
                id,
                name: name.to_string(),
                type_params: defs.clone(),
                sig,
                special: None,
            }))
        };
        // Install the new signature before checking the body so recursive
        // references in the body (and later statements in the input) resolve
        // against the new declaration. Compatibility with the persisted
        // signature is checked after the body resolves its type variables;
        // any mismatch rejects and rolls back the whole input transactionally.
        let redeclared_old = repl_redeclared.clone();
        self.module.globals.insert(
            name.to_string(),
            super::GlobalBinding {
                ty: function_ty.clone(),
                kind: GlobalKind::OwnFunction,
                type_export: None,
                namespace_id: None,
                namespace_display: None,
                namespace_boundary: false,
                annotated: all_params_annotated && ret_annotated,
            },
        );
        self.module.predeclared_functions.insert(name.to_string());
        pending.push(PendingFn {
            name: name.to_string(),
            type_param_defs: defs,
            type_param_map,
            params: params.to_vec(),
            param_tys,
            ret_ty,
            all_params_annotated,
            ret_annotated,
            is_async,
            body: body.to_vec(),
            line,
            function_ty,
            missing_annotation_reported: missing_reported,
            redeclared_old,
        });
    }

    fn detect_recursive_unannotated(&mut self, pending: &[PendingFn]) {
        let by_name: HashMap<String, usize> = pending
            .iter()
            .enumerate()
            .map(|(i, p)| (p.name.clone(), i))
            .collect();
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); pending.len()];
        for (i, p) in pending.iter().enumerate() {
            if p.all_params_annotated && p.ret_annotated {
                continue;
            }
            let locals = collect_function_locals(Some(&p.name), &p.params, &p.body);
            let mut refs = HashSet::new();
            for param in &p.params {
                if let Some(d) = &param.default {
                    collect_expr_var_refs(d, &mut refs);
                }
            }
            collect_stmt_var_refs(&p.body, &mut refs);
            for r in refs {
                if r != p.name && locals.contains(&r) {
                    continue;
                }
                if let Some(&j) = by_name.get(&r) {
                    edges[i].push(j);
                }
            }
        }
        // Find nodes participating in any cycle via reachability.
        let mut in_cycle = vec![false; pending.len()];
        for start in 0..pending.len() {
            let mut stack = vec![start];
            let mut seen = vec![false; pending.len()];
            while let Some(node) = stack.pop() {
                for &next in &edges[node] {
                    if next == start {
                        in_cycle[start] = true;
                    }
                    if !seen[next] {
                        seen[next] = true;
                        stack.push(next);
                    }
                }
            }
        }
        for (i, p) in pending.iter().enumerate() {
            if in_cycle[i]
                && !(p.all_params_annotated && p.ret_annotated)
                && !p.missing_annotation_reported
            {
                self.error_at(
                    Site::line(p.line),
                    format!(
                        "recursive function '{}' requires explicit type annotations for all parameters and return type",
                        p.name
                    ),
                );
            }
        }
    }
}

fn normalize_generic_sig(sig: &FuncType, map: &HashMap<u32, Ty>) -> FuncType {
    let mut out = sig.clone();
    for p in &mut out.params {
        p.ty = subst(&p.ty, map);
    }
    if let Some(rest) = &mut out.variadic {
        rest.ty = subst(&rest.ty, map);
    }
    out.ret = subst(&out.ret, map);
    out
}

fn sig_contains_var(sig: &FuncType) -> bool {
    sig.params.iter().any(|p| ty_contains_var(&p.ty))
        || sig
            .variadic
            .as_ref()
            .is_some_and(|rest| ty_contains_var(&rest.ty))
        || ty_contains_var(&sig.ret)
}

fn ty_contains_var(ty: &Ty) -> bool {
    match ty {
        Ty::Var(_) => true,
        Ty::List(t)
        | Ty::Task(t)
        | Ty::Channel(t)
        | Ty::Cell(t)
        | Ty::Iterator(t)
        | Ty::Optional(t) => ty_contains_var(t),
        Ty::Map(k, v) => ty_contains_var(k) || ty_contains_var(v),
        Ty::Record(_, _, args) | Ty::Enum(_, _, args) => args.iter().any(ty_contains_var),
        Ty::Function(sig) => sig_contains_var(sig),
        Ty::GenericFn(info) => sig_contains_var(&info.sig),
        Ty::Overload(info) => info.candidates.iter().any(|c| sig_contains_var(&c.sig)),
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
