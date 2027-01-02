//! Interpreter entry points, module/entry execution, function calls, task
//! awaiting, and native/builtin invocation.

use super::*;

impl Interpreter {
    pub fn run(&mut self, stmts: &[Stmt]) -> IResult<()> {
        self.run_with_snapshot(stmts, &ModuleSnapshot::default())
    }

    /// Run statements as a fresh REPL-style entry using the compile gate's
    /// module snapshot for imports instead of re-reading disk.
    pub fn run_with_snapshot(&mut self, stmts: &[Stmt], snapshot: &ModuleSnapshot) -> IResult<()> {
        let result = self.vm_run_stmts(stmts, snapshot);
        self.collect_scoped_cycles();
        result
    }

    /// REPL execution: returns the value of a trailing expression statement, if any.
    /// Success runs the paced safepoint; an error runs the forced
    /// full sweep before returning, mirroring run(), so
    /// cycles abandoned by a failing REPL batch are not left for
    /// the next batch to discover.
    pub fn run_repl(&mut self, stmts: &[Stmt]) -> IResult<Option<Value>> {
        self.run_repl_with_snapshot(stmts, &ModuleSnapshot::default())
    }

    /// REPL execution using the compile gate's module snapshot for imports
    /// instead of re-reading disk.
    pub fn run_repl_with_snapshot(
        &mut self,
        stmts: &[Stmt],
        snapshot: &ModuleSnapshot,
    ) -> IResult<Option<Value>> {
        match self.vm_run_repl(stmts, snapshot) {
            Ok(value) => {
                self.maybe_collect_scoped_cycles();
                Ok(value)
            }
            Err(e) => {
                self.collect_scoped_cycles();
                Err(e)
            }
        }
    }

    pub(crate) fn call_module_export_value(&mut self, receiver: &Value, name: &str, args: EvaluatedArgs, line: usize) -> IResult<Value> {
        let v = self.module_export_call_target(receiver, name, line)?;
        self.call_value_with_args(&v, args, line)
    }

    /// Keywords-free module-export call on a borrowed positional slice.
    /// The common dispatch shape (no keyword arguments) avoids
    /// materializing an `EvaluatedArgs` Vec at the module boundary. The
    /// slice is caller-owned storage external to the interpreter, so
    /// callee execution (`&mut self`) cannot mutate it; VM callees clone
    /// the headers into frame registers, native/builtin callees consume
    /// the slice directly, and lazy async native callees still copy into
    /// owned task args inside `call_native_function_slice`.
    pub(crate) fn call_module_export_value_slice(&mut self, receiver: &Value, name: &str, args: &[Value], line: usize) -> IResult<Value> {
        let v = self.module_export_call_target(receiver, name, line)?;
        self.call_value_slice(&v, args, line)
    }

    /// Dense export-slot variant of `call_module_export_value_slice` for a
    /// statically linked namespace call: uses the direct slot after the
    /// same local-interpreter/identity check as module attribute reads and
    /// falls back to the exact method-call export diagnostics on any miss.
    pub(crate) fn call_module_export_value_slot_slice(&mut self, receiver: &Value, slot: u32, name: &str, args: &[Value], line: usize) -> IResult<Value> {
        let v = self.module_export_call_slot_target(receiver, slot, name, line)?;
        self.call_value_slice(&v, args, line)
    }

    pub(crate) fn call_module_export_value_slot_args(&mut self, receiver: &Value, slot: u32, name: &str, args: EvaluatedArgs, line: usize) -> IResult<Value> {
        let v = self.module_export_call_slot_target(receiver, slot, name, line)?;
        self.call_value_with_args(&v, args, line)
    }

    fn module_export_call_slot_target(&self, receiver: &Value, slot: u32, name: &str, line: usize) -> IResult<Value> {
        if let Value::Module(mv) = receiver {
            if mv.interpreter_id == self.id {
                if let Some(env) = self.loader.modules.get(mv.id) {
                    if &*env.identity == mv.identity.as_str() {
                        if let Some(v) = env.export_get_slot_named(slot as usize, name) {
                            return Ok(v.clone());
                        }
                    }
                }
            }
        }
        self.module_export_call_target(receiver, name, line)
    }

