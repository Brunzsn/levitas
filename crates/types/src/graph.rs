use crate::bindings::collect_bindings;
use crate::checker::interface::ModuleCheckOutput;
use crate::checker::{Checker, ImportDeclSpec, ImportSpecKind, ModuleInput};
use crate::diag::TypeDiagnostic;
use crate::result::{
    CheckOptions, CheckResult, CheckedModule, ImportBindingInfo, ModuleKind,
};
use crate::ty::{
    FuncType, HostMethodArity, HostMethodDecl, HostTypeDecl, ModuleInterface, ParamSig, Ty,
    TypeExport, VariadicParam,
};
use crate::world::World;
use levitas_core::host::{Arity, MethodKind, NativeExport, NativeModule};
use levitas_plugin_loader::{library_filename, PluginExportKind, PluginModule};
use levitas_diagnostics::Span;
use levitas_syntax::ast::{Expr, ExprKind, FormattedPart, MatchBody, Stmt, StmtKind};
use std::collections::{BTreeMap, HashMap, HashSet};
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
                                            dotted: dotted.to_string(),
                                            display: dotted.to_string(),
                                            path: Some(plugin_path.clone()),
                                            path_display: Some(plugin_path.display().to_string()),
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

fn native_module_interface(world: &mut World, module: &NativeModule) -> ModuleInterface {
    let dotted = module.name();
    if dotted.starts_with("std.") {
        if let Some(interface) = world.catalog.modules.get(dotted) {
            return interface.clone();
        }
    }
    let mut exports = BTreeMap::new();
    for export in module.exports() {
        let name = export.name();
        if name.starts_with('_') {
            continue;
        }
        let ty = match export {
            NativeExport::Function { arity, params, .. } => Ty::function(
                native_callable_signature(name, *arity, params, false),
            ),
            NativeExport::AsyncFunction { arity, params, .. } => Ty::function(
                native_callable_signature(name, *arity, params, true),
            ),
            NativeExport::Constant { .. } => Ty::Any,
        };
        exports.insert(name.to_string(), ty);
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
                Some(HostMethodDecl {
                    name: method.name,
                    arity,
                    is_async: method.kind == MethodKind::Async,
                    sig: None,
                })
            })
            .collect();
        let properties = descriptor.property_names();
        world.register_host_type(HostTypeDecl {
            module: dotted.to_string(),
            name: host_name.clone(),
            methods,
            property_types: properties
                .iter()
                .map(|property| (property.clone(), Ty::Any))
                .collect(),
            properties,
            is_iterator: descriptor.is_iterator(),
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

fn native_callable_signature(
    name: &str,
    arity: Arity,
    params: &[String],
    is_async: bool,
) -> FuncType {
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
            Arity::Exact(n) => {
                for _ in 0..n {
                    sig_params.push(ParamSig {
                        name: None,
                        ty: Ty::Any,
                        optional: false,
                    });
                }
            }
            Arity::Range(min, Some(max)) => {
                for index in 0..max {
                    sig_params.push(ParamSig {
                        name: None,
                        ty: Ty::Any,
                        optional: index >= min,
                    });
                }
            }
            Arity::Range(min, None) => {
                variadic = Some(VariadicParam {
                    name: None,
                    ty: Ty::Any,
                    min,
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
                    sig: None,
                }
            })
            .collect();
        world.register_host_type(crate::ty::HostTypeDecl {
            module: dotted.to_string(),
            name: host.name.clone(),
            methods,
            properties: host.properties.clone(),
            property_types: host
                .properties
                .iter()
                .map(|p| (p.clone(), Ty::Any))
                .collect(),
            is_iterator: host.is_iterator,
            has_close: host.has_close,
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
