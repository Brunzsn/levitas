//! Module graph loading, import declaration handling, and REPL import
//! preparation. Graph loading stays on `Interpreter` because lazy native
//! module initialization must call the interpreter's host context; all module
//! state itself is owned by `ModuleLoader`.

use super::paths::{canonical_identity, mapped_module_path};
use crate::interpreter::{host_err, Interpreter};
use levitas_analysis::bindings::collect_block_bindings;
use levitas_core::error::{err_kind, IResult};
use levitas_syntax::ast::{Stmt, StmtKind};
use levitas_syntax::snapshot::{ModuleSnapshot, SnapshotResolution};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

#[derive(Clone)]
pub(in crate::interpreter) enum ImportKind {
    Import { binding: String },
    From { items: Vec<(String, String)> },
}

#[derive(Clone)]
pub(in crate::interpreter) struct ImportDeclInfo {
    pub(in crate::interpreter) dotted: String,
    pub(in crate::interpreter) kind: ImportKind,
    pub(in crate::interpreter) dep_id: Option<usize>,
    /// True when this declaration is an `export from` re-export.
    pub(in crate::interpreter) reexport: bool,
}

impl ImportDeclInfo {
    pub(in crate::interpreter) fn bindings(&self) -> Vec<String> {
        match &self.kind {
            ImportKind::Import { binding } => vec![binding.clone()],
            ImportKind::From { items } => items.iter().map(|(_, b)| b.clone()).collect(),
        }
    }
}

#[derive(Clone)]
pub(in crate::interpreter) struct LoadedModule {
    pub(in crate::interpreter) id: usize,
    pub(in crate::interpreter) stmts: Vec<Stmt>,
    pub(in crate::interpreter) decls: Vec<ImportDeclInfo>,
}

/// Build the `id -> position` index for a loaded-module table once, so
/// init planning/progress look modules up in O(1) instead of scanning
/// the Vec per module. First entry wins for a duplicate id, matching
/// linear first-match semantics; the Vec itself is retained for
/// load-order iteration.
pub(in crate::interpreter) fn loaded_module_index(loaded: &[LoadedModule]) -> HashMap<usize, usize> {
    let mut by_id = HashMap::with_capacity(loaded.len());
    for (pos, lm) in loaded.iter().enumerate() {
        by_id.entry(lm.id).or_insert(pos);
    }
    by_id
}

pub(in crate::interpreter) struct LoadFrame {
    pub(in crate::interpreter) identity: String,
    pub(in crate::interpreter) display: String,
}

/// In-progress module load chain (`load_module_graph` recursion) with an
/// identity -> stack-position index for O(1) cycle checks. The Vec keeps
/// load order for cycle messages; the map mirrors it (identities on the
/// stack are unique: a repeat is reported as a cycle before it is pushed).
pub(in crate::interpreter) struct LoadStack {
    pub(in crate::interpreter) frames: Vec<LoadFrame>,
    pub(in crate::interpreter) pos_by_identity: HashMap<String, usize>,
}

impl LoadStack {
    pub(in crate::interpreter) fn new() -> Self {
        Self { frames: Vec::new(), pos_by_identity: HashMap::new() }
    }

    pub(in crate::interpreter) fn with_root(frame: LoadFrame) -> Self {
        let mut stack = Self::new();
        stack.push(frame);
        stack
    }

    pub(in crate::interpreter) fn push(&mut self, frame: LoadFrame) {
        let pos = self.frames.len();
        self.pos_by_identity.insert(frame.identity.clone(), pos);
        self.frames.push(frame);
    }

    pub(in crate::interpreter) fn pop(&mut self) {
        if let Some(frame) = self.frames.pop() {
            self.pos_by_identity.remove(&frame.identity);
        }
    }

    pub(in crate::interpreter) fn position(&self, identity: &str) -> Option<usize> {
        self.pos_by_identity.get(identity).copied()
    }
}


pub(in crate::interpreter) fn reexport_names(decls: &[ImportDeclInfo]) -> HashSet<String> {
    let mut out = HashSet::new();
    for decl in decls {
        if !decl.reexport {
            continue;
        }
        if let ImportKind::From { items } = &decl.kind {
            for (_, binding) in items {
                out.insert(binding.clone());
            }
        }
    }
    out
}

