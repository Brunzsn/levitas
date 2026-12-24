//! Frame construction, pooling/recycling, register access, call-frame
//! setup, returns, and closure-capture assembly for the register VM.

use super::*;

struct CalleeFrameMeta {
    reg_size: usize,
    param_count: usize,
    try_count: usize,
    self_slot: Option<u16>,
    reads_self: bool,
    needs_bound: bool,
    required_until: u16,
}

fn unexpected_keyword_error(line: usize, display_name: &str, keyword: &str) -> RuntimeError {
    err_kind(
        line,
        "arity",
        format!("function '{}' got an unexpected keyword argument '{}'", display_name, keyword),
    )
}

fn multiple_values_error(line: usize, display_name: &str, keyword: &str) -> RuntimeError {
    err_kind(
        line,
        "arity",
        format!("function '{}' got multiple values for argument '{}'", display_name, keyword),
    )
}

fn missing_required_error(line: usize, display_name: &str, missing: &[String]) -> RuntimeError {
    err_kind(
        line,
        "arity",
        format!(
            "function '{}' missing required argument(s): {}",
            display_name,
            missing.join(", ")
        ),
    )
}

/// Positional argument storage for the OP_CALL and method-call fast
/// paths. Each small arity owns exactly-sized slots, so a
/// zero-, one-, two-, three-, or four-argument call initialises (and
/// drops) only the Values actually supplied instead of a fixed
/// four-slot array whose unused slots were written with Value::None
/// and dropped on every call. Arguments are evaluated in source
/// order into this storage before the slice reaches the callee;
/// past four arguments the pre-sized Vec fallback applies. The variants
/// mirror the sized-enum shape of SegViews.
pub(in crate::interpreter) enum SmallArgs {
    Empty,
    One(Value),
    Two([Value; 2]),
    Three([Value; 3]),
    Four([Value; 4]),
    Many(Vec<Value>),
}

impl SmallArgs {
    pub(in crate::interpreter) fn as_slice(&self) -> &[Value] {
        match self {
            SmallArgs::Empty => &[],
            SmallArgs::One(value) => std::slice::from_ref(value),
            SmallArgs::Two(values) => values,
            SmallArgs::Three(values) => values,
            SmallArgs::Four(values) => values,
            SmallArgs::Many(values) => values,
        }
    }
}

/// Evaluate one capture source against the defining frame, in proto
/// order. The slot value -- including the None uninitialized-capture
/// marker -- comes directly from the defining frame: ParentLocal reads
/// a defining-frame register, ParentCapture reads the defining frame's
/// own capture. get(...).cloned() on
/// the register/capture slot snapshots the Value handle (refcount
/// bump or scalar copy) and flatten() collapses a missing slot
/// and an uninitialized marker identically, so later mutation of
/// the source cannot affect the captured snapshot while Cell/List/
/// Map handles keep their shared/COW semantics unchanged.
pub(in crate::interpreter) fn eval_capture_source(frame: &Frame, source: &CaptureSource) -> Option<Value> {
    match source {
        CaptureSource::ParentLocal(slot) => frame.registers.get(*slot as usize).cloned().flatten(),
        CaptureSource::ParentCapture(idx) => frame.captures.get(*idx as usize).cloned().flatten(),
    }
}

/// Capture construction for OP_MAKE_CLOSURE: branch on the proto
/// capture-source count before evaluating anything, so the common
/// 0/1/2-capture closures never touch a [Option<Value>; 8] array, and
/// 2..=8 captures initialize only the exact slots used.
pub(in crate::interpreter) fn captures_from_sources(frame: &Frame, sources: &[CaptureSource]) -> Captures {
    match sources.len() {
        0 => Captures::Empty,
        1 => Captures::One(eval_capture_source(frame, &sources[0])),
        2 => captures_small::<2>(frame, sources),
        3 => captures_small::<3>(frame, sources),
        4 => captures_small::<4>(frame, sources),
        5 => captures_small::<5>(frame, sources),
        6 => captures_small::<6>(frame, sources),
        7 => captures_small::<7>(frame, sources),
        8 => captures_small::<8>(frame, sources),
        _ => captures_heap(frame, sources),
    }
}

pub(in crate::interpreter) fn captures_small<const N: usize>(frame: &Frame, sources: &[CaptureSource]) -> Captures {
    debug_assert_eq!(sources.len(), N);
    // Exact-size array: from_fn evaluates the sources in order and
    // initializes only the N used slots.
    let slots: [Option<Value>; N] = std::array::from_fn(|i| eval_capture_source(frame, &sources[i]));
    Captures::Many(Rc::from(&slots[..]))
}

pub(in crate::interpreter) fn captures_heap(frame: &Frame, sources: &[CaptureSource]) -> Captures {
    // >8 sources use the spill Vec with capacity max(source count, 16)
    // and finish.
    let mut captures: Vec<Option<Value>> = Vec::with_capacity(sources.len().max(16));
    for source in sources {
        captures.push(eval_capture_source(frame, source));
    }
    Captures::from(captures)
}

pub(in crate::interpreter) const VM_FRAME_POOL_MAX_FRAMES: usize = 512;
pub(in crate::interpreter) const VM_FRAME_POOL_MAX_REGISTER_SLOTS: usize = 8_192;
pub(in crate::interpreter) const VM_FRAME_POOL_MAX_RETAINED_BYTES: usize = 256 * 1024;

