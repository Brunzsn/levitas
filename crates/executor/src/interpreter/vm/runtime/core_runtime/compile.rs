//! Compilation driver and execution entry points for core bytecode.
//!
//! Source/AST -> HIR -> normalize -> SSA CFG -> SSA optimize -> LIR -> encode
//! -> `CoreProto` -> core runtime.

use super::*;
use levitas_syntax::ast::Stmt;

impl Interpreter {
    /// True when this checkpoint's protos lie in the immutable shared
    /// prefix and therefore cannot be released, reused, or rolled back.
    pub(in crate::interpreter) fn checkpoint_is_frozen_below_shared_floor(
        &self,
        checkpoint: &crate::interpreter::loader::ModuleInitCheckpoint,
    ) -> bool {
        checkpoint.proto_len > 0 && checkpoint.proto_base < self.shared_proto_floor.get()
    }

    /// Record that proto indices in [0, end) have been handed to another
    /// interpreter/isolate via a shared-program snapshot. Slots below the
    /// floor are never overwritten/reused; later tail slots remain reclaimable.
    pub(in crate::interpreter) fn mark_proto_program_shared(&self, end: usize) {
        let end = end.min(self.vm_core_protos.len());
        if end > self.shared_proto_floor.get() {
            self.shared_proto_floor.set(end);
        }
    }

    pub(in crate::interpreter) fn module_init_checkpoint(
        &self,
        module_id: usize,
    ) -> crate::interpreter::loader::ModuleInitCheckpoint {
        let generation_identity = self.loader.modules[module_id].identity.clone();
        let had_generation = self
            .module_compile_generations
            .contains_key(generation_identity.as_ref());
        let generation_before = self
            .module_compile_generations
            .get(generation_identity.as_ref())
            .unwrap_or(0);
        let nominal_start = self.nominal_types.borrow().version();
        crate::interpreter::loader::ModuleInitCheckpoint {
            proto_base: 0,
            proto_len: 0,
            nominal_start,
            nominal_end: nominal_start,
            generation_identity,
            had_generation,
            generation_before,
            next_dynamic_compile_serial: self.next_dynamic_compile_serial,
        }
    }

    pub(in crate::interpreter) fn finish_module_init_checkpoint(
        &self,
        mut checkpoint: crate::interpreter::loader::ModuleInitCheckpoint,
        proto_base: usize,
        proto_len: usize,
    ) -> crate::interpreter::loader::ModuleInitCheckpoint {
        checkpoint.proto_base = proto_base;
        checkpoint.proto_len = proto_len;
        checkpoint.nominal_end = self.nominal_types.borrow().version();
        checkpoint
    }

    fn clear_proto_cache_range(&mut self, base: usize, len: usize) {
        let end = base.saturating_add(len);
        if base < self.core_leaf_inline.len() {
            let end = end.min(self.core_leaf_inline.len());
            for entry in &mut self.core_leaf_inline[base..end] {
                *entry = 0;
            }
        }
        if base < self.core_closure_names.len() {
            let end = end.min(self.core_closure_names.len());
            for entry in &mut self.core_closure_names[base..end] {
                *entry = None;
            }
        }
    }

    fn merge_free_proto_ranges(&mut self) {
        let floor = self.shared_proto_floor.get();
        self.free_proto_ranges.sort_unstable_by_key(|range| range.start);
        let mut merged: Vec<std::ops::Range<usize>> =
            Vec::with_capacity(self.free_proto_ranges.len());
        for range in self.free_proto_ranges.drain(..) {
            let start = range.start.max(floor);
            if start >= range.end {
                continue;
            }
            let range = start..range.end;
            if let Some(last) = merged.last_mut() {
                if range.start <= last.end {
                    if range.end > last.end {
                        last.end = range.end;
                    }
                    continue;
                }
            }
            merged.push(range);
        }
        self.free_proto_ranges = merged;
    }

    fn normalize_free_proto_ranges(&mut self) {
        self.merge_free_proto_ranges();
    }

