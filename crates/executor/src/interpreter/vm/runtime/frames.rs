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

/// Spill collector for OP_MAKE_CLOSURE cell host-compat appends.
///
/// Ordinary closure creation never builds this collector: the lean
/// builders below branch on the proto capture-source count first
/// (0 sources -> Captures::Empty with no scan, 1 -> One, 2..=8 -> an
/// exact-size stack array initializing only the slots actually
/// captured, >8 -> a pre-sized Vec), so the 8-slot stack array (192
/// bytes of None initialization) is never zeroed for an ordinary
/// closure. This collector is seeded lazily -- only when a Cell
/// capture actually requires appending a host local (see
/// captures_from_sources) -- and then finishes zero/one inline,
/// 2..=8 as one Rc<[Option<Value>]> box built from the stack array,
/// and past 8 total by spilling once into a Vec pre-sized from the
/// source count (capacity_hint) through Vec -> Rc::from. Seeding and
/// the spill move handles with mem::take (no Value clones), and the
/// fixed array needs no unsafe: both crates forbid unsafe_code, and
/// drops stay correct on every path because capture evaluation is
/// infallible register/capture reads.
pub(in crate::interpreter) struct CaptureCollector {
    small: [Option<Value>; 8],
    len: usize,
    capacity_hint: usize,
    large: Option<Vec<Option<Value>>>,
}

impl CaptureCollector {
    fn with_capacity_hint(hint: usize) -> Self {
        CaptureCollector {
            small: [None, None, None, None, None, None, None, None],
            len: 0,
            capacity_hint: hint,
            large: None,
        }
    }

    fn push(&mut self, value: Option<Value>) {
        if let Some(captures) = &mut self.large {
            captures.push(value);
            return;
        }
        if self.len < self.small.len() {
            self.small[self.len] = value;
            self.len += 1;
            return;
        }
        // Spill: move the stack slots into a Vec sized for the known
        // capture count (host-compat appends past the hint may still
        // grow it -- the documented rare fallback).
        let mut captures = Vec::with_capacity(self.capacity_hint.max(16));
        for slot in self.small.iter_mut() {
            captures.push(std::mem::take(slot));
        }
        captures.push(value);
        self.large = Some(captures);
    }

    fn as_slice(&self) -> &[Option<Value>] {
        match &self.large {
            Some(captures) => captures,
            None => &self.small[..self.len],
        }
    }

    fn into_captures(mut self) -> Captures {
        match self.large.take() {
            // Spilled Vecs hold at least 9 entries, never empty;
            // Many converts the spill Vec into Rc via Rc::from.
            Some(captures) => Captures::Many(Rc::from(captures)),
            None => match self.len {
                0 => Captures::Empty,
                // mem::take moves the single slot out (no Value
                // clone); the emptied stack slot drops as None.
                1 => Captures::One(std::mem::take(&mut self.small[0])),
                _ => Captures::Many(Rc::from(&self.small[..self.len])),
            },
        }
    }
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

/// Whether slots already holds this exact host allocation (the
/// unchanged host-compat dedup: Rc identity, None markers skipped).
pub(in crate::interpreter) fn slice_contains_host(slots: &[Option<Value>], host: &Rc<HostValue>) -> bool {
    slots.iter().flatten().any(|v| matches!(v, Value::Host(x) if Rc::ptr_eq(x, host)))
}

/// Host values held in defining-frame locals 0..local_count, in
/// ascending slot order. Each candidate is the register's Rc clone;
/// the clone is dropped if unused because the slot was already
/// captured.
pub(in crate::interpreter) fn host_local_candidates(frame: &Frame, local_count: usize) -> impl Iterator<Item = Rc<HostValue>> + '_ {
    (0..local_count).filter_map(move |slot| match frame.registers.get(slot).and_then(|v| v.as_ref()) {
        Some(Value::Host(h)) => Some(h.clone()),
        _ => None,
    })
}