/// Error for reading an unset register. Local slots are directly addressable
/// operands in optimized bytecode, so an uninitialized local used as an
/// operand must still report the standard undefined-local error instead of
/// an internal register error.
#[cold]
pub(in crate::interpreter) fn unset_reg_error(proto: &Proto, reg: u32, line: usize) -> RuntimeError {
    let idx = reg as usize;
    if idx < proto.local_count as usize {
        uninitialized_error(
            line,
            proto.local_names.get(idx).map(|s| s.as_str()).unwrap_or("<local>"),
        )
    } else {
        err_kind(line, "value", "internal error: unset VM register")
    }
}

/// Parameter name -> index lookup for keyword binding at frame build.
///
/// Returns `None` (linear scan) when the worst-case scan work
/// `params * keywords` is at most 64 comparisons -- the common
/// zero/few-keyword case stays allocation-free. Above that, a
/// first-wins `HashMap` built once per frame build makes each keyword
/// lookup O(1), so binding is O(params + keywords) overall instead of
/// O(params * keywords). First-wins installation (`or_insert`) preserves
/// `position()` semantics if a parameter name were ever repeated.
/// Building the map performs no evaluation and cannot fail,
/// so building it before the keyword loop never changes which error
/// is reported first.
pub(in crate::interpreter) fn vm_kw_param_index<'a>(
    params: &'a [ParamMeta],
    keyword_count: usize,
) -> Option<HashMap<&'a str, usize>> {
    if keyword_count == 0 || params.len().saturating_mul(keyword_count) <= 64 {
        return None;
    }
    let mut index = HashMap::with_capacity(params.len());
    for (i, p) in params.iter().enumerate() {
        index.entry(p.name.as_str()).or_insert(i);
    }
    Some(index)
}

pub(in crate::interpreter) fn vm_param_position(
    params: &[ParamMeta],
    index: Option<&HashMap<&str, usize>>,
    keyword: &str,
) -> Option<usize> {
    match index {
        Some(index) => index.get(keyword).copied(),
        None => params.iter().position(|p| p.name == keyword),
    }
}

/// Retained Vec-buffer bytes of one pooled frame: the capacities that
/// stay allocated while the frame sits in the pool.
pub(in crate::interpreter) fn vm_frame_pool_retained_bytes(frame: &Frame) -> usize {
    frame
        .registers
        .capacity()
        .saturating_mul(std::mem::size_of::<Option<Value>>())
        .saturating_add(
            frame
                .loop_states
                .capacity()
                .saturating_mul(std::mem::size_of::<Option<LoopState>>()),
        )
        .saturating_add(frame.bound_params.capacity())
        .saturating_add(
            frame
                .try_states
                .capacity()
                .saturating_mul(std::mem::size_of::<TryState>()),
        )
}

impl Interpreter {
    pub(in crate::interpreter) fn vm_compile_unit(
        &mut self,
        stmts: &[Stmt],
        module_id: usize,
        repl_result: bool,
        dynamic: bool,
        flow_line_zero: bool,
    ) -> IResult<usize> {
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
        let base = self.vm_protos.len();
        let protos = compiler::compile_program(
            stmts,
            &ctx,
            RootOptions { flow_line_zero, repl_result },
            base,
        )?;
        self.vm_protos.extend(protos);
        Ok(base)
    }

    pub(in crate::interpreter) fn vm_recycle_frame(&mut self, mut frame: Frame) {
        // Admission first: Vec capacities (hence both pooled
        // budgets) are identical before and after clearing, so a
        // frame that will be dropped pays no register-clear writes.
        if self.vm_frame_pool.len() >= VM_FRAME_POOL_MAX_FRAMES {
            return;
        }
        let register_slots = frame.registers.capacity();
        let retained_bytes = vm_frame_pool_retained_bytes(&frame);
        if self.vm_frame_pool_register_slots + register_slots > VM_FRAME_POOL_MAX_REGISTER_SLOTS
            || self.vm_frame_pool_retained_bytes + retained_bytes > VM_FRAME_POOL_MAX_RETAINED_BYTES
        {
            return;
        }
        self.vm_frame_pool_register_slots += register_slots;
        self.vm_frame_pool_retained_bytes += retained_bytes;
        // Clear only slots holding a value; already-empty slots
        // need no 24-byte `None` rewrite.
        for slot in &mut frame.registers {
            if slot.is_some() {
                *slot = None;
            }
        }
        // Raw loop state holds no Values, so clearing is just
        // dropping the stale counters/kinds: a pooled frame must never
        // resurrect an earlier activation's loop state.
        for state in &mut frame.loop_states {
            *state = None;
        }
        frame.captures = self.empty_captures.clone();
        frame.bound_params.clear();
        frame.try_states.clear();
        frame.caught_error = None;
        frame.return_reg = None;
        frame.is_external_root = false;
        frame.call_line = 0;
        frame.ip = 0;
        frame.last_ip = 0;
        // Retain the cleared frame for reuse only within the pooled
        // budgets checked above: register slots and retained
        // bytes account for the Vec capacities that stay allocated
        // in the pool, and the frame-count ceiling bounds the pooled
        // Frame structs. A frame that alone exceeds a budget (e.g. a
        // huge register window) was dropped by the early returns; its
        // buffers are freed with it.
        self.vm_frame_pool.push(frame);
    }

