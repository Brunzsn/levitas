use crate::bindings::collect_bindings;
use crate::checker::interface::ModuleCheckOutput;
use crate::checker::{Checker, GlobalKind, ImportDeclSpec, ImportSpecKind, LineMap, ModuleCtx, ModuleInput};
use crate::diag::TypeDiagnostic;
use crate::result::{
    CheckOptions, CheckResult, CheckedModule, ImportBindingInfo, ModuleKind,
};
use crate::ty::{
    FuncType, HostKind, HostMethodArity, HostMethodDecl, HostTypeDecl, ModuleInterface, ParamSig,
    Ty, TypeExport, VariadicParam,
};
use crate::world::World;
use levitas_core::host::{Arity, MethodKind, NativeExport, NativeModule, MAX_ARITY};
use levitas_plugin_loader::{library_filename, PluginExportKind, PluginModule};
use levitas_project::{ResolvedPlugin, ResolvedProject};
use levitas_syntax::snapshot::SnapshotPluginModule;
use levitas_syntax::ast::{Expr, ExprKind, FormattedPart, MatchBody, Stmt, StmtKind};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
enum ParsedImportKind {
    Namespace { binding: String },
    From { items: Vec<(String, String)>, exported: bool },
}

#[derive(Debug, Clone)]
struct ParsedImport {
    dotted: String,
    line: usize,
    kind: ParsedImportKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Boundary {
    Root,
    Plugin(String),
}

#[derive(Debug, Clone)]
struct ModuleData {
    id: usize,
    namespace_id: u32,
    /// Exact module identity matching the runtime loader's cache identity
    /// (canonical source path identity or `native:<dotted>`).
    identity: String,
    dotted: String,
    display: String,
    path: Option<PathBuf>,
    path_display: Option<String>,
    source: String,
    stmts: Vec<Stmt>,
    kind: ModuleKind,
    boundary: Boundary,
    plugin_native: Option<SnapshotPluginModule>,
    resolved_imports: Vec<ImportDeclSpec>,
    interface: ModuleInterface,
    own_bindings: Vec<String>,
    import_bindings: Vec<String>,
    namespace_imports: Vec<(String, usize)>,
    export_names: Vec<String>,
}

#[derive(Debug, Clone)]
struct StackFrame {
    identity: String,
    display: String,
}

#[derive(Clone)]
struct Loader {
    world: World,
    options: CheckOptions,
    root: PathBuf,
    modules: Vec<ModuleData>,
    by_canonical: HashMap<String, usize>,
    native_cache: HashMap<String, usize>,
    native_interfaces: Option<HashMap<String, ModuleInterface>>,
    signature_interfaces: HashMap<String, ModuleInterface>,
    plugin_cache: HashMap<String, usize>,
    plugin_native_cache: HashMap<String, usize>,
    project: Option<ResolvedProject>,
    project_loaded: bool,
    project_error: Option<String>,
    stack: Vec<StackFrame>,
    order: Vec<usize>,
    diagnostics: Vec<TypeDiagnostic>,
    entry_ids: Vec<usize>,
    load_failed: bool,
    validation_failed: bool,
}

impl Loader {
    fn new(root: PathBuf, options: CheckOptions) -> Self {
        let mut world = World::new();
        let native_interfaces = options.native_modules.as_ref().map(|modules| {
            let mut map = HashMap::new();
            for module in modules {
                let name = module.name().to_string();
                let interface = native_module_interface(&mut world, module);
                map.insert(name, interface);
            }
            map
        });
        let mut signature_interfaces = HashMap::new();
        for signature in &options.native_signatures {
            for host_type in &signature.host_types {
                world.register_host_type(host_type.clone());
            }
            signature_interfaces.insert(signature.name.clone(), signature.interface.clone());
        }
        Loader {
            world,
            options,
            root,
            modules: Vec::new(),
            by_canonical: HashMap::new(),
            native_cache: HashMap::new(),
            native_interfaces,
            signature_interfaces,
            plugin_cache: HashMap::new(),
            plugin_native_cache: HashMap::new(),
            project: None,
            project_loaded: false,
            project_error: None,
            stack: Vec::new(),
            order: Vec::new(),
            diagnostics: Vec::new(),
            entry_ids: Vec::new(),
            load_failed: false,
            validation_failed: false,
        }
    }

    fn error(&mut self, path: Option<String>, line: usize, col: usize, message: impl Into<String>) {
        self.diagnostics.push(TypeDiagnostic::error(path, line, col, None, message));
    }

    fn push_module(&mut self, data: ModuleData) -> usize {
        let id = self.modules.len();
        let mut data = data;
        data.id = id;
        self.modules.push(data);
        id
    }

    fn resolve_root(entries: &[PathBuf], options: &CheckOptions) -> PathBuf {
        if let Some(root) = &options.root {
            return absolutize(root);
        }
        if let Some(first) = entries.first() {
            let abs = absolutize(first);
            let start = if abs.is_dir() {
                abs.clone()
            } else {
                abs.parent().unwrap_or(Path::new(".")).to_path_buf()
            };
            if let Some(found) = find_manifest_upward(&start) {
                return found;
            }
            return std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        }
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }

    fn load_entries(&mut self, entries: &[PathBuf]) {
        for entry in entries {
            let id = self.load_entry_file(entry);
            if let Some(id) = id {
                if !self.entry_ids_contains(id) {
                    self.entry_ids.push(id);
                }
            }
        }
    }

    fn entry_ids_contains(&self, id: usize) -> bool {
        self.entry_ids.iter().any(|x| *x == id)
    }

