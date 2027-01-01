//! Compile-time module context shared by AST lowering, the IR pipeline,
//! disassembly, and compiler benchmarks.

use std::collections::{HashMap, HashSet};

/// Sentinel import slot used when a compile-time slot map is absent; the
/// runtime resolves the binding by its name descriptor instead.
pub const IMPORT_SLOT_NONE: u32 = u32::MAX;

/// Maximum number of module slots (globals, imports, or exports) supported by
/// the 32-bit slot encoding. `IMPORT_SLOT_NONE` reserves index `u32::MAX`,
/// so valid slot indices are `0..u32::MAX`.
pub const MAX_MODULE_SLOTS: usize = u32::MAX as usize;

/// Convert a dense module-slot index into its 32-bit slot encoding, returning
/// `None` when the index cannot be represented without colliding with the
/// reserved sentinel.
#[inline]
pub fn module_slot_from_index(index: usize) -> Option<u32> {
    let slot = u32::try_from(index).ok()?;
    (slot != IMPORT_SLOT_NONE).then_some(slot)
}

#[derive(Debug, Clone, Default)]
pub struct ModuleContext {
    /// Stable module identity used to derive declaration identities for
    /// records/enums. Empty in synthetic/test contexts, yielding an
    /// anonymous per-compile identity fallback.
    pub module_identity: String,
    pub globals: HashMap<String, u32>,
    pub imports: HashSet<String>,
    /// Import binding name -> dense slot in the compiling module environment.
    pub import_slots: HashMap<String, u32>,
    /// Namespace import binding name -> dependency module id (plain
    /// `import dep` bindings whose value is that module's namespace).
    pub namespace_imports: HashMap<String, usize>,
    /// Dependency module id -> frozen export name -> dense export slot
    /// (snapshotted at compile time for statically linked attribute reads).
    pub module_export_slots: HashMap<usize, HashMap<String, u32>>,
    pub dynamic: bool,
    /// True when module globals can be rebound after this compile (entry
    /// module 0 can be mutated by later REPL chunks on the same Interpreter).
    pub mutable_globals: bool,
}

impl ModuleContext {
    #[inline]
    pub(crate) fn import_slot(&self, name: &str) -> Option<u32> {
        self.import_slots.get(name).copied()
    }

    pub(crate) fn namespace_export_slot(&self, binding: &str, name: &str) -> Option<u32> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_slot_from_index_enforces_32_bit_limit_and_sentinel() {
        assert_eq!(module_slot_from_index(0), Some(0));
        assert_eq!(module_slot_from_index(65_536), Some(65_536));
        assert_eq!(
            module_slot_from_index(u32::MAX as usize - 1),
            Some(u32::MAX - 1)
        );
        assert_eq!(module_slot_from_index(u32::MAX as usize), None);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(module_slot_from_index(u32::MAX as usize + 1), None);
    }
}
