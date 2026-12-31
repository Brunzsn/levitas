//! Module environment/registry state owned by the module loader.

use levitas_core::fast_hash::FastHashMap;
use levitas_core::value::Value;
use std::rc::Rc;

/// Inline-small map of per-module compile generations: most interpreters only
/// ever touch one or two module identities, so avoid a heap table until the
/// inline capacity is exceeded.
#[derive(Debug)]
pub(in crate::interpreter) struct CompileGenerations {
    inline: [Option<(Rc<str>, u64)>; 4],
    overflow: Vec<(Rc<str>, u64)>,
}

impl Default for CompileGenerations {
    fn default() -> Self {
        Self {
            inline: [None, None, None, None],
            overflow: Vec::new(),
        }
    }
}

impl CompileGenerations {
    pub(in crate::interpreter) fn get(&self, key: &str) -> Option<u64> {
        for (existing, value) in self.inline.iter().flatten() {
            if existing.as_ref() == key {
                return Some(*value);
            }
        }
        self.overflow
            .iter()
            .find(|(existing, _)| existing.as_ref() == key)
            .map(|(_, value)| *value)
    }

    pub(in crate::interpreter) fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Return the current generation for `key` and increment it.
    pub(in crate::interpreter) fn next_generation(&mut self, key: &Rc<str>) -> u64 {
        for (existing, value) in self.inline.iter_mut().flatten() {
            if existing.as_ref() == key.as_ref() {
                let current = *value;
                *value += 1;
                return current;
            }
        }
        for (existing, value) in self.overflow.iter_mut() {
            if existing.as_ref() == key.as_ref() {
                let current = *value;
                *value += 1;
                return current;
            }
        }
        if let Some(slot) = self.inline.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some((key.clone(), 1));
            return 0;
        }
        self.overflow.push((key.clone(), 1));
        0
    }

    pub(in crate::interpreter) fn set(&mut self, key: Rc<str>, value: u64) {
        for (existing, slot) in self.inline.iter_mut().flatten() {
            if existing.as_ref() == key.as_ref() {
                *slot = value;
                return;
            }
        }
        for (existing, slot) in self.overflow.iter_mut() {
            if existing.as_ref() == key.as_ref() {
                *slot = value;
                return;
            }
        }
        if let Some(slot) = self.inline.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some((key, value));
        } else {
            self.overflow.push((key, value));
        }
    }

    pub(in crate::interpreter) fn remove(&mut self, key: &str) {
        if let Some(slot) = self
            .inline
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|(existing, _)| existing.as_ref() == key))
        {
            *slot = None;
            return;
        }
        self.overflow.retain(|(existing, _)| existing.as_ref() != key);
    }
}

#[derive(Debug, Clone)]
pub(in crate::interpreter) struct ModuleInitCheckpoint {
    /// Allocated proto-table range [proto_base, proto_base + proto_len).
    /// proto_len is zero until the compile unit has been committed.
    pub proto_base: usize,
    pub proto_len: usize,
    /// Nominal-registry insertion versions [nominal_start, nominal_end)
    /// created by this compile unit.
    pub nominal_start: u64,
    pub nominal_end: u64,
    pub generation_identity: Rc<str>,
    pub had_generation: bool,
    pub generation_before: u64,
    pub next_dynamic_compile_serial: u64,
}