    fn load_entry_file(&mut self, raw_path: &Path) -> Option<usize> {
        let path = absolutize(raw_path);
        let display_path = raw_path.display().to_string();
        let canonical = match std::fs::canonicalize(&path) {
            Ok(p) => p,
            Err(e) => {
                self.error(
                    Some(display_path.clone()),
                    1,
                    1,
                    format!("cannot read '{}': {}", display_path, e),
                );
                self.load_failed = true;
                return None;
            }
        };
        let identity = canonical_identity(&canonical);
        if let Some(&id) = self.by_canonical.get(&identity) {
            return Some(id);
        }
        let source = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                self.error(
                    Some(display_path.clone()),
                    1,
                    1,
                    format!("cannot read '{}': {}", display_path, e),
                );
                self.load_failed = true;
                return None;
            }
        };
        let stmts = match levitas_syntax::parse_source(&source) {
            Ok(s) => s,
            Err(e) => {
                self.diagnostics.push(TypeDiagnostic::syntax(
                    Some(display_path.clone()),
                    e.line,
                    e.col,
                    Some(e.span),
                    e.message,
                ));
                self.load_failed = true;
                return None;
            }
        };
        self.register_entry_module(raw_path, &canonical, source, stmts)
    }

    /// Register an entry module from source/stmts already read and parsed by
    /// the caller. The entry file is not re-read from disk.
    fn load_entry_file_parsed(
        &mut self,
        raw_path: &Path,
        source: String,
        stmts: Vec<Stmt>,
    ) -> Option<usize> {
        let path = absolutize(raw_path);
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        let identity = canonical_identity(&canonical);
        if let Some(&id) = self.by_canonical.get(&identity) {
            return Some(id);
        }
        self.register_entry_module(raw_path, &canonical, source, stmts)
    }

    /// Register an entry module from source text already read by the caller.
    /// Parses it here so syntax diagnostics use the checker's canonical form;
    /// the file is not re-read from disk.
    fn load_entry_file_source(&mut self, raw_path: &Path, source: &str) -> Option<usize> {
        let path = absolutize(raw_path);
        let display_path = raw_path.display().to_string();
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        let identity = canonical_identity(&canonical);
        if let Some(&id) = self.by_canonical.get(&identity) {
            return Some(id);
        }
        let stmts = match levitas_syntax::parse_source(source) {
            Ok(s) => s,
            Err(e) => {
                self.diagnostics.push(TypeDiagnostic::syntax(
                    Some(display_path),
                    e.line,
                    e.col,
                    Some(e.span),
                    e.message,
                ));
                self.load_failed = true;
                return None;
            }
        };
        self.register_entry_module(raw_path, &canonical, source.to_string(), stmts)
    }

    fn register_entry_module(
        &mut self,
        raw_path: &Path,
        canonical: &Path,
        source: String,
        stmts: Vec<Stmt>,
    ) -> Option<usize> {
        let path = absolutize(raw_path);
        let display_path = raw_path.display().to_string();
        let identity = canonical_identity(canonical);
        if let Some(&id) = self.by_canonical.get(&identity) {
            return Some(id);
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "main".to_string());
        let namespace_id = self.world.alloc_module_id();
        let dotted = stem.clone();
        let id = self.push_module(ModuleData {
            id: 0,
            namespace_id,
            identity: identity.clone(),
            dotted: dotted.clone(),
            display: dotted.clone(),
            path: Some(raw_path.to_path_buf()),
            path_display: Some(display_path.clone()),
            source,
            stmts,
            kind: ModuleKind::Source,
            boundary: Boundary::Root,
            plugin_native: None,
            resolved_imports: Vec::new(),
            interface: ModuleInterface::default(),
            own_bindings: Vec::new(),
            import_bindings: Vec::new(),
            namespace_imports: Vec::new(),
            export_names: Vec::new(),
        });
        self.by_canonical.insert(identity.clone(), id);
        self.stack.push(StackFrame { identity, display: dotted.clone() });
        self.load_source_body(id, &display_path);
        self.stack.pop();
        self.order.push(id);
        Some(id)
    }

    fn load_source_module(
        &mut self,
        dotted: &str,
        canonical: &Path,
        path: &Path,
        display_path: &str,
        importer_path: Option<String>,
        importer_line: usize,
        boundary: Boundary,
    ) -> Option<usize> {
        let identity = canonical_identity(canonical);
        if let Some(pos) = self.stack.iter().position(|f| f.identity == identity) {
            let mut names: Vec<String> = self.stack[pos..].iter().map(|f| f.display.clone()).collect();
            names.push(self.stack[pos].display.clone());
            self.error(
                importer_path.or_else(|| Some(display_path.to_string())),
                importer_line,
                1,
                format!("circular import: {}", names.join(" -> ")),
            );
            self.load_failed = true;
            return None;
        }
        if let Some(&id) = self.by_canonical.get(&identity) {
            return Some(id);
        }
        let source = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                self.error(
                    importer_path.or_else(|| Some(display_path.to_string())),
                    importer_line,
                    1,
                    format!("cannot read module '{}' ({}): {}", dotted, display_path, e),
                );
                self.load_failed = true;
                return None;
            }
        };
        let stmts = match levitas_syntax::parse_source(&source) {
            Ok(s) => s,
            Err(e) => {
                self.diagnostics.push(TypeDiagnostic::syntax(
                    Some(display_path.to_string()),
                    e.line,
                    e.col,
                    Some(e.span),
                    e.message,
                ));
                self.load_failed = true;
                return None;
            }
        };
        let namespace_id = self.world.alloc_module_id();
        let id = self.push_module(ModuleData {
            id: 0,
            namespace_id,
            identity: identity.clone(),
            dotted: dotted.to_string(),
            display: dotted.to_string(),
            path: Some(path.to_path_buf()),
            path_display: Some(display_path.to_string()),
            source: source.clone(),
            stmts,
            kind: ModuleKind::Source,
            boundary,
            plugin_native: None,
            resolved_imports: Vec::new(),
            interface: ModuleInterface::default(),
            own_bindings: Vec::new(),
            import_bindings: Vec::new(),
            namespace_imports: Vec::new(),
            export_names: Vec::new(),
        });
        self.by_canonical.insert(identity.clone(), id);
        self.stack.push(StackFrame { identity, display: dotted.to_string() });
        self.load_source_body(id, display_path);
        self.stack.pop();
        self.order.push(id);
        Some(id)
    }

    fn load_source_body(&mut self, module_id: usize, display_path: &str) {
        let stmts = self.modules[module_id].stmts.clone();
        let parsed = extract_import_decls(&stmts);
        // Static placement validation: imports are allowed only directly at
        // module top level.
        let mut nested: Vec<usize> = Vec::new();
        collect_nested_imports(&stmts, true, &mut nested);
        for line in nested {
            self.diagnostics.push(TypeDiagnostic::syntax(
                Some(display_path.to_string()),
                line,
                1,
                None,
                "import declarations are allowed only at module top level",
            ));
            self.validation_failed = true;
        }
        let boundary = self.modules[module_id].boundary.clone();
        let mut resolved = Vec::new();
        for decl in parsed {
            let Some(dep) = self.resolve_import_module(
                &decl.dotted,
                &boundary,
                Some(display_path.to_string()),
                decl.line,
            ) else {
                continue;
            };
            let (dep_id, dep_ns, dep_display) = dep;
            let (kind, reexport) = match decl.kind {
                ParsedImportKind::Namespace { binding } => (ImportSpecKind::Namespace { binding }, false),
                ParsedImportKind::From { items, exported } => (ImportSpecKind::From { items }, exported),
            };
            resolved.push(ImportDeclSpec {
                dotted: decl.dotted,
                dep_graph_id: dep_id,
                dep_namespace_id: dep_ns,
                dep_display,
                line: decl.line,
                kind,
                reexport,
            });
        }
        self.modules[module_id].resolved_imports = resolved;
    }

    fn ensure_project(&mut self) -> bool {
        if self.project_loaded {
            return self.project_error.is_none();
        }
        self.project_loaded = true;
        match ResolvedProject::load(&self.root, &levitas_project::compiler_version()) {
            Ok(project) => {
                self.project = Some(project);
                true
            }
            Err(message) => {
                self.error(None, 1, 1, message.clone());
                self.load_failed = true;
                self.project_error = Some(message);
                false
            }
        }
    }

    fn check_private_plugin_module(
        &mut self,
        plugin: &ResolvedPlugin,
        display: &str,
        segments: &[String],
        importer_boundary: &Boundary,
        importer_path: Option<String>,
        importer_line: usize,
    ) -> bool {
        if segments.iter().any(|s| s.starts_with('_'))
            && importer_boundary != &Boundary::Plugin(plugin.name.clone())
        {
            self.error(
                importer_path,
                importer_line,
                1,
                format!(
                    "module '{}' is private to plugin '{}'",
                    display, plugin.name
                ),
            );
            self.load_failed = true;
            return false;
        }
        true
    }

    fn resolve_import_module(
        &mut self,
        dotted: &str,
        importer_boundary: &Boundary,
        importer_path: Option<String>,
        importer_line: usize,
    ) -> Option<(usize, u32, String)> {
        let segments: Vec<&str> = dotted.split('.').collect();
        let is_native_registry = self
            .native_interfaces
            .as_ref()
            .is_some_and(|map| map.contains_key(dotted))
            || self.signature_interfaces.contains_key(dotted)
            || segments.first() == Some(&"std");
        if !self.ensure_project() {
            return None;
        }
        if is_native_registry {
            return self.resolve_import_module_legacy(dotted, importer_path, importer_line);
        }
        let project = self.project.clone().unwrap_or_else(|| ResolvedProject::empty(&self.root));
        match importer_boundary {
            Boundary::Root => {
                let mapped = mapped_module_path(&self.root, &segments);
                if mapped.is_file() {
                    let canonical = match std::fs::canonicalize(&mapped) {
                        Ok(c) => c,
                        Err(e) => {
                            self.error(
                                importer_path,
                                importer_line,
                                1,
                                format!(
                                    "cannot read module '{}' ({}): {}",
                                    dotted,
                                    mapped.display(),
                                    e
                                ),
                            );
                            self.load_failed = true;
                            return None;
                        }
                    };
                    let display = segments.join(".");
                    let id = self.load_source_module(
                        &display,
                        &canonical,
                        &mapped,
                        &mapped.display().to_string(),
                        importer_path,
                        importer_line,
                        Boundary::Root,
                    )?;
                    let m = &self.modules[id];
                    return Some((id, m.namespace_id, m.display.clone()));
                }
                let first_is_dep_alias = segments
                    .first()
                    .is_some_and(|seg| project.root_dependencies.contains_key(*seg));
                if let Some(root_plugin) = project
                    .root_plugin_resolved()
                    .filter(|_| !first_is_dep_alias)
                {
                    let library_available =
                        levitas_project::find_plugin_library(&root_plugin).is_some();
                    if library_available || root_plugin.has_native_part() {
                        let rest: Vec<String> =
                            segments.iter().map(|s| s.to_string()).collect();
                        if segments.len() == 1 && segments[0] == root_plugin.name {
                            if let Some(found) = self.resolve_native_plugin_module(
                                &root_plugin,
                                &[],
                                true,
                                &root_plugin.name,
                                dotted,
                                importer_boundary,
                                importer_path.clone(),
                                importer_line,
                            ) {
                                return Some(found);
                            }
                            if self.load_failed {
                                return None;
                            }
                        } else if let Some(found) = self.resolve_native_plugin_module(
                            &root_plugin,
                            &rest,
                            false,
                            &root_plugin.module_display(&rest),
                            dotted,
                            importer_boundary,
                            importer_path.clone(),
                            importer_line,
                        ) {
                            return Some(found);
                        } else if self.load_failed {
                            return None;
                        }
                    }
                }
                if let Some(alias) = segments.first() {
                    if let Some(canonical_name) = project.root_dependencies.get(*alias).cloned() {
                        if let Some(plugin) = project.plugins.get(&canonical_name).cloned() {
                            let rest: Vec<String> =
                                segments[1..].iter().map(|s| s.to_string()).collect();
                            if rest.is_empty() {
                                return self.resolve_plugin_import(
                                    &plugin,
                                    &[],
                                    true,
                                    dotted,
                                    importer_boundary,
                                    importer_path,
                                    importer_line,
                                );
                            }
                            return self.resolve_plugin_import(
                                &plugin,
                                &rest,
                                false,
                                dotted,
                                importer_boundary,
                                importer_path,
                                importer_line,
                            );
                        }
                    }
                }
                // Legacy single-identifier plugin search directories (only
                // when the embedder explicitly configured search dirs).
                self.resolve_import_module_legacy(dotted, importer_path, importer_line)
            }
            Boundary::Plugin(plugin_name) => {
                let Some(plugin) = project.plugins.get(plugin_name).cloned() else {
                    self.error(
                        importer_path,
                        importer_line,
                        1,
                        format!("module '{}' not found", dotted),
                    );
                    self.load_failed = true;
                    return None;
                };
                let own: Vec<String> = segments.iter().map(|s| s.to_string()).collect();
                if let Some(plugin2) = project.plugins.get(plugin_name).cloned() {
                    let own_result = self.resolve_plugin_import(
                        &plugin2,
                        &own,
                        false,
                        dotted,
                        importer_boundary,
                        importer_path.clone(),
                        importer_line,
                    );
                    // For own-module misses we still want to check declared
                    // dependency aliases first when the first segment is an
                    // alias; only report a miss after trying aliases.
                    if !self.load_failed {
                        if let Some(found) = own_result {
                            return Some(found);
                        }
                    } else {
                        return own_result;
                    }
                }
                if let Some(alias) = segments.first() {
                    if let Some(canonical_name) = plugin.dependencies.get(*alias).cloned() {
                        if let Some(dep_plugin) = project.plugins.get(&canonical_name).cloned() {
                            let rest: Vec<String> =
                                segments[1..].iter().map(|s| s.to_string()).collect();
                            if rest.is_empty() {
                                return self.resolve_plugin_import(
                                    &dep_plugin,
                                    &[],
                                    true,
                                    dotted,
                                    importer_boundary,
                                    importer_path,
                                    importer_line,
                                );
                            }
                            return self.resolve_plugin_import(
                                &dep_plugin,
                                &rest,
                                false,
                                dotted,
                                importer_boundary,
                                importer_path,
                                importer_line,
                            );
                        }
                    }
                }
                let expected = plugin.source_module_path(&own).display().to_string();
                self.error(
                    importer_path,
                    importer_line,
                    1,
                    format!("module '{}' not found (expected {})", dotted, expected),
                );
                self.load_failed = true;
                None
            }
        }
    }

    fn resolve_plugin_import(
        &mut self,
        plugin: &ResolvedPlugin,
        rest: &[String],
        is_root: bool,
        import_dotted: &str,
        importer_boundary: &Boundary,
        importer_path: Option<String>,
        importer_line: usize,
    ) -> Option<(usize, u32, String)> {
        let display = if is_root {
            plugin.name.clone()
        } else {
            plugin.module_display(rest)
        };
        if !is_root {
            let module_segments = if rest.is_empty() {
                plugin.root_module_segments()
            } else {
                rest.to_vec()
            };
            if !self.check_private_plugin_module(
                plugin,
                &display,
                &module_segments,
                importer_boundary,
                importer_path.clone(),
                importer_line,
            ) {
                return None;
            }
        }
        let root_path = plugin.root_source_path();
        let canonical_root = std::fs::canonicalize(&root_path).ok();
        let source_path = if is_root {
            root_path.clone()
        } else {
            plugin.source_module_path(rest)
        };
        if source_path.is_file() {
            let canonical = match std::fs::canonicalize(&source_path) {
                Ok(c) => c,
                Err(e) => {
                    self.error(
                        importer_path,
                        importer_line,
                        1,
                        format!(
                            "cannot read module '{}' ({}): {}",
                            display,
                            source_path.display(),
                            e
                        ),
                    );
                    self.load_failed = true;
                    return None;
                }
            };
            let actual_display = if canonical_root.as_deref() == Some(canonical.as_path()) {
                plugin.name.clone()
            } else {
                display.clone()
            };
            let id = self.load_source_module(
                &actual_display,
                &canonical,
                &source_path,
                &source_path.display().to_string(),
                importer_path,
                importer_line,
                Boundary::Plugin(plugin.name.clone()),
            )?;
            let m = &self.modules[id];
            return Some((id, m.namespace_id, m.display.clone()));
        }
        let library_available = levitas_project::find_plugin_library(plugin).is_some();
        if library_available || plugin.has_native_part() {
            return self.resolve_native_plugin_module(
                plugin,
                rest,
                is_root,
                &display,
                import_dotted,
                importer_boundary,
                importer_path,
                importer_line,
            );
        }
        let expected = if is_root {
            plugin.root_source_path().display().to_string()
        } else {
            plugin.source_module_path(rest).display().to_string()
        };
        let own_target =
            importer_boundary == &Boundary::Plugin(plugin.name.clone()) && !is_root;
        if !own_target {
            self.error(
                importer_path,
                importer_line,
                1,
                format!("module '{}' not found (expected {})", import_dotted, expected),
            );
            self.load_failed = true;
        }
        None
    }

    fn resolve_native_plugin_module(
        &mut self,
        plugin: &ResolvedPlugin,
        rest: &[String],
        is_root: bool,
        display: &str,
        import_dotted: &str,
        importer_boundary: &Boundary,
        importer_path: Option<String>,
        importer_line: usize,
    ) -> Option<(usize, u32, String)> {
        if !self.options.dynamic_plugins {
            self.error(
                importer_path,
                importer_line,
                1,
                "native plugin modules are disabled (--no-native)".to_string(),
            );
            self.load_failed = true;
            return None;
        }
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(preferred) = levitas_project::find_plugin_library(plugin) {
            candidates.push(preferred);
        }
        for candidate in levitas_project::list_plugin_libraries(&plugin.prebuilt_dir()) {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        if candidates.is_empty() {
            if plugin.has_native_part() {
                self.error(
                    importer_path,
                    importer_line,
                    1,
                    format!(
                        "plugin '{}' {} does not support this platform (host target {})",
                        plugin.name,
                        plugin.version,
                        levitas_project::host_target_triple()
                    ),
                );
            } else {
                self.error(
                    importer_path,
                    importer_line,
                    1,
                    format!("module '{}' not found", import_dotted),
                );
            }
            self.load_failed = true;
            return None;
        }
        let identity = if is_root {
            format!("native:{}", plugin.name)
        } else {
            format!("native:{}:{}", plugin.name, rest.join("."))
        };
        if let Some(&id) = self.plugin_native_cache.get(&identity) {
            let m = &self.modules[id];
            return Some((id, m.namespace_id, m.display.clone()));
        }
        let mut loaded_opt: Option<PluginModule> = None;
        let mut library_path: Option<PathBuf> = None;
        let mut first_load_error: Option<String> = None;
        let mut declared_mismatch: Option<String> = None;
        for candidate in candidates {
            let loaded = match PluginModule::load_with_display(&candidate, display) {
                Ok(module) => module,
                Err(err) => {
                    if first_load_error.is_none() {
                        first_load_error = Some(err.message().to_string());
                    }
                    continue;
                }
            };
            let declared = loaded.name().to_string();
            let matches = if is_root {
                declared == plugin.name
            } else {
                declared == format!("{}.{}", plugin.name, rest.join("."))
                    || (rest.len() == 1 && declared == rest[0])
            };
            if matches {
                loaded_opt = Some(loaded);
                library_path = Some(candidate);
                break;
            }
            if declared_mismatch.is_none() {
                declared_mismatch = Some(declared);
            }
        }
        let (Some(loaded), Some(library_path)) = (loaded_opt, library_path) else {
            let message = if !is_root
                && declared_mismatch.as_deref() == Some(plugin.name.as_str())
            {
                let expected = plugin.source_module_path(rest).display().to_string();
                format!("module '{}' not found (expected {})", import_dotted, expected)
            } else if let Some(declared) = declared_mismatch {
                format!(
                    "native module '{}' descriptor declares module name '{}'",
                    display, declared
                )
            } else {
                first_load_error.unwrap_or_else(|| {
                    format!("module '{}' not found", import_dotted)
                })
            };
            self.error(importer_path, importer_line, 1, message);
            self.load_failed = true;
            return None;
        };
        let declared = loaded.name().to_string();
        let interface = plugin_module_interface(&mut self.world, display, &loaded);
        let mut export_names: Vec<String> = interface
            .exports
            .keys()
            .chain(interface.types.keys())
            .cloned()
            .collect();
        export_names.sort();
        export_names.dedup();
        let namespace_id = self.world.alloc_module_id();
        self.world
            .register_interface(namespace_id, interface.clone());
        let snapshot_info = SnapshotPluginModule {
            library_path: library_path.display().to_string(),
            descriptor_name: declared,
            display: display.to_string(),
            identity: identity.clone(),
        };
        let id = self.push_module(ModuleData {
            id: 0,
            namespace_id,
            identity: identity.clone(),
            dotted: display.to_string(),
            display: display.to_string(),
            path: Some(library_path),
            path_display: Some(display.to_string()),
            source: String::new(),
            stmts: Vec::new(),
            kind: ModuleKind::DynamicPlugin,
            boundary: Boundary::Plugin(plugin.name.clone()),
            plugin_native: Some(snapshot_info),
            resolved_imports: Vec::new(),
            interface,
            own_bindings: Vec::new(),
            import_bindings: Vec::new(),
            namespace_imports: Vec::new(),
            export_names,
        });
        self.plugin_native_cache.insert(identity, id);
        self.order.push(id);
        let _ = importer_boundary;
        let m = &self.modules[id];
        Some((id, m.namespace_id, m.display.clone()))
    }

    fn resolve_import_module_legacy(
        &mut self,
        dotted: &str,
        importer_path: Option<String>,
        importer_line: usize,
    ) -> Option<(usize, u32, String)> {
        let segments: Vec<&str> = dotted.split('.').collect();
        let mapped_display = mapped_module_path(&self.root, &segments).display().to_string();
        let configured = self
            .native_interfaces
            .as_ref()
            .and_then(|map| map.get(dotted).cloned())
            .or_else(|| self.signature_interfaces.get(dotted).cloned());
        let native_interface = if let Some(interface) = configured {
            Some(interface)
        } else if segments.first() == Some(&"std") {
            if self.native_interfaces.is_some() {
                self.error(
                    importer_path,
                    importer_line,
                    1,
                    format!("module '{}' not found (expected {})", dotted, mapped_display),
                );
                self.load_failed = true;
                return None;
            }
            match self.world.catalog.modules.get(dotted).cloned() {
                Some(interface) => Some(interface),
                None => {
                    self.error(
                        importer_path,
                        importer_line,
                        1,
                        format!("module '{}' not found (expected {})", dotted, mapped_display),
                    );
                    self.load_failed = true;
                    return None;
                }
            }
        } else {
            None
        };
        if let Some(interface) = native_interface {
            let key = format!("native:{}", dotted);
            if let Some(&id) = self.native_cache.get(&key) {
                let m = &self.modules[id];
                return Some((id, m.namespace_id, m.display.clone()));
            }
            let namespace_id = self.world.alloc_module_id();
            self.world.register_interface(namespace_id, interface.clone());
            let id = self.push_module(ModuleData {
                id: 0,
                namespace_id,
                identity: key.clone(),
                dotted: dotted.to_string(),
                display: dotted.to_string(),
                path: None,
                path_display: None,
                source: String::new(),
                stmts: Vec::new(),
                kind: ModuleKind::Native,
                boundary: Boundary::Root,
                plugin_native: None,
                resolved_imports: Vec::new(),
                interface,
                own_bindings: Vec::new(),
                import_bindings: Vec::new(),
                namespace_imports: Vec::new(),
                export_names: Vec::new(),
            });
            self.native_cache.insert(key, id);
            self.order.push(id);
            return Some((id, namespace_id, dotted.to_string()));
        }
        if segments.first() == Some(&"std") {
            self.error(
                importer_path,
                importer_line,
                1,
                format!("module '{}' not found", dotted),
            );
            self.load_failed = true;
            return None;
        }
        let mapped = mapped_module_path(&self.root, &segments);
        let mapped_display = mapped.display().to_string();
        match std::fs::canonicalize(&mapped) {
            Ok(canonical) => {
                let id = self.load_source_module(
                    dotted,
                    &canonical,
                    &mapped,
                    &mapped_display,
                    importer_path,
                    importer_line,
                    Boundary::Root,
                )?;
                let m = &self.modules[id];
                Some((id, m.namespace_id, m.display.clone()))
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound || !mapped.exists() {
                    if segments.len() == 1 && dotted != "std" {
                        if let Some(&id) = self.plugin_cache.get(dotted) {
                            let m = &self.modules[id];
                            return Some((id, m.namespace_id, m.display.clone()));
                        }
                        if self.options.dynamic_plugins {
                            if let Some(plugin_path) = self.find_plugin_library(dotted) {
                                match PluginModule::load(&plugin_path, dotted) {
                                    Ok(plugin) => {
                                        let interface =
                                            plugin_module_interface(&mut self.world, dotted, &plugin);
                                        let mut export_names: Vec<String> = interface
                                            .exports
                                            .keys()
                                            .chain(interface.types.keys())
                                            .cloned()
                                            .collect();
                                        export_names.sort();
                                        export_names.dedup();
                                        let namespace_id = self.world.alloc_module_id();
                                        self.world
                                            .register_interface(namespace_id, interface.clone());
                                        let id = self.push_module(ModuleData {
                                            id: 0,
                                            namespace_id,
                                            identity: format!("native:{}", dotted),
                                            dotted: dotted.to_string(),
                                            display: dotted.to_string(),
                                            path: Some(plugin_path.clone()),
                                            path_display: Some(plugin_path.display().to_string()),
                                            source: String::new(),
                                            stmts: Vec::new(),
                                            kind: ModuleKind::DynamicPlugin,
                                            boundary: Boundary::Root,
                                            plugin_native: Some(levitas_syntax::snapshot::SnapshotPluginModule {
                                                library_path: plugin_path.display().to_string(),
                                                descriptor_name: dotted.to_string(),
                                                display: dotted.to_string(),
                                                identity: format!("native:{}", dotted),
                                            }),
                                            resolved_imports: Vec::new(),
                                            interface,
                                            own_bindings: Vec::new(),
                                            import_bindings: Vec::new(),
                                            namespace_imports: Vec::new(),
                                            export_names,
                                        });
                                        self.plugin_cache.insert(dotted.to_string(), id);
                                        self.order.push(id);
                                        return Some((id, namespace_id, dotted.to_string()));
                                    }
                                    Err(err) => {
                                        self.error(
                                            importer_path,
                                            importer_line,
                                            1,
                                            err.message(),
                                        );
                                        self.load_failed = true;
                                        return None;
                                    }
                                }
                            }
                            let candidates = self.plugin_candidate_paths(dotted);
                            let message = if candidates.is_empty() {
                                format!(
                                    "module '{}' not found (expected {})",
                                    dotted, mapped_display
                                )
                            } else {
                                format!(
                                    "module '{}' not found (expected {} or {})",
                                    dotted,
                                    mapped_display,
                                    candidates.join(" or ")
                                )
                            };
                            self.error(importer_path, importer_line, 1, message);
                            self.load_failed = true;
                            return None;
                        }
                        self.error(
                            importer_path,
                            importer_line,
                            1,
                            format!(
                                "module '{}' not found (expected {}; dynamic plugin loading disabled)",
                                dotted, mapped_display
                            ),
                        );
                        self.load_failed = true;
                        return None;
                    }
                    self.error(
                        importer_path,
                        importer_line,
                        1,
                        format!("module '{}' not found (expected {})", dotted, mapped_display),
                    );
                    self.load_failed = true;
                    return None;
                }
                self.error(
                    importer_path,
                    importer_line,
                    1,
                    format!("cannot read module '{}' ({}): {}", dotted, mapped_display, e),
                );
                self.load_failed = true;
                None
            }
        }
    }

    fn find_plugin_library(&self, dotted: &str) -> Option<PathBuf> {
        if !self.options.dynamic_plugins {
            return None;
        }
        if dotted.is_empty() || dotted.contains('.') || dotted == "std" {
            return None;
        }
        let filename = library_filename(dotted);
        for dir in &self.options.plugin_search_dirs {
            let base = if dir.is_absolute() {
                dir.clone()
            } else {
                self.root.join(dir)
            };
            let candidate = base.join(&filename);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    fn plugin_candidate_paths(&self, dotted: &str) -> Vec<String> {
        if dotted.is_empty() || dotted.contains('.') || dotted == "std" {
            return Vec::new();
        }
        let filename = library_filename(dotted);
        self.options
            .plugin_search_dirs
            .iter()
            .map(|dir| {
                let base = if dir.is_absolute() {
                    dir.clone()
                } else {
                    self.root.join(dir)
                };
                base.join(&filename).display().to_string()
            })
            .collect()
    }

    fn validate_imports(&mut self) {
        for m in &self.modules {
            if m.kind != ModuleKind::Source {
                continue;
            }
            let own = collect_bindings(&m.stmts);
            let mut seen: HashSet<String> = HashSet::new();
            for decl in &m.resolved_imports {
                let bindings = match &decl.kind {
                    ImportSpecKind::Namespace { binding } => vec![binding.clone()],
                    ImportSpecKind::From { items } => {
                        items.iter().map(|(_, b)| b.clone()).collect()
                    }
                };
                for binding in bindings {
                    if !seen.insert(binding.clone()) {
                        self.diagnostics.push(TypeDiagnostic::error(
                            m.path_display.clone(),
                            decl.line,
                            1,
                            None,
                            format!("duplicate import binding '{}'", binding),
                        ));
                        self.validation_failed = true;
                    }
                    if own.contains(&binding) {
                        self.diagnostics.push(TypeDiagnostic::error(
                            m.path_display.clone(),
                            decl.line,
                            1,
                            None,
                            format!(
                                "cannot bind import name '{}': already defined in this module",
                                binding
                            ),
                        ));
                        self.validation_failed = true;
                    }
                }
            }
        }
    }

    fn check_all(&mut self) {
        if self.load_failed {
            self.finalize_unchecked();
            return;
        }
        self.validate_imports();
        let mut outputs: Vec<(usize, ModuleCheckOutput)> = Vec::new();
        {
            let mut checker = Checker::new(&mut self.world);
            let modules_ref = &self.modules;
            for &id in &self.order {
                let m = &modules_ref[id];
                if m.kind != ModuleKind::Source {
                    continue;
                }
                let input = ModuleInput {
                    id: m.id,
                    namespace_id: m.namespace_id,
                    display: m.display.clone(),
                    path: m.path_display.clone(),
                    source: m.source.clone(),
                    stmts: m.stmts.clone(),
                    imports: m.resolved_imports.clone(),
                };
                let output = checker.check_source_module(input);
                outputs.push((id, output));
            }
            self.diagnostics.append(&mut checker.diagnostics);
        }
        for (id, output) in outputs {
            if let Some(m) = self.modules.get_mut(id) {
                m.interface = output.interface.clone();
                m.own_bindings = output.own_bindings;
                m.import_bindings = output.import_bindings;
                m.namespace_imports = output.namespace_imports;
                m.export_names = output.export_names;
            }
        }
        self.refresh_source_interfaces();
    }

    fn refresh_source_interfaces(&mut self) {
        for m in &mut self.modules {
            if m.kind == ModuleKind::Source {
                if let Some(interface) = self.world.interface(m.namespace_id).cloned() {
                    m.interface = interface;
                }
            }
        }
    }

    fn finalize_unchecked(&mut self) {
        for m in &mut self.modules {
            if m.kind == ModuleKind::Source {
                m.interface = self
                    .world
                    .interface(m.namespace_id)
                    .cloned()
                    .unwrap_or_default();
                let import_set: HashSet<String> = m.import_bindings.iter().cloned().collect();
                let mut own: Vec<String> = collect_bindings(&m.stmts)
                    .into_iter()
                    .filter(|n| !import_set.contains(n))
                    .collect();
                own.sort();
                m.own_bindings = own;
                let mut ib: Vec<String> = Vec::new();
                let mut seen_ib = HashSet::new();
                for d in &m.resolved_imports {
                    let bindings: Vec<String> = match &d.kind {
                        ImportSpecKind::Namespace { binding } => vec![binding.clone()],
                        ImportSpecKind::From { items } => {
                            items.iter().map(|(_, b)| b.clone()).collect()
                        }
                    };
                    for b in bindings {
                        if seen_ib.insert(b.clone()) {
                            ib.push(b);
                        }
                    }
                }
                m.import_bindings = ib;
                m.namespace_imports = m
                    .resolved_imports
                    .iter()
                    .filter_map(|d| match &d.kind {
                        ImportSpecKind::Namespace { binding } => {
                            Some((binding.clone(), d.dep_graph_id))
                        }
                        _ => None,
                    })
                    .collect();
                m.export_names = m
                    .interface
                    .exports
                    .keys()
                    .chain(m.interface.types.keys())
                    .cloned()
                    .collect();
                m.export_names.sort();
            }
        }
    }

    fn build_result(&self, entry_ids: Vec<usize>) -> CheckResult {
        let mut modules = Vec::with_capacity(self.modules.len());
        for m in &self.modules {
            let interface = self
                .world
                .interface(m.namespace_id)
                .cloned()
                .unwrap_or_else(|| m.interface.clone());
            let mut imports = Vec::new();
            for decl in &m.resolved_imports {
                match &decl.kind {
                    ImportSpecKind::Namespace { binding } => {
                        imports.push(ImportBindingInfo {
                            binding: binding.clone(),
                            dep: decl.dep_graph_id,
                            dep_display: decl.dep_display.clone(),
                            export: None,
                        });
                    }
                    ImportSpecKind::From { items } => {
                        for (export, binding) in items {
                            imports.push(ImportBindingInfo {
                                binding: binding.clone(),
                                dep: decl.dep_graph_id,
                                dep_display: decl.dep_display.clone(),
                                export: Some(export.clone()),
                            });
                        }
                    }
                }
            }
            let mut export_names = m.export_names.clone();
            if export_names.is_empty() {
                export_names.extend(interface.exports.keys().cloned());
                // Catalog record types (std.process ProcessResult/Status) and
                // source record/enum declarations both have runtime
                // descriptors exported under the same name.
                export_names.extend(interface.types.keys().cloned());
                export_names.sort();
                export_names.dedup();
            }
            modules.push(CheckedModule {
                id: m.id,
                namespace_id: m.namespace_id,
                dotted: m.dotted.clone(),
                path: m.path.clone(),
                kind: m.kind,
                stmts: m.stmts.clone(),
                imports,
                interface,
                own_bindings: m.own_bindings.clone(),
                import_bindings: m.import_bindings.clone(),
                namespace_imports: m.namespace_imports.clone(),
                export_names,
            });
        }
        let mut diagnostics = self.diagnostics.clone();
        diagnostics.sort_by(|a, b| {
            let pa = a.path.as_deref().unwrap_or("");
            let pb = b.path.as_deref().unwrap_or("");
            (pa, a.line, a.col).cmp(&(pb, b.line, b.col))
        });
        let source_snapshot = build_module_snapshot(&self.modules, &[]);
        CheckResult {
            diagnostics,
            modules,
            entry_ids,
            source_snapshot,
        }
    }
}

/// Build the parsed-module snapshot used by the executor to run exactly the
/// modules this check read. Source modules are keyed by canonical identity;
/// each dotted import name maps to the module (or dynamic plugin) the checker
/// resolved it to.
fn build_module_snapshot(
    modules: &[ModuleData],
    extra_resolved: &[ImportDeclSpec],
) -> levitas_syntax::snapshot::ModuleSnapshot {
    let mut snapshot = levitas_syntax::snapshot::ModuleSnapshot::new();
    let mut source_indices: HashMap<usize, usize> = HashMap::new();
    for m in modules {
        if m.kind == ModuleKind::Source {
            let index = snapshot.add_source_with_display(&m.identity, &m.display, m.stmts.clone());
            source_indices.insert(m.id, index);
        }
    }
    let resolution_for = |decl: &ImportDeclSpec,
                          modules: &[ModuleData],
                          source_indices: &HashMap<usize, usize>|
     -> Option<levitas_syntax::snapshot::SnapshotResolution> {
        match modules.get(decl.dep_graph_id) {
            Some(dep) if dep.kind == ModuleKind::Source => {
                source_indices
                    .get(&decl.dep_graph_id)
                    .copied()
                    .map(levitas_syntax::snapshot::SnapshotResolution::Source)
            }
            Some(dep) if dep.kind == ModuleKind::DynamicPlugin => {
                match &dep.plugin_native {
                    Some(info) => Some(
                        levitas_syntax::snapshot::SnapshotResolution::PluginModule(
                            info.clone(),
                        ),
                    ),
                    None => Some(levitas_syntax::snapshot::SnapshotResolution::Plugin),
                }
            }
            _ => None,
        }
    };
    let bind = |snapshot: &mut levitas_syntax::snapshot::ModuleSnapshot,
                    importer_identity: &str,
                    decl: &ImportDeclSpec| {
        if let Some(resolution) = resolution_for(decl, modules, &source_indices) {
            snapshot.bind_edge(importer_identity, &decl.dotted, resolution.clone());
            match resolution {
                levitas_syntax::snapshot::SnapshotResolution::Source(index) => {
                    snapshot.bind_source(&decl.dotted, index);
                }
                levitas_syntax::snapshot::SnapshotResolution::Plugin => {
                    snapshot.bind_plugin(&decl.dotted);
                }
                levitas_syntax::snapshot::SnapshotResolution::PluginModule(info) => {
                    snapshot.bind_plugin_module(&decl.dotted, info);
                }
            }
        }
    };
    for m in modules {
        for decl in &m.resolved_imports {
            bind(&mut snapshot, &m.identity, decl);
        }
    }
    for decl in extra_resolved {
        bind(&mut snapshot, "repl:root", decl);
    }
    snapshot
}

pub fn check_files(entries: &[PathBuf], options: &CheckOptions) -> CheckResult {
    let root = Loader::resolve_root(entries, options);
    let mut loader = Loader::new(root, options.clone());
    loader.load_entries(entries);
    loader.check_all();
    let entry_ids = loader.entry_ids.clone();
    loader.build_result(entry_ids)
}

pub fn check_file(path: impl AsRef<Path>, options: &CheckOptions) -> CheckResult {
    check_files(&[path.as_ref().to_path_buf()], options)
}

/// Check a file entry whose source text and parsed statements were already
/// read by the caller, without re-reading the entry path from disk.
/// Imported dependencies are still read once by this check and captured in
/// the returned [`CheckResult::source_snapshot`].
pub fn check_file_parsed(
    path: impl AsRef<Path>,
    source: &str,
    stmts: Vec<Stmt>,
    options: &CheckOptions,
) -> CheckResult {
    let path = path.as_ref();
    let root = Loader::resolve_root(&[path.to_path_buf()], options);
    let mut loader = Loader::new(root, options.clone());
    if let Some(id) = loader.load_entry_file_parsed(path, source.to_string(), stmts) {
        if !loader.entry_ids_contains(id) {
            loader.entry_ids.push(id);
        }
    }
    loader.check_all();
    let entry_ids = loader.entry_ids.clone();
    loader.build_result(entry_ids)
}

/// Check a file entry whose source text was already read by the caller,
/// without re-reading the entry path from disk. The checker parses the
/// supplied source itself so syntax diagnostics use the canonical checker
/// form.
pub fn check_file_source(
    path: impl AsRef<Path>,
    source: &str,
    options: &CheckOptions,
) -> CheckResult {
    let path = path.as_ref();
    let root = Loader::resolve_root(&[path.to_path_buf()], options);
    let mut loader = Loader::new(root, options.clone());
    if let Some(id) = loader.load_entry_file_source(path, source) {
        if !loader.entry_ids_contains(id) {
            loader.entry_ids.push(id);
        }
    }
    loader.check_all();
    let entry_ids = loader.entry_ids.clone();
    loader.build_result(entry_ids)
}

pub fn check_source(source: &str, options: &CheckOptions) -> CheckResult {
    let root = options
        .root
        .as_ref()
        .map(|p| absolutize(p))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut loader = Loader::new(root, options.clone());
    loader.entry_ids = Vec::new();
    let stmts = match levitas_syntax::parse_source(source) {
        Ok(s) => s,
        Err(e) => {
            loader.diagnostics.push(TypeDiagnostic::syntax(
                None,
                e.line,
                e.col,
                Some(e.span),
                e.message,
            ));
            loader.load_failed = true;
            return loader.build_result(Vec::new());
        }
    };
    check_source_module(loader, source, stmts)
}

/// Check a source string whose statements were already parsed by the caller.
/// The checker still clones the parsed AST into its checked module record;
/// callers that already have a syntax diagnostic use this to avoid parsing
/// the same source twice.
pub fn check_source_parsed(
    source: &str,
    stmts: Vec<Stmt>,
    options: &CheckOptions,
) -> CheckResult {
    let root = options
        .root
        .as_ref()
        .map(|p| absolutize(p))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut loader = Loader::new(root, options.clone());
    loader.entry_ids = Vec::new();
    check_source_module(loader, source, stmts)
}

fn check_source_module(
    mut loader: Loader,
    source: &str,
    stmts: Vec<Stmt>,
) -> CheckResult {
    let namespace_id = loader.world.alloc_module_id();
    let id = loader.push_module(ModuleData {
        id: 0,
        namespace_id,
        identity: "source:entry".to_string(),
        dotted: "<source>".to_string(),
        display: "<source>".to_string(),
        path: None,
        path_display: None,
        source: source.to_string(),
        stmts,
        kind: ModuleKind::Source,
        boundary: Boundary::Root,
        plugin_native: None,
        resolved_imports: Vec::new(),
        interface: ModuleInterface::default(),
        own_bindings: Vec::new(),
        import_bindings: Vec::new(),
        namespace_imports: Vec::new(),
        export_names: Vec::new(),
    });
    let identity = "source:entry".to_string();
    loader.by_canonical.insert(identity.clone(), id);
    loader.stack.push(StackFrame { identity, display: "<source>".to_string() });
    loader.load_source_body(id, "<source>");
    loader.stack.pop();
    loader.order.push(id);
    loader.check_all();
    loader.build_result(vec![id])
}

fn extract_import_decls(stmts: &[Stmt]) -> Vec<ParsedImport> {
    let mut out = Vec::new();
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Import { module, alias } => {
                let dotted = module.join(".");
                let binding = alias
                    .clone()
                    .unwrap_or_else(|| module.last().cloned().unwrap_or_default());
                out.push(ParsedImport {
                    dotted,
                    line: stmt.line,
                    kind: ParsedImportKind::Namespace { binding },
                });
            }
            StmtKind::FromImport { module, items, exported } => {
                let dotted = module.join(".");
                let items = items
                    .iter()
                    .map(|(name, alias)| {
                        (name.clone(), alias.clone().unwrap_or_else(|| name.clone()))
                    })
                    .collect();
                out.push(ParsedImport {
                    dotted,
                    line: stmt.line,
                    kind: ParsedImportKind::From { items, exported: *exported },
                });
            }
            _ => {}
        }
    }
    out
}