pub(in crate::interpreter) fn extract_import_decls(stmts: &[Stmt]) -> Vec<ImportDeclInfo> {
    let mut out = Vec::new();
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Import { module, alias } => {
                let dotted = module.join(".");
                let binding = alias.clone().unwrap_or_else(|| module.last().cloned().unwrap_or_default());
                out.push(ImportDeclInfo { dotted, kind: ImportKind::Import { binding }, dep_id: None, reexport: false });
            }
            StmtKind::FromImport { module, items, exported } => {
                let dotted = module.join(".");
                let items = items.iter().map(|(name, alias)| (name.clone(), alias.clone().unwrap_or_else(|| name.clone()))).collect();
                out.push(ImportDeclInfo { dotted, kind: ImportKind::From { items }, dep_id: None, reexport: *exported });
            }
            _ => {}
        }
    }
    out
}
pub(in crate::interpreter) fn validate_import_decls(stmts: &[Stmt], decls: &[ImportDeclInfo]) -> IResult<()> {
    let mut seen: HashSet<String> = HashSet::new();
    for decl in decls {
        for binding in decl.bindings() {
            if !seen.insert(binding.clone()) {
                return Err(err_kind(0, "value", format!("duplicate import binding '{}'", binding)));
            }
        }
    }
    let mut own: HashSet<String> = HashSet::new();
    collect_block_bindings(stmts, &mut own);
    for decl in decls {
        for binding in decl.bindings() {
            if own.contains(&binding) {
                return Err(err_kind(0, "value", format!("cannot bind import name '{}': already defined in this module", binding)));
            }
        }
    }
    Ok(())
}