    fn consume_free_proto_range(&mut self, base: usize, len: usize) {
        let Some(index) = self
            .free_proto_ranges
            .iter()
            .position(|range| range.start == base && range.end - range.start >= len)
        else {
            return;
        };
        let range_len = self.free_proto_ranges[index].end - base;
        if range_len == len {
            self.free_proto_ranges.remove(index);
        } else {
            self.free_proto_ranges[index].start += len;
        }
    }

    fn commit_compiled_proto_range(&mut self, base: usize, compiled: Vec<Rc<crate::interpreter::vm::CoreProto>>) {
        let len = compiled.len();
        if len == 0 {
            return;
        }
        if base < self.vm_core_protos.len() {
            self.consume_free_proto_range(base, len);
            for (slot, proto) in self.vm_core_protos[base..base + len]
                .iter_mut()
                .zip(compiled)
            {
                *slot = proto;
            }
            self.clear_proto_cache_range(base, len);
        } else {
            debug_assert_eq!(base, self.vm_core_protos.len());
            self.vm_core_protos.extend(compiled);
        }
        self.active_proto_count += len;
        self.shared_program_cache = None;
    }

    fn release_proto_range(&mut self, base: usize, len: usize, keep_tail_free: bool) {
        if len == 0 {
            return;
        }
        let end = base.saturating_add(len);
        debug_assert!(end <= self.vm_core_protos.len());
        let end = end.min(self.vm_core_protos.len());
        self.normalize_free_proto_ranges();
        let floor = self.shared_proto_floor.get();
        let mutable_start = base.max(floor);
        if mutable_start >= end {
            // Entire range is frozen in the shared prefix: keep its proto
            // slots and active accounting untouched.
            return;
        }
        let placeholder = Rc::new(crate::interpreter::vm::CoreProto::default());
        for slot in &mut self.vm_core_protos[mutable_start..end] {
            *slot = placeholder.clone();
        }
        self.clear_proto_cache_range(mutable_start, end - mutable_start);
        self.free_proto_ranges.push(mutable_start..end);
        self.merge_free_proto_ranges();
        self.active_proto_count = self
            .active_proto_count
            .saturating_sub(end - mutable_start);
        if !keep_tail_free {
            while let Some(last) = self.free_proto_ranges.last() {
                if last.end == self.vm_core_protos.len() && last.start >= floor {
                    let start = last.start;
                    self.free_proto_ranges.pop();
                    self.vm_core_protos.truncate(start);
                    if self.core_leaf_inline.len() > start {
                        self.core_leaf_inline.truncate(start);
                    }
                    if self.core_closure_names.len() > start {
                        self.core_closure_names.truncate(start);
                    }
                } else {
                    break;
                }
            }
        }
        self.shared_program_cache = None;
    }

    /// Reserve one reusable proto range matching the largest live
    /// quarantine when no existing free range fits, keeping the table's
    /// high-water length stable from the first escaping failure onward.
    pub(in crate::interpreter) fn ensure_quarantine_proto_headroom(&mut self) {
        if self.quarantined_modules.is_empty() {
            return;
        }
        self.normalize_free_proto_ranges();
        let floor = self.shared_proto_floor.get();
        let needed = self
            .quarantined_modules
            .values()
            .filter(|checkpoint| {
                !(checkpoint.proto_len > 0 && checkpoint.proto_base < floor)
            })
            .map(|checkpoint| checkpoint.proto_len)
            .max()
            .unwrap_or(0);
        if needed == 0
            || self
                .free_proto_ranges
                .iter()
                .any(|range| range.end - range.start >= needed)
        {
            return;
        }
        let start = self.vm_core_protos.len();
        let placeholder = Rc::new(crate::interpreter::vm::CoreProto::default());
        self.vm_core_protos
            .resize_with(start + needed, || placeholder.clone());
        self.free_proto_ranges.push(start..start + needed);
        self.merge_free_proto_ranges();
        self.shared_program_cache = None;
    }

