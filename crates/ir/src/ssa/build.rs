//! HIR-to-SSA CFG construction with block parameters (IR.md).
//!
//! Lowers normalized structured HIR into a CFunction with block-parameter
//! joins, explicit exceptional edges/landing blocks, finally expansion,
//! await resume blocks, primitive For iteration (IterPrepare/IterNext with a
//! cleared internal loop-state slot), ParamBound, construct-head
//! preparation/checking, range validation/iteration, ValidateMapKey/
//! ValidateEnumerate, Raise/LoadUndefined, and explicit Clone/Drop ownership
//! repair so linear values satisfy the verifier.

use super::*;
use super::hir_scan::{hir_stmt_source_line, max_hir_value_id};
use crate::hir::{
    BindTarget, HirFunction, HirInst, HirInstKind, HirStmt, Region,
};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

/// Explicit failure while lowering HIR into the SSA CFG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    /// A structured form that has no faithful SSA lowering yet (staged subset).
    UnsupportedHirStmt {
        kind: &'static str,
    },
    /// A high-level HIR form that HIR normalization must eliminate first.
    UnnormalizedHirStmt {
        kind: &'static str,
    },
    /// An HIR operation with no faithful SSA operation in the committed model.
    UnsupportedOperation {
        op: &'static str,
        line: Line,
    },
    /// An HIR instruction's result list did not match its declared arity.
    ResultCountMismatch {
        op: &'static str,
        expected: usize,
        found: usize,
        line: Line,
    },
    /// An HIR-defined value has no ownership class annotation.
    MissingValueClass(ValueId),
    /// A `Bind` whose last value-producing instruction returns no value.
    BindMissingValue {
        line: Line,
    },
    /// A `Cleanup`/`InlineRegion` references a cleanup id not in the table.
    CleanupOutOfRange(CleanupId),
    BreakOutsideLoop,
    ContinueOutsideLoop,
    ValueIdOverflow,
    LocalOverflow,
    BlockOverflow,
    PatternOverflow,
    /// A reachable block was never terminated (internal consistency guard).
    UnterminatedBlock(BlockId),
    /// The constructed CFG still failed structural verification.
    VerificationFailed(Vec<VerifyError>),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedHirStmt { kind } => {
                write!(f, "HIR statement '{kind}' has no faithful SSA lowering")
            }
            Self::UnnormalizedHirStmt { kind } => {
                write!(
                    f,
                    "HIR statement '{kind}' must be normalized before SSA construction"
                )
            }
            Self::UnsupportedOperation { op, line } => {
                write!(
                    f,
                    "HIR operation '{op}' at line {} has no faithful SSA operation",
                    line.get()
                )
            }
            Self::ResultCountMismatch {
                op,
                expected,
                found,
                line,
            } => write!(
                f,
                "HIR operation '{op}' at line {} expects {expected} result(s), found {found}",
                line.get()
            ),
            Self::MissingValueClass(value) => {
                write!(f, "HIR value {} has no ownership class annotation", value.0)
            }
            Self::BindMissingValue { line } => {
                write!(
                    f,
                    "HIR bind at line {} has no final value-producing instruction",
                    line.get()
                )
            }
            Self::CleanupOutOfRange(id) => {
                write!(f, "cleanup id {} is out of range", id.0)
            }
            Self::BreakOutsideLoop => write!(f, "break is not enclosed by a loop"),
            Self::ContinueOutsideLoop => write!(f, "continue is not enclosed by a loop"),
            Self::ValueIdOverflow => write!(f, "exhausted SSA value ids"),
            Self::LocalOverflow => write!(f, "exhausted function local slots"),
            Self::BlockOverflow => write!(f, "exhausted SSA block ids"),
            Self::PatternOverflow => write!(f, "exhausted SSA pattern ids"),
            Self::UnterminatedBlock(block) => {
                write!(f, "reachable block {} was not terminated", block.0)
            }
            Self::VerificationFailed(errors) => {
                write!(f, "SSA verification failed with {} error(s)", errors.len())
            }
        }
    }
}

impl std::error::Error for BuildError {}

/// Locals of `hir` referenced as `ParentLocal` by any direct child
/// closure's capture sources. Those slots are read by closure creation and
/// must stay materialized in the parent frame.
fn parent_captured_locals(hir: &HirFunction) -> Vec<LocalId> {
    let mut locals: Vec<LocalId> = Vec::new();
    for child in &hir.children {
        for source in &child.capture_sources {
            if let CaptureSource::ParentLocal(local) = source {
                if !locals.contains(local) {
                    locals.push(*local);
                }
            }
        }
    }
    locals.sort();
    locals
}

/// Build a block-parameter SSA `CFunction` from one HIR function.
///
/// Child functions in `hir.children` are built separately by calling this
/// function on each child; `CFunction` references children by `FunctionId`
/// (for example through `MakeClosure`).
pub fn build_function(hir: &HirFunction) -> Result<CFunction, BuildError> {
    let max_value = max_hir_value_id(hir);
    let mut function = CFunction::new(hir.name.clone());
    function.is_function = hir.is_function;
    function.is_async = hir.is_async;
    function.return_type_test = hir.return_type_test.clone();
    function.locals = hir.local_decls.clone();
    function.captured_locals = parent_captured_locals(hir);
    function.captures = hir.capture_sources.clone();
    function.capture_names = hir.capture_names.clone();
    function.param_decls = hir.params.clone();
    function.constants = hir.constants.clone();
    function.names = hir.names.clone();
    function.patterns = hir.patterns.clone();
    function.cleanups = hir.cleanups.clone();
    function.value_classes = hir.value_classes.clone();
    Builder::from_parts(&hir.body, function, max_value)?.build()
}

/// Owned-input variant used by the core compiler: move HIR metadata tables
/// into the SSA function instead of cloning them.
pub fn build_function_owned(hir: HirFunction) -> Result<CFunction, BuildError> {
    let mut hir = hir;
    let max_value = max_hir_value_id(&hir);
    let captured_locals = parent_captured_locals(&hir);
    let mut function = CFunction::new(std::mem::take(&mut hir.name));
    function.is_function = hir.is_function;
    function.is_async = hir.is_async;
    function.return_type_test = hir.return_type_test.take();
    function.locals = std::mem::take(&mut hir.local_decls);
    function.captured_locals = captured_locals;
    function.captures = std::mem::take(&mut hir.capture_sources);
    function.capture_names = std::mem::take(&mut hir.capture_names);
    function.param_decls = std::mem::take(&mut hir.params);
    function.constants = std::mem::take(&mut hir.constants);
    function.names = std::mem::take(&mut hir.names);
    function.patterns = std::mem::take(&mut hir.patterns);
    function.cleanups = std::mem::take(&mut hir.cleanups);
    function.value_classes = std::mem::take(&mut hir.value_classes);
    let body = hir.body;
    Builder::from_parts(&body, function, max_value)?.build()
}

