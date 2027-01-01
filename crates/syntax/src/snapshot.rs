//! Parsed module-graph snapshot retained by the compile gate so execution
//! runs exactly the modules that were read and checked (no second disk read).

use crate::ast::Stmt;
use std::collections::BTreeMap;

/// One source module read and parsed during the compile gate.
#[derive(Debug, Clone)]
pub struct SnapshotSource {
    /// Canonical module identity matching the runtime loader cache key.
    pub identity: String,
    /// Parsed statements of the module body.
    pub stmts: Vec<Stmt>,
}

/// How a dotted import name resolved during the compile gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotResolution {
    /// The import resolved to a source module in this snapshot.
    Source(usize),
    /// The import resolved to a dynamic native plugin.
    Plugin,
}

/// Immutable snapshot of the source modules and import resolutions observed
/// by one compile-gate check. Handed to the executor so module loading does
/// not re-read source files that may have changed after the gate.
#[derive(Debug, Clone, Default)]
pub struct ModuleSnapshot {
    sources: Vec<SnapshotSource>,
    by_identity: BTreeMap<String, usize>,
    resolutions: BTreeMap<String, SnapshotResolution>,
}

impl ModuleSnapshot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a source module (deduplicated by canonical identity) and
    /// return its snapshot index.
    pub fn add_source(&mut self, identity: &str, stmts: Vec<Stmt>) -> usize {
        if let Some(&index) = self.by_identity.get(identity) {
            return index;
        }
        let index = self.sources.len();
        self.sources.push(SnapshotSource {
            identity: identity.to_string(),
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

    pub fn resolution(&self, dotted: &str) -> Option<SnapshotResolution> {
        self.resolutions.get(dotted).copied()
    }

    pub fn source(&self, index: usize) -> Option<&SnapshotSource> {
        self.sources.get(index)
    }

    pub fn is_empty(&self) -> bool {
        self.resolutions.is_empty() && self.sources.is_empty()
    }
}
