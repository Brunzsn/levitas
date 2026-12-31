use crate::bindings::collect_bindings;
use crate::checker::interface::ModuleCheckOutput;
use crate::checker::{Checker, GlobalKind, ImportDeclSpec, ImportSpecKind, LineMap, ModuleCtx, ModuleInput};
use crate::diag::TypeDiagnostic;
use crate::result::{
    CheckOptions, CheckResult, CheckedModule, ImportBindingInfo, ModuleKind,
};
use crate::ty::{FuncType, ModuleInterface, ParamSig, Ty, TypeExport, VariadicParam};
use levitas_plugin_loader::{library_filename, PluginExportKind, PluginModule};
use crate::world::World;
use levitas_diagnostics::Span;
use levitas_syntax::ast::{Expr, ExprKind, FormattedPart, MatchBody, Stmt, StmtKind};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
enum ParsedImportKind {
    Namespace { binding: String },
    From { items: Vec<(String, String)> },
}

#[derive(Debug, Clone)]
struct ParsedImport {
    dotted: String,
    line: usize,
    kind: ParsedImportKind,
}

impl ParsedImport {
    fn bindings(&self) -> Vec<String> {
        match &self.kind {
            ParsedImportKind::Namespace { binding } => vec![binding.clone()],
            ParsedImportKind::From { items } => items.iter().map(|(_, b)| b.clone()).collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct ModuleData {
    id: usize,
    namespace_id: u32,
    dotted: String,
    display: String,
    path: Option<PathBuf>,
    path_display: Option<String>,
    source: String,
    stmts: Vec<Stmt>,
    kind: ModuleKind,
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
    plugin_cache: HashMap<String, usize>,
    stack: Vec<StackFrame>,
    order: Vec<usize>,
    diagnostics: Vec<TypeDiagnostic>,
    entry_ids: Vec<usize>,
    load_failed: bool,
    validation_failed: bool,
}

impl Loader {
    fn new(root: PathBuf, options: CheckOptions) -> Self {
        Loader {
            world: World::new(),
            options,
            root,
            modules: Vec::new(),
            by_canonical: HashMap::new(),
            native_cache: HashMap::new(),
            plugin_cache: HashMap::new(),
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

    fn error_span(&mut self, path: Option<String>, line: usize, col: usize, span: Span, message: impl Into<String>) {
        self.diagnostics.push(TypeDiagnostic::error(path, line, col, Some(span), message));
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
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "main".to_string());
        let namespace_id = self.world.alloc_module_id();
        let dotted = stem.clone();
        let id = self.push_module(ModuleData {
            id: 0,
            namespace_id,
            dotted: dotted.clone(),
            display: dotted.clone(),
            path: Some(raw_path.to_path_buf()),
            path_display: Some(display_path.clone()),
            source: source.clone(),
            stmts,
            kind: ModuleKind::Source,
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
            dotted: dotted.to_string(),
            display: dotted.to_string(),
            path: Some(path.to_path_buf()),
            path_display: Some(display_path.to_string()),
            source: source.clone(),
            stmts,
            kind: ModuleKind::Source,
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
        let mut resolved = Vec::new();
        for decl in parsed {
            let Some(dep) = self.resolve_import_module(
                &decl.dotted,
                Some(display_path.to_string()),
                decl.line,
            ) else {
                continue;
            };
            let (dep_id, dep_ns, dep_display) = dep;
            let kind = match decl.kind {
                ParsedImportKind::Namespace { binding } => ImportSpecKind::Namespace { binding },
                ParsedImportKind::From { items } => ImportSpecKind::From { items },
            };
            resolved.push(ImportDeclSpec {
                dotted: decl.dotted,
                dep_graph_id: dep_id,
                dep_namespace_id: dep_ns,
                dep_display,
                line: decl.line,
                kind,
            });
        }
        self.modules[module_id].resolved_imports = resolved;
    }

    fn resolve_import_module(
        &mut self,
        dotted: &str,
        importer_path: Option<String>,
        importer_line: usize,
    ) -> Option<(usize, u32, String)> {
        let segments: Vec<&str> = dotted.split('.').collect();
        if segments.first() == Some(&"std") {
            let Some(interface) = self.world.catalog.modules.get(dotted).cloned() else {
                self.error(
                    importer_path,
                    importer_line,
                    1,
                    format!("module '{}' not found", dotted),
                );
                self.load_failed = true;
                return None;
            };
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
                dotted: dotted.to_string(),
                display: dotted.to_string(),
                path: None,
                path_display: None,
                source: String::new(),
                stmts: Vec::new(),
                kind: ModuleKind::Native,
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
                            let plugin_path =
                                self.root.join("src").join(library_filename(dotted));
                            if plugin_path.is_file() {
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
                                            dotted: dotted.to_string(),
                                            display: dotted.to_string(),
                                            path: Some(plugin_path),
                                            path_display: Some(mapped_display.clone()),
                                            source: String::new(),
                                            stmts: Vec::new(),
                                            kind: ModuleKind::DynamicPlugin,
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
                            self.error(
                                importer_path,
                                importer_line,
                                1,
                                format!(
                                    "module '{}' not found (expected {} or {})",
                                    dotted,
                                    mapped_display,
                                    plugin_path.display()
                                ),
                            );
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
        CheckResult {
            diagnostics,
            modules,
            entry_ids,
        }
    }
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
    let namespace_id = loader.world.alloc_module_id();
    let id = loader.push_module(ModuleData {
        id: 0,
        namespace_id,
        dotted: "<source>".to_string(),
        display: "<source>".to_string(),
        path: None,
        path_display: None,
        source: source.to_string(),
        stmts,
        kind: ModuleKind::Source,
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
            StmtKind::FromImport { module, items } => {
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
                    kind: ParsedImportKind::From { items },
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
#[derive(Clone)]
pub struct CheckerSession {
    loader: Loader,
    root_module: ModuleCtx,
    checked_order: usize,
    /// Root import binding name -> graph module id of its dependency.
    import_deps: HashMap<String, usize>,
    /// Dependency module graph ids newly loaded by the most recently accepted
    /// input (used to evict caches if that input fails at runtime).
    last_input_module_ids: Vec<usize>,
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
            last_input_module_ids: Vec::new(),
        }
    }

    /// Checked interface of the persistent REPL root module after all accepted
    /// inputs so far.
    pub fn root_interface(&self) -> &ModuleInterface {
        &self.root_module.interface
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
        if !ok {
            self.loader = backup_loader;
            self.root_module = backup_module;
        }
        CheckResult {
            diagnostics,
            modules: Vec::new(),
            entry_ids: Vec::new(),
        }
    }

    /// Reconcile the persistent typed environment after a runtime error in the
    /// most recently checked input. Runtime execution may fail before some
    /// declared/imported bindings are installed in the interpreter root
    /// module; remove typed bindings for which `installed` is false and evict
    /// dependency cache entries newly loaded by that failed input that are no
    /// longer reachable from any remaining root import.
    pub fn retain_installed_bindings<F: Fn(&str) -> bool>(&mut self, installed: F) {
        let keys: Vec<String> = self.root_module.globals.keys().cloned().collect();
        let mut removed_imports: Vec<String> = Vec::new();
        for name in keys {
            let Some(binding) = self.root_module.globals.get(&name) else {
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
            if !value_binding {
                continue;
            }
            if !installed(&name) {
                let imported = matches!(
                    binding.kind,
                    GlobalKind::ImportValue
                        | GlobalKind::ImportNamespace
                        | GlobalKind::ImportType
                );
                self.root_module.globals.remove(&name);
                if imported {
                    removed_imports.push(name);
                }
            }
        }
        for name in removed_imports {
            self.import_deps.remove(&name);
        }
        self.root_module
            .import_bindings
            .retain(|name| self.root_module.globals.contains_key(name));
        self.root_module
            .imported_types
            .retain(|name, _| self.root_module.globals.contains_key(name));
        self.root_module
            .namespaces
            .retain(|name, _| self.root_module.globals.contains_key(name));
        self.import_deps
            .retain(|name, _| self.root_module.globals.contains_key(name));

        let kept_roots: Vec<usize> = self
            .root_module
            .import_bindings
            .iter()
            .filter_map(|name| self.import_deps.get(name).copied())
            .collect();
        let mut reachable: HashSet<usize> = HashSet::new();
        let mut stack = kept_roots;
        while let Some(id) = stack.pop() {
            if !reachable.insert(id) {
                continue;
            }
            if let Some(module) = self.loader.modules.get(id) {
                for import in &module.resolved_imports {
                    stack.push(import.dep_graph_id);
                }
            }
        }
        let evicted: HashSet<usize> = self
            .last_input_module_ids
            .iter()
            .copied()
            .filter(|id| !reachable.contains(id))
            .collect();
        if !evicted.is_empty() {
            self.loader.by_canonical.retain(|_, id| !evicted.contains(id));
            self.loader.native_cache.retain(|_, id| !evicted.contains(id));
            self.loader.plugin_cache.retain(|_, id| !evicted.contains(id));
        }
        self.last_input_module_ids.clear();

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
                Some("<source>".to_string()),
                decl.line,
            ) else {
                continue;
            };
            let kind = match decl.kind {
                ParsedImportKind::Namespace { binding } => ImportSpecKind::Namespace { binding },
                ParsedImportKind::From { items } => ImportSpecKind::From { items },
            };
            resolved.push(ImportDeclSpec {
                dotted: decl.dotted,
                dep_graph_id: dep_id,
                dep_namespace_id: dep_ns,
                dep_display,
                line: decl.line,
                kind,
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
                let output = checker.check_source_module(input);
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
        self.loader.diagnostics.extend(diagnostics);
        true
    }
}

fn plugin_export_signature(
    info: &levitas_plugin_loader::PluginExportInfo,
) -> FuncType {
    let is_async = info.kind == PluginExportKind::AsyncFunction;
    let mut params = Vec::new();
    let mut variadic = None;
    let min = match info.arity {
        levitas_core::host::Arity::Exact(n) => n,
        levitas_core::host::Arity::Range(min, _) => min,
        levitas_core::host::Arity::Any => 0,
    };
    if !info.params.is_empty() {
        for (index, name) in info.params.iter().enumerate() {
            params.push(ParamSig {
                name: Some(name.clone()),
                ty: Ty::Any,
                optional: index >= min,
            });
        }
    } else {
        match info.arity {
            levitas_core::host::Arity::Exact(n) => {
                for _ in 0..n {
                    params.push(ParamSig {
                        name: None,
                        ty: Ty::Any,
                        optional: false,
                    });
                }
            }
            levitas_core::host::Arity::Range(min, Some(max)) => {
                for index in 0..max {
                    params.push(ParamSig {
                        name: None,
                        ty: Ty::Any,
                        optional: index >= min,
                    });
                }
            }
            levitas_core::host::Arity::Range(min, None) => {
                variadic = Some(VariadicParam {
                    name: None,
                    ty: Ty::Any,
                    min,
                });
            }
            levitas_core::host::Arity::Any => {
                variadic = Some(VariadicParam {
                    name: None,
                    ty: Ty::Any,
                    min: 0,
                });
            }
        }
    }
    FuncType {
        params,
        ret: Ty::Any,
        is_async,
        variadic,
        allow_keywords: !info.params.is_empty(),
        name: Some(info.name.clone()),
    }
}

fn plugin_module_interface(
    world: &mut World,
    dotted: &str,
    plugin: &PluginModule,
) -> ModuleInterface {
    let mut exports = std::collections::BTreeMap::new();
    for info in plugin.exports() {
        if info.name.starts_with('_') {
            continue;
        }
        let ty = match info.kind {
            PluginExportKind::Function | PluginExportKind::AsyncFunction => {
                Ty::function(plugin_export_signature(&info))
            }
            PluginExportKind::Constant => Ty::Any,
        };
        exports.insert(info.name, ty);
    }
    let mut types = std::collections::BTreeMap::new();
    for host in plugin.host_types() {
        if host.name.starts_with('_') {
            continue;
        }
        let methods = host
            .methods
            .iter()
            .map(|method| {
                let arity = match method.arity {
                    levitas_core::host::Arity::Exact(n) => {
                        crate::ty::HostMethodArity::Exact(n)
                    }
                    levitas_core::host::Arity::Range(min, max) => {
                        crate::ty::HostMethodArity::Range(min, max)
                    }
                    levitas_core::host::Arity::Any => crate::ty::HostMethodArity::Any,
                };
                crate::ty::HostMethodDecl {
                    name: method.name.clone(),
                    arity,
                    is_async: method.kind
                        == levitas_plugin_loader::PluginHostMethodKind::Async,
                }
            })
            .collect();
        world.register_host_type(crate::ty::HostTypeDecl {
            module: dotted.to_string(),
            name: host.name.clone(),
            methods,
            properties: host.properties.clone(),
            is_iterator: host.is_iterator,
        });
        types.insert(
            host.name.clone(),
            TypeExport::Host {
                module: dotted.to_string(),
                name: host.name,
            },
        );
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