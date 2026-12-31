//! Engine side of isolate spawning, parent event processing, and external
//! cancellation delivery.

use super::*;

impl Interpreter {
    /// Apply a parent cancellation request (child isolates only): on
    /// first observation, record it on the child root task and all
    /// descendants through the ordinary local cancellation tree.
    pub(crate) fn apply_external_cancel(&mut self) {
        let Some(signal) = self.external_cancel.clone() else { return };
        if self.external_cancel_applied || !signal.is_requested() {
            return;
        }
        // Do not consume the request until the root key exists (a
        // native init hook could observe cancellation before the
        // child root task is created).
        let Some(root_key) = self.external_root_key else { return };
        self.external_cancel_applied = true;
        self.safepoint_checks_active = true;
        let shielded_unstarted = self
            .tasks
            .get(&root_key)
            .map(|r| {
                let t = r.borrow();
                t.shielded && matches!(t.state, TaskState::Unstarted)
            })
            .unwrap_or(false);
        if shielded_unstarted {
            // Shielded: record the request (masked) without completing
            // the unstarted root, matching shield semantics.
            if let Some(runtime) = self.tasks.get(&root_key) {
                runtime.borrow_mut().pending_cancelled = true;
            }
            return;
        }
        self.vm_cancel_task_tree(root_key);
    }

    /// Drain queued cross-thread completions into this isolate:
    /// materialize each result snapshot in this heap, join the child
    /// thread, and complete the parent task (waking waiters FIFO).
    /// Stale/duplicate deliveries are ignored.
    pub(crate) fn process_external_events(&mut self) {
        while let Some(event) = self.external_queue.pop_event() {
            let key = event.task_key;
            let live = self
                .tasks
                .get(&key)
                .map(|r| !matches!(r.borrow().state, TaskState::Completed))
                .unwrap_or(false);
            if !live {
                // Stale delivery: nobody will materialize this
                // snapshot, so release the child's registered
                // internal edges exactly once before dropping it.
                if let ExternalOutcome::Value(snapshot) = &event.outcome {
                    release_snapshot_internal_edges(snapshot);
                }
                event.shared.join_thread();
                continue;
            }
            let outcome: Result<Value, RuntimeError> = match event.outcome {
                ExternalOutcome::Error { kind, message } => Err(err_kind(0, &kind, message)),
                ExternalOutcome::Value(snapshot) => {
                    match self.materialize_isolate_result(&snapshot, &event.reverse_modules) {
                        Ok(value) => {
                            // Convert the child's registered internal
                            // edges to parent external references
                            // (exactly one charge per distinct channel for
                            // this handoff),
                            // then note the materialized wrappers
                            // without charging again. The conversion
                            // happens before the child thread is joined
                            // below; either race order (child Drop
                            // sweep before/after this conversion) keeps
                            // the channel alive: internal edges block
                            // the sweep until conversion, the converted
                            // external blocks it afterwards.
                            materialize_snapshot_internal_edges(&snapshot);
                            self.note_values_deep(&value);
                            Ok(value)
                        }
                        Err(e) => {
                            // Materialization failed atomically: no
                            // wrapper was published, so release the
                            // registered internal edges exactly once.
                            release_snapshot_internal_edges(&snapshot);
                            Err(err_kind(0, e.kind(), e.message()))
                        }
                    }
                }
            };
            // The child root has drained before its outcome was sent;
            // joining here guarantees the thread has exited before
            // the parent task reports completion.
            event.shared.join_thread();
            self.vm_complete_task(key, outcome);
        }
    }