    /// Take a frame out of the pool (or build a fresh one), settling
    /// the pool budget counters for the popped buffers so retained
    /// accounting only ever covers frames actually in the pool.
    #[inline]
    pub(in crate::interpreter) fn vm_take_pooled_frame_from(
        pool: &mut Vec<Frame>,
        pool_register_slots: &mut usize,
        pool_retained_bytes: &mut usize,
        empty_captures: &Captures,
    ) -> Frame {
        match pool.pop() {
            Some(f) => {
                // The frame leaves the pool; its retained buffers are
                // now the active frame's working storage, so they no
                // longer count against the retention budgets.
                *pool_register_slots -= f.registers.capacity();
                *pool_retained_bytes -= vm_frame_pool_retained_bytes(&f);
                f
            }
            None => Frame {
                proto_id: 0,
                module_id: 0,
                ip: 0,
                last_ip: 0,
                registers: Vec::new(),
                loop_states: Vec::new(),
                captures: empty_captures.clone(),
                bound_params: Vec::new(),
                try_states: Vec::new(),
                caught_error: None,
                return_reg: None,
                call_line: 0,
                is_external_root: false,
            },
        }
    }

    pub(in crate::interpreter) fn vm_take_pooled_frame(&mut self) -> Frame {
        Self::vm_take_pooled_frame_from(
            &mut self.vm_frame_pool,
            &mut self.vm_frame_pool_register_slots,
            &mut self.vm_frame_pool_retained_bytes,
            &self.empty_captures,
        )
    }

    /// Initialize a taken frame in place for its next activation.
    /// Shared by the by-value and already-pushed allocation paths so
    /// both establish identical clean windows.
    #[inline]
    pub(in crate::interpreter) fn vm_prepare_frame(
        frame: &mut Frame,
        proto_id: usize,
        module_id: usize,
        reg_size: usize,
        bound_len: usize,
        bound_fill: bool,
        try_count: usize,
        captures: Captures,
        return_reg: Option<u16>,
        call_line: usize,
        external: bool,
    ) {
        frame.proto_id = proto_id;
        frame.module_id = module_id;
        frame.ip = 0;
        frame.last_ip = 0;
        // Pooled frames arrive from vm_recycle_frame with every slot
        // already cleared; fresh frames start with an empty register
        // vector, so one resize establishes the clean register window.
        // Recycled frames also arrive with loop_states already cleared,
        // so a second loop-state scan here would just repeat that work.
        frame.registers.resize(reg_size, None);
        frame.captures = captures;
        frame.bound_params.clear();
        frame.bound_params.resize(bound_len, bound_fill);
        frame.try_states.clear();
        frame.try_states.resize_with(try_count, TryState::default);
        frame.caught_error = None;
        frame.return_reg = return_reg;
        frame.call_line = call_line;
        frame.is_external_root = external;
    }

    pub(in crate::interpreter) fn vm_alloc_frame(
        &mut self,
        proto_id: usize,
        module_id: usize,
        reg_size: usize,
        bound_len: usize,
        try_count: usize,
        captures: Captures,
        return_reg: Option<u16>,
        call_line: usize,
        external: bool,
    ) -> Frame {
        let mut frame = self.vm_take_pooled_frame();
        Self::vm_prepare_frame(
            &mut frame, proto_id, module_id, reg_size, bound_len, false, try_count, captures,
            return_reg, call_line, external,
        );
        frame
    }

    /// Allocate a frame directly in its `vm_frames` slot:
    /// initialization and caller fill then write the pushed slot in
    /// place instead of filling a local that is pushed afterwards.
    pub(in crate::interpreter) fn vm_alloc_frame_pushed(
        &mut self,
        proto_id: usize,
        module_id: usize,
        reg_size: usize,
        bound_len: usize,
        bound_fill: bool,
        try_count: usize,
        captures: Captures,
        return_reg: Option<u16>,
        call_line: usize,
        external: bool,
    ) {
        let mut frame = self.vm_take_pooled_frame();
        Self::vm_prepare_frame(
            &mut frame, proto_id, module_id, reg_size, bound_len, bound_fill, try_count, captures,
            return_reg, call_line, external,
        );
        self.vm_frames.push(frame);
    }

    pub(in crate::interpreter) fn vm_root_frame(&mut self, proto_id: usize, module_id: usize) -> Frame {
        let (size, try_count) = {
            let proto = &self.vm_protos[proto_id];
            (
                (proto.max_registers.max(proto.local_count).max(1)) as usize,
                proto.try_count as usize,
            )
        };
        self.vm_alloc_frame(
            proto_id,
            module_id,
            size,
            0,
            try_count,
            self.empty_captures.clone(),
            None,
            0,
            false,
        )
    }