    /// Resolve a module namespace's exported callable or raise the standard
    /// private/missing-export error for `receiver.name`.
    fn module_export_call_target(&self, receiver: &Value, name: &str, line: usize) -> IResult<Value> {
        let mv = match receiver {
            Value::Module(mv) => mv,
            _ => unreachable!("module export call on non-module"),
        };
        if mv.interpreter_id != self.id {
            return Err(err_kind(line, "host", "module belongs to a different interpreter"));
        }
        if let Some(env) = self.loader.modules.get(mv.id) {
            if &*env.identity != mv.identity.as_str() {
                return Err(err_kind(line, "host", "module belongs to a different interpreter"));
            }
            if let Some(v) = env.export_get(name) {
                return Ok(v.clone());
            }
        } else if !mv.identity.is_empty() {
            return Err(err_kind(line, "host", "module belongs to a different interpreter"));
        }
        if name.starts_with('_') {
            Err(err_kind(line, "value", format!("name '{}' in module '{}' is private", name, mv.display)))
        } else {
            Err(err_kind(
                line,
                "key",
                format!(
                    "module '{}' has no exported name '{}': module has no method '{}'",
                    mv.display, name, name
                ),
            ))
        }
    }

    pub(crate) fn sorted_items(&mut self, items: &[Value], args: &[Value], line: usize) -> IResult<Vec<Value>> {
        let keys: Option<Vec<Value>> = if args.is_empty() {
            None
        } else {
            let mut keys = Vec::with_capacity(items.len());
            for item in items {
                // Stack temp: the comparator clones the header
                // into its frame registers; no argument Vec materializes.
                let arg = [item.clone()];
                keys.push(self.call_value_slice(&args[0], &arg, line)?);
            }
            Some(keys)
        };
        let comparable: &[Value] = keys.as_deref().unwrap_or(items);
        // Keys must be mutually comparable in our ordering: one homogeneous
        // type (all int, all float, all string, or all bytes). Mixed
        // int/float keys are not comparable (SPEC 4.5/7.2); checking up
        // front makes the comparator infallible.
        let key_kind = |k: &Value| match k {
            Value::Number(Number::Int(_)) => Some(0u8),
            Value::Number(Number::Float(_)) => Some(1u8),
            Value::Str(_) => Some(2u8),
            Value::Bytes(_) => Some(3u8),
            _ => None,
        };
        if let Some(first) = comparable.first() {
            let first_kind = key_kind(first);
            if first_kind.is_none() || comparable.iter().any(|k| key_kind(k) != first_kind) {
                return Err(err_kind(line, "type", "sort() keys must be all numbers, all strings, or all bytes"));
            }
        }
        if comparable.iter().any(|k| matches!(k, Value::Number(n) if n.is_nan())) {
            return Err(err_kind(line, "value", "cannot compare NaN"));
        }
        let mut order: Vec<usize> = (0..items.len()).collect();
        order.sort_by(|a, b| {
            let (ka, kb) = match &keys {
                Some(keys) => (&keys[*a], &keys[*b]),
                None => (&items[*a], &items[*b]),
            };
            let ord = compare_values(ka, kb, 0).expect("sort keys were validated as comparable");
            ord.then_with(|| a.cmp(b))
        });
        Ok(order.into_iter().map(|i| items[i].clone()).collect())
    }

    /// Call a function value from Rust with positional arguments only
    /// (SPEC 10.6 'call_function'): omitted optional user-function
    /// parameters take their defaults, and script errors cross the
    /// boundary as 'HostError' with their original kind and message.
    /// A function defined by a different interpreter (including one that
    /// has been dropped) is a catchable 'host' error.
    pub fn call_function(&mut self, func: &Value, args: &[Value]) -> NativeResult {
        // Values handed in from Rust are a native boundary too: register any
        // nested cells so Cell-rooted cycles they participate in are tracked
        // (SPEC 10.5/10.6).
        self.register_cells_deep(func);
        for arg in args {
            self.register_cells_deep(arg);
        }
        let result = self.call_value_slice(func, args, 0).map_err(HostError::from);
        if let Ok(value) = &result {
            self.register_cells_deep(value);
        }
        result
    }