impl Interpreter {
    pub(in crate::interpreter) fn load_module_graph(
        &mut self,
        loaded: &mut Vec<LoadedModule>,
        stack: &mut LoadStack,
        importer_identity: Option<&str>,
        dotted: &str,
        root: &Path,
        snapshot: &ModuleSnapshot,
    ) -> IResult<usize> {
        let segments: Vec<&str> = dotted.split('.').collect();
        let is_native_name = segments.first() == Some(&"std") || self.loader.native_modules.contains_key(dotted);
        if is_native_name {
            let identity = format!("native:{}", dotted);
            if let Some(pos) = stack.position(&identity) {
                let mut names: Vec<String> = stack.frames[pos..].iter().map(|f| f.display.clone()).collect();
                names.push(stack.frames[pos].display.clone());
                return Err(err_kind(0, "value", format!("circular import: {}", names.join(" -> "))));
            }
            if let Some(id) = self.loader.module_cache.get(&identity) { return Ok(*id); }
            let mapped = mapped_module_path(root, &segments);
            let Some(module) = self.loader.native_modules.get(dotted).cloned() else {
                return Err(err_kind(0, "io", format!("module '{}' not found (expected {})", dotted, mapped.display())));
            };
            let exports = self
                .native_module_exports(dotted, &module)
                .map_err(|e| host_err(0, &e))?;
            let id = self
                .install_native_module_env(dotted, identity, exports)
                .map_err(|err| err_kind(0, "value", format!("module '{}': {}", dotted, err)))?;
            loaded.push(LoadedModule { id, stmts: Vec::new(), decls: Vec::new() });
            return Ok(id);
        }
        if let Some(resolution) = snapshot.resolution_for(importer_identity, dotted) {
            match resolution {
                SnapshotResolution::Source(index) => {
                    let source = snapshot.source(index).cloned().ok_or_else(|| {
                        err_kind(0, "value", "internal error: module snapshot source missing")
                    })?;
                    let identity = source.identity;
                    let stmts = source.stmts;
                    let display = if source.display.is_empty() {
                        dotted.to_string()
                    } else {
                        source.display
                    };
                    if let Some(pos) = stack.position(&identity) {
                        let mut names: Vec<String> = stack.frames[pos..].iter().map(|f| f.display.clone()).collect();
                        names.push(stack.frames[pos].display.clone());
                        return Err(err_kind(0, "value", format!("circular import: {}", names.join(" -> "))));
                    }
                    if let Some(id) = self.loader.module_cache.get(&identity) { return Ok(*id); }
                    let id = self
                        .loader
                        .alloc_module_env(display.clone(), Rc::from(identity.as_str()));
                    let pos = loaded.len();
                    loaded.push(LoadedModule { id, stmts, decls: Vec::new() });
                    let decls = extract_import_decls(&loaded[pos].stmts);
                    self.loader.modules[id].reexport_bindings = reexport_names(&decls);
                    loaded[pos].decls = decls;
                    stack.push(LoadFrame { identity: identity.clone(), display: display.clone() });
                    for i in 0..loaded[pos].decls.len() {
                        let dep_dotted = loaded[pos].decls[i].dotted.clone();
                        let dep_id = self.load_module_graph(loaded, stack, Some(&identity), &dep_dotted, root, snapshot)?;
                        loaded[pos].decls[i].dep_id = Some(dep_id);
                    }
                    stack.pop();
                    self.loader.module_cache.insert(identity, id);
                    return Ok(id);
                }
                SnapshotResolution::Plugin => {
                    if segments.len() == 1 && dotted != "std" {
                        let plugin_identity = format!("native:{}", dotted);
                        if let Some(id) = self.loader.module_cache.get(&plugin_identity) {
                            return Ok(*id);
                        }
                        if let Some(path) = self.loader.resolve_plugin_path(dotted, root) {
                            let id = self.materialize_dynamic_plugin(dotted, &path).map_err(|e| host_err(0, &e))?;
                            loaded.push(LoadedModule { id, stmts: Vec::new(), decls: Vec::new() });
                            return Ok(id);
                        }
                    }
                    let mapped = mapped_module_path(root, &segments);
                    return Err(err_kind(0, "io", format!("module '{}' not found (expected {})", dotted, mapped.display())));
                }
                SnapshotResolution::PluginModule(info) => {
                    if let Some(id) = self.loader.module_cache.get(&info.identity) {
                        return Ok(*id);
                    }
                    if let Some(pos) = stack.position(&info.identity) {
                        let mut names: Vec<String> = stack.frames[pos..].iter().map(|f| f.display.clone()).collect();
                        names.push(stack.frames[pos].display.clone());
                        return Err(err_kind(0, "value", format!("circular import: {}", names.join(" -> "))));
                    }
                    let id = self
                        .materialize_plugin_native(
                            &info.display,
                            &info.identity,
                            &info.descriptor_name,
                            Path::new(&info.library_path),
                        )
                        .map_err(|e| host_err(0, &e))?;
                    loaded.push(LoadedModule { id, stmts: Vec::new(), decls: Vec::new() });
                    return Ok(id);
                }
            }
        }
        let mapped = mapped_module_path(root, &segments);
        let canonical = match std::fs::canonicalize(&mapped) {
            Ok(p) => p,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound || !mapped.exists() {
                    if segments.len() == 1 && dotted != "std" {
                        let plugin_identity = format!("native:{}", dotted);
                        if let Some(id) = self.loader.module_cache.get(&plugin_identity) {
                            return Ok(*id);
                        }
                        if let Some(path) = self.loader.resolve_plugin_path(dotted, root) {
                            let id = self.materialize_dynamic_plugin(dotted, &path).map_err(|e| host_err(0, &e))?;
                            loaded.push(LoadedModule { id, stmts: Vec::new(), decls: Vec::new() });
                            return Ok(id);
                        }
                    }
                    return Err(err_kind(0, "io", format!("module '{}' not found (expected {})", dotted, mapped.display())));
                }
                return Err(err_kind(0, "io", format!("cannot read module '{}' ({}): {}", dotted, mapped.display(), e)));
            }
        };
        let identity = canonical_identity(&canonical);
        if let Some(pos) = stack.position(&identity) {
            let mut names: Vec<String> = stack.frames[pos..].iter().map(|f| f.display.clone()).collect();
            names.push(stack.frames[pos].display.clone());
            return Err(err_kind(0, "value", format!("circular import: {}", names.join(" -> "))));
        }
        if let Some(id) = self.loader.module_cache.get(&identity) { return Ok(*id); }
        let source = match std::fs::read_to_string(&mapped) {
            Ok(s) => s,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    return Err(err_kind(0, "io", format!("module '{}' not found (expected {})", dotted, mapped.display())));
                }
                return Err(err_kind(0, "io", format!("cannot read module '{}' ({}): {}", dotted, mapped.display(), e)));
            }
        };
        let stmts = levitas_syntax::parse_source(&source)
            .map_err(|e| err_kind(0, "parse", format!("{}:{}:{}: {}", mapped.display(), e.line, e.col, e.message)))?;
        let id = self
            .loader
            .alloc_module_env(dotted.to_string(), Rc::from(identity.as_str()));
        let pos = loaded.len();
        loaded.push(LoadedModule { id, stmts, decls: Vec::new() });
        let decls = extract_import_decls(&loaded[pos].stmts);
        self.loader.modules[id].reexport_bindings = reexport_names(&decls);
        loaded[pos].decls = decls;
        stack.push(LoadFrame { identity: identity.clone(), display: dotted.to_string() });
        for i in 0..loaded[pos].decls.len() {
            let dep_dotted = loaded[pos].decls[i].dotted.clone();
            let dep_id = self.load_module_graph(loaded, stack, Some(&identity), &dep_dotted, root, snapshot)?;
            loaded[pos].decls[i].dep_id = Some(dep_id);
        }
        stack.pop();
        self.loader.module_cache.insert(identity, id);
        Ok(id)
    }

    pub(in crate::interpreter) fn prepare_repl_imports(&mut self, stmts: &[Stmt], decls: &[ImportDeclInfo], snapshot: &ModuleSnapshot) -> IResult<(Vec<LoadedModule>, Vec<ImportDeclInfo>)> {
        validate_import_decls(stmts, decls)?;
        let mut loaded: Vec<LoadedModule> = Vec::new();
        let mut resolved: Vec<ImportDeclInfo> = decls.to_vec();
        let result = self.prepare_repl_imports_inner(decls, &mut loaded, &mut resolved, snapshot);
        if result.is_err() {
            // Do not leave failed (never-initialized) modules in the session
            // cache: their statements live only in this call's `loaded` vec,
            // so a retry must reload them rather than find a cached id with
            // no program to initialize. Modules that did finish initializing
            // stay cached (initialized at most once, \u00a79.7).
            let candidate_ids: Vec<usize> = loaded.iter().map(|m| m.id).collect();
            self.evict_uninitialized_from_module_cache(&candidate_ids);
        }
        result.map(|()| (loaded, resolved))
    }

    pub(in crate::interpreter) fn prepare_repl_imports_inner(&mut self, decls: &[ImportDeclInfo], loaded: &mut Vec<LoadedModule>, resolved: &mut Vec<ImportDeclInfo>, snapshot: &ModuleSnapshot) -> IResult<()> {
        let root = self.loader.project_root.clone();
        let mut stack = LoadStack::with_root(LoadFrame { identity: "repl:root".to_string(), display: "main".to_string() });
        for decl in resolved.iter_mut() {
            let dep_id = self.load_module_graph(loaded, &mut stack, Some("repl:root"), &decl.dotted.clone(), &root, snapshot)?;
            decl.dep_id = Some(dep_id);
        }
        for lm in loaded.iter() {
            validate_import_decls(&lm.stmts, &lm.decls)?;
        }
        // The REPL root is one persistent module: an import binding that
        // already exists there (from an earlier input) cannot be rebound,
        // whether by the same or a different module (\u00a79.7).
        let root_reexports = reexport_names(decls);
        self.loader.modules[0].reexport_bindings.extend(root_reexports);
        for binding in decls.iter().flat_map(|d| d.bindings()) {
            if self.loader.modules[0].import_contains(&binding) {
                return Err(err_kind(0, "value", format!("duplicate import binding '{}'", binding)));
            }
            if self.loader.modules[0].global_contains(&binding) {
                return Err(err_kind(0, "value", format!("cannot bind import name '{}': already defined in this module", binding)));
            }
        }
        // Initialization itself runs as root-task steps in vm_run_repl,
        // so a dependency top-level await suspends the root task
        // instead of recursing through Rust module loading (SPEC 6.7).
        Ok(())
    }
}