pub(in crate::interpreter) struct ModuleEnv {
    pub(in crate::interpreter) display: String,
    /// Interned once per module environment so every closure defined
    /// in this module clones an Rc bump for VmFunctionVal.module_identity
    /// instead of a fresh String. Module cache keys and transfer
    /// snapshots still carry plain String copies.
    pub(in crate::interpreter) identity: Rc<str>,
    /// Module-owned global storage (SPEC §13.4): each statically known global
    /// has a fixed slot; None means declared but not yet assigned.
    pub(in crate::interpreter) global_names: Vec<String>,
    pub(in crate::interpreter) global_index: FastHashMap<String, usize>,
    pub(in crate::interpreter) global_slots: Vec<Option<Value>>,
    /// Dense immutable import binding storage: binding names are resolved to
    /// slots at compile/bind time, so VM import reads/calls index the slot
    /// vector directly instead of hashing the name on every execution.
    /// Slots are append-only per module environment (cleared only when the
    /// module is reset), which keeps earlier compiled protos valid across
    /// REPL inputs.
    pub(in crate::interpreter) import_slots: Vec<Option<Value>>,
    /// Binding name aligned with `import_slots`: lets slot hits verify the
    /// binding name without hashing, so a reset/reused slot correctly falls
    /// back to name resolution (preserving exact diagnostics).
    pub(in crate::interpreter) import_slot_names: Vec<String>,
    /// Binding name -> dense import slot.
    pub(in crate::interpreter) import_index: FastHashMap<String, u16>,
    /// Symbolic import wiring (SPEC 10.7 module-environment transfer):
    /// binding name -> (dependency module id, exported name for
    /// `from ... import` bindings, `None` for namespace imports). The
    /// import slots alone cannot identify the dependency of a
    /// plain-data `from` import, so transfer rebuilds bindings from
    /// this map by module/export identity instead of copying values.
    pub(in crate::interpreter) import_sources: FastHashMap<String, (usize, Option<String>)>,
    /// Dense frozen export storage: names are assigned slots in sorted
    /// name order by `set_exports`, so slot layouts are deterministic and
    /// survive transfer materialization unchanged. `export_index` maps
    /// names to slots for fallback diagnostics and link-time resolution.
    pub(in crate::interpreter) export_slots: Vec<Value>,
    /// Export name aligned with `export_slots` for hash-free slot
    /// validation on direct attribute reads.
    pub(in crate::interpreter) export_slot_names: Vec<String>,
    pub(in crate::interpreter) export_index: FastHashMap<String, u16>,
    pub(in crate::interpreter) initialized: bool,
    /// True once this module's body frame has begun execution (or is
    /// suspended at top-level await). Executed-but-uninitialized modules may
    /// have escaped module-bound function values, so their environment slot
    /// must never be overwritten or reused.
    pub(in crate::interpreter) body_started: bool,
    /// Compile-side state to roll back if this module fails before any
    /// escaped values exist.
    pub(in crate::interpreter) init_checkpoint: Option<ModuleInitCheckpoint>,
    /// True while this environment is retained only because a failed
    /// incarnation's values escaped into live state. Its checkpoint lives in
    /// the interpreter's quarantine registry until the slot is reclaimed.
    pub(in crate::interpreter) quarantined: bool,
}

impl ModuleEnv {
    pub(in crate::interpreter) fn new(display: String, identity: Rc<str>) -> Self {
        ModuleEnv {
            display,
            identity,
            global_names: Vec::new(),
            global_index: FastHashMap::default(),
            global_slots: Vec::new(),
            import_slots: Vec::new(),
            import_slot_names: Vec::new(),
            import_index: FastHashMap::default(),
            import_sources: FastHashMap::default(),
            export_slots: Vec::new(),
            export_slot_names: Vec::new(),
            export_index: FastHashMap::default(),
            initialized: false,
            body_started: false,
            init_checkpoint: None,
            quarantined: false,
        }
    }

    pub(in crate::interpreter) fn ensure_global_slot(&mut self, name: &str) -> u16 {
        if let Some(idx) = self.global_index.get(name) {
            return *idx as u16;
        }
        let idx = self.global_names.len();
        self.global_names.push(name.to_string());
        self.global_index.insert(name.to_string(), idx);
        self.global_slots.push(None);
        idx as u16
    }

    pub(in crate::interpreter) fn global_get(&self, name: &str) -> Option<&Value> {
        let idx = *self.global_index.get(name)?;
        self.global_slots.get(idx).and_then(|v| v.as_ref())
    }

    pub(in crate::interpreter) fn global_contains(&self, name: &str) -> bool {
        self.global_get(name).is_some()
    }

    pub(in crate::interpreter) fn globals_clear(&mut self) {
        self.global_names.clear();
        self.global_index.clear();
        self.global_slots.clear();
    }

    #[inline]
    pub(in crate::interpreter) fn import_get(&self, name: &str) -> Option<&Value> {
        let slot = *self.import_index.get(name)?;
        self.import_slots.get(slot as usize).and_then(|v| v.as_ref())
    }