    /// Await and drive a task value from Rust (SPEC 10.6 embedding API):
    /// starts an unstarted task, drives the isolate's cooperative
    /// scheduler until the task and its owned scope complete, and
    /// returns its result or error crossed as a catchable HostError.
    /// Awaiting an already-completed task returns its cached outcome
    /// without re-running it. The target task is adopted by an internal
    /// root scope so any children it owns drain before completion.
    pub fn await_task(&mut self, task: &Value) -> NativeResult {
        let Value::Task(_) = task else {
            return Err(HostError::type_error(format!(
                "await expects a task, got {}",
                task.type_name()
            )));
        };
        if self.driving {
            return Err(HostError::host("cannot await a task while the scheduler is already driving"));
        }
        self.register_cells_deep(task);
        let handle = self.vm_make_task(vm::TaskKind::AwaitTask(task.clone()), true);
        let key = Self::vm_task_key_of(&handle);
        self.vm_enqueue_task(key);
        let result = self.vm_drive_scheduler(key).map_err(HostError::from);
        if let Ok(value) = &result {
            self.register_cells_deep(value);
        }
        result
    }

    /// Positional-only internal call on a borrowed argument slice
    /// (host callbacks, `call_function`, `sort` keys): omitted
    /// optional parameters take their call-time defaults normally (§6.3).
    ///
    /// Borrow safety: `args` is caller-owned storage external to this
    /// interpreter (a frame-local stack array or Vec, a host-owned slice
    /// passed to `HostContext::call`/`invoke`, or a Rust caller's slice),
    /// so executing the callee with `&mut self` cannot mutate or
    /// reallocate it — no reference to that storage escapes into
    /// interpreter state. VM callees clone each header into frame
    /// registers (async VM callees build their task frame eagerly, so
    /// the task never borrows the slice); native callees consume the
    /// slice synchronously, except lazy async natives, which copy into
    /// owned task args inside `call_native_function_slice` (required,
    /// since that task outlives this call).
    pub(crate) fn call_value_slice(&mut self, func: &Value, args: &[Value], line: usize) -> IResult<Value> {
        match func {
            Value::VmFunction(f) => {
                let f = f.clone();
                self.call_vm_function_with_args(f, args, &[], line)
            }
            Value::NativeFunction(nf) => self.call_native_function_slice(nf, args, line),
            Value::Builtin(name) => {
                call_builtin_on_stdio(&mut self.stdio, name.as_str(), args, line, &self.script_args)
            }
            Value::BuiltinRef(name) => {
                call_builtin_on_stdio(&mut self.stdio, name, args, line, &self.script_args)
            }
            other => Err(err_kind(line, "type", format!("cannot call value of type {} ({})", other.type_name(), short(other)))),
        }
    }

    pub(crate) fn call_builtin_value(&mut self, name: &str, positional: &[Value], keywords: &[(String, Value)], line: usize) -> IResult<Value> {
        // Builtins are positional-only; keywords are rejected before the
        // arity check (SPEC §6.3, §8; kind "arity", §11.4).
        if !keywords.is_empty() {
            return Err(levitas_stdlib::builtin_keyword_error(name, line));
        }
        call_builtin_on_stdio(&mut self.stdio, name, positional, line, &self.script_args)
    }

    pub(crate) fn call_value_with_args(&mut self, func: &Value, args: EvaluatedArgs, line: usize) -> IResult<Value> {
        match func {
            Value::VmFunction(f) => {
                let f = f.clone();
                self.call_vm_function_with_args(f, &args.positional, &args.keywords, line)
            }
            Value::NativeFunction(nf) => self.call_native_function_args(nf, &args.positional, &args.keywords, line),
            Value::Builtin(name) => self.call_builtin_value(name.as_str(), &args.positional, &args.keywords, line),
            Value::BuiltinRef(name) => self.call_builtin_value(name, &args.positional, &args.keywords, line),
            other => Err(err_kind(line, "type", format!("cannot call value of type {} ({})", other.type_name(), short(other)))),
        }
    }

    /// Native call with positional and keyword arguments (SPEC §6.3).
    /// Positional-only natives reject keywords; natives that declare
    /// parameter names bind keywords by name and receive the bound values
    /// in positional order.
    pub(crate) fn call_native_function_args(
        &mut self,
        nf: &Rc<levitas_core::host::NativeFnVal>,
        positional: &[Value],
        keywords: &[(String, Value)],
        line: usize,
    ) -> IResult<Value> {
        if keywords.is_empty() {
            return self.call_native_function_slice(nf, positional, line);
        }
        if nf.params.is_empty() {
            return Err(err_kind(line, "arity", format!("native function {}() does not accept keyword arguments", nf.qualified_name())));
        }
        let bound = bind_native_arguments(nf, positional, keywords, line)?;
        self.call_native_function_slice(nf, &bound, line)
    }