    /// Release the compiled protos and nominal declarations owned by a
    /// discarded compile unit. Tail free space is trimmed only when allowed;
    /// while another quarantine remains alive the high-water table length is
    /// kept stable so repeated escaping retries plateau instead of oscillating.
    pub(in crate::interpreter) fn release_quarantined_compile_state(
        &mut self,
        checkpoint: &crate::interpreter::loader::ModuleInitCheckpoint,
        keep_tail_free: bool,
    ) {
        if self.checkpoint_is_frozen_below_shared_floor(checkpoint) {
            return;
        }
        if checkpoint.proto_len > 0 {
            self.release_proto_range(
                checkpoint.proto_base,
                checkpoint.proto_len,
                keep_tail_free,
            );
        }
        self.nominal_types
            .borrow_mut()
            .release_range(checkpoint.nominal_start, checkpoint.nominal_end);
    }

    pub(in crate::interpreter) fn rollback_module_compile(
        &mut self,
        module_id: usize,
        checkpoint: &crate::interpreter::loader::ModuleInitCheckpoint,
    ) {
        if checkpoint.proto_len > 0 {
            self.release_proto_range(checkpoint.proto_base, checkpoint.proto_len, false);
        }
        self.nominal_types
            .borrow_mut()
            .release_range(checkpoint.nominal_start, checkpoint.nominal_end);
        if checkpoint.had_generation {
            self.module_compile_generations.set(
                checkpoint.generation_identity.clone(),
                checkpoint.generation_before,
            );
        } else {
            self.module_compile_generations
                .remove(checkpoint.generation_identity.as_ref());
        }
        self.next_dynamic_compile_serial = checkpoint.next_dynamic_compile_serial;
        if let Some(env) = self.loader.modules.get_mut(module_id) {
            env.init_checkpoint = None;
        }
    }

    /// Compile one source unit through the layered IR pipeline into immutable
    /// core protos and append them to the interpreter's core proto table.
    fn canonicalize_compiled_protos(
        &mut self,
        compiled: &mut [Rc<crate::interpreter::vm::CoreProto>],
    ) {
        if !compiled.iter().any(|proto| {
            proto
                .constants
                .iter()
                .any(|value| matches!(value, Value::RecordType(_) | Value::EnumType(_)))
        }) {
            return;
        }
        let mut registry = self.nominal_types.borrow_mut();
        for proto in compiled {
            if !proto
                .constants
                .iter()
                .any(|value| matches!(value, Value::RecordType(_) | Value::EnumType(_)))
            {
                continue;
            }
            let mut next = (**proto).clone();
            for constant in &mut next.constants {
                match constant {
                    Value::RecordType(typ) => {
                        *constant =
                            Value::RecordType(registry.canonical_or_insert_record(typ.clone()));
                    }
                    Value::EnumType(typ) => {
                        *constant =
                            Value::EnumType(registry.canonical_or_insert_enum(typ.clone()));
                    }
                    _ => {}
                }
            }
            *proto = Rc::new(next);
        }
    }