    pub(in crate::interpreter) fn call_vm_function_with_args(
        &mut self,
        f: Rc<VmFunctionVal>,
        positional: &[Value],
        keywords: &[(String, Value)],
        line: usize,
    ) -> IResult<Value> {
        if f.interpreter_id != 0 && f.interpreter_id != self.id {
            return Err(err_kind(line, "host", "cannot call function from a different interpreter"));
        }
        let is_async = self.vm_protos.get(f.proto_id).map(|p| p.is_async).unwrap_or(false);
        if is_async {
            // Lazy call (SPEC 6.7): binding checks 1-3 ran while building
            // the frame; defaults and body run only when the task starts.
            let frame = self.vm_build_callee_frame(&f, positional, keywords, line, None, true)?;
            return Ok(self.vm_make_task(TaskKind::VmFrame(frame), false));
        }
        // Synchronous VM-function call boundary safepoint (SPEC 6.7):
        // a pending unmasked request is delivered here, before the
        // callee frame executes. Async calls above are lazy creation,
        // not a boundary. (`OP_CALL` checks the same boundary inline
        // for its fast path.)
        if self.safepoint_checks_active {
            self.vm_check_safepoint(line)?;
        }
        let frame = self.vm_build_callee_frame(&f, positional, keywords, line, None, true)?;
        if self.current_task.is_none() && !self.driving {
            // External synchronous entry (embedding call_function or a
            // host callback invoked outside any task): run the function
            // as its own task scope so spawns attach to it and its owned
            // children drain before the call returns (SPEC 6.7).
            let handle = self.vm_make_task(TaskKind::VmFrame(frame), true);
            let key = Self::vm_task_key_of(&handle);
            self.vm_enqueue_task(key);
            return self.vm_drive_scheduler(key);
        }
        let base = self.vm_frames.len();
        self.vm_frames.push(frame);
        self.vm_run_until(base)
    }

    pub(in crate::interpreter) fn vm_build_callee_frame(
        &mut self,
        f: &Rc<VmFunctionVal>,
        positional: &[Value],
        keywords: &[(String, Value)],
        line: usize,
        return_reg: Option<u16>,
        external: bool,
    ) -> IResult<Frame> {
        // Take one `Rc<Proto>` handle for the arity precheck, frame
        // allocation, and fill so the callee proto is looked up once.
        let proto = self
            .vm_protos
            .get(f.proto_id)
            .cloned()
            .ok_or_else(|| err_kind(line, "host", "function bytecode is no longer available"))?;
        let callee = Self::callee_frame_meta(
            &proto,
            f.name.as_deref().unwrap_or("<function>"),
            positional.len(),
            line,
        )?;
        // Bound storage exists only when the default prologue can
        // read it or keywords need duplicate tracking.
        let bound_sized = callee.needs_bound || !keywords.is_empty();
        let bound_len = if bound_sized { callee.param_count } else { 0 };
        let mut frame = self.vm_alloc_frame(
            f.proto_id,
            f.module_id,
            callee.reg_size,
            bound_len,
            callee.try_count,
            f.captures.clone(),
            return_reg,
            line,
            external,
        );
        match self.vm_fill_external_frame(
            &mut frame,
            f,
            &proto,
            positional,
            keywords,
            line,
            callee.self_slot,
            callee.reads_self,
            bound_sized,
            callee.required_until,
        ) {
            Ok(()) => Ok(frame),
            // Recycle instead of dropping so a rejected call keeps
            // its buffers pooled for the next activation.
            Err(e) => {
                self.vm_recycle_frame(frame);
                Err(e)
            }
        }
    }

    /// Fill a freshly allocated external-entry frame. Error
    /// kinds/messages/lines and check order are exact; the all-supplied
    /// fast path skips the bound-parameter writes and the
    /// missing-parameter scan using precomputed proto metadata.
    pub(in crate::interpreter) fn vm_fill_external_frame(
        &self,
        frame: &mut Frame,
        f: &Rc<VmFunctionVal>,
        proto: &Proto,
        positional: &[Value],
        keywords: &[(String, Value)],
        line: usize,
        self_slot: Option<u16>,
        reads_self: bool,
        bound_sized: bool,
        required_until: u16,
    ) -> IResult<()> {
        let display_name = || f.name.as_deref().unwrap_or("<function>");
        if reads_self {
            if let Some(slot) = self_slot {
                frame.registers[slot as usize] = Some(Value::VmFunction(f.clone()));
            }
        }
        for (i, arg) in positional.iter().enumerate() {
            let pm = &proto.params[i];
            frame.registers[pm.slot as usize] = Some(arg.clone());
            if bound_sized {
                frame.bound_params[i] = true;
            }
        }
        let param_index = vm_kw_param_index(&proto.params, keywords.len());
        for (keyword, value) in keywords {
            let Some(idx) = vm_param_position(&proto.params, param_index.as_ref(), &keyword) else {
                return Err(unexpected_keyword_error(line, display_name(), keyword));
            };
            if frame.bound_params[idx] {
                return Err(multiple_values_error(line, display_name(), keyword));
            }
            frame.registers[proto.params[idx].slot as usize] = Some(value.clone());
            frame.bound_params[idx] = true;
        }
        let supplied = positional.len() + keywords.len();
        let covered = supplied == proto.params.len()
            || (keywords.is_empty() && positional.len() >= required_until as usize);
        if !covered {
            let mut missing: Vec<String> = Vec::new();
            for (i, p) in proto.params.iter().enumerate() {
                let bound = if bound_sized { frame.bound_params[i] } else { i < positional.len() };
                if !p.has_default && !bound {
                    missing.push(format!("'{}'", p.name));
                }
            }
            if !missing.is_empty() {
                return Err(missing_required_error(line, display_name(), &missing));
            }
        }
        Ok(())
    }