    /// Positional-only native call path used by OP_CALL's small-argument
    /// fast path so ordinary native calls do not materialize a Vec first.
    pub(crate) fn call_native_function_slice(
        &mut self,
        nf: &Rc<levitas_core::host::NativeFnVal>,
        args: &[Value],
        line: usize,
    ) -> IResult<Value> {
        if nf.interpreter_id != 0 && nf.interpreter_id != self.id {
            return Err(err_kind(line, "host", format!("cannot call native function {} from a different interpreter", nf.qualified_name())));
        }
        nf.arity.check(&nf.name, args.len()).map_err(|e| host_err(line, &e))?;
        if nf.is_async() {
            // Lazy async native call (SPEC 10.6): callee/args were
            // already evaluated in ordinary order and arity/keyword
            // checks ran above at the call site; the producer runs
            // only when the returned task starts.
            return Ok(self.engine_make_async_native_task(nf.clone(), args.to_vec(), line));
        }
        let mut ctx = self.host_context(line);
        let result = nf.call(&mut ctx, args).map_err(|e| host_err(line, &e));
        if let Ok(value) = &result {
            self.register_cells_deep(value);
            self.host_return_safepoint();
        }
        result
    }

    pub fn run_entry_file(&mut self, path: &Path) -> IResult<()> {
        let source = std::fs::read_to_string(path)
            .map_err(|e| err_kind(0, "io", format!("cannot read '{}': {}", path.display(), e)))?;
        let stmts = levitas_syntax::parse_source(&source)
            .map_err(|e| err_kind(0, "parse", format!("{}:{}:{}: {}", path.display(), e.line, e.col, e.message)))?;
        self.run_parsed_entry(path, &stmts)
    }

    pub fn run_parsed_entry(&mut self, entry_path: &Path, stmts: &[Stmt]) -> IResult<()> {
        self.run_parsed_entry_with_snapshot(entry_path, stmts, &ModuleSnapshot::default())
    }

    /// Run an already-parsed entry file whose dependency sources come from
    /// the compile gate's snapshot instead of re-reading the disk.
    pub fn run_parsed_entry_with_snapshot(
        &mut self,
        entry_path: &Path,
        stmts: &[Stmt],
        snapshot: &ModuleSnapshot,
    ) -> IResult<()> {
        let entry_abs = absolutize_path(entry_path);
        let canonical = std::fs::canonicalize(&entry_abs).unwrap_or_else(|_| entry_abs.clone());
        let entry_dir = canonical.parent().map(|p| strip_verbatim_prefix(p)).unwrap_or_else(|| PathBuf::from("."));
        let stem = canonical.file_stem().and_then(|s| s.to_str()).unwrap_or("main").to_string();
        let decls = extract_import_decls(stmts);
        let root = if let Some(ov) = self.loader.project_root_override.clone() {
            ov
        } else if decls.is_empty() {
            // Lazy (§9.2): no levitas.toml probes for single-file programs.
            entry_dir.clone()
        } else {
            find_project_root_from(&entry_dir)
        };
        let identity = canonical_identity(&canonical);
        self.run_entry_inner(stmts, stem, identity, root, snapshot)
    }

    /// Run already-parsed source text as the entry module in the current
    /// project-root environment (SPEC 10.6 embedding entry point). The
    /// project root is the override set on this interpreter, or the
    /// interpreter's current project root; 'display_name' names the
    /// source in diagnostics and module identity.
    pub fn run_parsed_source(&mut self, stmts: &[Stmt], display_name: &str) -> IResult<()> {
        self.run_parsed_source_with_snapshot(stmts, display_name, &ModuleSnapshot::default())
    }

    /// Run already-parsed source text whose dependency sources come from the
    /// compile gate's snapshot instead of re-reading the disk.
    pub fn run_parsed_source_with_snapshot(
        &mut self,
        stmts: &[Stmt],
        display_name: &str,
        snapshot: &ModuleSnapshot,
    ) -> IResult<()> {
        let root = self.loader.project_root_override.clone().unwrap_or_else(|| self.loader.project_root.clone());
        let identity = format!("source:{}", display_name);
        self.run_entry_inner(stmts, display_name.to_string(), identity, root, snapshot)
    }