fn collect_nested_imports(stmts: &[Stmt], direct_top: bool, out: &mut Vec<usize>) {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Import { .. } | StmtKind::FromImport { .. } => {
                if !direct_top {
                    out.push(stmt.line);
                }
            }
            StmtKind::If { cond, then_body, else_body } => {
                collect_nested_imports_expr(cond, out);
                collect_nested_imports(then_body, false, out);
                collect_nested_imports(else_body, false, out);
            }
            StmtKind::While { cond, body } => {
                collect_nested_imports_expr(cond, out);
                collect_nested_imports(body, false, out);
            }
            StmtKind::For { pattern, iter, body } => {
                collect_nested_imports_expr(pattern, out);
                collect_nested_imports_expr(iter, out);
                collect_nested_imports(body, false, out);
            }
            StmtKind::Try { try_body, catch_body, finally_body, .. } => {
                collect_nested_imports(try_body, false, out);
                if let Some(b) = catch_body {
                    collect_nested_imports(b, false, out);
                }
                if let Some(b) = finally_body {
                    collect_nested_imports(b, false, out);
                }
            }
            StmtKind::FnDef { body, params, .. } => {
                for p in params {
                    if let Some(d) = &p.default {
                        collect_nested_imports_expr(d, out);
                    }
                }
                collect_nested_imports(body, false, out);
            }
            StmtKind::Assign { target, value, .. } => {
                collect_nested_imports_expr(target, out);
                collect_nested_imports_expr(value, out);
            }
            StmtKind::TypedBinding { value, .. } => collect_nested_imports_expr(value, out),
            StmtKind::Expr(e) => collect_nested_imports_expr(e, out),
            StmtKind::Return(Some(e)) => collect_nested_imports_expr(e, out),
            StmtKind::Throw(e) => collect_nested_imports_expr(e, out),
            _ => {}
        }
    }
}