#[derive(Clone)]
pub(super) struct LoopTarget {
    pub(super) break_target: BlockId,
    pub(super) continue_target: BlockId,
    pub(super) continue_args: Vec<Operand>,
    /// Number of enclosing `finally` frames when the loop was entered; break
    /// and continue only run finally frames added after this depth.
    pub(super) finally_depth: usize,
    /// Number of live pending values when the loop was entered; break and
    /// continue only drop pending values added after this depth.
    pub(super) pending_depth: usize,
}

#[derive(Clone)]
pub(super) struct FinallyFrame<'a> {
    pub(super) region: &'a Region,
    /// Lexical context immediately outside this try statement.
    pub(super) outer_ctx: Rc<FlowCtx<'a>>,
}

#[derive(Clone)]
pub(super) struct FlowCtx<'a> {
    pub(super) loops: Vec<LoopTarget>,
    pub(super) finallys: Vec<FinallyFrame<'a>>,
    /// Linear synthetic pending values (return/error completion payloads)
    /// currently live in this scope. They must be dropped or forwarded once.
    pub(super) pending: Vec<Operand>,
    /// Hidden iteration-state slots of currently active primitive `For`
    /// loops; abrupt exits clear them so loop snapshots are released.
    pub(super) state_slots: Vec<LocalId>,
    /// Innermost active error landing block (always has one block parameter).
    pub(super) error_target: Option<BlockId>,
    /// Prefix length of `pending` whose scopes contain `error_target`; pending
    /// entries at or after this index are exited when transferring to it.
    pub(super) error_pending_depth: usize,
    /// Loop-stack depths at entry to each currently lowered finally clone
    /// body (SPEC 6.7): a `continue` at the same stack depth is lexically
    /// inside the finally body and overrides pending cancellation.
    pub(super) finally_body_loop_depths: Vec<usize>,
}

impl<'a> FlowCtx<'a> {
    pub(super) fn root() -> Self {
        Self {
            loops: Vec::new(),
            finallys: Vec::new(),
            pending: Vec::new(),
            state_slots: Vec::new(),
            error_target: None,
            error_pending_depth: 0,
            finally_body_loop_depths: Vec::new(),
        }
    }
}

/// Normal completion of a transfer after all cloned `finally` bodies finish.
#[derive(Clone)]
pub(super) enum FinalAction {
    Jump {
        target: BlockId,
        args: Vec<Operand>,
        drop_from: usize,
        /// Emit a `Safepoint` marker before the jump (loop continue backedge).
        safepoint: bool,
        /// Emit a cancellation-waiving loop marker instead of a real
        /// safepoint (a `continue` lexically inside a finally body).
        waive_safepoint: bool,
        /// Active catch/finally handler for a cancellation error raised at
        /// the safepoint.
        safepoint_error: Option<BlockId>,
    },
    Return {
        drop_from: usize,
        state_slots: Vec<LocalId>,
    },
    Flow {
        kind: FlowKind,
        line: Line,
        drop_from: usize,
        state_slots: Vec<LocalId>,
    },
    PropagateError {
        drop_from: usize,
        handler: Option<BlockId>,
        line: Line,
    },
}

impl FinalAction {
    pub(super) fn drop_from(&self) -> usize {
        match self {
            Self::Jump { drop_from, .. }
            | Self::Return { drop_from, .. }
            | Self::Flow { drop_from, .. }
            | Self::PropagateError { drop_from, .. } => *drop_from,
        }
    }
}

pub(super) struct Builder<'a> {
    pub(super) body: &'a Region,
    pub(super) function: CFunction,
    pub(super) blocks: Vec<Block>,
    pub(super) terminated: Vec<bool>,
    pub(super) entry: BlockId,
    pub(super) current: Option<BlockId>,
    pub(super) next_value: u32,
    /// Value-id remapping frames for cloned `finally` bodies. The top frame is
    /// the innermost clone; an empty stack preserves HIR value ids unchanged.
    pub(super) renames: Vec<HashMap<ValueId, ValueId>>,
    /// Linear temporaries produced by a default-parameter prologue, keyed to
    /// hidden local slots that keep them alive until the first falling body
    /// statement boundary (matching legacy pre-body temp clearing).
    pub(super) default_temp_slots: HashMap<ValueId, LocalId>,
}

impl<'a> Builder<'a> {
    fn from_parts(
        body: &'a Region,
        function: CFunction,
        max_value: Option<ValueId>,
    ) -> Result<Self, BuildError> {
        let next_value = match max_value {
            Some(value) => value.0.checked_add(1).ok_or(BuildError::ValueIdOverflow)?,
            None => 0,
        };

        let mut builder = Self {
            body,
            function,
            blocks: Vec::new(),
            terminated: Vec::new(),
            entry: BlockId(0),
            current: None,
            next_value,
            renames: Vec::new(),
            default_temp_slots: HashMap::new(),
        };

        let params = std::mem::take(&mut builder.function.param_decls);
        let mut entry_params = Vec::with_capacity(params.len());
        for _ in &params {
            entry_params.push(builder.fresh_value(ValueClass::Owned)?);
        }
        let entry = builder.new_block(entry_params.clone())?;
        builder.entry = entry;
        builder.current = Some(entry);

        let root = FlowCtx::root();
        for (param, value) in params.iter().zip(entry_params) {
            builder.emit_inst(
                InstKind::StoreSlot {
                    slot: SlotRef::Local(param.local),
                    value: Operand::Value(value),
                },
                Vec::new(),
                Line::INTERNAL,
                &root,
            );
        }
        builder.function.param_decls = params;
        Ok(builder)
    }

