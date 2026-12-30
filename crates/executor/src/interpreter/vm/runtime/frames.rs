//! Frame construction, pooling/recycling, register writes, returns, and
//! shared runtime frame state for the core bytecode VM.

use super::*;

pub(in crate::interpreter) fn unexpected_keyword_error(line: usize, display_name: &str, keyword: &str) -> RuntimeError {
    err_kind(
        line,
        "arity",
        format!("function '{}' got an unexpected keyword argument '{}'", display_name, keyword),
    )
}

pub(in crate::interpreter) fn multiple_values_error(line: usize, display_name: &str, keyword: &str) -> RuntimeError {
    err_kind(
        line,
        "arity",
        format!("function '{}' got multiple values for argument '{}'", display_name, keyword),
    )
}

pub(in crate::interpreter) fn missing_required_error(line: usize, display_name: &str, missing: &[String]) -> RuntimeError {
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

pub(in crate::interpreter) const VM_FRAME_POOL_MAX_FRAMES: usize = 512;
pub(in crate::interpreter) const VM_FRAME_POOL_MAX_REGISTER_SLOTS: usize = 8_192;
pub(in crate::interpreter) const VM_FRAME_POOL_MAX_RETAINED_BYTES: usize = 256 * 1024;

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
    pub(in crate::interpreter) fn vm_recycle_frame(&mut self, mut frame: Box<Frame>) {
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
        // Clear slots in reverse allocation/slot order so owned values in
        // later locals/temporaries release before earlier ones on unwinding
        // and frame exit (deterministic LIFO cleanup).
        for slot in frame.registers.iter_mut().rev() {
            *slot = None;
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
        frame.discard_return = false;
        frame.is_external_root = false;
        frame.call_line = 0;
        frame.ip = 0;
        frame.last_ip = 0;
        self.vm_frame_pool.push(frame);
    }

    /// Take a frame out of the pool (or build a fresh one), settling
    /// the pool budget counters for the popped buffers so retained
    /// accounting only ever covers frames actually in the pool.
    pub(in crate::interpreter) fn vm_take_pooled_frame(&mut self) -> Box<Frame> {
        match self.vm_frame_pool.pop() {
            Some(f) => {
                self.vm_frame_pool_register_slots -= f.registers.capacity();
                self.vm_frame_pool_retained_bytes -= vm_frame_pool_retained_bytes(&f);
                f
            }
            None => Box::new(Frame {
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
                discard_return: false,
                call_line: 0,
                is_external_root: false,
            }),
        }
    }

    /// Initialize a taken frame in place for its next activation.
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
        frame.registers.resize(reg_size, None);
        // Recycled and fresh frames always arrive with empty loop state,
        // bound params, and try states: vm_recycle_frame clears them and a
        // fresh Frame starts empty. Re-establish only the requested sizes.
        frame.captures = captures;
        if bound_len > 0 {
            frame.bound_params.resize(bound_len, bound_fill);
        }
        if try_count > 0 {
            frame.try_states.resize_with(try_count, TryState::default);
        }
        frame.caught_error = None;
        frame.return_reg = return_reg;
        frame.discard_return = false;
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
    ) -> Box<Frame> {
        let mut frame = self.vm_take_pooled_frame();
        Self::vm_prepare_frame(
            &mut frame, proto_id, module_id, reg_size, bound_len, false, try_count, captures,
            return_reg, call_line, external,
        );
        frame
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
        let is_async = self.core_is_async_function(&f);
        if is_async {
            // Lazy call (SPEC 6.7): binding checks 1-3 ran while building
            // the frame; defaults and body run only when the task starts.
            let frame = self.vm_build_core_callee_frame(&f, positional, keywords, line, None, true)?;
            return Ok(self.vm_make_task(TaskKind::VmFrame(frame), false));
        }
        // Synchronous VM-function call boundary safepoint (SPEC 6.7):
        // a pending unmasked request is delivered here, before the
        // callee frame executes. Async calls above are lazy creation,
        // not a boundary.
        if self.safepoint_checks_active {
            self.vm_check_safepoint(line)?;
        }
        let frame = self.vm_build_core_callee_frame(&f, positional, keywords, line, None, true)?;
        if self.current_task.is_none() && !self.driving {
            let handle = self.vm_make_task(TaskKind::VmFrame(frame), true);
            let key = Self::vm_task_key_of(&handle);
            self.vm_enqueue_task(key);
            return self.vm_drive_scheduler(key);
        }
        let base = self.vm_frames.len();
        self.vm_frames.push(frame);
        self.vm_run_until(base)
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
        let discard_return = frame.discard_return;
        self.vm_recycle_frame(frame);
        if let Some(dest) = return_reg {
            if let Some(parent) = self.vm_frames.last_mut() {
                let slot = dest as usize;
                if slot >= parent.registers.len() {
                    parent.registers.resize(slot + 1, None);
                }
                parent.registers[slot] = if discard_return { None } else { Some(value) };
            }
            Ok(Step::Continue)
        } else {
            Ok(Step::Finished(value))
        }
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
    pub discard_return: bool,
    pub call_line: usize,
    pub is_external_root: bool,
}