    /// Dense import slot hit only when the slot still holds `name`.
    #[inline]
    pub(in crate::interpreter) fn import_get_slot_named(&self, slot: u16, name: &str) -> Option<&Value> {
        if self.import_slot_names.get(slot as usize).map(|n| n == name) != Some(true) {
            return None;
        }
        self.import_slots.get(slot as usize).and_then(|v| v.as_ref())
    }

    #[inline]
    pub(in crate::interpreter) fn import_contains(&self, name: &str) -> bool {
        self.import_index.contains_key(name)
    }

    pub(in crate::interpreter) fn import_bind(&mut self, name: String, value: Value) {
        if let Some(&slot) = self.import_index.get(&name) {
            let idx = slot as usize;
            if idx < self.import_slots.len() {
                self.import_slots[idx] = Some(value);
                return;
            }
        }
        let slot = self.import_slots.len();
        debug_assert!(slot < u16::MAX as usize, "import slot overflow");
        self.import_slots.push(Some(value));
        self.import_slot_names.push(name.clone());
        self.import_index.insert(name, slot as u16);
    }

    /// Bind a transfer-reconstructed import at the source module's dense
    /// slot so compiled protos shared with the destination keep resolving
    /// their import slot operands to the same bindings.
    pub(in crate::interpreter) fn import_bind_at_slot(
        &mut self,
        name: String,
        slot: u16,
        value: Value,
    ) {
        let idx = slot as usize;
        if idx >= self.import_slots.len() {
            self.import_slots.resize_with(idx + 1, || None);
            self.import_slot_names.resize_with(idx + 1, String::new);
        }
        self.import_slots[idx] = Some(value);
        self.import_slot_names[idx] = name.clone();
        self.import_index.insert(name, slot);
    }

    pub(in crate::interpreter) fn imports_clear(&mut self) {
        self.import_slots.clear();
        self.import_slot_names.clear();
        self.import_index.clear();
        self.import_sources.clear();
    }

    pub(in crate::interpreter) fn import_values(&self) -> impl Iterator<Item = &Value> {
        self.import_slots.iter().filter_map(|v| v.as_ref())
    }

    pub(in crate::interpreter) fn import_names(&self) -> impl Iterator<Item = &String> {
        self.import_index.keys()
    }

    #[inline]
    pub(in crate::interpreter) fn export_get(&self, name: &str) -> Option<&Value> {
        let slot = *self.export_index.get(name)?;
        self.export_slots.get(slot as usize)
    }

    /// Dense export slot hit only when the slot still holds `name`.
    #[inline]
    pub(in crate::interpreter) fn export_get_slot_named(&self, slot: usize, name: &str) -> Option<&Value> {
        if self.export_slot_names.get(slot).map(|n| n == name) != Some(true) {
            return None;
        }
        self.export_slots.get(slot)
    }

    /// Replace the frozen exports with `entries`, assigning dense slots in
    /// sorted name order (duplicate names keep the last value, matching
    /// repeated map inserts). Deterministic sorted layout lets transfer
    /// materialization rebuild the same slot indices without recompiling.
    pub(in crate::interpreter) fn set_exports(&mut self, mut entries: Vec<(String, Value)>) {
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        self.export_slots.clear();
        self.export_slot_names.clear();
        self.export_index.clear();
        for (name, value) in entries {
            if let Some(&slot) = self.export_index.get(&name) {
                self.export_slots[slot as usize] = value;
            } else {
                let slot = self.export_slots.len();
                debug_assert!(slot < u16::MAX as usize, "export slot overflow");
                self.export_slots.push(value);
                self.export_slot_names.push(name.clone());
                self.export_index.insert(name, slot as u16);
            }
        }
    }

    pub(in crate::interpreter) fn exports_clear(&mut self) {
        self.export_slots.clear();
        self.export_slot_names.clear();
        self.export_index.clear();
    }

    pub(in crate::interpreter) fn export_values(&self) -> impl Iterator<Item = &Value> {
        self.export_slots.iter()
    }

    pub(in crate::interpreter) fn export_entries(
        &self,
    ) -> impl Iterator<Item = (&String, &Value)> {
        self.export_index
            .iter()
            .map(move |(name, &slot)| (name, &self.export_slots[slot as usize]))
    }

    pub(in crate::interpreter) fn export_names(&self) -> impl Iterator<Item = &String> {
        self.export_index.keys()
    }
}
