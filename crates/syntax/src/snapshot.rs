//! Parsed module-graph snapshot retained by the compile gate so execution
//! runs exactly the modules that were read and checked (no second disk read).

use crate::ast::Stmt;
use std::collections::BTreeMap;

/// One source module read and parsed during the compile gate.
#[derive(Debug, Clone)]
pub struct SnapshotSource {
    /// Canonical module identity matching the runtime loader cache key.
    pub identity: String,
    /// Canonical display name (relative dotted root module name or
    /// plugin-qualified name). Empty uses the import dotted name (legacy
    /// snapshot callers).
    pub display: String,
    /// Parsed statements of the module body.
    pub stmts: Vec<Stmt>,
}

/// Resolution metadata for a module supplied by a plugin's compiled native
/// library (SPEC §9.2/§10.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotPluginModule {
    /// Library path on disk (host-target prebuilt artifact).
    pub library_path: String,
    /// ABI descriptor module name expected from the library.
    pub descriptor_name: String,
    /// Canonical display name (`<plugin>` or `<plugin>.<module>`).
    pub display: String,
    /// Stable runtime module identity (`native:<plugin>:<module>`).
    pub identity: String,
}

/// How a dotted import name resolved during the compile gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotResolution {
    /// The import resolved to a source module in this snapshot.
    Source(usize),
    /// The import resolved to a legacy dynamic native plugin.
    Plugin,
    /// The import resolved to a plugin-declared native module.
    PluginModule(SnapshotPluginModule),
}

/// Immutable snapshot of the source modules and import resolutions observed
/// by one compile-gate check. Handed to the executor so module loading does
/// not re-read source files that may have changed after the gate.
#[derive(Debug, Clone, Default)]
pub struct ModuleSnapshot {
    sources: Vec<SnapshotSource>,
    by_identity: BTreeMap<String, usize>,
    resolutions: BTreeMap<String, SnapshotResolution>,
    /// Per-importer edge resolutions keyed by importer module identity.
    edge_resolutions: BTreeMap<String, BTreeMap<String, SnapshotResolution>>,
}

impl ModuleSnapshot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a source module (deduplicated by canonical identity) and
    /// return its snapshot index.
    pub fn add_source(&mut self, identity: &str, stmts: Vec<Stmt>) -> usize {
        self.add_source_with_display(identity, "", stmts)
    }

    /// Register a source module with a canonical display name.
    pub fn add_source_with_display(
        &mut self,
        identity: &str,
        display: &str,
        stmts: Vec<Stmt>,
    ) -> usize {
        if let Some(&index) = self.by_identity.get(identity) {
            return index;
        }
        let index = self.sources.len();
        self.sources.push(SnapshotSource {
            identity: identity.to_string(),
            display: display.to_string(),
            stmts,
        });
        self.by_identity.insert(identity.to_string(), index);
        index
    }

    /// Bind dotted import name `dotted` to the source at `source`.
    pub fn bind_source(&mut self, dotted: &str, source: usize) {
        debug_assert!(source < self.sources.len());
        self.resolutions
            .insert(dotted.to_string(), SnapshotResolution::Source(source));
    }

    /// Record that dotted import name `dotted` resolved to a dynamic plugin.
    pub fn bind_plugin(&mut self, dotted: &str) {
        self.resolutions
            .insert(dotted.to_string(), SnapshotResolution::Plugin);
    }

    /// Bind dotted import name `dotted` to a plugin native module.
    pub fn bind_plugin_module(&mut self, dotted: &str, module: SnapshotPluginModule) {
        self.resolutions
            .insert(dotted.to_string(), SnapshotResolution::PluginModule(module));
    }

    /// Bind an import edge from `importer_identity` to `dotted`.
    pub fn bind_edge(&mut self, importer_identity: &str, dotted: &str, resolution: SnapshotResolution) {
        self.edge_resolutions
            .entry(importer_identity.to_string())
            .or_default()
            .insert(dotted.to_string(), resolution);
    }

    pub fn bind_source_edge(&mut self, importer_identity: &str, dotted: &str, source: usize) {
        debug_assert!(source < self.sources.len());
        self.bind_edge(
            importer_identity,
            dotted,
            SnapshotResolution::Source(source),
        );
    }

    pub fn bind_plugin_edge(
        &mut self,
        importer_identity: &str,
        dotted: &str,
        module: SnapshotPluginModule,
    ) {
        self.bind_edge(
            importer_identity,
            dotted,
            SnapshotResolution::PluginModule(module),
        );
    }

    pub fn resolution(&self, dotted: &str) -> Option<SnapshotResolution> {
        self.resolutions.get(dotted).cloned()
    }

    /// Resolve an import edge using the importer identity when recorded,
    /// falling back to the legacy global dotted-name table.
    pub fn resolution_for(
        &self,
        importer_identity: Option<&str>,
        dotted: &str,
    ) -> Option<SnapshotResolution> {
        if let Some(importer) = importer_identity {
            if let Some(map) = self.edge_resolutions.get(importer) {
                if let Some(found) = map.get(dotted) {
                    return Some(found.clone());
                }
            }
        }
        self.resolutions.get(dotted).cloned()
    }

    pub fn source(&self, index: usize) -> Option<&SnapshotSource> {
        self.sources.get(index)
    }

    pub fn is_empty(&self) -> bool {
        self.resolutions.is_empty()
            && self.sources.is_empty()
            && self.edge_resolutions.is_empty()
    }
}
