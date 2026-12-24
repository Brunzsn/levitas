//! Shared VM value helpers used by the core runtime: temp clearing,
//! import-slot resolution, and attribute lookup.

use super::*;

impl Interpreter {
    /// Clear temporaries in `base..end` and run the statement-boundary
    /// cycle collector safepoint when due. `end == 0` means an unbounded
    /// range (frame end). Empty slots are not rewritten (matching frame
    /// recycling). The collector safepoint is attempted at every boundary,
    /// but the call is skipped unless `scoped_sweep_armed` proves a sweep is
    /// due.
    pub(in crate::interpreter) fn vm_clear_temps_range(&mut self, fi: usize, base: usize, end: usize) {
        Self::vm_clear_temps_range_raw(&mut self.vm_frames[fi].registers, base, end);
        if self.collector.scoped_sweep_armed() {
            self.scoped_cycle_safepoint();
        }
    }

    /// Clear a register range without running the statement-boundary cycle
    /// collector safepoint. Used by inlined-callee return cleanup, which
    /// mirrors frame recycling (plain drops, no collector boundary).
    pub(in crate::interpreter) fn vm_clear_temps_range_raw(
        registers: &mut [Option<Value>],
        base: usize,
        end: usize,
    ) {
        let end = if end == 0 {
            registers.len()
        } else {
            end.min(registers.len())
        };
        if base < end {
            for slot in &mut registers[base..end] {
                if slot.is_some() {
                    *slot = None;
                }
            }
        }
    }

    /// Dense import slot read without diagnostics: returns None for a
    /// sentinel/stale slot so the cold helper resolves by name with the
    /// exact undefined-variable error.
    #[inline(always)]
    fn vm_import_slot_value(&self, module_id: usize, slot: u16, name: &str) -> Option<Value> {
        let env = self.loader.modules.get(module_id)?;
        let idx = slot as usize;
        if env.import_slot_names.get(idx).map(|n| n == name) != Some(true) {
            return None;
        }
        env.import_slots.get(idx).and_then(|v| v.as_ref()).cloned()
    }

    #[cold]
    fn vm_import_value_by_name(&self, module_id: usize, name: &str, line: usize) -> IResult<Value> {
        let value = self
            .loader
            .modules
            .get(module_id)
            .and_then(|env| env.import_get(name))
            .cloned();
        value.ok_or_else(|| err_kind(line, "undefined", format!("undefined variable '{}'", name)))
    }

    /// Resolve an immutable import binding from its dense slot, falling
    /// back to the name index for stale/sentinel slots so missing-binding
    /// diagnostics keep the exact kind, message, and line.
    #[inline]
    pub(in crate::interpreter) fn vm_import_value(
        &self,
        module_id: usize,
        slot: Option<u16>,
        name: &str,
        line: usize,
    ) -> IResult<Value> {
        if let Some(slot) = slot {
            if let Some(value) = self.vm_import_slot_value(module_id, slot, name) {
                return Ok(value);
            }
        }
        self.vm_import_value_by_name(module_id, name, line)
    }

    pub(in crate::interpreter) fn vm_attr_lookup(&mut self, value: Value, name: &str, line: usize) -> IResult<Value> {
        if let Value::Module(mv) = &value {
            return self.module_export_value(mv, name, line);
        }
        if matches!(&value, Value::Host(_)) {
            return self.host_property(&value, name, line);
        }
        get_attribute(&value, name, line)
    }
}