/// Lean capture construction for OP_MAKE_CLOSURE: branch on
/// the proto capture-source count before evaluating anything, so
/// the common 0/1/2-capture closures never touch a [Option<Value>; 8]
/// array, and 2..=8 captures initialize only the exact slots used.
///
/// Cell host-compat (unchanged semantics): when a captured value is
/// a Cell, keep host locals of the defining frame alive inside the
/// closure's capture snapshot until the cycle is collected
/// (by-value capture of the defining frame has this effect).
/// Appended after the proto captures, in ascending slot order,
/// skipping hosts already captured. Empty captures skip the scan
/// entirely (no captured Cell can be present); the collector is
/// seeded lazily only on the first real append, preserving the
/// exact allocation counts on every path (inline One/Empty,
/// one Rc captures box for 2..=8 total, Vec+Rc-copy spill past 8).
pub(in crate::interpreter) fn captures_from_sources(frame: &Frame, sources: &[CaptureSource], local_count: usize) -> Captures {
    match sources.len() {
        0 => Captures::Empty,
        1 => captures_one_source(frame, &sources[0], local_count),
        2 => captures_small::<2>(frame, sources, local_count),
        3 => captures_small::<3>(frame, sources, local_count),
        4 => captures_small::<4>(frame, sources, local_count),
        5 => captures_small::<5>(frame, sources, local_count),
        6 => captures_small::<6>(frame, sources, local_count),
        7 => captures_small::<7>(frame, sources, local_count),
        8 => captures_small::<8>(frame, sources, local_count),
        _ => captures_heap(frame, sources, local_count),
    }
}

pub(in crate::interpreter) fn captures_one_source(frame: &Frame, source: &CaptureSource, local_count: usize) -> Captures {
    let mut slot = eval_capture_source(frame, source);
    if !matches!(&slot, Some(Value::Cell(_))) {
        return Captures::One(slot);
    }
    // Cell capture: append distinct host locals, seeding the spill
    // collector only if one is actually appended.
    let mut collector: Option<CaptureCollector> = None;
    for host in host_local_candidates(frame, local_count) {
        let already = match &collector {
            Some(c) => slice_contains_host(c.as_slice(), &host),
            None => matches!(&slot, Some(Value::Host(x)) if Rc::ptr_eq(x, &host)),
        };
        if already {
            continue;
        }
        collector
            .get_or_insert_with(|| {
                let mut c = CaptureCollector::with_capacity_hint(1);
                c.push(std::mem::take(&mut slot));
                c
            })
            .push(Some(Value::Host(host)));
    }
    match collector {
        Some(c) => c.into_captures(),
        None => Captures::One(slot),
    }
}

pub(in crate::interpreter) fn captures_small<const N: usize>(frame: &Frame, sources: &[CaptureSource], local_count: usize) -> Captures {
    debug_assert_eq!(sources.len(), N);
    // Exact-size array: from_fn evaluates the sources in order and
    // initializes only the N used slots.
    let mut slots: [Option<Value>; N] = std::array::from_fn(|i| eval_capture_source(frame, &sources[i]));
    if !slots.iter().flatten().any(|v| matches!(v, Value::Cell(_))) {
        return Captures::Many(Rc::from(&slots[..]));
    }
    // Cell capture: append distinct host locals, seeding the spill
    // collector only if one is actually appended.
    let mut collector: Option<CaptureCollector> = None;
    for host in host_local_candidates(frame, local_count) {
        let already = match &collector {
            Some(c) => slice_contains_host(c.as_slice(), &host),
            None => slice_contains_host(&slots, &host),
        };
        if already {
            continue;
        }
        collector
            .get_or_insert_with(|| {
                let mut c = CaptureCollector::with_capacity_hint(sources.len());
                for slot in slots.iter_mut() {
                    c.push(std::mem::take(slot));
                }
                c
            })
            .push(Some(Value::Host(host)));
    }
    match collector {
        Some(c) => c.into_captures(),
        None => Captures::Many(Rc::from(&slots[..])),
    }
}