    /// Existing record/enum type allocations in this isolate's module
    /// environments, keyed nominally, so values created in a child
    /// from a copied declaration rebind to the parent's own type
    /// identity (records/enums compare by allocation identity).
    pub(crate) fn parent_type_registry(
        &self,
    ) -> (HashMap<RecordTypeKey, Rc<RecordTypeVal>>, HashMap<EnumTypeKey, Rc<EnumTypeVal>>) {
        // Hash-indexed by declaration identity (RecordTypeKey/EnumTypeKey
        // include the stable declaration ID). Distinct same-shape declarations
        // have distinct keys and are preserved; aliases of the same Rc share a
        // key and rebind to that one destination identity.
        let mut records: HashMap<RecordTypeKey, Rc<RecordTypeVal>> = HashMap::new();
        let mut enums: HashMap<EnumTypeKey, Rc<EnumTypeVal>> = HashMap::new();
        fn visit(
            value: &Value,
            records: &mut HashMap<RecordTypeKey, Rc<RecordTypeVal>>,
            enums: &mut HashMap<EnumTypeKey, Rc<EnumTypeVal>>,
        ) {
            match value {
                Value::RecordType(t) => {
                    records
                        .entry(RecordTypeKey::from_type(t))
                        .or_insert_with(|| t.clone());
                }
                Value::EnumType(t) => {
                    enums
                        .entry(EnumTypeKey::from_type(t))
                        .or_insert_with(|| t.clone());
                }
                Value::List(items) => {
                    for item in items.iter() {
                        visit(item, records, enums);
                    }
                }
                Value::Map(map) => {
                    for (k, v) in map.pairs().iter() {
                        visit(k, records, enums);
                        visit(v, records, enums);
                    }
                }
                Value::Record(rec) => {
                    for field in &rec.fields {
                        visit(field, records, enums);
                    }
                }
                Value::EnumValue(ev) => {
                    for (_, field) in ev.iter_fields() {
                        visit(field, records, enums);
                    }
                }
                _ => {}
            }
        }
        for env in &self.loader.modules {
            for slot in env.global_slots.iter().flatten() {
                visit(slot, &mut records, &mut enums);
            }
            for value in env.export_values() {
                visit(value, &mut records, &mut enums);
            }
            for value in env.import_values() {
                visit(value, &mut records, &mut enums);
            }
        }
        for proto in &self.vm_core_protos {
            for constant in &proto.constants {
                visit(constant, &mut records, &mut enums);
            }
        }
        // Compiler-known prelude/catalog record declarations may not appear in
        // module globals, but transferred values still need this isolate's
        // canonical declaration by stable identity.
        for name in ["Pair", "IteratorStep", "RecvResult"] {
            if let Some(typ) = levitas_core::value::prelude_record_type(name) {
                records
                    .entry(RecordTypeKey::from_type(&typ))
                    .or_insert(typ);
            }
        }
        for name in ["ProcessResult", "ProcessStatus"] {
            if let Some(typ) = levitas_core::value::catalog_record_type(name) {
                records
                    .entry(RecordTypeKey::from_type(&typ))
                    .or_insert(typ);
            }
        }
        (records, enums)
    }

    /// Seed the interpreter's persistent nominal registry from all currently
    /// known modules/protos (existing registry entries win, so a fallback
    /// declaration materialized earlier stays canonical).
    pub(crate) fn sync_nominal_types(&self) {
        let (records, enums) = self.parent_type_registry();
        let mut registry = self.nominal_types.borrow_mut();
        for (key, typ) in records {
            registry.seed_record(key, typ);
        }
        for (key, typ) in enums {
            registry.seed_enum(key, typ);
        }
    }

    pub(crate) fn materialize_isolate_result(
        &mut self,
        snapshot: &TransferSnapshot,
        reverse_modules: &HashMap<usize, usize>,
    ) -> Result<Value, HostError> {
        let env_bound = self.snapshot_env_bound(snapshot, |identity| {
            reverse_modules.get(&identity.module_id).copied()
        });
        let native_exports = self.snapshot_native_exports(snapshot)?;
        self.sync_nominal_types();
        let resolver = ReturnResolver {
            dest_interpreter_id: self.id,
            reverse_modules: reverse_modules.clone(),
            env_bound,
            native_exports,
            nominal_types: self.nominal_types.clone(),
        };
        snapshot.materialize(&resolver)
    }

