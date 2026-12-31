use crate::diag::TypeDiagnostic;
use crate::ty::{ModuleInterface, Ty};
use levitas_core::host::NativeModule;
use levitas_syntax::ast::Stmt;
use std::path::PathBuf;

/// Options for a compile-gate check. `root` overrides project-root discovery;
/// otherwise tool/embedding callers fall back to the manifest search rules of
/// SPEC §9.2. `dynamic_plugins` mirrors the CLI `--no-plugins` policy;
/// `plugin_search_dirs` is the ordered list of directories probed for
/// single-identifier dynamic plugin imports (relative paths resolve against
/// the checker root). When `native_modules` is set, only those native/bundled
/// modules resolve from the native registry (matching the executor's
/// enabled-module set); when `None`, the built-in standard signature catalog
/// remains available for standalone checker use.
#[derive(Debug, Clone)]
pub struct CheckOptions {
    pub root: Option<PathBuf>,
    pub dynamic_plugins: bool,
    pub plugin_search_dirs: Vec<PathBuf>,
    pub native_modules: Option<Vec<NativeModule>>,
}

impl Default for CheckOptions {
    fn default() -> Self {
        CheckOptions {
            root: None,
            dynamic_plugins: true,
            plugin_search_dirs: Vec::new(),
            native_modules: None,
        }
    }
}

impl CheckOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn root(mut self, root: impl Into<PathBuf>) -> Self {
        self.root = Some(root.into());
        self
    }

    pub fn dynamic_plugins(mut self, enabled: bool) -> Self {
        self.dynamic_plugins = enabled;
        self
    }

    pub fn plugin_search_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.plugin_search_dirs.push(dir.into());
        self
    }

    pub fn plugin_search_dirs<I, P>(mut self, dirs: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.plugin_search_dirs = dirs.into_iter().map(Into::into).collect();
        self
    }

    pub fn clear_plugin_search_dirs(mut self) -> Self {
        self.plugin_search_dirs.clear();
        self
    }

    pub fn native_module(mut self, module: NativeModule) -> Self {
        self.native_modules.get_or_insert_with(Vec::new).push(module);
        self
    }

    pub fn native_modules<I>(mut self, modules: I) -> Self
    where
        I: IntoIterator<Item = NativeModule>,
    {
        self.native_modules = Some(modules.into_iter().collect());
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleKind {
    Source,
    Native,
    DynamicPlugin,
}

/// One resolved import binding in a checked module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportBindingInfo {
    pub binding: String,
    pub dep: usize,
    pub dep_display: String,
    /// `None` for a namespace import; `Some(export)` for `from` imports.
    pub export: Option<String>,
}

/// Checked module result: parsed statements, checked interface, and module
/// graph metadata sufficient for HIR/bytecode compilation.
#[derive(Debug, Clone)]
pub struct CheckedModule {
    pub id: usize,
    pub namespace_id: u32,
    pub dotted: String,
    pub path: Option<PathBuf>,
    pub kind: ModuleKind,
    pub stmts: Vec<Stmt>,
    pub imports: Vec<ImportBindingInfo>,
    pub interface: ModuleInterface,
    /// Sorted own top-level binding names (excluding imports), matching the
    /// runtime's module-global slot layout.
    pub own_bindings: Vec<String>,
    /// Import binding names in runtime binding order (source declaration
    /// order, deduplicated), matching the dense import-slot layout.
    pub import_bindings: Vec<String>,
    /// Namespace import binding name -> dependency graph module id.
    pub namespace_imports: Vec<(String, usize)>,
    /// Sorted exported names (own non-private bindings) for export slots.
    pub export_names: Vec<String>,
}

/// Result of checking one entry or a set of entries.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub diagnostics: Vec<TypeDiagnostic>,
    /// Modules indexed by graph module id.
    pub modules: Vec<CheckedModule>,
    /// Entry module ids in the order entries were checked.
    pub entry_ids: Vec<usize>,
}

impl CheckResult {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(|d| d.is_error())
    }

    pub fn ok(&self) -> bool {
        !self.has_errors()
    }

    pub fn errors(&self) -> impl Iterator<Item = &TypeDiagnostic> {
        self.diagnostics.iter().filter(|d| d.is_error())
    }

    pub fn warnings(&self) -> impl Iterator<Item = &TypeDiagnostic> {
        self.diagnostics.iter().filter(|d| !d.is_error())
    }

    pub fn entry_interfaces(&self) -> Vec<&ModuleInterface> {
        self.entry_ids
            .iter()
            .filter_map(|id| self.modules.get(*id))
            .map(|m| &m.interface)
            .collect()
    }

    pub fn module_by_dotted(&self, dotted: &str) -> Option<&CheckedModule> {
        self.modules.iter().find(|m| m.dotted == dotted)
    }

    pub fn export_type(&self, module_id: usize, name: &str) -> Option<&Ty> {
        self.modules.get(module_id)?.interface.exports.get(name)
    }
}