pub(in crate::interpreter) fn captures_heap(frame: &Frame, sources: &[CaptureSource], local_count: usize) -> Captures {
    // >8 sources use the spill Vec with capacity max(source count, 16)
    // and finish.
    let mut captures: Vec<Option<Value>> = Vec::with_capacity(sources.len().max(16));
    let mut has_cell = false;
    for source in sources {
        let value = eval_capture_source(frame, source);
        if matches!(value, Some(Value::Cell(_))) {
            has_cell = true;
        }
        captures.push(value);
    }
    if has_cell {
        for host in host_local_candidates(frame, local_count) {
            if !slice_contains_host(&captures, &host) {
                captures.push(Some(Value::Host(host)));
            }
        }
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
                if !env.imports.contains_key(&name) {
                    env.ensure_global_slot(&name);
                }
            }
        }
        let ctx = {
            let env = &self.loader.modules[module_id];
            ModuleContext {
                globals: env
                    .global_index
                    .iter()
                    .map(|(k, v)| (k.clone(), *v as u16))
                    .collect(),
                imports: env.imports.keys().cloned().collect(),
                dynamic,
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
    pub(in crate::interpreter) fn vm_take_pooled_frame(&mut self) -> Frame {
        match self.vm_frame_pool.pop() {
            Some(f) => {
                // The frame leaves the pool; its retained buffers are
                // now the active frame's working storage, so they no
                // longer count against the retention budgets.
                self.vm_frame_pool_register_slots -= f.registers.capacity();
                self.vm_frame_pool_retained_bytes -= vm_frame_pool_retained_bytes(&f);
                f
            }
            None => Frame {
                proto_id: 0,
                module_id: 0,
                ip: 0,
                last_ip: 0,
                registers: Vec::new(),
                loop_states: Vec::new(),
                captures: self.empty_captures.clone(),
                bound_params: Vec::new(),
                try_states: Vec::new(),
                caught_error: None,
                return_reg: None,
                call_line: 0,
                is_external_root: false,
            },
        }
    }

    /// Initialize a taken frame in place for its next activation.
    /// Shared by the by-value and already-pushed allocation paths so
    /// both establish identical clean windows.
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
        frame.registers.resize(reg_size, None);
        frame.registers.truncate(reg_size);
        // Pooled frames arrive cleared by vm_recycle_frame; clear again
        // so no loop state can outlive the activation that created it
        // even if a frame reaches the pool by another path. In
        // the shared prepare path this covers both the by-value and
        // already-pushed allocations.
        for state in &mut frame.loop_states {
            *state = None;
        }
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
        // Phase A: copy the small call scalars under a short
        // proto borrow so neither the arity precheck nor allocation
        // needs an `Rc<Proto>` clone; the fill re-borrows below.
        let callee = self.callee_frame_meta(f, positional.len(), line)?;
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
        positional: &[Value],
        keywords: &[(String, Value)],
        line: usize,
        self_slot: Option<u16>,
        reads_self: bool,
        bound_sized: bool,
        required_until: u16,
    ) -> IResult<()> {
        let proto = self
            .vm_protos
            .get(f.proto_id)
            .ok_or_else(|| err_kind(line, "host", "function bytecode is no longer available"))?;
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
        &self,
        f: &Rc<VmFunctionVal>,
        positional_count: usize,
        line: usize,
    ) -> IResult<CalleeFrameMeta> {
        let proto = self
            .vm_protos
            .get(f.proto_id)
            .ok_or_else(|| err_kind(line, "host", "function bytecode is no longer available"))?;
        if positional_count > proto.params.len() {
            return Err(err_kind(
                line,
                "arity",
                format!(
                    "function '{}' expects at most {} argument(s), got {}",
                    f.name.as_deref().unwrap_or("<function>"),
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
        // Phase A: arity precheck and small-scalar copy under
        // a short proto borrow -- no `Rc<Proto>` clone per call.
        let callee = self.callee_frame_meta(f, positional_count, line)?;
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
            f, frame_i, caller_fi, caller_proto, meta, line, callee.self_slot, callee.reads_self,
            bound_sized, bound_fill, callee.required_until,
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
        let proto = self
            .vm_protos
            .get(f.proto_id)
            .ok_or_else(|| err_kind(line, "host", "function bytecode is no longer available"))?;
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

    #[inline(always)]
    pub(in crate::interpreter) fn reg_get(&self, fi: usize, idx: u32) -> IResult<Value> {
        self.vm_frames[fi]
            .registers
            .get(idx as usize)
            .and_then(|v| v.clone())
            .ok_or_else(|| err_kind(0, "value", "internal error: read of unset VM register"))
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