    pub(crate) fn run_entry_inner(
        &mut self,
        stmts: &[Stmt],
        stem: String,
        identity: String,
        root: PathBuf,
        snapshot: &ModuleSnapshot,
    ) -> IResult<()> {
        let decls = extract_import_decls(stmts);
        self.loader.project_root = root.clone();
        {
            let env = &mut self.loader.modules[0];
            env.display = stem.clone();
            env.identity = Rc::from(identity.as_str());
            env.globals_clear();
            env.imports_clear();
            env.exports_clear();
            env.initialized = false;
        }
        // Previous entry identities all point at the root slot; drop them so
        // a later import of one of those paths cannot bind the current root.
        self.loader.module_cache.retain(|_, id| *id != 0);
        self.loader.module_cache.insert(identity.clone(), 0);
        let mut loaded: Vec<LoadedModule> = vec![LoadedModule { id: 0, stmts: stmts.to_vec(), decls }];
        self.loader.modules[0].reexport_bindings = super::loader::reexport_names(&loaded[0].decls);
        let mut stack = LoadStack::with_root(LoadFrame { identity: identity.clone(), display: stem.clone() });
        let mut loaded_ids: Vec<usize> = Vec::new();
        let result = (|| -> IResult<()> {
            for i in 0..loaded[0].decls.len() {
                let dotted = loaded[0].decls[i].dotted.clone();
                let dep_id = self.load_module_graph(&mut loaded, &mut stack, Some(&identity), &dotted, &root, snapshot)?;
                loaded[0].decls[i].dep_id = Some(dep_id);
            }
            for lm in loaded.iter() {
                validate_import_decls(&lm.stmts, &lm.decls)?;
            }
            let steps = self.module_init_steps(&mut loaded, 0);
            loaded_ids = loaded.iter().map(|m| m.id).collect();
            let to_drive = std::mem::take(&mut loaded);
            self.vm_drive_module_init(to_drive, steps).map(|_| ())
        })();
        if result.is_err() {
            if loaded_ids.is_empty() {
                loaded_ids = loaded.iter().map(|m| m.id).collect();
            }
            self.evict_uninitialized_from_module_cache(&loaded_ids);
        }
        self.reclaim_unreachable_quarantined_modules();
        self.collect_scoped_cycles();
        result
    }

    /// Load a module by dotted name in this interpreter's project-root
    /// environment (SPEC 10.6/9.2): resolve through the native registry
    /// first, then the project-root file mapping, initialize it (and its
    /// dependencies) once, and return its namespace value.
    pub fn load_module_by_name(&mut self, dotted: &str) -> IResult<Value> {
        self.load_module_by_name_with_snapshot(dotted, &ModuleSnapshot::default())
    }

    /// Load a module by dotted name using the compile gate's snapshot for
    /// its source files and transitive dependencies instead of re-reading
    /// disk.
    pub fn load_module_by_name_with_snapshot(
        &mut self,
        dotted: &str,
        snapshot: &ModuleSnapshot,
    ) -> IResult<Value> {
        if dotted.is_empty() || dotted.split('.').any(|seg| seg.is_empty() || !seg.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') || !seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
            return Err(err_kind(0, "value", format!("invalid module name '{}'", dotted)));
        }
        let root = self.loader.project_root.clone();
        let mut loaded: Vec<LoadedModule> = Vec::new();
        let mut stack = LoadStack::new();
        // Snapshot ids right after loading, before `loaded` moves
        // into the init drive: a drive failure evicts by snapshot,
        // an earlier load/validate failure by the still-owned table.
        let mut loaded_ids: Vec<usize> = Vec::new();
        let result = (|| -> IResult<usize> {
            let id = self.load_module_graph(&mut loaded, &mut stack, None, dotted, &root, snapshot)?;
            loaded_ids = loaded.iter().map(|m| m.id).collect();
            if self.loader.modules[id].initialized {
                return Ok(id);
            }
            for lm in loaded.iter() {
                validate_import_decls(&lm.stmts, &lm.decls)?;
            }
            let steps = self.module_init_steps(&mut loaded, id);
            let to_drive = std::mem::take(&mut loaded);
            self.vm_drive_module_init(to_drive, steps)?;
            Ok(id)
        })();
        // Forced full sweep on both arms, mirroring
        // run_entry_inner: module initialization may have created
        // and abandoned cycles whether it succeeded or failed.
        self.collect_scoped_cycles();
        match result {
            Ok(id) => {
                self.reclaim_unreachable_quarantined_modules();
                Ok(self.namespace_value(id))
            }
            Err(e) => {
                if loaded_ids.is_empty() {
                    loaded_ids = loaded.iter().map(|m| m.id).collect();
                }
                self.evict_uninitialized_from_module_cache(&loaded_ids);
                Err(e)
            }
        }
    }