    fn build(mut self) -> Result<CFunction, BuildError> {
        let body = self.body;
        let root = FlowCtx::root();
        let stmts = &body.stmts;
        // Normalized default-parameter prologues are [ParamBound, If] pairs.
        // Linear temporaries produced by a default expression are kept alive
        // through the first falling body statement and only dropped at that
        // statement boundary (matching the legacy pre-body clear floor).
        let mut prologue_end = 0usize;
        while prologue_end + 1 < stmts.len()
            && matches!(
                &stmts[prologue_end],
                HirStmt::Inst(inst) if matches!(inst.kind, HirInstKind::ParamBound(_))
            )
            && matches!(&stmts[prologue_end + 1], HirStmt::If { .. })
        {
            prologue_end += 2;
        }
        if prologue_end == 0 {
            self.lower_region(body, &root)?;
        } else {
            for stmt in &stmts[..prologue_end] {
                if self.current.is_none() {
                    break;
                }
                self.lower_stmt(stmt, &root)?;
            }
            let mut consumed: std::collections::HashSet<ValueId> =
                std::collections::HashSet::new();
            let mut linear_defs: Vec<ValueId> = Vec::new();
            let mut seen_defs: std::collections::HashSet<ValueId> =
                std::collections::HashSet::new();
            for block in &self.blocks {
                for inst in &block.insts {
                    super::verify::visit_inst_operands(&inst.kind, |operand, mode| {
                        if let Operand::Value(value) = operand {
                            if mode == super::verify::UseMode::Consume {
                                consumed.insert(value);
                            }
                        }
                    });
                    super::verify::visit_inst_pattern_uses(
                        &inst.kind,
                        &self.function.patterns,
                        &mut |operand, mode| {
                            if let Operand::Value(value) = operand {
                                if mode == super::verify::UseMode::Consume {
                                    consumed.insert(value);
                                }
                            }
                        },
                    );
                    for &result in &inst.results {
                        if self
                            .function
                            .value_classes
                            .get(&result)
                            .is_some_and(|class| class.is_linear())
                            && seen_defs.insert(result)
                        {
                            linear_defs.push(result);
                        }
                    }
                }
                super::verify::visit_terminator_operands(&block.term, |operand, mode| {
                    if let Operand::Value(value) = operand {
                        if mode == super::verify::UseMode::Consume {
                            consumed.insert(value);
                        }
                    }
                });
            }
            let deferred: Vec<ValueId> = linear_defs
                .into_iter()
                .filter(|value| !consumed.contains(value))
                .collect();
            let mut deferred_slots: Vec<(LocalId, ValueClass, ConstId)> = Vec::new();
            if prologue_end < stmts.len() {
                let none_const = if deferred.is_empty() {
                    None
                } else {
                    let id = ConstId(self.function.constants.len() as u32);
                    self.function
                        .constants
                        .push(levitas_core::value::Value::None);
                    Some(id)
                };
                if let Some(none_const) = none_const {
                    let entry_index = self.entry.index();
                    for value in deferred {
                        let class = self
                            .function
                            .value_classes
                            .get(&value)
                            .copied()
                            .unwrap_or(ValueClass::Owned);
                        let id = u16::try_from(self.function.locals.len())
                            .map_err(|_| BuildError::LocalOverflow)?;
                        let local = LocalId(id);
                        self.function.locals.push(LocalDecl {
                            name: format!("<default-temp#{id}>"),
                        });
                        self.default_temp_slots.insert(value, local);
                        deferred_slots.push((local, class, none_const));
                        self.blocks[entry_index].insts.push(Inst::new(
                            InstKind::StoreSlot {
                                slot: SlotRef::Local(local),
                                value: Operand::Const(none_const),
                            },
                            Vec::new(),
                            Line::INTERNAL,
                        ));
                    }
                }
                // Lower all normalized HIR statements belonging to the first
                // source statement (split binds keep the same source line),
                // then discharge deferred default temps at that boundary.
                let first_line = hir_stmt_source_line(&stmts[prologue_end]);
                let mut split = prologue_end + 1;
                if let Some(first_line) = first_line {
                    while split < stmts.len()
                        && hir_stmt_source_line(&stmts[split]) == Some(first_line)
                    {
                        split += 1;
                    }
                }
                for stmt in &stmts[prologue_end..split] {
                    if self.current.is_none() {
                        break;
                    }
                    self.lower_stmt(stmt, &root)?;
                }
                if self.current.is_some() {
                    for (local, class, none_const) in deferred_slots {
                        let loaded = self.fresh_value(class)?;
                        self.emit_pure(
                            InstKind::LoadSlot(SlotRef::Local(local)),
                            vec![loaded],
                            Line::INTERNAL,
                        );
                        self.emit_pure(
                            InstKind::StoreSlot {
                                slot: SlotRef::Local(local),
                                value: Operand::Const(none_const),
                            },
                            Vec::new(),
                            Line::INTERNAL,
                        );
                        self.emit_pure(
                            InstKind::Drop(Operand::Value(loaded)),
                            Vec::new(),
                            Line::INTERNAL,
                        );
                    }
                }
                for stmt in &stmts[split..] {
                    if self.current.is_none() {
                        break;
                    }
                    self.lower_stmt(stmt, &root)?;
                }
            }
        }
        if self.current.is_some() {
            self.set_term(Terminator::Return(None));
        }
        super::repair::prune_unreachable(&mut self);
        if let Some((index, _)) = self
            .terminated
            .iter()
            .enumerate()
            .find(|(_, terminated)| !**terminated)
        {
            return Err(BuildError::UnterminatedBlock(BlockId(index as u32)));
        }

        // Move the built blocks into the function tables and verify in place.
        // only on failure do we move the blocks back out to run ownership
        // repair, avoiding a full deep clone of the function on the common
        // clean path.
        self.function.blocks = std::mem::take(&mut self.blocks);
        self.function.entry = self.entry;
        self.function.params = self.function.blocks[self.entry.index()].params.clone();
        let probe_clean =
            self.default_temp_slots.is_empty() && verify_function(&self.function).is_ok();
        if !probe_clean {
            self.blocks = std::mem::take(&mut self.function.blocks);
            super::repair::repair_linear_ownership(&mut self)?;
            self.function.blocks = std::mem::take(&mut self.blocks);
            self.function.entry = self.entry;
            self.function.params = self.function.blocks[self.entry.index()].params.clone();
            if let Err(errors) = verify_function(&self.function) {
                return Err(BuildError::VerificationFailed(errors));
            }
        }
        Ok(self.function)
    }

    // ---- allocation / lookup helpers --------------------------------------

    pub(super) fn fresh_value(&mut self, class: ValueClass) -> Result<ValueId, BuildError> {
        let id = ValueId(self.next_value);
        self.next_value = self
            .next_value
            .checked_add(1)
            .ok_or(BuildError::ValueIdOverflow)?;
        self.function.annotate_value(id, class);
        Ok(id)
    }

    pub(super) fn new_block(&mut self, params: Vec<ValueId>) -> Result<BlockId, BuildError> {
        let id = u32::try_from(self.blocks.len()).map_err(|_| BuildError::BlockOverflow)?;
        self.blocks
            .push(Block::new(params, Vec::new(), Terminator::Unreachable));
        self.terminated.push(false);
        Ok(BlockId(id))
    }

    pub(super) fn set_term(&mut self, term: Terminator) {
        let Some(block) = self.current.take() else {
            return;
        };
        let index = block.index();
        debug_assert!(!self.terminated[index], "block terminated twice");
        self.blocks[index].term = term;
        self.terminated[index] = true;
    }

    fn resolve_value(&self, value: ValueId) -> ValueId {
        for frame in self.renames.iter().rev() {
            if let Some(&mapped) = frame.get(&value) {
                return mapped;
            }
        }
        value
    }

    pub(super) fn resolve_operand(&self, operand: Operand) -> Operand {
        match operand {
            Operand::Value(value) => Operand::Value(self.resolve_value(value)),
            Operand::Const(id) => Operand::Const(id),
        }
    }

    pub(super) fn resolve_operands(&self, operands: &[Operand]) -> Vec<Operand> {
        operands
            .iter()
            .map(|operand| self.resolve_operand(*operand))
            .collect()
    }