fn collect_nested_imports_expr(expr: &Expr, out: &mut Vec<usize>) {
    match &expr.kind {
        ExprKind::Match { scrutinee, arms } => {
            collect_nested_imports_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_nested_imports_expr(g, out);
                }
                match &arm.body {
                    MatchBody::Expr(e) => collect_nested_imports_expr(e, out),
                    MatchBody::Block(stmts) => collect_nested_imports(stmts, false, out),
                }
            }
        }
        ExprKind::IfExpr { cond, then_expr, else_expr } => {
            collect_nested_imports_expr(cond, out);
            collect_nested_imports_expr(then_expr, out);
            collect_nested_imports_expr(else_expr, out);
        }
        ExprKind::Function { body, params, .. } => {
            for p in params {
                if let Some(d) = &p.default {
                    collect_nested_imports_expr(d, out);
                }
            }
            collect_nested_imports(body, false, out);
        }
        ExprKind::List(items) => {
            for e in items {
                collect_nested_imports_expr(e, out);
            }
        }
        ExprKind::Map(pairs) => {
            for (k, v) in pairs {
                collect_nested_imports_expr(k, out);
                collect_nested_imports_expr(v, out);
            }
        }
        ExprKind::Unary(_, e) | ExprKind::Paren(e) | ExprKind::TypeTest { value: e, .. } => {
            collect_nested_imports_expr(e, out);
        }
        ExprKind::Binary(_, l, r) => {
            collect_nested_imports_expr(l, out);
            collect_nested_imports_expr(r, out);
        }
        ExprKind::Call(callee, args) => {
            collect_nested_imports_expr(callee, out);
            for a in args {
                collect_nested_imports_expr(&a.expr, out);
            }
        }
        ExprKind::Index(b, k) => {
            collect_nested_imports_expr(b, out);
            collect_nested_imports_expr(k, out);
        }
        ExprKind::Slice { object, start, stop, step } => {
            collect_nested_imports_expr(object, out);
            for part in [start, stop, step].into_iter().flatten() {
                collect_nested_imports_expr(part, out);
            }
        }
        ExprKind::Get(b, _) => collect_nested_imports_expr(b, out),
        ExprKind::Construct { head, fields } => {
            collect_nested_imports_expr(head, out);
            for (_, v) in fields {
                collect_nested_imports_expr(v, out);
            }
        }
        ExprKind::FormattedString(parts) => {
            for p in parts {
                if let FormattedPart::Expr(e) = p {
                    collect_nested_imports_expr(e, out);
                }
            }
        }
        _ => {}
    }
}