    /// Resolve the proto-derived call scalars and run the positional arity
    /// precheck for one callee frame build.
    fn callee_frame_meta(
        proto: &Proto,
        display_name: &str,
        positional_count: usize,
        line: usize,
    ) -> IResult<CalleeFrameMeta> {
        if positional_count > proto.params.len() {
            return Err(err_kind(
                line,
                "arity",
                format!(
                    "function '{}' expects at most {} argument(s), got {}",
                    display_name,
                    proto.params.len(),
                    positional_count
                ),
            ));
        }
        Ok(CalleeFrameMeta {
            reg_size: (proto.max_registers.max(proto.local_count).max(1)) as usize,
            param_count: proto.params.len(),
            try_count: proto.try_count as usize,
            self_slot: proto.self_slot,
            reads_self: proto.reads_self,
            needs_bound: proto.needs_bound_params,
            required_until: proto.required_until,
        })
    }

    /// Build a callee frame from call-site metadata and return it
    /// by value (async lazy calls and other task-bound entries).
    /// The synchronous `OP_CALL` path uses the pushed variant
    /// directly so the frame is filled in its `vm_frames` slot.
    pub(in crate::interpreter) fn vm_build_callee_frame_from_meta(
        &mut self,
        f: &Rc<VmFunctionVal>,
        caller_fi: usize,
        caller_proto: &Proto,
        meta: &CallMeta,
        line: usize,
        return_reg: Option<u16>,
        external: bool,
    ) -> IResult<Frame> {
        self.vm_push_callee_frame_from_meta(f, caller_fi, caller_proto, meta, line, return_reg, external)?;
        Ok(self.vm_frames.pop().expect("just-pushed callee frame"))
    }

    /// Push and fill a callee frame in place. On any fill
    /// error the partially built frame is popped and recycled, so
    /// the caller's stack is restored to its pre-call state and the
    /// error (kind/message/line and check order) is unchanged.
    pub(in crate::interpreter) fn vm_push_callee_frame_from_meta(
        &mut self,
        f: &Rc<VmFunctionVal>,
        caller_fi: usize,
        caller_proto: &Proto,
        meta: &CallMeta,
        line: usize,
        return_reg: Option<u16>,
        external: bool,
    ) -> IResult<()> {
        let positional_count = meta.positional_count as usize;
        // One `Rc<Proto>` handle serves the arity precheck, frame
        // allocation, and fill without re-reading the proto table.
        let proto = self
            .vm_protos
            .get(f.proto_id)
            .cloned()
            .ok_or_else(|| err_kind(line, "host", "function bytecode is no longer available"))?;
        let callee = Self::callee_frame_meta(
            &proto,
            f.name.as_deref().unwrap_or("<function>"),
            positional_count,
            line,
        )?;
        // Bound storage exists only when the default prologue can
        // read it or keywords need duplicate tracking. When
        // every parameter is supplied positionally the default
        // prologue still needs all-true entries, established with
        // one fill at allocation instead of per-argument writes.
        let bound_sized = callee.needs_bound || !meta.keywords.is_empty();
        let bound_len = if bound_sized { callee.param_count } else { 0 };
        let bound_fill = callee.needs_bound && meta.keywords.is_empty() && positional_count == callee.param_count;
        let frame_i = self.vm_frames.len();
        self.vm_alloc_frame_pushed(
            f.proto_id,
            f.module_id,
            callee.reg_size,
            bound_len,
            bound_fill,
            callee.try_count,
            f.captures.clone(),
            return_reg,
            line,
            external,
        );
        match self.vm_fill_pushed_frame_from_meta(
            f, &proto, frame_i, caller_fi, caller_proto, meta, line, callee.self_slot,
            callee.reads_self, bound_sized, bound_fill, callee.required_until,
        ) {
            Ok(()) => Ok(()),
            Err(e) => {
                let frame = self.vm_frames.pop().expect("just-pushed callee frame");
                debug_assert_eq!(self.vm_frames.len(), frame_i);
                self.vm_recycle_frame(frame);
                Err(e)
            }
        }
    }