    pub(super) fn resolve_place(&self, place: &Place) -> Place {
        Place {
            root: place.root,
            segments: place
                .segments
                .iter()
                .map(|segment| match segment {
                    PlaceSegment::Index(operand) => {
                        PlaceSegment::Index(self.resolve_operand(*operand))
                    }
                    PlaceSegment::Attr(name) => PlaceSegment::Attr(*name),
                })
                .collect(),
        }
    }

    pub(super) fn resolve_method_receiver(&self, receiver: &MethodReceiver) -> MethodReceiver {
        match receiver {
            MethodReceiver::Value(operand) => {
                MethodReceiver::Value(self.resolve_operand(*operand))
            }
            MethodReceiver::Place(place) => MethodReceiver::Place(self.resolve_place(place)),
        }
    }

    fn operand_class(&self, operand: Operand) -> ValueClass {
        match operand {
            Operand::Const(_) => ValueClass::Scalar,
            Operand::Value(value) => self
                .function
                .value_classes
                .get(&value)
                .copied()
                .unwrap_or(ValueClass::Scalar),
        }
    }

    /// Map one HIR result value to its SSA value, allocating a fresh id and
    /// recording the mapping when lowering a cloned `finally` body.
    pub(super) fn map_result(&mut self, hir_value: ValueId) -> Result<ValueId, BuildError> {
        let class = self
            .function
            .value_classes
            .get(&hir_value)
            .copied()
            .ok_or(BuildError::MissingValueClass(hir_value))?;
        if self.renames.is_empty() {
            Ok(hir_value)
        } else {
            let fresh = self.fresh_value(class)?;
            if let Some(frame) = self.renames.last_mut() {
                frame.insert(hir_value, fresh);
            }
            Ok(fresh)
        }
    }

    // ---- low-level emission -----------------------------------------------

    pub(super) fn emit_inst(&mut self, kind: InstKind, results: Vec<ValueId>, line: Line, ctx: &FlowCtx<'a>) {
        let Some(block) = self.current else {
            return;
        };
        let mut inst = Inst::new(kind, results, line);
        if inst.kind.effects().can_error() {
            if let Some(target) = ctx.error_target {
                inst.error_edge = Some(target);
            }
        }
        self.blocks[block.index()].insts.push(inst);
    }

    pub(super) fn emit_pure(&mut self, kind: InstKind, results: Vec<ValueId>, line: Line) {
        let Some(block) = self.current else {
            return;
        };
        self.blocks[block.index()]
            .insts
            .push(Inst::new(kind, results, line));
    }

    fn emit_safepoint(&mut self, line: Line, handler: Option<BlockId>) {
        let Some(block) = self.current else {
            return;
        };
        let mut inst = Inst::new(InstKind::Safepoint, Vec::new(), line);
        inst.error_edge = handler;
        self.blocks[block.index()].insts.push(inst);
    }

    fn emit_waived_safepoint(&mut self, line: Line) {
        let Some(block) = self.current else {
            return;
        };
        self.blocks[block.index()]
            .insts
            .push(Inst::new(InstKind::SafepointWaived, Vec::new(), line));
    }

    fn emit_pending_drops(&mut self, pending: &[Operand], from: usize, line: Line) {
        let start = from.min(pending.len());
        for operand in pending[start..].iter().rev() {
            self.emit_pure(InstKind::Drop(*operand), Vec::new(), line);
        }
    }

    // ---- structured lowering ----------------------------------------------

    fn lower_region(&mut self, region: &'a Region, ctx: &FlowCtx<'a>) -> Result<(), BuildError> {
        for stmt in &region.stmts {
            if self.current.is_none() {
                break;
            }
            self.lower_stmt(stmt, ctx)?;
        }
        Ok(())
    }

    fn lower_stmt(&mut self, stmt: &'a HirStmt, ctx: &FlowCtx<'a>) -> Result<(), BuildError> {
        match stmt {
            HirStmt::Inst(inst) => self.lower_inst(inst, ctx),
            HirStmt::Bind {
                line,
                target,
                value_insts,
            } => self.lower_bind(*line, target, value_insts, ctx),
            HirStmt::If {
                cond,
                then_region,
                else_region,
                ..
            } => self.lower_if(*cond, then_region, else_region, ctx),
            HirStmt::While {
                line, cond, body, ..
            } => self.lower_while(*line, *cond, body, ctx),
            HirStmt::For {
                line,
                pattern,
                iter,
                body,
            } => self.lower_for(*line, *pattern, *iter, body, ctx),
            HirStmt::ForRange { .. } => Err(BuildError::UnnormalizedHirStmt { kind: "ForRange" }),
            HirStmt::ForEnumerate { .. } => Err(BuildError::UnnormalizedHirStmt {
                kind: "ForEnumerate",
            }),
            HirStmt::Match { .. } => Err(BuildError::UnnormalizedHirStmt { kind: "Match" }),
            HirStmt::Try {
                line,
                try_region,
                catch_binding,
                catch_region,
                finally_region,
            } => self.lower_try(
                *line,
                try_region,
                catch_binding.as_ref(),
                catch_region.as_ref(),
                finally_region.as_ref(),
                ctx,
            ),
            HirStmt::Return { value, line } => {
                let value = value.map(|operand| self.resolve_operand(operand));
                self.emit_return(value, *line, ctx)
            }
            HirStmt::ReplResult { value, line } => {
                let value = self.resolve_operand(*value);
                if !ctx.pending.is_empty() {
                    self.emit_pending_drops(&ctx.pending, 0, *line);
                }
                for slot in ctx.state_slots.iter().rev().copied() {
                    self.emit_clear_slot(slot, *line);
                }
                self.set_term(Terminator::Return(Some(value)));
                Ok(())
            }
            HirStmt::Break { line } => self.emit_break(*line, ctx),
            HirStmt::Continue { line } => self.emit_continue(*line, ctx),
            HirStmt::Throw { value, line } => {
                let value = self.resolve_operand(*value);
                self.emit_throw(value, *line, ctx);
                Ok(())
            }
            HirStmt::Cleanup(id) => {
                let point = self.cleanup_point(*id)?;
                self.emit_pure(InstKind::CleanupPoint(*id), Vec::new(), point.line);
                Ok(())
            }
            HirStmt::InlineRegion {
                callee: _,
                body,
                cleanup,
            } => {
                let point = self.cleanup_point(*cleanup)?;
                self.emit_pure(InstKind::CleanupPoint(*cleanup), Vec::new(), point.line);
                self.lower_region(body, ctx)?;
                if self.current.is_some() {
                    self.emit_pure(
                        InstKind::ClearRange {
                            base: point.base,
                            end: point.end,
                        },
                        Vec::new(),
                        point.line,
                    );
                }
                Ok(())
            }
        }
    }