/// Persistent REPL checker session: one root module whose typed globals,
/// functions, types, and imports accumulate across inputs (SPEC §9.7).
/// Each input is checked transactionally against the accumulated environment;
/// on any compile/type diagnostic the session state is rolled back unchanged,
/// and dependency modules/plugins loaded by earlier valid inputs stay cached
/// (no hot reload). Top-level `await` is allowed and typed like any module
/// top-level expression.
#[derive(Clone, Copy, Debug, Default)]
struct ModuleNominalRange {
    records_start: usize,
    records_end: usize,
    enums_start: usize,
    enums_end: usize,
}

#[derive(Clone)]
pub struct CheckerSession {
    loader: Loader,
    root_module: ModuleCtx,
    checked_order: usize,
    /// Root import binding name -> graph module id of its dependency.
    import_deps: HashMap<String, usize>,
    /// Resolved root import declarations of the most recently accepted input,
    /// retained alongside the loader's module graph to build the execution
    /// snapshot for that input.
    last_input_resolved: Vec<ImportDeclSpec>,
    /// Dependency module graph ids newly loaded by the most recently accepted
    /// input (used to evict uninitialized modules after execution).
    last_input_module_ids: Vec<usize>,
    /// World nominal allocation ranges for each graph module id.
    module_nominals: HashMap<usize, ModuleNominalRange>,
    /// World nominal allocation starts recorded before checking the root
    /// module of the most recent accepted input.
    last_root_records_start: usize,
    last_root_enums_start: usize,
}

impl CheckerSession {
    /// Create a fresh REPL root module. `options.root` fixes the project root
    /// for import/plugin resolution; `dynamic_plugins` mirrors `--no-plugins`.
    pub fn new(options: CheckOptions) -> Self {
        let root = Loader::resolve_root(&[], &options);
        let mut loader = Loader::new(root, options);
        let namespace_id = loader.world.alloc_module_id();
        let root_module = ModuleCtx::empty(0, namespace_id, "main".to_string());
        CheckerSession {
            loader,
            root_module,
            checked_order: 0,
            import_deps: HashMap::new(),
            last_input_resolved: Vec::new(),
            last_input_module_ids: Vec::new(),
            module_nominals: HashMap::new(),
            last_root_records_start: 0,
            last_root_enums_start: 0,
        }
    }

    /// Checked interface of the persistent REPL root module after all accepted
    /// inputs so far.
    pub fn root_interface(&self) -> &ModuleInterface {
        &self.root_module.interface
    }