    /// Fill the just-pushed frame at `frame_i` from caller argument
    /// sources. The callee proto is borrowed from the
    /// disjoint `vm_protos` field while caller registers are read
    /// and the pushed frame is written through `vm_frames` indexing;
    /// check order and errors are exact (per keyword: argument read,
    /// unexpected-name, then multiple-values).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::interpreter) fn vm_fill_pushed_frame_from_meta(
        &mut self,
        f: &Rc<VmFunctionVal>,
        proto: &Proto,
        frame_i: usize,
        caller_fi: usize,
        caller_proto: &Proto,
        meta: &CallMeta,
        line: usize,
        self_slot: Option<u16>,
        reads_self: bool,
        bound_sized: bool,
        bound_fill: bool,
        required_until: u16,
    ) -> IResult<()> {
        let display_name = || f.name.as_deref().unwrap_or("<function>");
        let positional_count = meta.positional_count as usize;
        if reads_self {
            if let Some(slot) = self_slot {
                self.vm_frames[frame_i].registers[slot as usize] = Some(Value::VmFunction(f.clone()));
            }
        }
        for i in 0..positional_count {
            let arg = self.vm_arg_value(caller_fi, caller_proto, &meta.args[i], line)?;
            let slot = proto.params[i].slot as usize;
            self.vm_frames[frame_i].registers[slot] = Some(arg);
            if bound_sized && !bound_fill {
                self.vm_frames[frame_i].bound_params[i] = true;
            }
        }
        let param_index = vm_kw_param_index(&proto.params, meta.keywords.len());
        for (pos, keyword) in &meta.keywords {
            let value = self.vm_arg_value(caller_fi, caller_proto, &meta.args[*pos as usize], line)?;
            let Some(idx) = vm_param_position(&proto.params, param_index.as_ref(), keyword) else {
                return Err(unexpected_keyword_error(line, display_name(), keyword));
            };
            if self.vm_frames[frame_i].bound_params[idx] {
                return Err(multiple_values_error(line, display_name(), keyword));
            }
            let slot = proto.params[idx].slot as usize;
            self.vm_frames[frame_i].registers[slot] = Some(value);
            self.vm_frames[frame_i].bound_params[idx] = true;
        }
        let supplied = positional_count + meta.keywords.len();
        let covered = supplied == proto.params.len()
            || (meta.keywords.is_empty() && positional_count >= required_until as usize);
        if !covered {
            let mut missing: Vec<String> = Vec::new();
            for (i, p) in proto.params.iter().enumerate() {
                let bound = if bound_sized {
                    self.vm_frames[frame_i].bound_params[i]
                } else {
                    i < positional_count
                };
                if !p.has_default && !bound {
                    missing.push(format!("'{}'", p.name));
                }
            }
            if !missing.is_empty() {
                return Err(missing_required_error(line, display_name(), &missing));
            }
        }
        Ok(())
    }

    /// Fast synchronous user-function call path for OP_CALL / OP_CALL_STATIC.
    /// Validates the callee, arity/keyword binding, defaults coverage, and
    /// argument sources before taking a pooled frame, then fills a local
    /// frame directly from borrowed operands and pushes it in place. Returns
    /// false without mutating interpreter state for any unsupported or
    /// erroring shape so the slow arm preserves exact diagnostics, ordering,
    /// async laziness, and cancellation-safepoint behavior.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::interpreter) fn vm_try_push_sync_call(
        &mut self,
        op: u8,
        caller_fi: usize,
        caller_proto: &Proto,
        a: usize,
        b: usize,
        c: usize,
        start_ip: usize,
        next_ip: usize,
    ) -> bool {
        if self.safepoint_checks_active {
            return false;
        }
        let (dest, meta, static_callee) = if op == OP_CALL {
            let Some(meta) = caller_proto.calls.get(c) else {
                return false;
            };
            (b as u16, meta, false)
        } else if op == OP_CALL_STATIC {
            let Some(meta) = caller_proto.calls.get(b) else {
                return false;
            };
            (a as u16, meta, true)
        } else {
            return false;
        };
        let line = caller_proto.line_for(start_ip);

        let frame = {
            let caller = &self.vm_frames[caller_fi];
            let Some(env) = self.loader.modules.get(caller.module_id) else {
                return false;
            };
            let callee_value = if static_callee {
                match meta.callee.as_ref() {
                    Some(StaticCallee::Local(slot)) => {
                        caller.registers.get(*slot as usize).and_then(|s| s.as_ref())
                    }
                    Some(StaticCallee::Global(slot)) => {
                        env.global_slots.get(*slot as usize).and_then(|s| s.as_ref())
                    }
                    Some(StaticCallee::ImportSlot { slot: Some(slot), name }) => {
                        env.import_get_slot_named(*slot, name)
                    }
                    _ => return false,
                }
            } else {
                caller.registers.get(a).and_then(|s| s.as_ref())
            };
            let Some(callee_value) = callee_value else {
                return false;
            };
            let Value::VmFunction(f) = callee_value else {
                return false;
            };
            if f.interpreter_id != 0 && f.interpreter_id != self.id {
                return false;
            }
            let Some(proto) = self.vm_protos.get(f.proto_id) else {
                return false;
            };
            if proto.is_async {
                return false;
            }
            let params = &proto.params;
            let positional_count = meta.positional_count as usize;
            let keywords = &meta.keywords;
            if positional_count > params.len()
                || meta.args.len() != positional_count + keywords.len()
            {
                return false;
            }
            let supplied = meta.args.len();
            let covered = supplied == params.len()
                || (keywords.is_empty() && positional_count >= proto.required_until as usize);
            if !keywords.is_empty() || !covered {
                if params.len() > 64 || positional_count > 64 {
                    return false;
                }
                if keywords.is_empty() {
                    // Positional count below required_until always leaves a
                    // required parameter unbound; delegate for the exact
                    // missing-argument list.
                    return false;
                }
                let mut bound_mask = if positional_count == 64 {
                    u64::MAX
                } else {
                    (1u64 << positional_count) - 1
                };
                for (arg_pos, keyword) in keywords {
                    if *arg_pos as usize >= meta.args.len() {
                        return false;
                    }
                    let Some(idx) = params.iter().position(|p| p.name == *keyword) else {
                        return false;
                    };
                    let bit = 1u64 << idx;
                    if bound_mask & bit != 0 {
                        return false;
                    }
                    bound_mask |= bit;
                }
                if !covered {
                    for (i, p) in params.iter().enumerate() {
                        if !p.has_default && bound_mask & (1u64 << i) == 0 {
                            return false;
                        }
                    }
                }
            }
            let imports = FastImports {
                slots: &env.import_slots,
                names: &env.import_slot_names,
            };
            let Some(args) = fast_arg_refs(
                &caller.registers,
                &caller.captures,
                &env.global_slots,
                caller_proto,
                imports,
                &meta.args,
            ) else {
                return false;
            };
            let reg_size = (proto.max_registers.max(proto.local_count).max(1)) as usize;
            let param_count = params.len();
            let try_count = proto.try_count as usize;
            let self_slot = proto.self_slot;
            let reads_self = proto.reads_self;
            let needs_bound = proto.needs_bound_params;
            let bound_sized = needs_bound || !keywords.is_empty();
            let bound_len = if bound_sized { param_count } else { 0 };
            let bound_fill =
                needs_bound && keywords.is_empty() && positional_count == param_count;
            let captures = f.captures.clone();
            let self_fn = if reads_self && self_slot.is_some() {
                Some(Rc::clone(f))
            } else {
                None
            };
            let callee_proto_id = f.proto_id;
            let callee_module_id = f.module_id;
            let mut frame = Self::vm_take_pooled_frame_from(
                &mut self.vm_frame_pool,
                &mut self.vm_frame_pool_register_slots,
                &mut self.vm_frame_pool_retained_bytes,
                &self.empty_captures,
            );
            Self::vm_prepare_frame(
                &mut frame,
                callee_proto_id,
                callee_module_id,
                reg_size,
                bound_len,
                bound_fill,
                try_count,
                captures,
                Some(dest),
                line,
                false,
            );
            if let (true, Some(slot)) = (reads_self, self_slot) {
                frame.registers[slot as usize] =
                    Some(Value::VmFunction(self_fn.expect("self clone prepared above")));
            }
            let arg_slice = args.as_slice();
            for i in 0..positional_count {
                let value = Value::clone(arg_slice[i]);
                let slot = proto.params[i].slot as usize;
                frame.registers[slot] = Some(value);
                if bound_sized && !bound_fill {
                    frame.bound_params[i] = true;
                }
            }
            for (arg_pos, keyword) in keywords {
                let idx = proto
                    .params
                    .iter()
                    .position(|p| p.name == *keyword)
                    .expect("validated keyword binding");
                let value = Value::clone(arg_slice[*arg_pos as usize]);
                let slot = proto.params[idx].slot as usize;
                frame.registers[slot] = Some(value);
                frame.bound_params[idx] = true;
            }
            frame
        };
        self.vm_frames.push(frame);
        let caller = &mut self.vm_frames[caller_fi];
        caller.last_ip = start_ip;
        caller.ip = next_ip;
        true
    }

    #[inline(always)]
    pub(in crate::interpreter) fn reg_get(&self, fi: usize, idx: u32) -> IResult<Value> {
        self.vm_frames[fi]
            .registers
            .get(idx as usize)
            .and_then(|v| v.clone())
            .ok_or_else(|| err_kind(0, "value", "internal error: read of unset VM register"))
    }

    /// Borrowed read with the same unset-register error as
    /// `reg_get` (line 0 internal message), for operands used only by
    /// reference (pattern heads, scrutinees).
    #[inline(always)]
    pub(in crate::interpreter) fn reg_ref(&self, fi: usize, idx: u32) -> IResult<&Value> {
        self.vm_frames[fi]
            .registers
            .get(idx as usize)
            .and_then(|v| v.as_ref())
            .ok_or_else(|| err_kind(0, "value", "internal error: read of unset VM register"))
    }

    /// Move a register value out without cloning so a mutating binding
    /// pass can borrow the already-taken scrutinee; identical unset
    /// error to `reg_get`.
    #[inline]
    pub(in crate::interpreter) fn reg_take(&mut self, fi: usize, idx: u32) -> IResult<Value> {
        self.vm_frames[fi]
            .registers
            .get_mut(idx as usize)
            .and_then(|slot| slot.take())
            .ok_or_else(|| err_kind(0, "value", "internal error: read of unset VM register"))
    }

    /// Move a direct-local register value out without cloning; identical
    /// unset error line/kind to `reg_get_named`.
    #[inline]
    pub(in crate::interpreter) fn reg_take_named(
        &mut self,
        fi: usize,
        proto: &Proto,
        idx: u32,
        line: usize,
    ) -> IResult<Value> {
        self.vm_frames[fi]
            .registers
            .get_mut(idx as usize)
            .and_then(|slot| slot.take())
            .ok_or_else(|| unset_reg_error(proto, idx, line))
    }

    /// Restore a value moved out by `reg_take`/`reg_take_named` unless
    /// a binding wrote that slot in the meantime (keeping the binding's
    /// value matches the previous clone-then-bind semantics).
    #[inline]
    pub(in crate::interpreter) fn reg_restore_if_unset(
        &mut self,
        fi: usize,
        idx: u32,
        value: Value,
    ) {
        if let Some(slot) = self.vm_frames[fi].registers.get_mut(idx as usize) {
            if slot.is_none() {
                *slot = Some(value);
            }
        }
    }

    /// Checked register read for operands that may be direct local slots.
    #[inline]
    pub(in crate::interpreter) fn reg_get_named(&self, fi: usize, proto: &Proto, idx: u32, line: usize) -> IResult<Value> {
        self.vm_frames[fi]
            .registers
            .get(idx as usize)
            .and_then(|v| v.clone())
            .ok_or_else(|| unset_reg_error(proto, idx, line))
    }

    /// Checked register borrow for operands consumed by reference:
    /// identical unset-register error to [`Self::reg_get_named`]
    /// but hands out `&Value` so callers (OP_SLICE, OP_FORMAT) never
    /// clone the register value.
    #[inline]
    pub(in crate::interpreter) fn reg_ref_named<'a>(
        &'a self,
        fi: usize,
        proto: &Proto,
        idx: u32,
        line: usize,
    ) -> IResult<&'a Value> {
        self.vm_frames[fi]
            .registers
            .get(idx as usize)
            .and_then(|v| v.as_ref())
            .ok_or_else(|| unset_reg_error(proto, idx, line))
    }

    #[inline(always)]
    pub(in crate::interpreter) fn reg_set(&mut self, fi: usize, idx: u32, value: Value) {
        let slot = idx as usize;
        if slot >= self.vm_frames[fi].registers.len() {
            self.vm_frames[fi].registers.resize(slot + 1, None);
        }
        self.vm_frames[fi].registers[slot] = Some(value);
    }

    #[inline]
    pub(in crate::interpreter) fn vm_return_frame(&mut self, value: Value) -> IResult<Step> {
        let frame = self.vm_frames.pop().expect("active frame");
        let return_reg = frame.return_reg;
        self.vm_recycle_frame(frame);
        if let Some(dest) = return_reg {
            if let Some(parent) = self.vm_frames.last_mut() {
                let slot = dest as usize;
                if slot >= parent.registers.len() {
                    parent.registers.resize(slot + 1, None);
                }
                parent.registers[slot] = Some(value);
            }
            Ok(Step::Continue)
        } else {
            Ok(Step::Finished(value))
        }
    }

    pub(in crate::interpreter) fn vm_flow_error(&mut self, flow: VmFlow, exit_line: usize, proto: &Proto) -> RuntimeError {
        let frame = self.vm_frames.pop().expect("active frame");
        let msg = match flow {
            VmFlow::Break => "'break' outside a loop",
            VmFlow::Continue => "'continue' outside a loop",
            VmFlow::Return => "'return' outside a function",
        };
        let line = if frame.return_reg.is_some() || frame.is_external_root {
            frame.call_line
        } else if proto.flow_line_zero {
            0
        } else {
            exit_line
        };
        self.vm_recycle_frame(frame);
        err_kind(line, "value", msg)
    }
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Completion {
    Normal,
    Return,
    Break,
    Continue,
    Error,
}