    /// Engine side of `std.isolate.spawn` (SPEC 10.7): validate and
    /// snapshot the whole transfer before creating anything; on any
    /// failure (non-transferable value, host transfer error, spawner
    /// rejection/thread failure) no isolate and no task handle exist.
    pub(crate) fn engine_isolate_spawn(&mut self, callable: &Value, args: &[Value]) -> NativeResult {
        let mut prepared = self.prepare_module_transfer(callable, args)?;
        // Validate every Transfer host restore before creating any
        // isolate or consulting the spawner (SPEC 10.7 whole-transfer
        // atomicity): the probe is a throwaway destination value built
        // with the same default resolver restore path the child uses;
        // a restore HostError aborts atomically here. Transfer
        // snapshots are designed to materialize repeatedly into
        // independent copies, so the child's real materialization
        // still owns its own fresh handle.
        validate_spawn_host_restores(prepared.snapshot())?;
        if !self.stdio.is_shareable() {
            return Err(HostError::host(
                "standard I/O is not thread-safe and cannot be inherited by a child isolate",
            ));
        }
        // Protect channels inside the spawn transfer snapshot as
        // internal graph edges while the snapshot is in flight to the
        // child thread (SPEC 10.7); Drop releases them on spawner
        // failure or materialization error, and successful destination
        // adoption releases them after charging external references.
        prepared.register_channel_edges();
        // Apply any pending cross-isolate cancellation before reading
        // the owner's pending/shielded state, so a child spawned by an
        // already-cancelled owner inherits it at attachment.
        self.apply_external_cancel();
        let shared_program_len = self.vm_core_protos.len();
        let shared_program: SharedProgramCache = match &self.shared_program_cache {
            Some(cached)
                if cached.core_len == self.vm_core_protos.len()
                    && cached.active_proto_count == self.active_proto_count =>
            {
                cached.clone()
            }
            _ => {
                let core = Arc::new(
                    self.vm_core_protos
                        .iter()
                        .map(|p| p.to_shared())
                        .collect::<Vec<_>>(),
                );
                let built = SharedProgramCache {
                    core_len: self.vm_core_protos.len(),
                    active_proto_count: self.active_proto_count,
                    core,
                };
                self.shared_program_cache = Some(built.clone());
                built
            }
        };
        let config = self.build_child_config(prepared.native_modules());
        let owner_key = self.current_task;
        let (owner_pending, owner_shielded) = owner_key
            .and_then(|k| self.tasks.get(&k).map(|r| { let t = r.borrow(); (t.pending_cancelled, t.shielded) }))
            .unwrap_or((false, false));
        // Pre-allocate the parent handle so the child thread knows the
        // completion key before the thread starts; registration in
        // this isolate happens only after the thread exists, so a
        // spawner failure leaves nothing attached.
        let id = self.next_task_id;
        self.next_task_id += 1;
        let handle = Value::task(id);
        let parent_key = Self::vm_task_key_of(&handle);
        let child_queue = Arc::new(ExternalWakeQueue::new());
        let signal = Arc::new(CancelSignal::new(child_queue.clone()));
        if owner_pending && !owner_shielded {
            // Inherited pending request: the child root completes
            // cancelled at its first slice without running its body.
            signal.request_cancel();
        }
        let shared = Arc::new(IsolateShared::new(signal.clone()));
        let parent_queue = self.external_queue.clone();
        let job_shared = shared.clone();
        let job_signal = signal.clone();
        let initial_shielded = owner_shielded;
        let initial_masked_pending = owner_pending && owner_shielded;
        let child_interpreter_id = crate::interpreter::next_interpreter_id();
        let job: Box<dyn FnOnce() + Send + 'static> = Box::new(move || {
            run_child_isolate(
                prepared,
                shared_program,
                config,
                parent_queue,
                parent_key,
                job_shared,
                child_queue,
                job_signal,
                initial_shielded,
                initial_masked_pending,
                child_interpreter_id,
            );
        });
        let spawner: Arc<dyn IsolateSpawner> = self
            .isolate_spawner
            .clone()
            .unwrap_or_else(|| Arc::new(DedicatedThreadIsolateSpawner));
        let join_handle = spawner.spawn_isolate_thread(job)?;
        // The child now owns a snapshot of [0, shared_program_len); freeze
        // that prefix while keeping later tail slots reclaimable.
        self.mark_proto_program_shared(shared_program_len);
        shared.store_join(join_handle);
        self.external_queue.register_pending();
        let key = self.vm_register_task(handle.clone(), TaskKind::External, false);
        debug_assert_eq!(key, parent_key);
        {
            let runtime = self.vm_task_runtime(key);
            let mut t = runtime.borrow_mut();
            t.state = TaskState::Running;
            t.external = Some(shared);
        }
        if let Some(owner) = owner_key {
            self.vm_attach_child(owner, key);
        }
        Ok(handle)
    }
}