    /// Names of root value/import bindings currently installed in this session.
    pub fn value_binding_names(&self) -> Vec<String> {
        self.root_module
            .globals
            .iter()
            .filter(|(_, binding)| {
                matches!(
                    binding.kind,
                    GlobalKind::OwnValue
                        | GlobalKind::OwnFunction
                        | GlobalKind::OwnInferred
                        | GlobalKind::ImportValue
                        | GlobalKind::ImportNamespace
                        | GlobalKind::ImportType
                )
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Typecheck one REPL input against the accumulated typed environment.
    /// Diagnostics are returned with `<source>` locations; on any error the
    /// typed environment and dependency cache are left exactly as before.
    pub fn check_source(&mut self, source: &str) -> CheckResult {
        self.loader.diagnostics.clear();
        self.loader.load_failed = false;
        self.loader.validation_failed = false;
        let backup_loader = self.loader.clone();
        let backup_module = self.root_module.clone();
        let ok = self.check_input_inner(source);
        let diagnostics = std::mem::take(&mut self.loader.diagnostics);
        let source_snapshot = if ok {
            build_module_snapshot(&self.loader.modules, &self.last_input_resolved)
        } else {
            self.loader = backup_loader;
            self.root_module = backup_module;
            levitas_syntax::snapshot::ModuleSnapshot::default()
        };
        CheckResult {
            diagnostics,
            modules: Vec::new(),
            entry_ids: Vec::new(),
            source_snapshot,
        }
    }

    /// Reconcile the persistent typed environment after one REPL input has
    /// been checked and executed. `before` is the pre-input snapshot, so on a
    /// runtime failure pre-existing bindings keep their prior (sound) types
    /// while newly introduced bindings are retained only if the interpreter
    /// installed them. On success, newly declared bindings that never ran (for
    /// example inside a false conditional) are removed. Dependency modules
    /// are reconciled with the interpreter's initialized-module set, evicting
    /// and compacting only modules the interpreter did not retain.
    pub fn reconcile_after_execution<F, G, H>(
        &mut self,
        before: &CheckerSession,
        runtime_error: bool,
        installed: F,
        module_initialized: G,
        unchanged: H,
    ) where
        F: Fn(&str) -> bool,
        G: Fn(&str) -> bool,
        H: Fn(&str) -> bool,
    {
        let current = std::mem::replace(
            &mut self.root_module,
            ModuleCtx::empty(0, 0, String::new()),
        );
        let next_root = if runtime_error {
            let mut restored = before.root_module.clone();
            for (name, binding) in &current.globals {
                if before.root_module.globals.contains_key(name) {
                    continue;
                }
                let value_binding = matches!(
                    binding.kind,
                    GlobalKind::OwnValue
                        | GlobalKind::OwnFunction
                        | GlobalKind::OwnInferred
                        | GlobalKind::ImportValue
                        | GlobalKind::ImportNamespace
                        | GlobalKind::ImportType
                );
                if !value_binding || !installed(name) {
                    continue;
                }
                restored.globals.insert(name.clone(), binding.clone());
                if matches!(
                    binding.kind,
                    GlobalKind::ImportValue
                        | GlobalKind::ImportNamespace
                        | GlobalKind::ImportType
                ) {
                    if current.import_bindings.iter().any(|n| n == name)
                        && !restored.import_bindings.contains(name)
                    {
                        restored.import_bindings.push(name.clone());
                    }
                    if let Some(ns) = current.namespaces.get(name) {
                        restored.namespaces.insert(name.clone(), ns.clone());
                    }
                    if let Some(export) = current.imported_types.get(name) {
                        restored.imported_types.insert(name.clone(), export.clone());
                    }
                }
            }
            restored
        } else {
            let mut next = current;
            let keys: Vec<String> = next.globals.keys().cloned().collect();
            for name in keys {
                let Some(binding) = next.globals.get(&name) else {
                    continue;
                };
                let value_binding = matches!(
                    binding.kind,
                    GlobalKind::OwnValue
                        | GlobalKind::OwnFunction
                        | GlobalKind::OwnInferred
                        | GlobalKind::ImportValue
                        | GlobalKind::ImportNamespace
                        | GlobalKind::ImportType
                );
                if value_binding && !installed(&name) {
                    next.globals.remove(&name);
                } else if let Some(old_binding) = before.root_module.globals.get(&name) {
                    // An existing binding whose type changed but whose runtime
                    // value is unchanged was not actually reassigned/redefined
                    // by this input (for example a declaration in a false
                    // branch). Keep its pre-input type, which matches the
                    // still-installed value.
                    let type_changed = next
                        .globals
                        .get(&name)
                        .is_some_and(|binding| binding.ty != old_binding.ty);
                    if type_changed && unchanged(&name) {
                        next.globals.insert(name.clone(), old_binding.clone());
                    }
                }
            }
            next
        };
        self.root_module = next_root;

        // Match checker module retention with interpreter initialized state by
        // exact module identity (display names are ambiguous across plugins
        // and source files).
        let mut evicted: HashSet<usize> = HashSet::new();
        for id in &self.last_input_module_ids {
            if let Some(module) = self.loader.modules.get(*id) {
                if !module_initialized(&module.identity) {
                    evicted.insert(*id);
                }
            }
        }

        // Nominal IDs that are about to be removed: new root declarations from
        // a failed input plus allocations owned by evicted modules.
        let mut dropped_records: Vec<(u32, u32)> = Vec::new();
        let mut dropped_enums: Vec<(u32, u32)> = Vec::new();
        if runtime_error {
            let records_end = self.loader.world.records.len();
            let records_start = self.last_root_records_start.min(records_end);
            if records_start < records_end {
                dropped_records.push((records_start as u32, records_end as u32));
            }
            let enums_end = self.loader.world.enums.len();
            let enums_start = self.last_root_enums_start.min(enums_end);
            if enums_start < enums_end {
                dropped_enums.push((enums_start as u32, enums_end as u32));
            }
        }
        for id in &evicted {
            if let Some(range) = self.module_nominals.get(id) {
                if range.records_start < range.records_end {
                    dropped_records.push((range.records_start as u32, range.records_end as u32));
                }
                if range.enums_start < range.enums_end {
                    dropped_enums.push((range.enums_start as u32, range.enums_end as u32));
                }
            }
        }
        if !dropped_records.is_empty() || !dropped_enums.is_empty() {
            let keys: Vec<String> = self.root_module.globals.keys().cloned().collect();
            for name in keys {
                if before.root_module.globals.contains_key(&name) {
                    continue;
                }
                let Some(binding) = self.root_module.globals.get(&name) else {
                    continue;
                };
                let mut bad_type = ty_references_ranges(
                    &binding.ty,
                    &dropped_records,
                    &dropped_enums,
                );
                if let Some(export) = &binding.type_export {
                    match export {
                        TypeExport::Record(id, _) => {
                            bad_type |= id_in_ranges(*id, &dropped_records);
                        }
                        TypeExport::Enum(id, _) => {
                            bad_type |= id_in_ranges(*id, &dropped_enums);
                        }
                        TypeExport::Host { .. } => {}
                    }
                }
                if bad_type {
                    self.root_module.globals.remove(&name);
                }
            }
        }

        let own_names = std::mem::take(&mut self.root_module.own_names);
        self.root_module.own_names = own_names
            .into_iter()
            .filter(|name| self.root_module.globals.contains_key(name))
            .collect();
        let predeclared = std::mem::take(&mut self.root_module.predeclared_functions);
        self.root_module.predeclared_functions = predeclared
            .into_iter()
            .filter(|name| {
                matches!(
                    self.root_module.globals.get(name).map(|binding| binding.kind),
                    Some(GlobalKind::OwnFunction)
                )
            })
            .collect();
        self.root_module.import_bindings.retain(|name| {
            matches!(
                self.root_module.globals.get(name).map(|b| b.kind),
                Some(
                    GlobalKind::ImportValue
                        | GlobalKind::ImportNamespace
                        | GlobalKind::ImportType
                )
            )
        });
        self.root_module
            .imported_types
            .retain(|name, _| self.root_module.globals.contains_key(name));
        self.root_module
            .namespaces
            .retain(|name, _| self.root_module.globals.contains_key(name));
        let import_names: HashSet<String> =
            self.root_module.import_bindings.iter().cloned().collect();
        self.import_deps.retain(|name, _| import_names.contains(name));

        // Drop nominal allocations that belong only to evicted/unexecuted
        // failed inputs. Never truncate below any nominal ID still referenced
        // by persisted root bindings/types or retained module interfaces.
        if runtime_error {
            let mut cut_records = self.last_root_records_start;
            let mut cut_enums = self.last_root_enums_start;
            for id in &evicted {
                if let Some(range) = self.module_nominals.get(id) {
                    cut_records = cut_records.min(range.records_start);
                    cut_enums = cut_enums.min(range.enums_start);
                }
            }
            let mut referenced_records: HashSet<u32> = HashSet::new();
            let mut referenced_enums: HashSet<u32> = HashSet::new();
            for binding in self.root_module.globals.values() {
                collect_ty_nominal_ids(
                    &binding.ty,
                    &mut referenced_records,
                    &mut referenced_enums,
                );
                if let Some(export) = &binding.type_export {
                    collect_type_export_nominal_ids(
                        export,
                        &mut referenced_records,
                        &mut referenced_enums,
                    );
                }
            }
            for export in self
                .root_module
                .own_types
                .values()
                .chain(self.root_module.imported_types.values())
            {
                collect_type_export_nominal_ids(
                    export,
                    &mut referenced_records,
                    &mut referenced_enums,
                );
            }
            for (id, module) in self.loader.modules.iter().enumerate() {
                if evicted.contains(&id) {
                    continue;
                }
                collect_interface_nominal_ids(
                    &module.interface,
                    &mut referenced_records,
                    &mut referenced_enums,
                );
            }
            if let Some(max_id) = referenced_records.iter().max() {
                cut_records = cut_records.max(*max_id as usize + 1);
            }
            if let Some(max_id) = referenced_enums.iter().max() {
                cut_enums = cut_enums.max(*max_id as usize + 1);
            }
            let records_len = self.loader.world.records.len();
            let enums_len = self.loader.world.enums.len();
            cut_records = cut_records.min(records_len);
            cut_enums = cut_enums.min(enums_len);
            let records_safe = cut_records >= records_len
                || self.module_nominals.iter().all(|(id, range)| {
                    evicted.contains(id) || range.records_end <= cut_records
                });
            let enums_safe = cut_enums >= enums_len
                || self.module_nominals.iter().all(|(id, range)| {
                    evicted.contains(id) || range.enums_end <= cut_enums
                });
            if cut_records < records_len && records_safe {
                self.loader.world.records.truncate(cut_records);
            }
            if cut_enums < enums_len && enums_safe {
                self.loader.world.enums.truncate(cut_enums);
            }
        }

        if !evicted.is_empty() {
            let mut evicted_namespaces: HashSet<u32> = HashSet::new();
            let mut evicted_plugins: Vec<String> = Vec::new();
            for id in &evicted {
                if let Some(module) = self.loader.modules.get(*id) {
                    evicted_namespaces.insert(module.namespace_id);
                    if module.kind == ModuleKind::DynamicPlugin {
                        evicted_plugins.push(module.dotted.clone());
                    }
                }
            }
            if !evicted_namespaces.is_empty() {
                self.loader
                    .world
                    .module_interfaces
                    .retain(|namespace_id, _| !evicted_namespaces.contains(namespace_id));
            }
            if !evicted_plugins.is_empty() {
                self.loader.world.host_types.retain(|key, _| {
                    !evicted_plugins
                        .iter()
                        .any(|dotted| key.starts_with(&format!("{}.", dotted)))
                });
            }
            let old_modules = std::mem::take(&mut self.loader.modules);
            let mut id_map: HashMap<usize, usize> = HashMap::new();
            let mut new_modules = Vec::with_capacity(old_modules.len().saturating_sub(evicted.len()));
            for (old_id, mut module) in old_modules.into_iter().enumerate() {
                if evicted.contains(&old_id) {
                    continue;
                }
                let new_id = new_modules.len();
                id_map.insert(old_id, new_id);
                module.id = new_id;
                new_modules.push(module);
            }
            for module in &mut new_modules {
                for import in &mut module.resolved_imports {
                    if let Some(&new_dep) = id_map.get(&import.dep_graph_id) {
                        import.dep_graph_id = new_dep;
                    }
                }
                for (_, dep) in &mut module.namespace_imports {
                    if let Some(&new_dep) = id_map.get(dep) {
                        *dep = new_dep;
                    }
                }
            }
            self.loader.modules = new_modules;
            self.loader.order = self
                .loader
                .order
                .iter()
                .filter_map(|id| id_map.get(id).copied())
                .collect();
            self.loader.entry_ids = self
                .loader
                .entry_ids
                .iter()
                .filter_map(|id| id_map.get(id).copied())
                .collect();
            remap_dep_cache(&mut self.loader.by_canonical, &id_map);
            remap_dep_cache(&mut self.loader.native_cache, &id_map);
            remap_dep_cache(&mut self.loader.plugin_cache, &id_map);
            remap_dep_cache(&mut self.loader.plugin_native_cache, &id_map);
            let old_nominals = std::mem::take(&mut self.module_nominals);
            self.module_nominals = old_nominals
                .into_iter()
                .filter_map(|(old_id, range)| {
                    id_map.get(&old_id).copied().map(|new_id| (new_id, range))
                })
                .collect();
            self.import_deps.retain(|_, dep| id_map.contains_key(dep));
            for dep in self.import_deps.values_mut() {
                *dep = id_map[dep];
            }
            for namespace in self.root_module.namespaces.values_mut() {
                if let Some(&new_dep) = id_map.get(&namespace.dep_graph_id) {
                    namespace.dep_graph_id = new_dep;
                }
            }
        }
        self.checked_order = self.loader.order.len();
        self.last_input_module_ids.clear();

        // Final safety net: root bindings/interfaces must never retain a
        // nominal ID that no longer exists in the world arenas.
        let records_len = self.loader.world.records.len() as u32;
        let enums_len = self.loader.world.enums.len() as u32;
        let keys: Vec<String> = self.root_module.globals.keys().cloned().collect();
        for name in keys {
            let Some(binding) = self.root_module.globals.get(&name) else {
                continue;
            };
            let mut valid = type_in_bounds(&binding.ty, records_len, enums_len);
            if let Some(export) = &binding.type_export {
                valid &= type_export_in_bounds(export, records_len, enums_len);
            }
            if !valid {
                self.root_module.globals.remove(&name);
            }
        }
        self.root_module
            .own_types
            .retain(|_, export| type_export_in_bounds(export, records_len, enums_len));
        self.root_module
            .imported_types
            .retain(|_, export| type_export_in_bounds(export, records_len, enums_len));
        self.root_module.import_bindings.retain(|name| {
            matches!(
                self.root_module.globals.get(name).map(|b| b.kind),
                Some(
                    GlobalKind::ImportValue
                        | GlobalKind::ImportNamespace
                        | GlobalKind::ImportType
                )
            )
        });
        self.root_module
            .imported_types
            .retain(|name, _| self.root_module.globals.contains_key(name));
        self.root_module
            .namespaces
            .retain(|name, _| self.root_module.globals.contains_key(name));
        let import_names: HashSet<String> =
            self.root_module.import_bindings.iter().cloned().collect();
        self.import_deps.retain(|name, _| import_names.contains(name));

        let mut root_ctx = std::mem::replace(
            &mut self.root_module,
            ModuleCtx::empty(0, 0, String::new()),
        );
        {
            let mut checker = Checker::new(&mut self.loader.world);
            checker.module = root_ctx;
            checker.refresh_repl_interface();
            root_ctx = std::mem::replace(
                &mut checker.module,
                ModuleCtx::empty(0, 0, String::new()),
            );
        }
        self.root_module = root_ctx;
    }

    fn check_input_inner(&mut self, source: &str) -> bool {
        let stmts = match levitas_syntax::parse_source(source) {
            Ok(stmts) => stmts,
            Err(err) => {
                self.loader.diagnostics.push(TypeDiagnostic::syntax(
                    None,
                    err.line,
                    err.col,
                    Some(err.span),
                    err.message,
                ));
                return false;
            }
        };
        let mut nested = Vec::new();
        collect_nested_imports(&stmts, true, &mut nested);
        for line in nested {
            self.loader.diagnostics.push(TypeDiagnostic::syntax(
                Some("<source>".to_string()),
                line,
                1,
                None,
                "import declarations are allowed only at module top level",
            ));
            self.loader.validation_failed = true;
        }
        if self.loader.validation_failed {
            return false;
        }

        let parsed = extract_import_decls(&stmts);
        let mut resolved = Vec::new();
        for decl in parsed {
            let Some((dep_id, dep_ns, dep_display)) = self.loader.resolve_import_module(
                &decl.dotted,
                &Boundary::Root,
                Some("<source>".to_string()),
                decl.line,
            ) else {
                continue;
            };
            let (kind, reexport) = match decl.kind {
                ParsedImportKind::Namespace { binding } => (ImportSpecKind::Namespace { binding }, false),
                ParsedImportKind::From { items, exported } => (ImportSpecKind::From { items }, exported),
            };
            resolved.push(ImportDeclSpec {
                dotted: decl.dotted,
                dep_graph_id: dep_id,
                dep_namespace_id: dep_ns,
                dep_display,
                line: decl.line,
                kind,
                reexport,
            });
        }
        if self.loader.load_failed {
            return false;
        }

        // Import binding validation against the accumulated root module and
        // declarations introduced by this same input.
        let own_new = collect_bindings(&stmts);
        let mut seen_imports: HashSet<String> = HashSet::new();
        for decl in &resolved {
            let bindings: Vec<String> = match &decl.kind {
                ImportSpecKind::Namespace { binding } => vec![binding.clone()],
                ImportSpecKind::From { items } => {
                    items.iter().map(|(_, binding)| binding.clone()).collect()
                }
            };
            for binding in bindings {
                let mut failed = false;
                if !seen_imports.insert(binding.clone()) {
                    self.loader.diagnostics.push(TypeDiagnostic::error(
                        Some("<source>".to_string()),
                        decl.line,
                        1,
                        None,
                        format!("duplicate import binding '{}'", binding),
                    ));
                    failed = true;
                } else if self.root_module.import_bindings.contains(&binding) {
                    self.loader.diagnostics.push(TypeDiagnostic::error(
                        Some("<source>".to_string()),
                        decl.line,
                        1,
                        None,
                        format!("duplicate import binding '{}'", binding),
                    ));
                    failed = true;
                } else if self.root_module.globals.contains_key(&binding)
                    || self.root_module.own_types.contains_key(&binding)
                    || own_new.contains(&binding)
                {
                    self.loader.diagnostics.push(TypeDiagnostic::error(
                        Some("<source>".to_string()),
                        decl.line,
                        1,
                        None,
                        format!(
                            "cannot bind import name '{}': already defined in this module",
                            binding
                        ),
                    ));
                    failed = true;
                }
                if failed {
                    self.loader.validation_failed = true;
                }
            }
        }
        if self.loader.validation_failed {
            return false;
        }

        // Validate imports of newly loaded dependency modules, then check only
        // those modules in dependency-first order.
        self.loader.validate_imports();
        if self.loader.validation_failed {
            return false;
        }
        let old_checked = self.checked_order;
        let order_len = self.loader.order.len();
        let mut outputs: Vec<(usize, crate::checker::interface::ModuleCheckOutput)> = Vec::new();
        let mut new_nominals: HashMap<usize, ModuleNominalRange> = HashMap::new();
        {
            let checker_inputs: Vec<ModuleInput> = self.loader.order[old_checked..order_len]
                .iter()
                .filter_map(|&id| {
                    let m = &self.loader.modules[id];
                    if m.kind != ModuleKind::Source {
                        return None;
                    }
                    Some(ModuleInput {
                        id: m.id,
                        namespace_id: m.namespace_id,
                        display: m.display.clone(),
                        path: m.path_display.clone(),
                        source: m.source.clone(),
                        stmts: m.stmts.clone(),
                        imports: m.resolved_imports.clone(),
                    })
                })
                .collect();
            let mut checker = Checker::new(&mut self.loader.world);
            for input in checker_inputs {
                let id = input.id;
                let records_start = checker.world.records.len();
                let enums_start = checker.world.enums.len();
                let output = checker.check_source_module(input);
                let records_end = checker.world.records.len();
                let enums_end = checker.world.enums.len();
                new_nominals.insert(
                    id,
                    ModuleNominalRange {
                        records_start,
                        records_end,
                        enums_start,
                        enums_end,
                    },
                );
                outputs.push((id, output));
            }
            self.loader.diagnostics.append(&mut checker.diagnostics);
        }
        for (id, output) in outputs {
            if let Some(m) = self.loader.modules.get_mut(id) {
                m.interface = output.interface.clone();
                m.own_bindings = output.own_bindings;
                m.import_bindings = output.import_bindings;
                m.namespace_imports = output.namespace_imports;
                m.export_names = output.export_names;
            }
        }
        self.loader.refresh_source_interfaces();
        if self.loader.diagnostics.iter().any(|d| d.is_error()) {
            return false;
        }

        // Check the input incrementally against the persistent root module.
        let root_records_start = self.loader.world.records.len();
        let root_enums_start = self.loader.world.enums.len();
        let mut root_ctx = self.root_module.clone();
        root_ctx.path = None;
        root_ctx.display = "main".to_string();
        root_ctx.source = source.to_string();
        root_ctx.line_map = LineMap::new(source);
        root_ctx.type_scopes.clear();
        root_ctx.type_param_scopes.clear();
        let mut checker = Checker::new(&mut self.loader.world);
        checker.module = root_ctx;
        checker.repl_mode = true;
        checker.var_start = 0;
        checker.checking_module_id = checker.module.id;
        checker.check_repl_input(&stmts, &resolved);
        if checker.persisted_types_have_var() {
            checker.diagnostics.push(TypeDiagnostic::error(
                None,
                1,
                1,
                None,
                "internal error: unresolved type variable remained in the REPL environment",
            ));
        }
        let has_errors = checker.diagnostics.iter().any(|d| d.is_error());
        let diagnostics = std::mem::take(&mut checker.diagnostics);
        if has_errors {
            drop(checker);
            self.loader.diagnostics.extend(diagnostics);
            return false;
        }
        let module = std::mem::replace(
            &mut checker.module,
            ModuleCtx::empty(0, 0, String::new()),
        );
        drop(checker);
        self.root_module = module;
        self.checked_order = order_len;
        self.import_deps.retain(|name, _| self.root_module.globals.contains_key(name));
        for decl in &resolved {
            match &decl.kind {
                ImportSpecKind::Namespace { binding } => {
                    self.import_deps.insert(binding.clone(), decl.dep_graph_id);
                }
                ImportSpecKind::From { items } => {
                    for (_, binding) in items {
                        self.import_deps.insert(binding.clone(), decl.dep_graph_id);
                    }
                }
            }
        }
        self.last_input_module_ids = self.loader.order[old_checked..order_len].to_vec();
        self.last_input_resolved = resolved;
        for (id, range) in new_nominals {
            self.module_nominals.insert(id, range);
        }
        self.last_root_records_start = root_records_start;
        self.last_root_enums_start = root_enums_start;
        self.loader.diagnostics.extend(diagnostics);
        true
    }
}

fn collect_func_sig_nominal_ids(
    sig: &FuncType,
    records: &mut HashSet<u32>,
    enums: &mut HashSet<u32>,
) {
    for param in &sig.params {
        collect_ty_nominal_ids(&param.ty, records, enums);
    }
    if let Some(rest) = &sig.variadic {
        collect_ty_nominal_ids(&rest.ty, records, enums);
    }
    collect_ty_nominal_ids(&sig.ret, records, enums);
}

fn collect_ty_nominal_ids(ty: &Ty, records: &mut HashSet<u32>, enums: &mut HashSet<u32>) {
    match ty {
        Ty::Record(id, _, args) => {
            records.insert(*id);
            for arg in args {
                collect_ty_nominal_ids(arg, records, enums);
            }
        }
        Ty::Enum(id, _, args) => {
            enums.insert(*id);
            for arg in args {
                collect_ty_nominal_ids(arg, records, enums);
            }
        }
        Ty::List(t)
        | Ty::Task(t)
        | Ty::Channel(t)
        | Ty::Cell(t)
        | Ty::Iterator(t)
        | Ty::Optional(t) => collect_ty_nominal_ids(t, records, enums),
        Ty::Map(k, v) => {
            collect_ty_nominal_ids(k, records, enums);
            collect_ty_nominal_ids(v, records, enums);
        }
        Ty::Function(sig) => collect_func_sig_nominal_ids(sig, records, enums),
        Ty::GenericFn(info) => collect_func_sig_nominal_ids(&info.sig, records, enums),
        Ty::Overload(info) => {
            for candidate in &info.candidates {
                collect_func_sig_nominal_ids(&candidate.sig, records, enums);
            }
        }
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
        | Ty::Module { .. }
        | Ty::Var(_) => {}
    }
}

fn collect_type_export_nominal_ids(
    export: &TypeExport,
    records: &mut HashSet<u32>,
    enums: &mut HashSet<u32>,
) {
    match export {
        TypeExport::Record(id, _) => {
            records.insert(*id);
        }
        TypeExport::Enum(id, _) => {
            enums.insert(*id);
        }
        TypeExport::Host { .. } => {}
    }
}

fn collect_interface_nominal_ids(
    interface: &ModuleInterface,
    records: &mut HashSet<u32>,
    enums: &mut HashSet<u32>,
) {
    for ty in interface.exports.values() {
        collect_ty_nominal_ids(ty, records, enums);
    }
    for export in interface.types.values() {
        collect_type_export_nominal_ids(export, records, enums);
    }
}

fn id_in_ranges(id: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|(start, end)| id >= *start && id < *end)
}

fn ty_references_ranges(ty: &Ty, record_ranges: &[(u32, u32)], enum_ranges: &[(u32, u32)]) -> bool {
    let mut records = HashSet::new();
    let mut enums = HashSet::new();
    collect_ty_nominal_ids(ty, &mut records, &mut enums);
    records.iter().any(|id| id_in_ranges(*id, record_ranges))
        || enums.iter().any(|id| id_in_ranges(*id, enum_ranges))
}

fn type_export_in_bounds(export: &TypeExport, records_len: u32, enums_len: u32) -> bool {
    match export {
        TypeExport::Record(id, _) => *id < records_len,
        TypeExport::Enum(id, _) => *id < enums_len,
        TypeExport::Host { .. } => true,
    }
}

fn type_in_bounds(ty: &Ty, records_len: u32, enums_len: u32) -> bool {
    let mut records = HashSet::new();
    let mut enums = HashSet::new();
    collect_ty_nominal_ids(ty, &mut records, &mut enums);
    records.iter().all(|id| *id < records_len) && enums.iter().all(|id| *id < enums_len)
}

fn remap_dep_cache(cache: &mut HashMap<String, usize>, id_map: &HashMap<usize, usize>) {
    cache.retain(|_, id| id_map.contains_key(id));
    for id in cache.values_mut() {
        *id = id_map[id];
    }
}

fn native_module_interface(world: &mut World, module: &NativeModule) -> ModuleInterface {
    let dotted = module.name();
    if dotted.starts_with("std.") {
        if let Some(interface) = world.catalog.modules.get(dotted) {
            return interface.clone();
        }
    }
    // Unqualified NativeType::Host metadata resolves to the declaring
    // module's host type when that module declares one, matching the
    // NativeType contract; built-in host names are only used when the module
    // does not declare a host type with the same name.
    let mut host_scope = HostTypeScope::new(dotted);
    for descriptor in module.host_types() {
        if descriptor.module() == Some(dotted) {
            host_scope.declare(descriptor.name());
        }
    }
    let mut types = BTreeMap::new();
    for descriptor in module.host_types() {
        let host_name = descriptor.name().to_string();
        if host_name.starts_with('_') {
            continue;
        }
        // Match runtime namespace exposure exactly: only descriptors whose
        // defining module identity equals this module are exposed as nominal
        // host types (built-in type-name-only descriptors are omitted).
        if descriptor.module() != Some(dotted) {
            continue;
        }
        let methods = descriptor
            .method_names()
            .into_iter()
            .filter_map(|method_name| {
                let method = descriptor.method(&method_name)?;
                let arity = match method.arity {
                    Arity::Exact(n) => HostMethodArity::Exact(n),
                    Arity::Range(min, max) => HostMethodArity::Range(min, max),
                    Arity::Any => HostMethodArity::Any,
                };
                let is_async = method.kind == MethodKind::Async;
                let sig = method.sig.as_ref().and_then(|sig| {
                    host_method_func_type(&host_scope, &method.name, arity.clone(), is_async, sig)
                });
                Some(HostMethodDecl {
                    name: method.name,
                    arity,
                    is_async,
                    sig,
                })
            })
            .collect();
        let properties = descriptor.property_names();
        let property_types = properties
            .iter()
            .filter_map(|property| {
                descriptor
                    .property_type(property)
                    .map(|ty| (property.clone(), native_type_to_ty(&host_scope, ty)))
            })
            .collect();
        let iterator_item = descriptor
            .iterator_item()
            .map(|ty| native_type_to_ty(&host_scope, ty));
        world.register_host_type(HostTypeDecl {
            module: dotted.to_string(),
            name: host_name.clone(),
            methods,
            property_types,
            properties,
            is_iterator: descriptor.is_iterator(),
            iterator_item,
            has_close: descriptor.has_close(),
        });
        types.insert(
            host_name.clone(),
            TypeExport::Host {
                module: dotted.to_string(),
                name: host_name,
            },
        );
    }
    let mut exports = BTreeMap::new();
    for export in module.exports() {
        let name = export.name();
        if name.starts_with('_') {
            continue;
        }
        let ty = match export {
            NativeExport::Function { arity, params, .. } => Ty::function(native_callable_signature(
                &host_scope,
                name,
                *arity,
                params,
                false,
                export.signature(),
            )),
            NativeExport::AsyncFunction { arity, params, .. } => Ty::function(native_callable_signature(
                &host_scope,
                name,
                *arity,
                params,
                true,
                export.signature(),
            )),
            NativeExport::Constant { .. } => export
                .constant_type()
                .map(|ty| native_type_to_ty(&host_scope, ty))
                .unwrap_or(Ty::Any),
        };
        exports.insert(name.to_string(), ty);
    }
    let boundary_any = exports.is_empty()
        && types.is_empty()
        && module.init_hook().is_some();
    ModuleInterface {
        name: dotted.to_string(),
        exports,
        types,
        boundary_any,
    }
}

/// Declaring module and nominal host types exposed by one native/plugin
/// module while its typed metadata is translated to checker types.
struct HostTypeScope<'a> {
    module: &'a str,
    declared: HashSet<String>,
}

impl<'a> HostTypeScope<'a> {
    fn new(module: &'a str) -> Self {
        HostTypeScope { module, declared: HashSet::new() }
    }