#[derive(Debug, Clone)]
pub struct TryState {
    pub completion: Completion,
    pub value: Option<Value>,
    pub error: Option<RuntimeError>,
    pub line: usize,
    /// True only for a `continue` lexically inside a `finally` body
    /// crossing an outer `finally` (SPEC 6.7): such a continue
    /// overrides pending cancellation, so the final finally dispatch
    /// must not safepoint it (unlike a try/catch-body continue, which
    /// resumes at the loop header as a loop back-edge safepoint).
    pub from_finally: bool,
}

impl Default for TryState {
    fn default() -> Self {
        TryState {
            completion: Completion::Normal,
            value: None,
            error: None,
            line: 0,
            from_finally: false,
        }
    }
}

/// Iterator container kind cached at FOR_PREPARE: the
/// FOR_NEXT step matches on this tag instead of re-checking the
/// host descriptor and re-matching the container Value variant on
/// every iteration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopIterKind {
    List,
    Map,
    Bytes,
    Str,
    Host,
}

/// Raw loop state for one active for loop, kept as plain
/// integers instead of round-tripping through Value::Number
/// registers every iteration. Indexed by the loop's 4-register block
/// base in Frame::loop_states: simultaneously active loops (nesting)
/// hold disjoint register blocks, and re-entering a loop re-prepares
/// (overwrites) its slot, so the base is a stable key for the loop's
/// whole activation. The iterated snapshot (or host iterator) itself
/// stays in its register (base + 1, or base for host iterators),
/// so collector roots scanned from frame registers are unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopState {
    Range {
        cur: i64,
        step: i64,
        remaining: usize,
    },
    Iter {
        kind: LoopIterKind,
        idx: usize,
    },
    /// Counted enumerate iteration over the snapshot in base+1. `pos`
    /// is the snapshot position (a byte offset for strings, element
    /// index otherwise), while `index` is the 0-based enumerate index
    /// yielded with each value.
    Enumerate {
        kind: LoopIterKind,
        pos: usize,
        index: usize,
    },
}


pub struct Frame {
    pub proto_id: usize,
    pub module_id: usize,
    pub ip: usize,
    pub last_ip: usize,
    pub registers: Vec<Option<Value>>,
    /// Raw per-loop working state, indexed by loop register
    /// base; see LoopState. Entries are cleared when the frame is
    /// recycled into the pool and overwritten by every loop prepare.
    pub loop_states: Vec<Option<LoopState>>,
    /// Capture slots of the callee closure, inline for zero/one
    /// captures: cloning the closure metadata for a call
    /// never allocates a captures slice per call.
    pub captures: Captures,
    pub bound_params: Vec<bool>,
    pub try_states: Vec<TryState>,
    pub caught_error: Option<Value>,
    pub return_reg: Option<u16>,
    pub call_line: usize,
    pub is_external_root: bool,
}