    fn cleanup_point(&self, id: CleanupId) -> Result<CleanupPoint, BuildError> {
        self.function
            .cleanups
            .get(id.index())
            .copied()
            .ok_or(BuildError::CleanupOutOfRange(id))
    }

    fn lower_bind(
        &mut self,
        line: Line,
        target: &BindTarget,
        value_insts: &[HirInst],
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        for inst in value_insts {
            if self.current.is_none() {
                break;
            }
            self.lower_inst(inst, ctx)?;
        }
        if self.current.is_none() {
            return Ok(());
        }
        let Some(last) = value_insts.last() else {
            // Declaration-only bind: no value instructions and no runtime work.
            return Ok(());
        };
        if last.results.len() != 1 {
            return Err(BuildError::BindMissingValue { line: last.line });
        }
        let value = Operand::Value(self.resolve_value(last.results[0]));
        let bind_line = if last.line.is_internal() { line } else { last.line };
        self.apply_bind_target(target, value, bind_line, ctx)
    }

    fn apply_bind_target(
        &mut self,
        target: &BindTarget,
        value: Operand,
        line: Line,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        match target {
            BindTarget::Slot(ValueTarget::Local(local)) => {
                self.emit_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(*local),
                        value,
                    },
                    Vec::new(),
                    line,
                    ctx,
                );
                Ok(())
            }
            BindTarget::Slot(ValueTarget::Global(global)) => {
                self.emit_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Global(*global),
                        value,
                    },
                    Vec::new(),
                    line,
                    ctx,
                );
                Ok(())
            }
            BindTarget::Slot(target @ ValueTarget::Import { .. }) => {
                // Import bindings are not writable via `StoreSlot` in the
                // committed verifier, but pattern binding accepts import
                // targets (matching the unified caught-binding model).
                let id = PatternId(
                    u32::try_from(self.function.patterns.len())
                        .map_err(|_| BuildError::PatternOverflow)?,
                );
                self.function.patterns.push(Pattern::Bind(*target));
                self.emit_inst(
                    InstKind::BindPattern { pattern: id, value },
                    Vec::new(),
                    line,
                    ctx,
                );
                Ok(())
            }
            BindTarget::Pattern(pattern) => {
                let pattern = self.resolve_pattern_id(*pattern)?;
                self.emit_inst(
                    InstKind::BindPattern { pattern, value },
                    Vec::new(),
                    line,
                    ctx,
                );
                Ok(())
            }
        }
    }

    fn lower_if(
        &mut self,
        cond: Operand,
        then_region: &'a Region,
        else_region: &'a Region,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let cond = self.resolve_operand(cond);
        let then_block = self.new_block(Vec::new())?;
        let else_block = self.new_block(Vec::new())?;
        let join_block = self.new_block(Vec::new())?;
        self.set_term(Terminator::Branch {
            cond,
            then_target: (then_block, Vec::new()),
            else_target: (else_block, Vec::new()),
        });

        self.current = Some(then_block);
        self.lower_region(then_region, ctx)?;
        let mut falls_through = false;
        if self.current.is_some() {
            self.set_term(Terminator::Jump(join_block, Vec::new()));
            falls_through = true;
        }

        self.current = Some(else_block);
        self.lower_region(else_region, ctx)?;
        if self.current.is_some() {
            self.set_term(Terminator::Jump(join_block, Vec::new()));
            falls_through = true;
        }

        self.current = if falls_through {
            Some(join_block)
        } else {
            None
        };
        Ok(())
    }

    fn lower_while(
        &mut self,
        line: Line,
        cond: Operand,
        body: &'a Region,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let resolved_cond = self.resolve_operand(cond);
        // A statically true loop condition needs no loop-header parameter or
        // runtime branch; the body block becomes the loop header directly.
        let always_true = match resolved_cond {
            Operand::Const(id) => self
                .function
                .constants
                .get(id.index())
                .is_some_and(|value| value.truthy()),
            Operand::Value(_) => false,
        };
        if always_true {
            let header = self.new_block(Vec::new())?;
            let exit_block = self.new_block(Vec::new())?;
            self.set_term(Terminator::Jump(header, Vec::new()));
            let mut loop_ctx = ctx.clone();
            loop_ctx.loops.push(LoopTarget {
                break_target: exit_block,
                continue_target: header,
                continue_args: Vec::new(),
                finally_depth: ctx.finallys.len(),
                pending_depth: ctx.pending.len(),
            });
            self.current = Some(header);
            self.lower_region(body, &loop_ctx)?;
            if self.current.is_some() {
                self.emit_safepoint(line, ctx.error_target);
                self.set_term(Terminator::Jump(header, Vec::new()));
            }
            self.current = Some(exit_block);
            return Ok(());
        }
        let cond_param = self.fresh_value(ValueClass::Scalar)?;
        let header = self.new_block(vec![cond_param])?;
        let body_block = self.new_block(Vec::new())?;
        let exit_block = self.new_block(Vec::new())?;

        self.set_term(Terminator::Jump(header, vec![resolved_cond]));
        self.current = Some(header);
        self.set_term(Terminator::Branch {
            cond: Operand::Value(cond_param),
            then_target: (body_block, Vec::new()),
            else_target: (exit_block, Vec::new()),
        });

        let mut loop_ctx = ctx.clone();
        loop_ctx.loops.push(LoopTarget {
            break_target: exit_block,
            continue_target: header,
            continue_args: vec![Operand::Value(cond_param)],
            finally_depth: ctx.finallys.len(),
            pending_depth: ctx.pending.len(),
        });

        self.current = Some(body_block);
        self.lower_region(body, &loop_ctx)?;
        if self.current.is_some() {
            self.emit_safepoint(line, ctx.error_target);
            self.set_term(Terminator::Jump(header, vec![Operand::Value(cond_param)]));
        }

        self.current = Some(exit_block);
        Ok(())
    }

    fn lower_for(
        &mut self,
        line: Line,
        pattern: PatternId,
        iter: Operand,
        body: &'a Region,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let iter = self.resolve_operand(iter);
        let slot = self.fresh_local("iter-state")?;
        self.emit_inst(InstKind::IterPrepare { iter, slot }, Vec::new(), line, ctx);

        // Errors raised inside the loop unwind the snapshot slot before
        // reaching an outer handler.
        let loop_error = if let Some(handler) = ctx.error_target {
            let err_param = self.fresh_value(ValueClass::Owned)?;
            let none = self.none_const_operand();
            let trampoline = self.new_block(vec![err_param])?;
            self.blocks[trampoline.index()].insts.push(Inst::new(
                InstKind::StoreSlot {
                    slot: SlotRef::Local(slot),
                    value: none,
                },
                Vec::new(),
                line,
            ));
            self.blocks[trampoline.index()].term =
                Terminator::Jump(handler, vec![Operand::Value(err_param)]);
            self.terminated[trampoline.index()] = true;
            Some(trampoline)
        } else {
            None
        };

        let header = self.new_block(Vec::new())?;
        let body_block = self.new_block(Vec::new())?;
        let exhaust = self.new_block(Vec::new())?;
        let exit_block = self.new_block(Vec::new())?;

        self.set_term(Terminator::Jump(header, Vec::new()));
        self.current = Some(header);
        let item = self.fresh_value(ValueClass::Unknown)?;
        let has_next = self.fresh_value(ValueClass::Scalar)?;
        let mut iter_ctx = ctx.clone();
        if let Some(trampoline) = loop_error {
            iter_ctx.error_target = Some(trampoline);
        }
        self.emit_inst(
            InstKind::IterNext { slot },
            vec![item, has_next],
            line,
            &iter_ctx,
        );
        self.set_term(Terminator::Branch {
            cond: Operand::Value(has_next),
            then_target: (body_block, Vec::new()),
            else_target: (exhaust, Vec::new()),
        });

        let mut loop_ctx = iter_ctx;
        loop_ctx.state_slots.push(slot);
        loop_ctx.loops.push(LoopTarget {
            break_target: exit_block,
            continue_target: header,
            continue_args: Vec::new(),
            finally_depth: ctx.finallys.len(),
            pending_depth: ctx.pending.len(),
        });

        self.current = Some(body_block);
        let pattern = self.resolve_pattern_id(pattern)?;
        let simple_local = match self.function.patterns.get(pattern.index()) {
            Some(Pattern::Bind(ValueTarget::Local(local))) => Some(*local),
            _ => None,
        };
        if let Some(local) = simple_local {
            // Simple `for x in ...` binds directly to its local slot; no
            // pattern descriptor or error path is needed.
            self.emit_inst(
                InstKind::StoreSlot {
                    slot: SlotRef::Local(local),
                    value: Operand::Value(item),
                },
                Vec::new(),
                line,
                &loop_ctx,
            );
        } else {
            self.emit_inst(
                InstKind::BindPattern {
                    pattern,
                    value: Operand::Value(item),
                },
                Vec::new(),
                line,
                &loop_ctx,
            );
        }
        self.lower_region(body, &loop_ctx)?;
        if self.current.is_some() {
            self.emit_safepoint(line, ctx.error_target);
            self.set_term(Terminator::Jump(header, Vec::new()));
        }

        self.current = Some(exhaust);
        self.emit_pure(InstKind::Drop(Operand::Value(item)), Vec::new(), line);
        self.set_term(Terminator::Jump(exit_block, Vec::new()));

        self.current = Some(exit_block);
        self.emit_clear_slot(slot, line);
        Ok(())
    }

    pub(super) fn resolve_pattern_id(&mut self, pattern: PatternId) -> Result<PatternId, BuildError> {
        if self.renames.is_empty() {
            return Ok(pattern);
        }
        let Some(source) = self.function.patterns.get(pattern.index()).cloned() else {
            return Ok(pattern);
        };
        let resolved = self.map_pattern(source)?;
        let id = PatternId(
            u32::try_from(self.function.patterns.len()).map_err(|_| BuildError::PatternOverflow)?,
        );
        self.function.patterns.push(resolved);
        Ok(id)
    }

    fn map_pattern(&mut self, pattern: Pattern) -> Result<Pattern, BuildError> {
        Ok(match pattern {
            Pattern::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.map_pattern(item)?);
                }
                Pattern::List(out)
            }
            Pattern::Variant {
                root,
                head,
                variant,
                fields,
                resolved_head,
            } => {
                let mut out = Vec::with_capacity(fields.len());
                for (name, sub) in fields {
                    out.push((name, self.map_pattern(sub)?));
                }
                Pattern::Variant {
                    root,
                    head,
                    variant,
                    fields: out,
                    resolved_head: resolved_head.map(|op| self.resolve_operand(op)),
                }
            }
            other => other,
        })
    }

    fn lower_try(
        &mut self,
        line: Line,
        try_region: &'a Region,
        catch_binding: Option<&'a BindTarget>,
        catch_region: Option<&'a Region>,
        finally_region: Option<&'a Region>,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let has_catch = catch_region.is_some() || catch_binding.is_some();
        if !has_catch && finally_region.is_none() {
            return self.lower_region(try_region, ctx);
        }

        let outer = ctx.clone();
        let frame = finally_region.map(|region| FinallyFrame {
            region,
            outer_ctx: Rc::new(outer.clone()),
        });
        let join = self.new_block(Vec::new())?;

        let error_exit = if frame.is_some() {
            let param = self.fresh_value(ValueClass::Owned)?;
            Some((self.new_block(vec![param])?, param))
        } else {
            None
        };
        let catch_landing = if has_catch {
            let param = self.fresh_value(ValueClass::Owned)?;
            Some((self.new_block(vec![param])?, param))
        } else {
            None
        };

        // Protected try body: errors go to the catch landing when present,
        // otherwise to the finally error-propagation block.
        let try_handler = catch_landing
            .map(|(block, _)| block)
            .or_else(|| error_exit.map(|(block, _)| block))
            .expect("try has catch or finally");
        let mut try_ctx = outer.clone();
        if let Some(frame) = &frame {
            try_ctx.finallys.push(frame.clone());
        }
        try_ctx.error_target = Some(try_handler);
        try_ctx.error_pending_depth = try_ctx.pending.len();

        self.lower_region(try_region, &try_ctx)?;
        let try_fell = self.current.is_some();
        if try_fell {
            self.finish_normal_try_exit(&outer, frame.as_ref(), join)?;
        }

        let mut catch_fell = false;
        if let Some((landing, err_param)) = catch_landing {
            self.current = Some(landing);
            let mut catch_ctx = outer.clone();
            if let Some(frame) = &frame {
                catch_ctx.finallys.push(frame.clone());
            }
            if let Some((error_exit, _)) = error_exit {
                catch_ctx.error_target = Some(error_exit);
                catch_ctx.error_pending_depth = catch_ctx.pending.len();
            } else {
                catch_ctx.error_target = outer.error_target;
                catch_ctx.error_pending_depth = outer.error_pending_depth;
            }

            match catch_binding {
                Some(target) => {
                    self.apply_bind_target(target, Operand::Value(err_param), line, &catch_ctx)?
                }
                None => self.emit_pure(
                    InstKind::Drop(Operand::Value(err_param)),
                    Vec::new(),
                    line,
                ),
            }
            if let Some(region) = catch_region {
                self.lower_region(region, &catch_ctx)?;
            }
            if self.current.is_some() {
                catch_fell = true;
                self.finish_normal_try_exit(&outer, frame.as_ref(), join)?;
            }
        }

        if let (Some((exit_block, err_param)), Some(frame)) = (error_exit, frame.as_ref()) {
            self.current = Some(exit_block);
            let active = outer.pending.clone();
            let drop_from = outer.error_pending_depth.min(active.len());
            self.run_finally_chain(
                std::slice::from_ref(frame),
                active,
                Some(Operand::Value(err_param)),
                FinalAction::PropagateError {
                    drop_from,
                    handler: outer.error_target,
                    line: Line::INTERNAL,
                },
                Line::INTERNAL,
            )?;
        }

        self.current = if try_fell || catch_fell {
            Some(join)
        } else {
            None
        };
        Ok(())
    }

    fn finish_normal_try_exit(
        &mut self,
        outer: &FlowCtx<'a>,
        frame: Option<&FinallyFrame<'a>>,
        join: BlockId,
    ) -> Result<(), BuildError> {
        if let Some(frame) = frame {
            let active = outer.pending.clone();
            let drop_from = active.len();
            self.run_finally_chain(
                std::slice::from_ref(frame),
                active,
                None,
                FinalAction::Jump {
                    target: join,
                    args: Vec::new(),
                    drop_from,
                    safepoint: false,
                    waive_safepoint: false,
                    safepoint_error: None,
                },
                Line::INTERNAL,
            )
        } else {
            self.set_term(Terminator::Jump(join, Vec::new()));
            Ok(())
        }
    }

    // ---- abrupt transfers --------------------------------------------------

    fn emit_return(
        &mut self,
        value: Option<Operand>,
        line: Line,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let frames: Vec<FinallyFrame<'a>> = ctx.finallys.iter().rev().cloned().collect();
        let active = ctx.pending.clone();
        let action = if self.function.is_function {
            FinalAction::Return {
                drop_from: 0,
                state_slots: ctx.state_slots.clone(),
            }
        } else {
            FinalAction::Flow {
                kind: FlowKind::Return,
                line,
                drop_from: 0,
                state_slots: ctx.state_slots.clone(),
            }
        };
        self.run_finally_chain(&frames, active, value, action, line)
    }

    fn emit_break(&mut self, line: Line, ctx: &FlowCtx<'a>) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let Some(target) = ctx.loops.last().cloned() else {
            let frames: Vec<FinallyFrame<'a>> = ctx.finallys.iter().rev().cloned().collect();
            let active = ctx.pending.clone();
            return self.run_finally_chain(
                &frames,
                active,
                None,
                FinalAction::Flow {
                    kind: FlowKind::Break,
                    line,
                    drop_from: 0,
                    state_slots: ctx.state_slots.clone(),
                },
                line,
            );
        };
        let depth = target.finally_depth.min(ctx.finallys.len());
        let frames: Vec<FinallyFrame<'a>> = ctx.finallys[depth..].iter().rev().cloned().collect();
        let active = ctx.pending.clone();
        let drop_from = target.pending_depth.min(active.len());
        self.run_finally_chain(
            &frames,
            active,
            None,
            FinalAction::Jump {
                target: target.break_target,
                args: Vec::new(),
                drop_from,
                safepoint: false,
                waive_safepoint: false,
                safepoint_error: None,
            },
            line,
        )
    }

    fn emit_continue(&mut self, line: Line, ctx: &FlowCtx<'a>) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let Some(target) = ctx.loops.last().cloned() else {
            let frames: Vec<FinallyFrame<'a>> = ctx.finallys.iter().rev().cloned().collect();
            let active = ctx.pending.clone();
            return self.run_finally_chain(
                &frames,
                active,
                None,
                FinalAction::Flow {
                    kind: FlowKind::Continue,
                    line,
                    drop_from: 0,
                    state_slots: ctx.state_slots.clone(),
                },
                line,
            );
        };
        let depth = target.finally_depth.min(ctx.finallys.len());
        let frames: Vec<FinallyFrame<'a>> = ctx.finallys[depth..].iter().rev().cloned().collect();
        let active = ctx.pending.clone();
        let drop_from = target.pending_depth.min(active.len());
        let from_finally = ctx.finally_body_loop_depths.last().copied()
            == Some(ctx.loops.len());
        let safepoint = !from_finally;
        let safepoint_error = if safepoint {
            match frames.last() {
                Some(frame) => frame.outer_ctx.error_target,
                None => ctx.error_target,
            }
        } else {
            None
        };
        self.run_finally_chain(
            &frames,
            active,
            None,
            FinalAction::Jump {
                target: target.continue_target,
                args: target.continue_args,
                drop_from,
                safepoint,
                waive_safepoint: from_finally,
                safepoint_error,
            },
            line,
        )
    }

    pub(super) fn emit_throw(&mut self, value: Operand, line: Line, ctx: &FlowCtx<'a>) {
        if ctx.error_target.is_some() {
            // Inside a try/finally region, throw conversion must happen at
            // runtime so strings become error values and non-throwable values
            // raise the catchable type error through the same error edge.
            self.emit_inst(InstKind::Throw(value), Vec::new(), line, ctx);
            self.set_term(Terminator::Unreachable);
            return;
        }
        for slot in ctx.state_slots.iter().rev().copied() {
            self.emit_clear_slot(slot, line);
        }
        if !ctx.pending.is_empty() {
            self.emit_pending_drops(&ctx.pending, 0, line);
        }
        self.set_term(Terminator::Throw { value, line });
    }

    fn none_const_operand(&mut self) -> Operand {
        let index = self
            .function
            .constants
            .iter()
            .position(|value| matches!(value, levitas_core::value::Value::None));
        let id = match index {
            Some(index) => ConstId(index as u32),
            None => {
                let id = ConstId(self.function.constants.len() as u32);
                self.function
                    .constants
                    .push(levitas_core::value::Value::None);
                id
            }
        };
        Operand::Const(id)
    }

    pub(super) fn emit_clear_slot(&mut self, slot: LocalId, line: Line) {
        let none = self.none_const_operand();
        self.emit_pure(
            InstKind::StoreSlot {
                slot: SlotRef::Local(slot),
                value: none,
            },
            Vec::new(),
            line,
        );
    }

    fn fresh_local(&mut self, hint: &str) -> Result<LocalId, BuildError> {
        let index = self.function.locals.len();
        let id = u16::try_from(index).map_err(|_| BuildError::LocalOverflow)?;
        self.function.locals.push(LocalDecl {
            name: format!("<{hint}:{index}>"),
        });
        Ok(LocalId(id))
    }

    /// Run a chain of cloned `finally` regions (innermost first) and then the
    /// pending final action. `active_pending` lists linear pending values live
    /// at the transfer site; entries from the action's `drop_from` onward are
    /// released once the chain completes normally.
    fn run_finally_chain(
        &mut self,
        frames: &[FinallyFrame<'a>],
        active_pending: Vec<Operand>,
        payload: Option<Operand>,
        action: FinalAction,
        line: Line,
    ) -> Result<(), BuildError> {
        if frames.is_empty() {
            self.emit_pending_drops(&active_pending, action.drop_from(), line);
            match action {
                FinalAction::Jump {
                    target,
                    args,
                    safepoint,
                    waive_safepoint,
                    safepoint_error,
                    ..
                } => {
                    if safepoint {
                        self.emit_safepoint(line, safepoint_error);
                    } else if waive_safepoint {
                        self.emit_waived_safepoint(line);
                    }
                    self.set_term(Terminator::Jump(target, args));
                }
                FinalAction::Return { state_slots, .. } => {
                    for slot in state_slots.iter().rev().copied() {
                        self.emit_clear_slot(slot, line);
                    }
                    self.set_term(Terminator::Return(payload));
                }
                FinalAction::Flow {
                    kind,
                    line: flow_line,
                    state_slots,
                    ..
                } => {
                    if let Some(payload) = payload {
                        if self.operand_class(payload).is_linear() {
                            self.emit_pure(InstKind::Drop(payload), Vec::new(), flow_line);
                        }
                    }
                    for slot in state_slots.iter().rev().copied() {
                        self.emit_clear_slot(slot, flow_line);
                    }
                    self.set_term(Terminator::Flow {
                        kind,
                        line: flow_line,
                    });
                }
                FinalAction::PropagateError { handler, line, .. } => {
                    let payload = payload.expect("error propagation carries payload");
                    if let Some(handler) = handler {
                        self.set_term(Terminator::Jump(handler, vec![payload]));
                    } else {
                        self.set_term(Terminator::Throw {
                            value: payload,
                            line,
                        });
                    }
                }
            }
            return Ok(());
        }

        let frame = frames[0].clone();
        let rest = &frames[1..];
        let payload_class = payload.map(|operand| self.operand_class(operand));
        let payload_param = match payload {
            Some(_) => Some(self.fresh_value(payload_class.unwrap_or(ValueClass::Scalar))?),
            None => None,
        };
        let entry_params = payload_param.into_iter().collect();
        let clone_entry = self.new_block(entry_params)?;
        self.set_term(Terminator::Jump(clone_entry, payload.into_iter().collect()));

        let mut body_ctx = (*frame.outer_ctx).clone();
        body_ctx.pending = active_pending.clone();
        body_ctx.finally_body_loop_depths.push(body_ctx.loops.len());
        let payload_is_linear = payload_param.is_some_and(|param| {
            self.function
                .value_classes
                .get(&param)
                .is_some_and(|class| class.is_linear())
        });
        if payload_is_linear {
            body_ctx
                .pending
                .push(Operand::Value(payload_param.expect("payload param")));
        }

        let outer_drop_from = frame
            .outer_ctx
            .error_pending_depth
            .min(active_pending.len());
        let landing_param = self.fresh_value(ValueClass::Owned)?;
        let landing = self.new_block(vec![landing_param])?;
        body_ctx.error_target = Some(landing);
        body_ctx.error_pending_depth = body_ctx.pending.len();

        self.renames.push(HashMap::new());
        self.current = Some(clone_entry);
        let result = self.lower_region(frame.region, &body_ctx);
        self.renames.pop();
        result?;

        if self.current.is_some() {
            let landing_used = self.blocks.iter().any(|block| {
                block
                    .insts
                    .iter()
                    .any(|inst| inst.error_edge == Some(landing))
            });
            let next_payload = if payload_is_linear && landing_used {
                let param = payload_param.expect("linear payload has a block parameter");
                let class = self
                    .function
                    .value_classes
                    .get(&param)
                    .copied()
                    .unwrap_or(ValueClass::Owned);
                let clone = self.fresh_value(class)?;
                self.emit_pure(
                    InstKind::Clone(Operand::Value(param)),
                    vec![clone],
                    line,
                );
                Some(Operand::Value(clone))
            } else {
                payload_param.map(Operand::Value)
            };
            self.run_finally_chain(rest, active_pending, next_payload, action, line)?;
        }

        // Error landing for this finally clone: drop pending values whose
        // scopes are exited when forwarding to the outer handler, then forward
        // the error value.
        self.current = Some(landing);
        let drops: Vec<Operand> = body_ctx.pending[outer_drop_from..]
            .iter()
            .rev()
            .copied()
            .collect();
        for operand in drops {
            self.emit_pure(InstKind::Drop(operand), Vec::new(), Line::INTERNAL);
        }
        if let Some(handler) = frame.outer_ctx.error_target {
            self.set_term(Terminator::Jump(
                handler,
                vec![Operand::Value(landing_param)],
            ));
        } else {
            self.set_term(Terminator::Throw {
                value: Operand::Value(landing_param),
                line: Line::INTERNAL,
            });
        }
        self.current = None;
        Ok(())
    }

    // ---- HIR instruction lowering -----------------------------------------


    pub(super) fn create_edge_block(
        &mut self,
        target: BlockId,
        arg_count: usize,
        drops: &[ValueId],
    ) -> Result<BlockId, BuildError> {
        let mut params = Vec::with_capacity(arg_count);
        for index in 0..arg_count {
            let target_param = self
                .blocks
                .get(target.index())
                .and_then(|block| block.params.get(index))
                .copied();
            let class = target_param
                .and_then(|param| self.function.value_classes.get(&param).copied())
                .unwrap_or(ValueClass::Scalar);
            params.push(self.fresh_value(class)?);
        }
        let mut insts = Vec::with_capacity(drops.len());
        for &value in drops {
            insts.push(Inst::new(
                self.cleanup_inst(value),
                Vec::new(),
                Line::INTERNAL,
            ));
        }
        let args = params.iter().map(|&param| Operand::Value(param)).collect();
        let id = BlockId(
            u32::try_from(self.blocks.len()).map_err(|_| BuildError::BlockOverflow)?,
        );
        self.blocks
            .push(Block::new(params, insts, Terminator::Jump(target, args)));
        self.terminated.push(true);
        Ok(id)
    }

    pub(super) fn create_error_bridge(
        &mut self,
        target: BlockId,
        drops: &[ValueId],
    ) -> Result<BlockId, BuildError> {
        let target_param = self
            .blocks
            .get(target.index())
            .and_then(|block| block.params.first())
            .copied();
        let class = target_param
            .and_then(|param| self.function.value_classes.get(&param).copied())
            .unwrap_or(ValueClass::Owned);
        let param = self.fresh_value(class)?;
        let mut insts = Vec::with_capacity(drops.len());
        for &value in drops {
            insts.push(Inst::new(
                self.cleanup_inst(value),
                Vec::new(),
                Line::INTERNAL,
            ));
        }
        let id = BlockId(
            u32::try_from(self.blocks.len()).map_err(|_| BuildError::BlockOverflow)?,
        );
        self.blocks.push(Block::new(
            vec![param],
            insts,
            Terminator::Jump(target, vec![Operand::Value(param)]),
        ));
        self.terminated.push(true);
        Ok(id)
    }

    // ---- unreachable-block compaction -------------------------------------

}


// ---- tests -------------------------------------------------------------------

#[cfg(test)]
mod tests;