    fn declare(&mut self, name: &str) {
        self.declared.insert(name.to_string());
    }

    /// Resolve a host type reference from this module's metadata. An explicit
    /// defining module always wins; an unqualified name resolves to the
    /// declaring module's host type when present, otherwise to a built-in
    /// host type, and finally to the declaring module (matching the
    /// NativeType::Host contract).
    fn resolve_host(&self, host_module: Option<&str>, name: &str) -> HostKind {
        if let Some(host_module) = host_module {
            return HostKind::Plugin {
                module: host_module.to_string(),
                name: name.to_string(),
            };
        }
        if self.declared.contains(name) {
            return HostKind::Plugin {
                module: self.module.to_string(),
                name: name.to_string(),
            };
        }
        if let Some(kind) = HostKind::from_name(name) {
            return kind;
        }
        HostKind::Plugin {
            module: self.module.to_string(),
            name: name.to_string(),
        }
    }
}

fn native_type_to_ty(scope: &HostTypeScope<'_>, ty: &levitas_core::host::NativeType) -> Ty {
    use levitas_core::host::NativeType;
    match ty {
        NativeType::None => Ty::None,
        NativeType::Bool => Ty::Bool,
        NativeType::Int => Ty::Int,
        NativeType::Float => Ty::Float,
        NativeType::String => Ty::String,
        NativeType::Bytes => Ty::Bytes,
        NativeType::Error => Ty::Error,
        NativeType::Never => Ty::Never,
        NativeType::Any => Ty::Any,
        NativeType::List(inner) => Ty::list(native_type_to_ty(scope, inner)),
        NativeType::Map(key, value) => {
            Ty::map(native_type_to_ty(scope, key), native_type_to_ty(scope, value))
        }
        NativeType::Task(inner) => Ty::task(native_type_to_ty(scope, inner)),
        NativeType::Channel(inner) => Ty::channel(native_type_to_ty(scope, inner)),
        NativeType::Cell(inner) => Ty::cell(native_type_to_ty(scope, inner)),
        NativeType::Iterator(inner) => Ty::iterator(native_type_to_ty(scope, inner)),
        NativeType::Optional(inner) => Ty::optional(native_type_to_ty(scope, inner)),
        NativeType::Host { module: host_module, name } => {
            Ty::Host(scope.resolve_host(host_module.as_deref(), name))
        }
        NativeType::Function(ft) => Ty::function(native_function_type_to_func(scope, ft)),
    }
}

fn native_function_type_to_func(
    scope: &HostTypeScope<'_>,
    ft: &levitas_core::host::NativeFunctionType,
) -> FuncType {
    FuncType {
        params: ft
            .params
            .iter()
            .map(|param| ParamSig {
                name: param.name.clone(),
                ty: native_type_to_ty(scope, &param.ty),
                optional: param.optional,
            })
            .collect(),
        ret: native_type_to_ty(scope, &ft.ret),
        is_async: ft.is_async,
        variadic: ft.variadic.as_ref().map(|variadic| VariadicParam {
            name: variadic.name.clone(),
            ty: native_type_to_ty(scope, &variadic.ty),
            min: variadic.min,
        }),
        allow_keywords: ft.allow_keywords,
        name: None,
    }
}

fn callable_sig_func_type(
    scope: &HostTypeScope<'_>,
    name: &str,
    arity: Arity,
    param_names: &[String],
    is_async: bool,
    sig: &levitas_core::host::NativeCallableSig,
) -> FuncType {
    let min = match arity {
        Arity::Exact(n) => n,
        Arity::Range(min, _) => min,
        Arity::Any => 0,
    };
    let mut func = FuncType {
        params: Vec::new(),
        ret: native_type_to_ty(scope, &sig.ret),
        is_async,
        variadic: None,
        allow_keywords: !param_names.is_empty(),
        name: Some(name.to_string()),
    };
    match arity {
        Arity::Range(_, None) | Arity::Any => {
            let variadic_ty = sig
                .variadic
                .as_ref()
                .map(|ty| native_type_to_ty(scope, ty))
                .unwrap_or(Ty::Any);
            func.variadic = Some(VariadicParam {
                name: None,
                ty: variadic_ty,
                min,
            });
        }
        _ => {
            for (index, ty) in sig.params.iter().enumerate() {
                func.params.push(ParamSig {
                    name: param_names.get(index).cloned(),
                    ty: native_type_to_ty(scope, ty),
                    optional: index >= min,
                });
            }
        }
    }
    func
}

fn native_callable_signature(
    scope: &HostTypeScope<'_>,
    name: &str,
    arity: Arity,
    params: &[String],
    is_async: bool,
    sig: Option<&levitas_core::host::NativeCallableSig>,
) -> FuncType {
    if let Some(sig) = sig {
        if sig.validate_for_arity(arity).is_ok() {
            return callable_sig_func_type(scope, name, arity, params, is_async, sig);
        }
    }
    let min = match arity {
        Arity::Exact(n) => n,
        Arity::Range(min, _) => min,
        Arity::Any => 0,
    };
    let mut sig_params = Vec::new();
    let mut variadic = None;
    if !params.is_empty() {
        for (index, param) in params.iter().enumerate() {
            sig_params.push(ParamSig {
                name: Some(param.clone()),
                ty: Ty::Any,
                optional: index >= min,
            });
        }
    } else {
        match arity {
            Arity::Exact(n) if n <= MAX_ARITY => {
                for _ in 0..n {
                    sig_params.push(ParamSig {
                        name: None,
                        ty: Ty::Any,
                        optional: false,
                    });
                }
            }
            Arity::Range(min, Some(max)) if max <= MAX_ARITY => {
                for index in 0..max {
                    sig_params.push(ParamSig {
                        name: None,
                        ty: Ty::Any,
                        optional: index >= min,
                    });
                }
            }
            // Oversized arity metadata should already have been rejected at
            // registration/load. If an unvalidated descriptor reaches the
            // checker, fall back to a bounded variadic signature instead of
            // allocating/looping proportional to the declared count.
            Arity::Exact(n) => {
                variadic = Some(VariadicParam {
                    name: None,
                    ty: Ty::Any,
                    min: n.min(MAX_ARITY),
                });
            }
            Arity::Range(min, Some(_)) => {
                variadic = Some(VariadicParam {
                    name: None,
                    ty: Ty::Any,
                    min: min.min(MAX_ARITY),
                });
            }
            Arity::Range(min, None) => {
                variadic = Some(VariadicParam {
                    name: None,
                    ty: Ty::Any,
                    min: min.min(MAX_ARITY),
                });
            }
            Arity::Any => {
                variadic = Some(VariadicParam {
                    name: None,
                    ty: Ty::Any,
                    min: 0,
                });
            }
        }
    }
    FuncType {
        params: sig_params,
        ret: Ty::Any,
        is_async,
        variadic,
        allow_keywords: !params.is_empty(),
        name: Some(name.to_string()),
    }
}

fn host_method_func_type(
    scope: &HostTypeScope<'_>,
    name: &str,
    arity: HostMethodArity,
    is_async: bool,
    sig: &levitas_core::host::NativeCallableSig,
) -> Option<FuncType> {
    let core_arity = match &arity {
        HostMethodArity::Exact(n) => Arity::Exact(*n),
        HostMethodArity::Range(min, Some(max)) => Arity::Range(*min, Some(*max)),
        HostMethodArity::Range(min, None) => Arity::Range(*min, None),
        HostMethodArity::Any => Arity::Any,
    };
    if sig.validate_for_arity(core_arity).is_err() {
        return None;
    }
    let mut func = callable_sig_func_type(scope, name, core_arity, &[], is_async, sig);
    func.allow_keywords = false;
    Some(func)
}

fn plugin_module_interface(
    world: &mut World,
    dotted: &str,
    plugin: &PluginModule,
) -> ModuleInterface {
    let host_types = plugin.host_types();
    let mut host_scope = HostTypeScope::new(dotted);
    for host in &host_types {
        host_scope.declare(&host.name);
    }
    let mut types = std::collections::BTreeMap::new();
    for host in &host_types {
        if host.name.starts_with('_') {
            continue;
        }
        let methods = host
            .methods
            .iter()
            .map(|method| {
                let arity = match method.arity {
                    Arity::Exact(n) => crate::ty::HostMethodArity::Exact(n),
                    Arity::Range(min, max) => crate::ty::HostMethodArity::Range(min, max),
                    Arity::Any => crate::ty::HostMethodArity::Any,
                };
                let is_async = method.kind == levitas_plugin_loader::PluginHostMethodKind::Async;
                let sig = method.sig.as_ref().and_then(|sig| {
                    host_method_func_type(&host_scope, &method.name, arity.clone(), is_async, sig)
                });
                crate::ty::HostMethodDecl {
                    name: method.name.clone(),
                    arity,
                    is_async,
                    sig,
                }
            })
            .collect();
        let property_types = host
            .property_types
            .iter()
            .map(|(name, ty)| (name.clone(), native_type_to_ty(&host_scope, ty)))
            .collect();
        let iterator_item = host
            .iterator_item
            .as_ref()
            .map(|ty| native_type_to_ty(&host_scope, ty));
        world.register_host_type(crate::ty::HostTypeDecl {
            module: dotted.to_string(),
            name: host.name.clone(),
            methods,
            properties: host.properties.clone(),
            property_types,
            is_iterator: host.is_iterator,
            iterator_item,
            has_close: host.has_close,
        });
        types.insert(
            host.name.clone(),
            TypeExport::Host {
                module: dotted.to_string(),
                name: host.name.clone(),
            },
        );
    }
    let mut exports = std::collections::BTreeMap::new();
    for info in plugin.exports() {
        if info.name.starts_with('_') {
            continue;
        }
        let ty = match info.kind {
            PluginExportKind::Function | PluginExportKind::AsyncFunction => {
                let is_async = info.kind == PluginExportKind::AsyncFunction;
                Ty::function(native_callable_signature(
                    &host_scope,
                    &info.name,
                    info.arity,
                    &info.params,
                    is_async,
                    info.sig.as_ref(),
                ))
            }
            PluginExportKind::Constant => info
                .ty
                .as_ref()
                .map(|ty| native_type_to_ty(&host_scope, ty))
                .unwrap_or(Ty::Any),
        };
        exports.insert(info.name, ty);
    }
    ModuleInterface {
        name: dotted.to_string(),
        exports,
        types,
        boundary_any: false,
    }
}

fn mapped_module_path(root: &Path, segments: &[&str]) -> PathBuf {
    let mut out = root.to_path_buf();
    for seg in &segments[..segments.len().saturating_sub(1)] {
        out.push(seg);
    }
    if let Some(last) = segments.last() {
        out.push(format!("{}.lv", last));
    }
    out
}

fn canonical_identity(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn find_manifest_upward(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        if d.join("levitas.toml").is_file() {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}