    pub(in crate::interpreter) fn vm_compile_unit(
        &mut self,
        stmts: &[Stmt],
        module_id: usize,
        repl_result: bool,
        dynamic: bool,
        flow_line_zero: bool,
    ) -> IResult<(usize, usize, usize)> {
        let bindings = collect_bindings(stmts);
        {
            let env = &mut self.loader.modules[module_id];
            let mut names: Vec<String> = bindings.into_iter().collect();
            names.sort();
            for name in names {
                if !env.import_contains(&name) {
                    env.ensure_global_slot(&name);
                }
            }
        }
        let base_identity = self.loader.modules[module_id].identity.clone();
        let generation = self.module_compile_generations.next_generation(&base_identity);
        // First compilation of a non-dynamic file module keeps its stable
        // module-identity declaration IDs (so independent isolates loading
        // the same file agree). Dynamic REPL chunks and recompilations of an
        // entry/root module get a fresh compile-unit scope.
        let module_identity = if !dynamic && generation == 0 {
            base_identity.to_string()
        } else {
            let serial = self.next_dynamic_compile_serial;
            self.next_dynamic_compile_serial += 1;
            format!("{}#compile:{}:{}", base_identity, self.id, serial)
        };
        let ctx = {
            let env = &self.loader.modules[module_id];
            let import_slots: HashMap<String, u16> = env
                .import_index
                .iter()
                .map(|(name, slot)| (name.clone(), *slot))
                .collect();
            let imports: HashSet<String> = env.import_names().cloned().collect();
            let mut namespace_imports: HashMap<String, usize> = HashMap::new();
            for (binding, (dep_id, export)) in &env.import_sources {
                if export.is_none() {
                    namespace_imports.insert(binding.clone(), *dep_id);
                }
            }
            let mut module_export_slots: HashMap<usize, HashMap<String, u16>> = HashMap::new();
            for &dep_id in namespace_imports.values() {
                if let Some(dep_env) = self.loader.modules.get(dep_id) {
                    module_export_slots.entry(dep_id).or_insert_with(|| {
                        dep_env
                            .export_index
                            .iter()
                            .map(|(name, slot)| (name.clone(), *slot))
                            .collect()
                    });
                }
            }
            ModuleContext {
                module_identity,
                globals: env
                    .global_index
                    .iter()
                    .map(|(k, v)| (k.clone(), *v as u16))
                    .collect(),
                imports,
                import_slots,
                namespace_imports,
                module_export_slots,
                dynamic,
                mutable_globals: module_id == 0 && !dynamic,
            }
        };
        let options = RootOptions {
            flow_line_zero,
            repl_result,
        };
        let tail_base = self.vm_core_protos.len();
        let (base, mut compiled, root_id) = if self.free_proto_ranges.is_empty() {
            let (compiled, root_id) = crate::interpreter::vm::ir::compile::compile_program_at(
                stmts, &ctx, options, tail_base,
            )?;
            (tail_base, compiled, root_id)
        } else {
            self.normalize_free_proto_ranges();
            let mut free: Vec<(usize, usize)> = self
                .free_proto_ranges
                .iter()
                .filter(|range| !range.is_empty())
                .map(|range| (range.end - range.start, range.start))
                .collect();
            free.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            let mut candidate_bases: Vec<usize> =
                free.into_iter().map(|(_, start)| start).collect();
            candidate_bases.push(tail_base);
            let mut chosen: Option<(usize, Vec<Rc<crate::interpreter::vm::CoreProto>>, usize)> =
                None;
            for base in candidate_bases {
                let capacity = if base == tail_base {
                    None
                } else {
                    self.free_proto_ranges
                        .iter()
                        .find(|range| range.start == base)
                        .map(|range| range.end - range.start)
                };
                if capacity == Some(0) {
                    continue;
                }
                let (compiled, root_id) =
                    crate::interpreter::vm::ir::compile::compile_program_at(
                        stmts, &ctx, options, base,
                    )?;
                if let Some(capacity) = capacity {
                    if compiled.len() > capacity {
                        continue;
                    }
                }
                chosen = Some((base, compiled, root_id));
                break;
            }
            chosen.expect("tail proto base always has room")
        };
        self.canonicalize_compiled_protos(&mut compiled);
        let proto_len = compiled.len();
        self.commit_compiled_proto_range(base, compiled);
        Ok((root_id, base, proto_len))
    }

    pub(in crate::interpreter) fn vm_run_core_inner(
        &mut self,
        stmts: &[Stmt],
        repl_result: bool,
        flow_line_zero: bool,
    ) -> IResult<Option<Value>> {
        let has_trailing_expr = repl_result
            && stmts
                .last()
                .map(|s| matches!(s.kind, levitas_syntax::ast::StmtKind::Expr(_)))
                .unwrap_or(false);
        let (mut loaded, mut steps) = self.prepare_repl_entry(stmts)?;
        loaded.push(crate::interpreter::LoadedModule {
            id: 0,
            stmts: stmts.to_vec(),
            decls: Vec::new(),
        });
        steps.push(InitStep::Run {
            module_id: 0,
            dynamic: true,
            flow_line_zero,
            repl_result,
        });
        let loaded_ids: Vec<usize> = loaded.iter().map(|m| m.id).collect();
        match self.vm_drive_module_init(loaded, steps) {
            Ok(value) => {
                self.reclaim_unreachable_quarantined_modules();
                if has_trailing_expr {
                    Ok(Some(value))
                } else {
                    Ok(None)
                }
            }
            Err(err) => {
                self.evict_uninitialized_from_module_cache(&loaded_ids);
                Err(err)
            }
        }
    }
}
