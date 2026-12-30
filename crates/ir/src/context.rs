//! Compile-time module context shared by AST lowering, the IR pipeline,
//! disassembly, and compiler benchmarks.

use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Default)]
pub struct ModuleContext {
    /// Stable module identity used to derive declaration identities for
    /// records/enums. Empty in synthetic/test contexts, yielding an
    /// anonymous per-compile identity fallback.
    pub module_identity: String,
    pub globals: HashMap<String, u16>,
    pub imports: HashSet<String>,
    /// Import binding name -> dense slot in the compiling module environment.
    pub import_slots: HashMap<String, u16>,
    /// Namespace import binding name -> dependency module id (plain
    /// `import dep` bindings whose value is that module's namespace).
    pub namespace_imports: HashMap<String, usize>,
    /// Dependency module id -> frozen export name -> dense export slot
    /// (snapshotted at compile time for statically linked attribute reads).
    pub module_export_slots: HashMap<usize, HashMap<String, u16>>,
    pub dynamic: bool,
    /// True when module globals can be rebound after this compile (entry
    /// module 0 can be mutated by later REPL chunks on the same Interpreter).
    pub mutable_globals: bool,
}

impl ModuleContext {
    #[inline]
    pub(crate) fn import_slot(&self, name: &str) -> Option<u16> {
        self.import_slots.get(name).copied()
    }

    pub(crate) fn namespace_export_slot(&self, binding: &str, name: &str) -> Option<u16> {
        let dep = *self.namespace_imports.get(binding)?;
        self.module_export_slots
            .get(&dep)
            .and_then(|slots| slots.get(name))
            .copied()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RootOptions {
    pub flow_line_zero: bool,
    pub repl_result: bool,
}