    /// The entry/root module's binding for 'name' (its own globals first,
    /// then its imported bindings), if any. Used by embedders to retrieve
    /// function values defined by a run entry point.
    pub fn get_global(&self, name: &str) -> Option<Value> {
        let env = self.loader.modules.get(0)?;
        env.global_get(name).or_else(|| env.import_get(name)).cloned()
    }

    /// Whether this interpreter currently holds an initialized module with
    /// the exact loader identity (canonical source path identity or
    /// `native:<dotted>`). Display names alone are ambiguous when a source
    /// module and plugin share a base name.
    pub fn is_module_identity_initialized(&self, identity: &str) -> bool {
        self.loader
            .modules
            .iter()
            .any(|env| &*env.identity == identity && env.initialized)
    }

    /// Number of retained module environments (including the root module).
    /// Failed imports reclaim their slots, so repeated retries stay bounded.
    pub fn module_env_count(&self) -> usize {
        self.loader.modules.len()
    }

    /// Read exported binding 'name' from a module namespace value owned
    /// by this interpreter. A namespace belonging to another interpreter
    /// is a catchable 'host' error (SPEC 10.6 identity rule).
    pub fn module_export(&self, module: &Value, name: &str) -> IResult<Value> {
        match module {
            Value::Module(mv) => self.module_export_value(mv, name, 0),
            other => Err(err_kind(0, "type", format!("{} is not a module", other.repr()))),
        }
    }
}

/// Bind positional and keyword arguments for a native function that declares
/// parameter names (SPEC §6.3). Positional arguments fill leading parameters;
/// keywords are processed in source order and matched by name; omitted
/// optional parameters before a supplied later parameter become `none` and
/// trailing omitted parameters are not passed. The returned values are in
/// positional parameter order.
fn bind_native_arguments(
    nf: &levitas_core::host::NativeFnVal,
    positional: &[Value],
    keywords: &[(String, Value)],
    line: usize,
) -> IResult<Vec<Value>> {
    let params = &nf.params;
    if positional.len() > params.len() {
        return Err(match nf.arity.check(&nf.name, positional.len()) {
            Err(e) => host_err(line, &e),
            Ok(()) => err_kind(line, "arity", format!("native function {}() expects at most {} argument(s), got {}", nf.qualified_name(), params.len(), positional.len())),
        });
    }
    let qualified = nf.qualified_name();
    let mut bound: Vec<Option<Value>> = vec![None; params.len()];
    for (idx, value) in positional.iter().enumerate() {
        bound[idx] = Some(value.clone());
    }
    for (keyword, value) in keywords {
        let Some(idx) = params.iter().position(|param| param == keyword) else {
            return Err(err_kind(line, "arity", format!("native function {qualified}() got an unexpected keyword argument '{keyword}'")));
        };
        if bound[idx].is_some() {
            return Err(err_kind(line, "arity", format!("native function {qualified}() got multiple values for argument '{keyword}'")));
        }
        bound[idx] = Some(value.clone());
    }
    let required = match nf.arity {
        levitas_core::host::Arity::Exact(n) => n,
        levitas_core::host::Arity::Range(min, _) => min,
        levitas_core::host::Arity::Any => 0,
    };
    let missing: Vec<String> = (0..params.len())
        .filter(|&idx| idx < required && bound[idx].is_none())
        .map(|idx| format!("'{}'", params[idx]))
        .collect();
    if !missing.is_empty() {
        return Err(err_kind(line, "arity", format!("native function {qualified}() missing required argument(s): {}", missing.join(", "))));
    }
    let highest = bound.iter().rposition(|value| value.is_some()).map(|idx| idx + 1).unwrap_or(0);
    Ok((0..highest).map(|idx| bound[idx].clone().unwrap_or(Value::None)).collect())
}
