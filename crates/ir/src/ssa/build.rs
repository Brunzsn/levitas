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
use crate::hir::{
    BindTarget, HirFunction, HirInst, HirInstKind, HirStmt, Region,
};
use levitas_core::ops::UnaryOp;
use std::collections::{BTreeMap, BTreeSet, HashMap};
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
struct LoopTarget {
    break_target: BlockId,
    continue_target: BlockId,
    continue_args: Vec<Operand>,
    /// Number of enclosing `finally` frames when the loop was entered; break
    /// and continue only run finally frames added after this depth.
    finally_depth: usize,
    /// Number of live pending values when the loop was entered; break and
    /// continue only drop pending values added after this depth.
    pending_depth: usize,
}

#[derive(Clone)]
struct FinallyFrame<'a> {
    region: &'a Region,
    /// Lexical context immediately outside this try statement.
    outer_ctx: Rc<FlowCtx<'a>>,
}

#[derive(Clone)]
struct FlowCtx<'a> {
    loops: Vec<LoopTarget>,
    finallys: Vec<FinallyFrame<'a>>,
    /// Linear synthetic pending values (return/error completion payloads)
    /// currently live in this scope. They must be dropped or forwarded once.
    pending: Vec<Operand>,
    /// Hidden iteration-state slots of currently active primitive `For`
    /// loops; abrupt exits clear them so loop snapshots are released.
    state_slots: Vec<LocalId>,
    /// Innermost active error landing block (always has one block parameter).
    error_target: Option<BlockId>,
    /// Prefix length of `pending` whose scopes contain `error_target`; pending
    /// entries at or after this index are exited when transferring to it.
    error_pending_depth: usize,
    /// Loop-stack depths at entry to each currently lowered finally clone
    /// body (SPEC 6.7): a `continue` at the same stack depth is lexically
    /// inside the finally body and overrides pending cancellation.
    finally_body_loop_depths: Vec<usize>,
}

impl<'a> FlowCtx<'a> {
    fn root() -> Self {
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
enum FinalAction {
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
    fn drop_from(&self) -> usize {
        match self {
            Self::Jump { drop_from, .. }
            | Self::Return { drop_from, .. }
            | Self::Flow { drop_from, .. }
            | Self::PropagateError { drop_from, .. } => *drop_from,
        }
    }
}

struct Builder<'a> {
    body: &'a Region,
    function: CFunction,
    blocks: Vec<Block>,
    terminated: Vec<bool>,
    entry: BlockId,
    current: Option<BlockId>,
    next_value: u32,
    /// Value-id remapping frames for cloned `finally` bodies. The top frame is
    /// the innermost clone; an empty stack preserves HIR value ids unchanged.
    renames: Vec<HashMap<ValueId, ValueId>>,
    /// Linear temporaries produced by a default-parameter prologue, keyed to
    /// hidden local slots that keep them alive until the first falling body
    /// statement boundary (matching legacy pre-body temp clearing).
    default_temp_slots: HashMap<ValueId, LocalId>,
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
        self.prune_unreachable();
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
            self.repair_linear_ownership()?;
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

    fn fresh_value(&mut self, class: ValueClass) -> Result<ValueId, BuildError> {
        let id = ValueId(self.next_value);
        self.next_value = self
            .next_value
            .checked_add(1)
            .ok_or(BuildError::ValueIdOverflow)?;
        self.function.annotate_value(id, class);
        Ok(id)
    }

    fn new_block(&mut self, params: Vec<ValueId>) -> Result<BlockId, BuildError> {
        let id = u32::try_from(self.blocks.len()).map_err(|_| BuildError::BlockOverflow)?;
        self.blocks
            .push(Block::new(params, Vec::new(), Terminator::Unreachable));
        self.terminated.push(false);
        Ok(BlockId(id))
    }

    fn set_term(&mut self, term: Terminator) {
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

    fn resolve_operand(&self, operand: Operand) -> Operand {
        match operand {
            Operand::Value(value) => Operand::Value(self.resolve_value(value)),
            Operand::Const(id) => Operand::Const(id),
        }
    }

    fn resolve_operands(&self, operands: &[Operand]) -> Vec<Operand> {
        operands
            .iter()
            .map(|operand| self.resolve_operand(*operand))
            .collect()
    }

    fn resolve_place(&self, place: &Place) -> Place {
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

    fn resolve_method_receiver(&self, receiver: &MethodReceiver) -> MethodReceiver {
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
    fn map_result(&mut self, hir_value: ValueId) -> Result<ValueId, BuildError> {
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

    fn emit_inst(&mut self, kind: InstKind, results: Vec<ValueId>, line: Line, ctx: &FlowCtx<'a>) {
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

    fn emit_pure(&mut self, kind: InstKind, results: Vec<ValueId>, line: Line) {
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

    fn resolve_pattern_id(&mut self, pattern: PatternId) -> Result<PatternId, BuildError> {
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

    fn emit_throw(&mut self, value: Operand, line: Line, ctx: &FlowCtx<'a>) {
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

    fn emit_clear_slot(&mut self, slot: LocalId, line: Line) {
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

    fn lower_inst(&mut self, inst: &HirInst, ctx: &FlowCtx<'a>) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let expected = inst.kind.result_count();
        if inst.results.len() != expected {
            return Err(BuildError::ResultCountMismatch {
                op: hir_inst_name(&inst.kind),
                expected,
                found: inst.results.len(),
                line: inst.line,
            });
        }

        match &inst.kind {
            HirInstKind::Throw(value) => {
                let value = self.resolve_operand(*value);
                self.emit_throw(value, inst.line, ctx);
                Ok(())
            }
            HirInstKind::Raise { kind, message } => {
                if ctx.error_target.is_none() {
                    for slot in ctx.state_slots.iter().rev().copied() {
                        self.emit_clear_slot(slot, inst.line);
                    }
                }
                self.emit_inst(
                    InstKind::Raise {
                        kind: *kind,
                        message: *message,
                    },
                    Vec::new(),
                    inst.line,
                    ctx,
                );
                self.set_term(Terminator::Unreachable);
                Ok(())
            }
            HirInstKind::LoadUndefined(name) => {
                let result = self.map_result(inst.results[0])?;
                if ctx.error_target.is_none() {
                    for slot in ctx.state_slots.iter().rev().copied() {
                        self.emit_clear_slot(slot, inst.line);
                    }
                }
                self.emit_inst(InstKind::LoadUndefined(*name), vec![result], inst.line, ctx);
                self.set_term(Terminator::Unreachable);
                Ok(())
            }
            HirInstKind::Await(task) => {
                let task = self.resolve_operand(*task);
                self.lower_await(task, &inst.results, inst.line, ctx)
            }
            HirInstKind::Unary {
                op: UnaryOp::Await,
                value,
            } => {
                let task = self.resolve_operand(*value);
                self.lower_await(task, &inst.results, inst.line, ctx)
            }
            HirInstKind::ReadPlace(place) => {
                self.lower_read_place(place, &inst.results, inst.line, ctx)
            }
            HirInstKind::TestPattern { pattern, value } => {
                let pattern = self.resolve_pattern_id(*pattern)?;
                let value = self.resolve_operand(*value);
                let results = inst
                    .results
                    .iter()
                    .map(|&value| self.map_result(value))
                    .collect::<Result<Vec<_>, _>>()?;
                self.emit_inst(InstKind::TestPattern { pattern, value }, results, inst.line, ctx);
                Ok(())
            }
            HirInstKind::BindPattern { pattern, value } => {
                let pattern = self.resolve_pattern_id(*pattern)?;
                let value = self.resolve_operand(*value);
                self.emit_inst(InstKind::BindPattern { pattern, value }, Vec::new(), inst.line, ctx);
                Ok(())
            }
            other => {
                let kind = self
                    .convert_inst_kind(other)
                    .expect("special HIR operations handled above");
                let results = inst
                    .results
                    .iter()
                    .map(|&value| self.map_result(value))
                    .collect::<Result<Vec<_>, _>>()?;
                self.emit_inst(kind, results, inst.line, ctx);
                Ok(())
            }
        }
    }

    fn lower_await(
        &mut self,
        task: Operand,
        results: &[ValueId],
        line: Line,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        let resume_param = self.map_result(results[0])?;
        let resume_block = self.new_block(vec![resume_param])?;
        self.set_term(Terminator::Await {
            task,
            resume: (resume_block, resume_param),
            error_edge: ctx.error_target,
            line,
        });
        self.current = Some(resume_block);
        Ok(())
    }

    fn lower_read_place(
        &mut self,
        place: &Place,
        results: &[ValueId],
        line: Line,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        let final_value = self.map_result(results[0])?;
        if place.segments.is_empty() {
            self.emit_inst(InstKind::LoadSlot(place.root), vec![final_value], line, ctx);
            return Ok(());
        }

        let first = self.fresh_value(ValueClass::Owned)?;
        self.emit_inst(InstKind::LoadSlot(place.root), vec![first], line, ctx);
        let mut current = first;
        let last_index = place.segments.len() - 1;
        for (index, segment) in place.segments.iter().enumerate() {
            let is_last = index == last_index;
            let out_value = if is_last {
                final_value
            } else {
                self.fresh_value(ValueClass::Owned)?
            };
            let kind = match segment {
                PlaceSegment::Index(operand) => InstKind::Index {
                    base: Operand::Value(current),
                    key: self.resolve_operand(*operand),
                },
                PlaceSegment::Attr(name) => InstKind::GetAttr {
                    base: Operand::Value(current),
                    attr: *name,
                    export: None,
                },
            };
            self.emit_inst(kind, vec![out_value], line, ctx);
            // The synthetic load/segment intermediate is released after the
            // next segment borrows it.
            self.emit_pure(InstKind::Drop(Operand::Value(current)), Vec::new(), line);
            if !is_last {
                current = out_value;
            }
        }
        Ok(())
    }

    fn convert_inst_kind(&self, kind: &HirInstKind) -> Option<InstKind> {
        Some(match kind {
            HirInstKind::Const(id) => InstKind::Const(*id),
            HirInstKind::List(operands) => InstKind::MakeList(self.resolve_operands(operands)),
            HirInstKind::Map(pairs) => InstKind::MakeMap(
                pairs
                    .iter()
                    .map(|(key, value)| (self.resolve_operand(*key), self.resolve_operand(*value)))
                    .collect(),
            ),
            HirInstKind::MakeClosure(child) => InstKind::MakeClosure(*child),
            HirInstKind::LoadLocal(local) => InstKind::LoadSlot(SlotRef::Local(*local)),
            HirInstKind::StoreLocal { local, value } => InstKind::StoreSlot {
                slot: SlotRef::Local(*local),
                value: self.resolve_operand(*value),
            },
            HirInstKind::LoadCapture(capture) => InstKind::LoadSlot(SlotRef::Capture(*capture)),
            HirInstKind::LoadGlobal(global) => InstKind::LoadSlot(SlotRef::Global(*global)),
            HirInstKind::StoreGlobal { global, value } => InstKind::StoreSlot {
                slot: SlotRef::Global(*global),
                value: self.resolve_operand(*value),
            },
            HirInstKind::LoadImport { slot, name } => InstKind::LoadSlot(SlotRef::Import {
                slot: *slot,
                name: *name,
            }),
            HirInstKind::LoadName(name) => InstKind::LoadSlot(SlotRef::Name(*name)),
            HirInstKind::Unary { op, value } => InstKind::Unary {
                op: *op,
                value: self.resolve_operand(*value),
            },
            HirInstKind::Binary { op, lhs, rhs } => InstKind::Binary {
                op: *op,
                lhs: self.resolve_operand(*lhs),
                rhs: self.resolve_operand(*rhs),
            },
            HirInstKind::Truthy(value) => InstKind::Truthy(self.resolve_operand(*value)),
            HirInstKind::Index { base, key } => InstKind::Index {
                base: self.resolve_operand(*base),
                key: self.resolve_operand(*key),
            },
            HirInstKind::GetAttr { base, attr, export } => InstKind::GetAttr {
                base: self.resolve_operand(*base),
                attr: *attr,
                export: *export,
            },
            HirInstKind::Slice { base, bounds } => InstKind::Slice {
                base: self.resolve_operand(*base),
                bounds: SliceBounds {
                    start: bounds.start.map(|operand| self.resolve_operand(operand)),
                    stop: bounds.stop.map(|operand| self.resolve_operand(operand)),
                    step: bounds.step.map(|operand| self.resolve_operand(operand)),
                },
            },
            HirInstKind::Format(parts) => InstKind::Format(
                parts
                    .iter()
                    .map(|part| match part {
                        FormatPart::Text(text) => FormatPart::Text(text.clone()),
                        FormatPart::Value(operand) => {
                            FormatPart::Value(self.resolve_operand(*operand))
                        }
                    })
                    .collect(),
            ),
            HirInstKind::ParamBound(index) => InstKind::ParamBound(*index),
            HirInstKind::CheckConstructHead(head) => {
                InstKind::CheckConstructHead(self.resolve_operand(*head))
            }
            HirInstKind::PrepareConstructHead { head, name } => {
                InstKind::PrepareConstructHead {
                    head: self.resolve_operand(*head),
                    name: *name,
                }
            }
            HirInstKind::Construct { head, fields } => InstKind::Construct {
                head: match head {
                    ConstructHead::Value(value) => {
                        ConstructHead::Value(self.resolve_operand(*value))
                    }
                    ConstructHead::Dotted {
                        head,
                        variant_selected,
                        variant,
                    } => ConstructHead::Dotted {
                        head: self.resolve_operand(*head),
                        variant_selected: self.resolve_operand(*variant_selected),
                        variant: *variant,
                    },
                },
                fields: fields
                    .iter()
                    .map(|(name, value)| (*name, self.resolve_operand(*value)))
                    .collect(),
            },
            HirInstKind::Call {
                callee,
                args,
                kwargs,
            } => InstKind::Call {
                callee: self.resolve_operand(*callee),
                args: self.resolve_operands(args),
                kwargs: kwargs
                    .iter()
                    .map(|(name, value)| (*name, self.resolve_operand(*value)))
                    .collect(),
            },
            HirInstKind::MethodCall {
                receiver,
                method,
                method_id,
                method_flags,
                args,
                kwargs,
                export,
            } => InstKind::MethodCall {
                receiver: self.resolve_method_receiver(receiver),
                method: *method,
                method_id: *method_id,
                method_flags: *method_flags,
                args: self.resolve_operands(args),
                kwargs: kwargs
                    .iter()
                    .map(|(name, value)| (*name, self.resolve_operand(*value)))
                    .collect(),
                export: *export,
            },
            HirInstKind::Await(_) => return None,
            HirInstKind::AssignPlace { place, value, op } => InstKind::AssignPlace {
                place: self.resolve_place(place),
                value: self.resolve_operand(*value),
                op: *op,
            },
            HirInstKind::TestPattern { pattern, value } => InstKind::TestPattern {
                pattern: *pattern,
                value: self.resolve_operand(*value),
            },
            HirInstKind::BindPattern { pattern, value } => InstKind::BindPattern {
                pattern: *pattern,
                value: self.resolve_operand(*value),
            },
            HirInstKind::ResolveVariantHead {
                head,
                variant,
                fields,
            } => InstKind::ResolveVariantHead {
                head: self.resolve_operand(*head),
                variant: *variant,
                fields: fields.clone(),
            },
            HirInstKind::NoMatch(value) => InstKind::NoMatch(self.resolve_operand(*value)),
            HirInstKind::ValidateMapKey(value) => {
                InstKind::ValidateMapKey(self.resolve_operand(*value))
            }
            HirInstKind::ValidateEnumerate(value) => {
                InstKind::ValidateEnumerate(self.resolve_operand(*value))
            }
            HirInstKind::RangePrepare { start, stop, step } => InstKind::RangePrepare {
                start: self.resolve_operand(*start),
                stop: self.resolve_operand(*stop),
                step: step.map(|operand| self.resolve_operand(operand)),
            },
            HirInstKind::RangeNext { state } => {
                InstKind::RangeNext { state: self.resolve_operand(*state) }
            }
            HirInstKind::ReadPlace(_)
            | HirInstKind::Raise { .. }
            | HirInstKind::Throw(_)
            | HirInstKind::LoadUndefined(_) => return None,
        })
    }

    // ---- ownership/linear-value repair ------------------------------------

    fn cleanup_inst(&self, value: ValueId) -> InstKind {
        if let Some(&local) = self.default_temp_slots.get(&value) {
            InstKind::StoreSlot {
                slot: SlotRef::Local(local),
                value: Operand::Value(value),
            }
        } else {
            InstKind::Drop(Operand::Value(value))
        }
    }

    fn repair_linear_ownership(&mut self) -> Result<(), BuildError> {
        // 1. Wrap linear Branch conditions with `Truthy` so the branch
        //    condition itself is a scalar operand and the original linear
        //    value can die before the branch terminator.
        for bi in 0..self.blocks.len() {
            let linear_cond = match &self.blocks[bi].term {
                Terminator::Branch {
                    cond: old @ Operand::Value(value),
                    ..
                } if self
                    .function
                    .value_classes
                    .get(value)
                    .is_some_and(|class| class.is_linear()) =>
                {
                    Some(*old)
                }
                _ => None,
            };
            if let Some(old) = linear_cond {
                let truthy = self.fresh_value(ValueClass::Scalar)?;
                if let Terminator::Branch { cond, .. } = &mut self.blocks[bi].term {
                    *cond = Operand::Value(truthy);
                }
                self.blocks[bi].insts.push(Inst::new(
                    InstKind::Truthy(old),
                    vec![truthy],
                    Line::INTERNAL,
                ));
            }
        }

        // 2. Collect definitions and use information for linear values.
        let mut linear_defs: BTreeMap<ValueId, (usize, usize, ValueClass)> = BTreeMap::new();
        for (bi, block) in self.blocks.iter().enumerate() {
            for &param in &block.params {
                if let Some(&class) = self.function.value_classes.get(&param) {
                    if class.is_linear() {
                        linear_defs.insert(param, (bi, 0, class));
                    }
                }
            }
            for (ii, inst) in block.insts.iter().enumerate() {
                for &result in &inst.results {
                    if let Some(&class) = self.function.value_classes.get(&result) {
                        if class.is_linear() {
                            linear_defs.insert(result, (bi, ii + 1, class));
                        }
                    }
                }
            }
        }

        let mut borrow_count: BTreeMap<ValueId, usize> = BTreeMap::new();
        let mut consume_count: BTreeMap<ValueId, usize> = BTreeMap::new();
        let mut consume_sites: BTreeMap<ValueId, Vec<(usize, usize)>> = BTreeMap::new();

        for (bi, block) in self.blocks.iter().enumerate() {
            for (ii, inst) in block.insts.iter().enumerate() {
                let mut tmp = inst.kind.clone();
                map_inst_operands(&mut tmp, &mut |operand, mode| {
                    if let Operand::Value(value) = operand {
                        if linear_defs.contains_key(&value) {
                            match mode {
                                LinearUse::Borrow => {
                                    *borrow_count.entry(value).or_insert(0) += 1;
                                }
                                LinearUse::Consume => {
                                    *consume_count.entry(value).or_insert(0) += 1;
                                    consume_sites
                                        .entry(value)
                                        .or_default()
                                        .push((bi, ii + 1));
                                }
                            }
                        }
                    }
                    operand
                });
                if let InstKind::TestPattern { pattern, .. }
                | InstKind::BindPattern { pattern, .. } = &inst.kind
                {
                    if let Some(pattern) = self.function.patterns.get(pattern.index()) {
                        visit_pattern_operand_refs(pattern, &mut |operand| {
                            if let Operand::Value(value) = operand {
                                if linear_defs.contains_key(&value) {
                                    *borrow_count.entry(value).or_insert(0) += 1;
                                }
                            }
                        });
                    }
                }
            }
            let mut tmp = block.term.clone();
            let term_pos = block.insts.len() + 1;
            map_term_operands(&mut tmp, &mut |operand, mode| {
                if let Operand::Value(value) = operand {
                    if linear_defs.contains_key(&value) {
                        match mode {
                            LinearUse::Borrow => {
                                *borrow_count.entry(value).or_insert(0) += 1;
                            }
                            LinearUse::Consume => {
                                *consume_count.entry(value).or_insert(0) += 1;
                                consume_sites
                                    .entry(value)
                                    .or_default()
                                    .push((bi, term_pos));
                            }
                        }
                    }
                }
                operand
            });
        }

        // 3. Decide which values can keep a direct single consuming use and
        //    which need explicit drop handling (all remaining consumes become
        //    Clone + move).
        let mut drop_set: BTreeSet<ValueId> = BTreeSet::new();
        for (&value, &(def_bi, def_pos, _)) in &linear_defs {
            let consumes = consume_count.get(&value).copied().unwrap_or(0);
            let borrows = borrow_count.get(&value).copied().unwrap_or(0);
            if consumes == 1 && borrows == 0 {
                if let Some(sites) = consume_sites.get(&value) {
                    if let Some(&(use_bi, use_pos)) = sites.first() {
                        if use_bi == def_bi && def_pos < use_pos {
                            continue;
                        }
                    }
                }
            }
            if consumes > 1 && borrows == 0 {
                if let Some(sites) = consume_sites.get(&value) {
                    if branch_exclusive_linear_consumes(
                        &self.blocks,
                        value,
                        def_bi,
                        def_pos,
                        sites,
                    ) {
                        continue;
                    }
                }
            }
            drop_set.insert(value);
        }
        if drop_set.is_empty() {
            return Ok(());
        }

        // 4. Rewrite every Consume use of a drop-needed value to consume an
        //    explicit Clone while keeping the original for its cleanup Drop.
        for bi in 0..self.blocks.len() {
            let insts = std::mem::take(&mut self.blocks[bi].insts);
            let mut new_insts = Vec::with_capacity(insts.len() + 4);
            for mut inst in insts {
                let mut pending = Vec::new();
                let mut failed = false;
                {
                    let drop_set = &drop_set;
                    let mut map = |operand: Operand, mode: LinearUse| -> Operand {
                        if mode == LinearUse::Consume {
                            if let Operand::Value(value) = operand {
                                if drop_set.contains(&value) {
                                    let class = self
                                        .function
                                        .value_classes
                                        .get(&value)
                                        .copied()
                                        .unwrap_or(ValueClass::Scalar);
                                    match self.fresh_value(class) {
                                        Ok(clone_value) => {
                                            pending.push(Inst::new(
                                                InstKind::Clone(Operand::Value(value)),
                                                vec![clone_value],
                                                inst.line,
                                            ));
                                            return Operand::Value(clone_value);
                                        }
                                        Err(_) => failed = true,
                                    }
                                }
                            }
                        }
                        operand
                    };
                    map_inst_operands(&mut inst.kind, &mut map);
                }
                if failed {
                    return Err(BuildError::ValueIdOverflow);
                }
                new_insts.extend(pending);
                new_insts.push(inst);
            }
            let clone_line = match &self.blocks[bi].term {
                Terminator::Await { line, .. } => *line,
                _ => Line::INTERNAL,
            };
            let mut term = std::mem::replace(
                &mut self.blocks[bi].term,
                Terminator::Unreachable,
            );
            let mut pending = Vec::new();
            let mut failed = false;
            {
                let drop_set = &drop_set;
                let mut map = |operand: Operand, mode: LinearUse| -> Operand {
                    if mode == LinearUse::Consume {
                        if let Operand::Value(value) = operand {
                            if drop_set.contains(&value) {
                                let class = self
                                    .function
                                    .value_classes
                                    .get(&value)
                                    .copied()
                                    .unwrap_or(ValueClass::Scalar);
                                match self.fresh_value(class) {
                                    Ok(clone_value) => {
                                        pending.push(Inst::new(
                                            InstKind::Clone(Operand::Value(value)),
                                            vec![clone_value],
                                            clone_line,
                                        ));
                                        return Operand::Value(clone_value);
                                    }
                                    Err(_) => failed = true,
                                }
                            }
                        }
                    }
                    operand
                };
                map_term_operands(&mut term, &mut map);
            }
            if failed {
                return Err(BuildError::ValueIdOverflow);
            }
            new_insts.extend(pending);
            self.blocks[bi].insts = new_insts;
            self.blocks[bi].term = term;
        }

        // 5. Compute block-level liveness for the drop-needed values.
        let n = self.blocks.len();
        let mut infos: Vec<LinearBlockInfo> = Vec::with_capacity(n);
        for bi in 0..n {
            let block = &self.blocks[bi];
            let mut info = LinearBlockInfo::default();
            for &param in &block.params {
                if drop_set.contains(&param) {
                    info.defs.insert(param);
                    info.def_pos.insert(param, 0);
                }
            }
            for (ii, inst) in block.insts.iter().enumerate() {
                for &result in &inst.results {
                    if drop_set.contains(&result) {
                        info.defs.insert(result);
                        info.def_pos.insert(result, ii + 1);
                    }
                }
                let mut tmp = inst.kind.clone();
                map_inst_operands(&mut tmp, &mut |operand, _| {
                    if let Operand::Value(value) = operand {
                        if drop_set.contains(&value) {
                            info.uses.insert(value);
                            info.last_use.insert(value, ii + 1);
                        }
                    }
                    operand
                });
                if let InstKind::TestPattern { pattern, .. }
                | InstKind::BindPattern { pattern, .. } = &inst.kind
                {
                    if let Some(pattern) = self.function.patterns.get(pattern.index()) {
                        visit_pattern_operand_refs(pattern, &mut |operand| {
                            if let Operand::Value(value) = operand {
                                if drop_set.contains(&value) {
                                    info.uses.insert(value);
                                    info.last_use.insert(value, ii + 1);
                                }
                            }
                        });
                    }
                }
            }
            let term_pos = block.insts.len() + 1;
            let mut tmp = block.term.clone();
            map_term_operands(&mut tmp, &mut |operand, _| {
                if let Operand::Value(value) = operand {
                    if drop_set.contains(&value) {
                        info.uses.insert(value);
                        info.last_use.insert(value, term_pos);
                    }
                }
                operand
            });
            infos.push(info);
        }

        let edges: Vec<Vec<(EdgeKind, BlockId)>> =
            self.blocks.iter().map(block_edges).collect();
        let mut live_in: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
        let mut live_out: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
        loop {
            let mut changed = false;
            for bi in 0..n {
                let mut out = BTreeSet::new();
                for &(_, target) in &edges[bi] {
                    if let Some(incoming) = live_in.get(target.index()) {
                        out.extend(incoming.iter().copied());
                    }
                }
                let mut incoming = BTreeSet::new();
                for &value in &infos[bi].uses {
                    if !infos[bi].defs.contains(&value) {
                        incoming.insert(value);
                    }
                }
                for &value in &out {
                    if !infos[bi].defs.contains(&value) {
                        incoming.insert(value);
                    }
                }
                if out != live_out[bi] {
                    live_out[bi] = out;
                    changed = true;
                }
                if incoming != live_in[bi] {
                    live_in[bi] = incoming;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        // 6. Plan block-local and edge-local cleanup Drops.
        let mut block_drops: Vec<Vec<(usize, ValueId)>> = vec![Vec::new(); n];
        let mut edge_drops: BTreeMap<(usize, EdgeKind, BlockId), Vec<ValueId>> =
            BTreeMap::new();
        for bi in 0..n {
            let mut active: BTreeSet<ValueId> = infos[bi].defs.clone();
            active.extend(live_in[bi].iter().copied());
            let term_pos = self.blocks[bi].insts.len() + 1;
            for value in active {
                if !drop_set.contains(&value) {
                    continue;
                }
                let is_live_out = live_out[bi].contains(&value);
                if is_live_out {
                    for &(kind, target) in &edges[bi] {
                        let needed = live_in
                            .get(target.index())
                            .is_some_and(|set| set.contains(&value));
                        if !needed {
                            if kind == EdgeKind::AwaitResume {
                                block_drops[target.index()].push((0, value));
                            } else {
                                edge_drops
                                    .entry((bi, kind, target))
                                    .or_default()
                                    .push(value);
                            }
                        }
                    }
                } else {
                    let pos = infos[bi]
                        .last_use
                        .get(&value)
                        .copied()
                        .or_else(|| infos[bi].def_pos.get(&value).copied());
                    if let Some(pos) = pos {
                        if pos == term_pos {
                            for &(kind, target) in &edges[bi] {
                                if kind == EdgeKind::AwaitResume {
                                    block_drops[target.index()].push((0, value));
                                } else {
                                    edge_drops
                                        .entry((bi, kind, target))
                                        .or_default()
                                        .push(value);
                                }
                            }
                        } else {
                            block_drops[bi].push((pos, value));
                        }
                    }
                }
            }
        }

        // 7. Apply block-local drops (stable position order, reverse value
        //    creation order at each cleanup point).
        for bi in 0..n {
            let mut drops = std::mem::take(&mut block_drops[bi]);
            drops.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1 .0.cmp(&a.1 .0)));
            let insts = std::mem::take(&mut self.blocks[bi].insts);
            let len = insts.len();
            let mut new_insts = Vec::with_capacity(len + drops.len());
            let mut drop_index = 0usize;
            for pos in 0..=len {
                while drop_index < drops.len() && drops[drop_index].0 == pos {
                    let value = drops[drop_index].1;
                    new_insts.push(Inst::new(
                        self.cleanup_inst(value),
                        Vec::new(),
                        Line::INTERNAL,
                    ));
                    drop_index += 1;
                }
                if pos < len {
                    new_insts.push(insts[pos].clone());
                }
            }
            self.blocks[bi].insts = new_insts;
        }

        // 8. Apply edge-local drops with edge blocks, and retarget error,
        //    switch, branch, and jump edges deterministically.
        for bi in 0..n {
            let mut block_edge_drops: BTreeMap<(EdgeKind, BlockId), Vec<ValueId>> =
                BTreeMap::new();
            for key in edge_drops.keys() {
                if key.0 == bi {
                    block_edge_drops
                        .entry((key.1, key.2))
                        .or_default()
                        .extend(edge_drops[key].iter().copied());
                }
            }
            for drops in block_edge_drops.values_mut() {
                drops.sort_by(|a, b| b.0.cmp(&a.0));
                drops.dedup();
            }
            let inst_error_drops: BTreeMap<BlockId, Vec<ValueId>> = block_edge_drops
                .iter()
                .filter_map(|((kind, target), drops)| {
                    (*kind == EdgeKind::InstError).then(|| (*target, drops.clone()))
                })
                .collect();
            if !inst_error_drops.is_empty() {
                let mut bridges: BTreeMap<BlockId, BlockId> = BTreeMap::new();
                for (&target, drops) in &inst_error_drops {
                    let bridge = self.create_error_bridge(target, drops)?;
                    bridges.insert(target, bridge);
                }
                for inst in &mut self.blocks[bi].insts {
                    if let Some(target) = inst.error_edge {
                        if let Some(&bridge) = bridges.get(&target) {
                            inst.error_edge = Some(bridge);
                        }
                    }
                }
            }
            // Terminator edges.
            let term = self.blocks[bi].term.clone();
            let mut new_term = term;
            match &mut new_term {
                Terminator::Jump(target, args) => {
                    if let Some(drops) =
                        block_edge_drops.get(&(EdgeKind::Jump, *target))
                    {
                        // Move a pending loop safepoint marker onto the drop
                        // bridge so drops run before the cancellation/collector
                        // check and the new back-edge block carries the marker.
                        let moved_safepoint = self.blocks[bi].insts.last().and_then(|inst| {
                            matches!(inst.kind, InstKind::Safepoint | InstKind::SafepointWaived)
                                .then_some(())
                        });
                        let marker = if moved_safepoint.is_some() {
                            self.blocks[bi].insts.pop()
                        } else {
                            None
                        };
                        let bridge = self.create_edge_block(*target, args.len(), drops)?;
                        if let Some(marker) = marker {
                            self.blocks[bridge.index()].insts.push(marker);
                        }
                        *target = bridge;
                    }
                }
                Terminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    if let Some(drops) =
                        block_edge_drops.get(&(EdgeKind::BranchThen, then_target.0))
                    {
                        let bridge =
                            self.create_edge_block(then_target.0, then_target.1.len(), drops)?;
                        then_target.0 = bridge;
                    }
                    if let Some(drops) =
                        block_edge_drops.get(&(EdgeKind::BranchElse, else_target.0))
                    {
                        let bridge =
                            self.create_edge_block(else_target.0, else_target.1.len(), drops)?;
                        else_target.0 = bridge;
                    }
                }
                Terminator::Switch { cases, default, .. } => {
                    for (case_index, case) in cases.iter_mut().enumerate() {
                        if let Some(drops) = block_edge_drops
                            .get(&(EdgeKind::SwitchCase(case_index), case.target))
                        {
                            let bridge =
                                self.create_edge_block(case.target, case.args.len(), drops)?;
                            case.target = bridge;
                        }
                    }
                    if let Some(drops) =
                        block_edge_drops.get(&(EdgeKind::SwitchDefault, default.0))
                    {
                        let bridge =
                            self.create_edge_block(default.0, default.1.len(), drops)?;
                        default.0 = bridge;
                    }
                }
                Terminator::Await { error_edge, .. } => {
                    if let Some(target) = *error_edge {
                        if let Some(drops) =
                            block_edge_drops.get(&(EdgeKind::AwaitError, target))
                        {
                            let bridge = self.create_error_bridge(target, drops)?;
                            *error_edge = Some(bridge);
                        }
                    }
                }
                Terminator::Return(_)
                | Terminator::Flow { .. }
                | Terminator::Throw { .. }
                | Terminator::Unreachable => {}
            }
            self.blocks[bi].term = new_term;
        }
        Ok(())
    }

    fn create_edge_block(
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

    fn create_error_bridge(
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

    fn prune_unreachable(&mut self) {
        let n = self.blocks.len();
        let mut reachable = vec![false; n];
        let mut stack = vec![self.entry.index()];
        while let Some(index) = stack.pop() {
            if index >= n || reachable[index] {
                continue;
            }
            reachable[index] = true;
            let mut successors = Vec::new();
            collect_successors(&self.blocks[index], &mut successors);
            for target in successors {
                let target = target.index();
                if target < n && !reachable[target] {
                    stack.push(target);
                }
            }
        }

        let mut map: Vec<Option<BlockId>> = vec![None; n];
        let mut blocks = Vec::new();
        let mut terminated = Vec::new();
        for index in 0..n {
            if reachable[index] {
                map[index] = Some(BlockId(blocks.len() as u32));
                blocks.push(self.blocks[index].clone());
                terminated.push(self.terminated[index]);
            }
        }

        let remap = |target: BlockId| -> BlockId {
            map[target.index()].expect("terminator target must be reachable")
        };
        for block in &mut blocks {
            match &mut block.term {
                Terminator::Jump(target, _) => *target = remap(*target),
                Terminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    then_target.0 = remap(then_target.0);
                    else_target.0 = remap(else_target.0);
                }
                Terminator::Switch { cases, default, .. } => {
                    for case in cases {
                        case.target = remap(case.target);
                    }
                    default.0 = remap(default.0);
                }
                Terminator::Await {
                    resume, error_edge, ..
                } => {
                    resume.0 = remap(resume.0);
                    if let Some(target) = error_edge {
                        *target = remap(*target);
                    }
                }
                Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
            }
            for inst in &mut block.insts {
                if let Some(target) = inst.error_edge {
                    inst.error_edge = Some(remap(target));
                }
            }
        }

        self.blocks = blocks;
        self.terminated = terminated;
        self.entry = map[self.entry.index()].expect("entry block is reachable");
    }
}

fn collect_successors(block: &Block, out: &mut Vec<BlockId>) {
    match &block.term {
        Terminator::Jump(target, _) => out.push(*target),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            out.push(then_target.0);
            out.push(else_target.0);
        }
        Terminator::Switch { cases, default, .. } => {
            for case in cases {
                out.push(case.target);
            }
            out.push(default.0);
        }
        Terminator::Await {
            resume, error_edge, ..
        } => {
            out.push(resume.0);
            if let Some(target) = error_edge {
                out.push(*target);
            }
        }
        Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
    }
    for inst in &block.insts {
        if let Some(target) = inst.error_edge {
            out.push(target);
        }
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinearUse {
    Borrow,
    Consume,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum EdgeKind {
    Jump,
    BranchThen,
    BranchElse,
    SwitchCase(usize),
    SwitchDefault,
    AwaitResume,
    AwaitError,
    InstError,
}

#[derive(Default)]
struct LinearBlockInfo {
    defs: BTreeSet<ValueId>,
    def_pos: BTreeMap<ValueId, usize>,
    uses: BTreeSet<ValueId>,
    last_use: BTreeMap<ValueId, usize>,
}

fn block_edges(block: &Block) -> Vec<(EdgeKind, BlockId)> {
    let mut out = Vec::new();
    match &block.term {
        Terminator::Jump(target, _) => out.push((EdgeKind::Jump, *target)),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            out.push((EdgeKind::BranchThen, then_target.0));
            out.push((EdgeKind::BranchElse, else_target.0));
        }
        Terminator::Switch { cases, default, .. } => {
            for (index, case) in cases.iter().enumerate() {
                out.push((EdgeKind::SwitchCase(index), case.target));
            }
            out.push((EdgeKind::SwitchDefault, default.0));
        }
        Terminator::Await {
            resume, error_edge, ..
        } => {
            out.push((EdgeKind::AwaitResume, resume.0));
            if let Some(target) = *error_edge {
                out.push((EdgeKind::AwaitError, target));
            }
        }
        Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
    }
    for inst in &block.insts {
        if let Some(target) = inst.error_edge {
            out.push((EdgeKind::InstError, target));
        }
    }
    out
}

fn map_place_operands(
    place: &mut Place,
    f: &mut impl FnMut(Operand, LinearUse) -> Operand,
) {
    for segment in &mut place.segments {
        if let PlaceSegment::Index(operand) = segment {
            *operand = f(*operand, LinearUse::Borrow);
        }
    }
}

fn map_slice_operands(
    bounds: &mut SliceBounds,
    f: &mut impl FnMut(Operand, LinearUse) -> Operand,
) {
    if let Some(operand) = bounds.start.as_mut() {
        *operand = f(*operand, LinearUse::Borrow);
    }
    if let Some(operand) = bounds.stop.as_mut() {
        *operand = f(*operand, LinearUse::Borrow);
    }
    if let Some(operand) = bounds.step.as_mut() {
        *operand = f(*operand, LinearUse::Borrow);
    }
}

fn map_inst_operands(
    kind: &mut InstKind,
    f: &mut impl FnMut(Operand, LinearUse) -> Operand,
) {
    match kind {
        InstKind::Const(_)
        | InstKind::ParamBound(_)
        | InstKind::LoadSlot(_)
        | InstKind::MakeClosure(_)
        | InstKind::Safepoint
        | InstKind::SafepointWaived
        | InstKind::CleanupPoint(_)
        | InstKind::ClearRange { .. }
        | InstKind::IterNext { .. }
        | InstKind::Raise { .. }
        | InstKind::LoadUndefined(_) => {}
        InstKind::Clone(operand)
        | InstKind::Truthy(operand)
        | InstKind::Guard(operand)
        | InstKind::CheckConstructHead(operand)
        | InstKind::ValidateMapKey(operand)
        | InstKind::ValidateEnumerate(operand) => {
            *operand = f(*operand, LinearUse::Borrow);
        }
        InstKind::Drop(operand) => *operand = f(*operand, LinearUse::Consume),
        InstKind::StoreSlot { value, .. } => {
            *value = f(*value, LinearUse::Consume);
        }
        InstKind::Unary { value, .. } => *value = f(*value, LinearUse::Borrow),
        InstKind::Binary { lhs, rhs, .. } => {
            *lhs = f(*lhs, LinearUse::Borrow);
            *rhs = f(*rhs, LinearUse::Borrow);
        }
        InstKind::Index { base, key } => {
            *base = f(*base, LinearUse::Borrow);
            *key = f(*key, LinearUse::Borrow);
        }
        InstKind::GetAttr { base, .. } => *base = f(*base, LinearUse::Borrow),
        InstKind::Slice { base, bounds } => {
            *base = f(*base, LinearUse::Borrow);
            map_slice_operands(bounds, f);
        }
        InstKind::Format(parts) => {
            for part in parts {
                if let FormatPart::Value(operand) = part {
                    *operand = f(*operand, LinearUse::Borrow);
                }
            }
        }
        InstKind::MakeList(elems) => {
            for elem in elems {
                *elem = f(*elem, LinearUse::Consume);
            }
        }
        InstKind::MakeMap(pairs) => {
            for (key, value) in pairs {
                *key = f(*key, LinearUse::Consume);
                *value = f(*value, LinearUse::Consume);
            }
        }
        InstKind::PrepareConstructHead { head, .. } => {
            *head = f(*head, LinearUse::Consume);
        }
        InstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(operand) => {
                    *operand = f(*operand, LinearUse::Consume);
                }
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    *head = f(*head, LinearUse::Consume);
                    *variant_selected = f(*variant_selected, LinearUse::Consume);
                }
            }
            for (_, value) in fields {
                *value = f(*value, LinearUse::Consume);
            }
        }
        InstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            *callee = f(*callee, LinearUse::Consume);
            for arg in args {
                *arg = f(*arg, LinearUse::Consume);
            }
            for (_, value) in kwargs {
                *value = f(*value, LinearUse::Consume);
            }
        }
        InstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(operand) => {
                    *operand = f(*operand, LinearUse::Consume);
                }
                MethodReceiver::Place(place) => map_place_operands(place, f),
            }
            for arg in args {
                *arg = f(*arg, LinearUse::Consume);
            }
            for (_, value) in kwargs {
                *value = f(*value, LinearUse::Consume);
            }
        }
        InstKind::AssignPlace { place, value, .. } => {
            map_place_operands(place, f);
            *value = f(*value, LinearUse::Consume);
        }
        InstKind::TestPattern { value, .. } => *value = f(*value, LinearUse::Borrow),
        InstKind::BindPattern { value, .. } => *value = f(*value, LinearUse::Consume),
        InstKind::ResolveVariantHead { head, .. } => *head = f(*head, LinearUse::Borrow),
        InstKind::NoMatch(value) => *value = f(*value, LinearUse::Borrow),
        InstKind::RangePrepare { start, stop, step } => {
            *start = f(*start, LinearUse::Consume);
            *stop = f(*stop, LinearUse::Consume);
            if let Some(operand) = step {
                *operand = f(*operand, LinearUse::Consume);
            }
        }
        InstKind::RangeNext { state } => *state = f(*state, LinearUse::Consume),
        InstKind::IterPrepare { iter, .. } => *iter = f(*iter, LinearUse::Consume),
        InstKind::Throw(value) => *value = f(*value, LinearUse::Consume),
    }
}

fn map_term_operands(
    term: &mut Terminator,
    f: &mut impl FnMut(Operand, LinearUse) -> Operand,
) {
    match term {
        Terminator::Jump(_, args) => {
            for arg in args {
                *arg = f(*arg, LinearUse::Consume);
            }
        }
        Terminator::Branch {
            cond,
            then_target,
            else_target,
        } => {
            *cond = f(*cond, LinearUse::Borrow);
            for arg in &mut then_target.1 {
                *arg = f(*arg, LinearUse::Consume);
            }
            for arg in &mut else_target.1 {
                *arg = f(*arg, LinearUse::Consume);
            }
        }
        Terminator::Switch {
            scrutinee,
            cases,
            default,
        } => {
            *scrutinee = f(*scrutinee, LinearUse::Borrow);
            for case in cases {
                case.value = f(case.value, LinearUse::Borrow);
                for arg in &mut case.args {
                    *arg = f(*arg, LinearUse::Consume);
                }
            }
            for arg in &mut default.1 {
                *arg = f(*arg, LinearUse::Consume);
            }
        }
        Terminator::Return(Some(value)) => {
            *value = f(*value, LinearUse::Consume);
        }
        Terminator::Return(None) | Terminator::Flow { .. } | Terminator::Unreachable => {}
        Terminator::Throw { value, .. } => {
            *value = f(*value, LinearUse::Consume);
        }
        Terminator::Await { task, .. } => {
            *task = f(*task, LinearUse::Borrow);
        }
    }
}

fn visit_pattern_operand_refs(pattern: &Pattern, visit: &mut impl FnMut(Operand)) {
    match pattern {
        Pattern::List(items) => {
            for item in items {
                visit_pattern_operand_refs(item, visit);
            }
        }
        Pattern::Variant {
            fields,
            resolved_head,
            ..
        } => {
            if let Some(operand) = resolved_head {
                visit(*operand);
            }
            for (_, field) in fields {
                visit_pattern_operand_refs(field, visit);
            }
        }
        _ => {}
    }
}

fn hir_inst_name(kind: &HirInstKind) -> &'static str {
    match kind {
        HirInstKind::Const(_) => "Const",
        HirInstKind::List(_) => "List",
        HirInstKind::Map(_) => "Map",
        HirInstKind::MakeClosure(_) => "MakeClosure",
        HirInstKind::LoadLocal(_) => "LoadLocal",
        HirInstKind::StoreLocal { .. } => "StoreLocal",
        HirInstKind::LoadCapture(_) => "LoadCapture",
        HirInstKind::LoadGlobal(_) => "LoadGlobal",
        HirInstKind::StoreGlobal { .. } => "StoreGlobal",
        HirInstKind::LoadImport { .. } => "LoadImport",
        HirInstKind::LoadName(_) => "LoadName",
        HirInstKind::LoadUndefined(_) => "LoadUndefined",
        HirInstKind::ParamBound(_) => "ParamBound",
        HirInstKind::Unary { .. } => "Unary",
        HirInstKind::Binary { .. } => "Binary",
        HirInstKind::Truthy(_) => "Truthy",
        HirInstKind::Index { .. } => "Index",
        HirInstKind::GetAttr { .. } => "GetAttr",
        HirInstKind::Slice { .. } => "Slice",
        HirInstKind::Format(_) => "Format",
        HirInstKind::CheckConstructHead(_) => "CheckConstructHead",
        HirInstKind::PrepareConstructHead { .. } => "PrepareConstructHead",
        HirInstKind::Construct { .. } => "Construct",
        HirInstKind::Call { .. } => "Call",
        HirInstKind::MethodCall { .. } => "MethodCall",
        HirInstKind::Await(_) => "Await",
        HirInstKind::AssignPlace { .. } => "AssignPlace",
        HirInstKind::ReadPlace(_) => "ReadPlace",
        HirInstKind::TestPattern { .. } => "TestPattern",
        HirInstKind::BindPattern { .. } => "BindPattern",
        HirInstKind::ResolveVariantHead { .. } => "ResolveVariantHead",
        HirInstKind::NoMatch(_) => "NoMatch",
        HirInstKind::ValidateMapKey(_) => "ValidateMapKey",
        HirInstKind::ValidateEnumerate(_) => "ValidateEnumerate",
        HirInstKind::RangePrepare { .. } => "RangePrepare",
        HirInstKind::RangeNext { .. } => "RangeNext",
        HirInstKind::Raise { .. } => "Raise",
        HirInstKind::Throw(_) => "Throw",
    }
}

// ---- HIR value-id scan (fresh synthetic ids must never collide) --------------

fn bump_value(max: &mut Option<ValueId>, value: ValueId) {
    if max.is_none_or(|current| value > current) {
        *max = Some(value);
    }
}

fn scan_operand(max: &mut Option<ValueId>, operand: Operand) {
    if let Operand::Value(value) = operand {
        bump_value(max, value);
    }
}

fn scan_place(max: &mut Option<ValueId>, place: &Place) {
    for segment in &place.segments {
        if let PlaceSegment::Index(operand) = segment {
            scan_operand(max, *operand);
        }
    }
}

fn scan_inst(max: &mut Option<ValueId>, inst: &HirInst) {
    for &result in &inst.results {
        bump_value(max, result);
    }
    match &inst.kind {
        HirInstKind::Const(_)
        | HirInstKind::MakeClosure(_)
        | HirInstKind::LoadLocal(_)
        | HirInstKind::LoadCapture(_)
        | HirInstKind::LoadGlobal(_)
        | HirInstKind::LoadImport { .. }
        | HirInstKind::LoadName(_)
        | HirInstKind::LoadUndefined(_)
        | HirInstKind::ParamBound(_)
        | HirInstKind::Raise { .. } => {}
        HirInstKind::List(operands) => {
            for &operand in operands {
                scan_operand(max, operand);
            }
        }
        HirInstKind::Map(pairs) => {
            for &(key, value) in pairs {
                scan_operand(max, key);
                scan_operand(max, value);
            }
        }
        HirInstKind::StoreLocal { value, .. } | HirInstKind::StoreGlobal { value, .. } => {
            scan_operand(max, *value);
        }
        HirInstKind::Unary { value, .. }
        | HirInstKind::Truthy(value)
        | HirInstKind::Await(value)
        | HirInstKind::Throw(value)
        | HirInstKind::NoMatch(value)
        | HirInstKind::ValidateMapKey(value)
        | HirInstKind::ValidateEnumerate(value)
        | HirInstKind::RangeNext { state: value }
        | HirInstKind::CheckConstructHead(value)
        | HirInstKind::PrepareConstructHead { head: value, .. }
        | HirInstKind::ResolveVariantHead { head: value, .. } => scan_operand(max, *value),
        HirInstKind::Binary { lhs, rhs, .. } => {
            scan_operand(max, *lhs);
            scan_operand(max, *rhs);
        }
        HirInstKind::Index { base, key } => {
            scan_operand(max, *base);
            scan_operand(max, *key);
        }
        HirInstKind::GetAttr { base, .. } => scan_operand(max, *base),
        HirInstKind::Slice { base, bounds } => {
            scan_operand(max, *base);
            for operand in [bounds.start, bounds.stop, bounds.step]
                .into_iter()
                .flatten()
            {
                scan_operand(max, operand);
            }
        }
        HirInstKind::Format(parts) => {
            for part in parts {
                if let FormatPart::Value(operand) = part {
                    scan_operand(max, *operand);
                }
            }
        }
        HirInstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(operand) => scan_operand(max, *operand),
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    scan_operand(max, *head);
                    scan_operand(max, *variant_selected);
                }
            }
            for &(_, value) in fields {
                scan_operand(max, value);
            }
        }
        HirInstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            scan_operand(max, *callee);
            for &arg in args {
                scan_operand(max, arg);
            }
            for &(_, value) in kwargs {
                scan_operand(max, value);
            }
        }
        HirInstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(operand) => scan_operand(max, *operand),
                MethodReceiver::Place(place) => scan_place(max, place),
            }
            for &arg in args {
                scan_operand(max, arg);
            }
            for &(_, value) in kwargs {
                scan_operand(max, value);
            }
        }
        HirInstKind::RangePrepare { start, stop, step } => {
            scan_operand(max, *start);
            scan_operand(max, *stop);
            if let Some(step) = step {
                scan_operand(max, *step);
            }
        }
        HirInstKind::AssignPlace { place, value, .. } => {
            scan_place(max, place);
            scan_operand(max, *value);
        }
        HirInstKind::ReadPlace(place) => scan_place(max, place),
        HirInstKind::TestPattern { value, .. } | HirInstKind::BindPattern { value, .. } => {
            scan_operand(max, *value);
        }
    }
}

fn scan_region(max: &mut Option<ValueId>, region: &Region) {
    for stmt in &region.stmts {
        match stmt {
            HirStmt::Inst(inst) => scan_inst(max, inst),
            HirStmt::Bind {
                target,
                value_insts,
                ..
            } => {
                let _ = target;
                for inst in value_insts {
                    scan_inst(max, inst);
                }
            }
            HirStmt::If {
                cond,
                then_region,
                else_region,
                ..
            } => {
                scan_operand(max, *cond);
                scan_region(max, then_region);
                scan_region(max, else_region);
            }
            HirStmt::While { cond, body, .. } => {
                scan_operand(max, *cond);
                scan_region(max, body);
            }
            HirStmt::For {
                pattern: _,
                iter,
                body,
                ..
            } => {
                scan_operand(max, *iter);
                scan_region(max, body);
            }
            HirStmt::ForRange {
                target,
                start,
                stop,
                step,
                body,
                ..
            } => {
                let _ = target;
                scan_operand(max, *start);
                scan_operand(max, *stop);
                if let Some(step) = step {
                    scan_operand(max, *step);
                }
                scan_region(max, body);
            }
            HirStmt::ForEnumerate {
                bind,
                iter,
                body,
                ..
            } => {
                let _ = bind;
                scan_operand(max, *iter);
                scan_region(max, body);
            }
            HirStmt::Match {
                scrutinee,
                arms,
                ..
            } => {
                scan_operand(max, *scrutinee);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        scan_operand(max, guard.value);
                        scan_region(max, &guard.region);
                    }
                    if let Some(result) = arm.result {
                        scan_operand(max, result);
                    }
                    scan_region(max, &arm.body);
                }
            }
            HirStmt::Try {
                try_region,
                catch_binding,
                catch_region,
                finally_region,
                ..
            } => {
                let _ = catch_binding;
                scan_region(max, try_region);
                if let Some(region) = catch_region {
                    scan_region(max, region);
                }
                if let Some(region) = finally_region {
                    scan_region(max, region);
                }
            }
            HirStmt::Return { value: Some(value), .. } => scan_operand(max, *value),
            HirStmt::ReplResult { value, .. } => scan_operand(max, *value),
            HirStmt::Return { value: None, .. }
            | HirStmt::Break { .. }
            | HirStmt::Continue { .. } => {}
            HirStmt::Throw { value, .. } => scan_operand(max, *value),
            HirStmt::Cleanup(_) => {}
            HirStmt::InlineRegion { body, .. } => scan_region(max, body),
        }
    }
}

fn hir_stmt_source_line(stmt: &HirStmt) -> Option<Line> {
    match stmt {
        HirStmt::Inst(inst) => Some(inst.line),
        HirStmt::Bind { line, .. }
        | HirStmt::If { line, .. }
        | HirStmt::While { line, .. }
        | HirStmt::For { line, .. }
        | HirStmt::ForRange { line, .. }
        | HirStmt::ForEnumerate { line, .. }
        | HirStmt::Match { line, .. }
        | HirStmt::Try { line, .. }
        | HirStmt::Return { line, .. }
        | HirStmt::ReplResult { line, .. }
        | HirStmt::Break { line }
        | HirStmt::Continue { line }
        | HirStmt::Throw { line, .. } => Some(*line),
        HirStmt::Cleanup(_) | HirStmt::InlineRegion { .. } => None,
    }
}

fn max_hir_value_id(hir: &HirFunction) -> Option<ValueId> {
    let mut max = hir.value_classes.keys().copied().max();
    scan_region(&mut max, &hir.body);
    max
}

// ---- tests -------------------------------------------------------------------

/// Whether every path from a linear value definition reaches exactly one
/// consumption before any sink/redefinition, and no path can reach two
/// consumption sites. Such values need no Clone/Drop repair: the verifier's
/// per-path linear dataflow accepts the direct consumes (for example a loop
/// item consumed by the body pattern on the next-iteration edge and by the
/// exhaustion drop on the done edge).
fn branch_exclusive_linear_consumes(
    blocks: &[Block],
    _value: ValueId,
    def_bi: usize,
    def_pos: usize,
    sites: &[(usize, usize)],
) -> bool {
    // Keep the direct multi-consume optimization to plain CFGs: any
    // exceptional edge or await error edge can observe a value before its
    // branch-local consume/drop, where Clone/Drop repair is required.
    if blocks.iter().any(|block| {
        block.insts.iter().any(|inst| inst.error_edge.is_some())
            || matches!(
                block.term,
                Terminator::Await {
                    error_edge: Some(_),
                    ..
                }
            )
    }) {
        return false;
    }
    let n = blocks.len();
    let mut positions: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(bi, pos) in sites {
        if bi >= n {
            return false;
        }
        positions[bi].push(pos);
    }
    for list in &mut positions {
        list.sort_unstable();
        if list.windows(2).any(|pair| pair[0] == pair[1]) {
            return false;
        }
    }
    if positions[def_bi].iter().any(|&pos| pos <= def_pos) {
        return false;
    }
    fn dfs(
        blocks: &[Block],
        positions: &[Vec<usize>],
        def_bi: usize,
        block_idx: usize,
        start_pos: usize,
        visiting: &mut [bool],
    ) -> bool {
        if block_idx == def_bi && start_pos == 0 {
            return true;
        }
        if block_idx >= blocks.len() || visiting[block_idx] {
            return false;
        }
        visiting[block_idx] = true;
        let block = &blocks[block_idx];
        for (ii, inst) in block.insts.iter().enumerate() {
            let pos = ii + 1;
            if pos <= start_pos {
                continue;
            }
            if positions[block_idx].binary_search(&pos).is_ok() {
                visiting[block_idx] = false;
                return true;
            }
            if inst.error_edge.is_some() {
                visiting[block_idx] = false;
                return false;
            }
        }
        let term_pos = block.insts.len() + 1;
        if positions[block_idx].binary_search(&term_pos).is_ok() {
            visiting[block_idx] = false;
            return true;
        }
        let ok = match &block.term {
            Terminator::Jump(target, _) => {
                dfs(blocks, positions, def_bi, target.index(), 0, visiting)
            }
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                dfs(blocks, positions, def_bi, then_target.0.index(), 0, visiting)
                    && dfs(blocks, positions, def_bi, else_target.0.index(), 0, visiting)
            }
            Terminator::Switch { cases, default, .. } => {
                cases.iter().all(|case| {
                    dfs(blocks, positions, def_bi, case.target.index(), 0, visiting)
                }) && dfs(blocks, positions, def_bi, default.0.index(), 0, visiting)
            }
            Terminator::Await {
                resume, error_edge, ..
            } => {
                error_edge.is_none()
                    && dfs(blocks, positions, def_bi, resume.0.index(), 0, visiting)
            }
            Terminator::Return(_)
            | Terminator::Flow { .. }
            | Terminator::Throw { .. }
            | Terminator::Unreachable => false,
        };
        visiting[block_idx] = false;
        ok
    }
    let mut visiting = vec![false; n];
    dfs(blocks, &positions, def_bi, def_bi, def_pos, &mut visiting)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir::HirMatchArm;
    use levitas_core::value::Value;

    fn ann(hir: &mut HirFunction, pairs: &[(u32, ValueClass)]) {
        for &(id, class) in pairs {
            hir.annotate_value(ValueId(id), class);
        }
    }

    fn stmt(kind: HirInstKind, results: &[ValueId], line: u32) -> HirStmt {
        HirStmt::Inst(HirInst::new(kind, results.to_vec(), Line::new(line)))
    }

    fn inst(kind: HirInstKind, results: &[ValueId], line: u32) -> HirInst {
        HirInst::new(kind, results.to_vec(), Line::new(line))
    }

    fn build_and_verify(hir: &HirFunction) -> CFunction {
        let function = build_function(hir).expect("build should succeed");
        assert_eq!(verify_function(&function), Ok(()));
        function
    }

    fn build_err(hir: &HirFunction) -> Result<(), BuildError> {
        match build_function(hir) {
            Ok(_) => panic!("expected build error"),
            Err(error) => Err(error),
        }
    }

    fn const_kind() -> HirInstKind {
        HirInstKind::Const(ConstId(0))
    }

    fn local_decls(count: usize) -> Vec<LocalDecl> {
        (0..count)
            .map(|index| LocalDecl {
                name: format!("l{index}"),
            })
            .collect()
    }

    fn find_inst_with_result(function: &CFunction, result: ValueId) -> (BlockId, usize) {
        for (block_index, block) in function.blocks.iter().enumerate() {
            for (inst_index, inst) in block.insts.iter().enumerate() {
                if inst.results.contains(&result) {
                    return (BlockId(block_index as u32), inst_index);
                }
            }
        }
        panic!("no instruction defines {result:?}");
    }

    #[test]
    fn carries_metadata_and_entry_parameters() {
        let mut hir = HirFunction::new("demo");
        hir.is_function = true;
        hir.is_async = false;
        hir.local_decls = local_decls(2);
        hir.params = vec![ParamDecl { default: None,
            name: "l0".into(),
            local: LocalId(0),
            has_default: false,
        }];
        hir.capture_sources = vec![CaptureSource::ParentLocal(LocalId(0))];
        hir.constants = vec![Value::None];
        hir.names = vec!["field".into()];
        hir.patterns = vec![Pattern::Wildcard];
        hir.cleanups = vec![CleanupPoint {
            line: Line::new(9),
            base: 0,
            end: 3,
        }];
        ann(
            &mut hir,
            &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
        );

        hir.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 2),
            HirStmt::Bind { line: Line::INTERNAL,
                target: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
                value_insts: vec![inst(const_kind(), &[ValueId(1)], 3)],
            },
            HirStmt::Return{ value: Some(Operand::Value(ValueId(0))), line: Line::INTERNAL },
        ]);

        let function = build_and_verify(&hir);
        assert_eq!(function.name, "demo");
        assert!(function.is_function);
        assert!(!function.is_async);
        assert_eq!(function.locals, hir.local_decls);
        assert_eq!(function.captures, hir.capture_sources);
        assert_eq!(function.constants, hir.constants);
        assert_eq!(function.names, hir.names);
        assert_eq!(function.patterns, hir.patterns);
        assert_eq!(function.cleanups, hir.cleanups);
        assert_eq!(function.entry, BlockId(0));
        assert_eq!(function.params.len(), 1);
        assert_eq!(function.blocks[0].params, function.params);
        assert_eq!(
            function.value_class(function.params[0]),
            Some(ValueClass::Owned)
        );

        let entry = &function.blocks[0];
        assert!(matches!(
            &entry.insts[0].kind,
            InstKind::StoreSlot {
                slot: SlotRef::Local(LocalId(0)),
                value: Operand::Value(value),
            } if *value == function.params[0]
        ));
        assert_eq!(entry.insts[0].line, Line::INTERNAL);

        let (block, index) = find_inst_with_result(&function, ValueId(0));
        assert_eq!(block, BlockId(0));
        assert_eq!(function.blocks[0].insts[index].line, Line::new(2));
        assert_eq!(
            function.blocks[0].insts[index].kind,
            InstKind::Const(ConstId(0))
        );

        let (_, index) = find_inst_with_result(&function, ValueId(1));
        assert_eq!(function.blocks[0].insts[index].line, Line::new(3));

        assert!(entry.insts.iter().any(|inst| matches!(
            &inst.kind,
            InstKind::StoreSlot {
                slot: SlotRef::Local(LocalId(1)),
                value: Operand::Value(ValueId(1)),
            } if inst.line == Line::new(3)
        )));
        assert_eq!(
            entry.term,
            Terminator::Return(Some(Operand::Value(ValueId(0))))
        );
    }

    #[test]
    fn lowers_if_else_join_with_branch() {
        let mut hir = HirFunction::new("branchy");
        hir.constants = vec![Value::Bool(true)];
        ann(
            &mut hir,
            &[
                (0, ValueClass::Scalar),
                (1, ValueClass::Scalar),
                (2, ValueClass::Scalar),
                (3, ValueClass::Scalar),
            ],
        );
        hir.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 1),
            HirStmt::If { line: Line::INTERNAL,
                cond: Operand::Value(ValueId(0)),
                then_region: Region::new(vec![stmt(
                    HirInstKind::Binary {
                        op: BinaryOp::Add,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(0)),
                    },
                    &[ValueId(1)],
                    3,
                )]),
                else_region: Region::new(vec![stmt(
                    HirInstKind::Unary {
                        op: UnaryOp::Neg,
                        value: Operand::Value(ValueId(0)),
                    },
                    &[ValueId(2)],
                    4,
                )]),
            },
            stmt(const_kind(), &[ValueId(3)], 6),
        ]);

        let function = build_and_verify(&hir);
        let entry = &function.blocks[0];
        let (then_block, else_block) = match &entry.term {
            Terminator::Branch {
                cond,
                then_target,
                else_target,
            } => {
                assert_eq!(*cond, Operand::Value(ValueId(0)));
                assert!(then_target.1.is_empty());
                assert!(else_target.1.is_empty());
                (then_target.0, else_target.0)
            }
            other => panic!("expected Branch, got {other:?}"),
        };
        let then_join = match &function.blocks[then_block.index()].term {
            Terminator::Jump(join, args) => {
                assert!(args.is_empty());
                *join
            }
            other => panic!("expected then Jump, got {other:?}"),
        };
        let else_join = match &function.blocks[else_block.index()].term {
            Terminator::Jump(join, args) => {
                assert!(args.is_empty());
                *join
            }
            other => panic!("expected else Jump, got {other:?}"),
        };
        assert_eq!(then_join, else_join);
        let join = &function.blocks[then_join.index()];
        assert!(join.params.is_empty());
        assert_eq!(join.insts.len(), 1);
        assert_eq!(join.insts[0].results, vec![ValueId(3)]);
        assert_eq!(join.insts[0].line, Line::new(6));
        assert_eq!(join.term, Terminator::Return(None));

        let then_inst = &function.blocks[then_block.index()].insts[0];
        assert_eq!(then_inst.line, Line::new(3));
        assert_eq!(then_inst.results, vec![ValueId(1)]);
        let else_inst = &function.blocks[else_block.index()].insts[0];
        assert_eq!(else_inst.line, Line::new(4));
        assert_eq!(else_inst.results, vec![ValueId(2)]);
    }

    #[test]
    fn lowers_while_with_block_parameter_and_backedge_safepoint() {
        let mut hir = HirFunction::new("looper");
        hir.constants = vec![Value::Bool(true)];
        ann(
            &mut hir,
            &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
        );
        hir.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 1),
            HirStmt::While { line: Line::INTERNAL,
                cond: Operand::Value(ValueId(0)),
                body: Region::new(vec![stmt(const_kind(), &[ValueId(1)], 4)]),
            },
        ]);

        let function = build_and_verify(&hir);
        let entry = &function.blocks[0];
        let header_id = match &entry.term {
            Terminator::Jump(header, args) => {
                assert_eq!(*args, vec![Operand::Value(ValueId(0))]);
                *header
            }
            other => panic!("expected Jump to header, got {other:?}"),
        };
        let header = &function.blocks[header_id.index()];
        assert_eq!(header.params.len(), 1);
        let cond_param = header.params[0];
        assert_eq!(function.value_class(cond_param), Some(ValueClass::Scalar));
        let (body_id, exit_id) = match &header.term {
            Terminator::Branch {
                cond,
                then_target,
                else_target,
            } => {
                assert_eq!(*cond, Operand::Value(cond_param));
                (then_target.0, else_target.0)
            }
            other => panic!("expected header Branch, got {other:?}"),
        };
        let body = &function.blocks[body_id.index()];
        assert!(
            body.insts
                .iter()
                .any(|inst| inst.kind == InstKind::Safepoint)
        );
        match &body.term {
            Terminator::Jump(target, args) => {
                assert_eq!(*target, header_id, "body must jump back to header");
                assert_eq!(*args, vec![Operand::Value(cond_param)]);
            }
            other => panic!("expected loop backedge, got {other:?}"),
        }
        assert_eq!(
            function.blocks[exit_id.index()].term,
            Terminator::Return(None)
        );
    }

    #[test]
    fn lowers_break_and_continue_targets() {
        let mut hir = HirFunction::new("break_continue");
        hir.constants = vec![Value::Bool(true)];
        ann(
            &mut hir,
            &[(0, ValueClass::Scalar), (9, ValueClass::Scalar)],
        );
        hir.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 1),
            HirStmt::While { line: Line::INTERNAL,
                cond: Operand::Value(ValueId(0)),
                body: Region::new(vec![
                    HirStmt::If { line: Line::INTERNAL,
                        cond: Operand::Value(ValueId(0)),
                        then_region: Region::new(vec![HirStmt::Break { line: Line::INTERNAL }]),
                        else_region: Region::default(),
                    },
                    HirStmt::Continue { line: Line::INTERNAL },
                    // Dead statement after Continue must not be lowered.
                    stmt(const_kind(), &[ValueId(9)], 9),
                ]),
            },
        ]);

        let function = build_and_verify(&hir);
        assert!(function.blocks.iter().all(|block| {
            block
                .insts
                .iter()
                .all(|inst| !inst.results.contains(&ValueId(9)))
        }));

        let header_id = match &function.blocks[0].term {
            Terminator::Jump(header, _) => *header,
            other => panic!("expected header jump, got {other:?}"),
        };
        let header = &function.blocks[header_id.index()];
        let (body_id, exit_id) = match &header.term {
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => (then_target.0, else_target.0),
            other => panic!("expected header branch, got {other:?}"),
        };
        let body = &function.blocks[body_id.index()];
        let (then_id, else_id) = match &body.term {
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => (then_target.0, else_target.0),
            other => panic!("expected body branch, got {other:?}"),
        };
        match &function.blocks[then_id.index()].term {
            Terminator::Jump(target, args) => {
                assert_eq!(*target, exit_id);
                assert!(args.is_empty());
            }
            other => panic!("expected break Jump to exit, got {other:?}"),
        }
        let join_id = match &function.blocks[else_id.index()].term {
            Terminator::Jump(target, args) => {
                assert!(args.is_empty());
                *target
            }
            other => panic!("expected else Jump to join, got {other:?}"),
        };
        let join = &function.blocks[join_id.index()];
        assert!(
            join.insts
                .iter()
                .any(|inst| inst.kind == InstKind::Safepoint)
        );
        match &join.term {
            Terminator::Jump(target, args) => {
                assert_eq!(*target, header_id);
                assert_eq!(args.len(), 1);
                assert_eq!(args[0], Operand::Value(header.params[0]));
            }
            other => panic!("expected continue Jump to header, got {other:?}"),
        }
    }

    #[test]
    fn lowers_return_and_throw() {
        let mut hir = HirFunction::new("returns");
        hir.is_function = true;
        hir.constants = vec![Value::Bool(true)];
        ann(&mut hir, &[(0, ValueClass::Scalar)]);
        hir.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 4),
            HirStmt::Return{ value: Some(Operand::Value(ValueId(0))), line: Line::INTERNAL },
        ]);
        let function = build_and_verify(&hir);
        assert_eq!(
            function.blocks[0].term,
            Terminator::Return(Some(Operand::Value(ValueId(0))))
        );

        let mut thrown = HirFunction::new("throws");
        thrown.constants = vec![Value::None];
        ann(&mut thrown, &[(0, ValueClass::Scalar)]);
        thrown.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 2),
            stmt(HirInstKind::Throw(Operand::Value(ValueId(0))), &[], 5),
        ]);
        let thrown_fn = build_and_verify(&thrown);
        assert_eq!(
            thrown_fn.blocks[0].term,
            Terminator::Throw {
                value: Operand::Value(ValueId(0)),
                line: Line::new(5),
            }
        );

        let mut throw_stmt = HirFunction::new("throw_stmt");
        throw_stmt.constants = vec![Value::None];
        ann(&mut throw_stmt, &[(0, ValueClass::Scalar)]);
        throw_stmt.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 1),
            HirStmt::Throw{ value: Operand::Value(ValueId(0)), line: Line::INTERNAL },
        ]);
        let throw_stmt_fn = build_and_verify(&throw_stmt);
        assert_eq!(
            throw_stmt_fn.blocks[0].term,
            Terminator::Throw {
                value: Operand::Value(ValueId(0)),
                line: Line::INTERNAL,
            }
        );
    }

    #[test]
    fn lowers_try_catch_with_error_edge_and_binding() {
        let mut hir = HirFunction::new("try_catch");
        hir.local_decls = local_decls(1);
        hir.constants = vec![Value::Bool(true)];
        ann(
            &mut hir,
            &[
                (0, ValueClass::Scalar),
                (1, ValueClass::Owned),
                (2, ValueClass::Scalar),
                (3, ValueClass::Scalar),
            ],
        );
        let try_region = Region::new(vec![
            stmt(HirInstKind::LoadLocal(LocalId(0)), &[ValueId(0)], 2),
            stmt(
                HirInstKind::Call {
                    callee: Operand::Value(ValueId(0)),
                    args: Vec::new(),
                    kwargs: Vec::new(),
                },
                &[ValueId(1)],
                3,
            ),
            stmt(
                HirInstKind::StoreLocal {
                    local: LocalId(0),
                    value: Operand::Value(ValueId(1)),
                },
                &[],
                4,
            ),
        ]);
        hir.body = Region::new(vec![
            HirStmt::Try { line: Line::INTERNAL,
                try_region,
                catch_binding: Some(BindTarget::Slot(ValueTarget::Local(LocalId(0)))),
                catch_region: Some(Region::new(vec![stmt(const_kind(), &[ValueId(2)], 6)])),
                finally_region: None,
            },
            stmt(const_kind(), &[ValueId(3)], 8),
        ]);

        let function = build_and_verify(&hir);
        let entry = &function.blocks[0];
        let call_inst = entry
            .insts
            .iter()
            .find(|inst| matches!(&inst.kind, InstKind::Call { .. }))
            .expect("call instruction");
        let landing_id = call_inst.error_edge.expect("call error edge");
        let load = entry
            .insts
            .iter()
            .find(|inst| matches!(&inst.kind, InstKind::LoadSlot(SlotRef::Local(LocalId(0)))))
            .expect("local load");
        assert_eq!(load.error_edge, Some(landing_id));

        let landing = &function.blocks[landing_id.index()];
        assert_eq!(landing.params.len(), 1);
        let error_param = landing.params[0];
        assert!(matches!(
            &landing.insts[0].kind,
            InstKind::StoreSlot {
                slot: SlotRef::Local(LocalId(0)),
                value: Operand::Value(value),
            } if *value == error_param
        ));
        let catch_const = landing
            .insts
            .iter()
            .find(|inst| inst.results == vec![ValueId(2)])
            .expect("catch body instruction");
        assert_eq!(catch_const.line, Line::new(6));

        let join_id = match &entry.term {
            Terminator::Jump(join, args) => {
                assert!(args.is_empty());
                *join
            }
            other => panic!("expected try fallthrough Jump, got {other:?}"),
        };
        match &landing.term {
            Terminator::Jump(target, args) => {
                assert_eq!(*target, join_id);
                assert!(args.is_empty());
            }
            other => panic!("expected catch Jump to join, got {other:?}"),
        }
        assert!(
            function.blocks[join_id.index()]
                .insts
                .iter()
                .any(|inst| inst.results == vec![ValueId(3)] && inst.line == Line::new(8))
        );
        assert_eq!(
            function.blocks[join_id.index()].term,
            Terminator::Return(None)
        );
    }

    #[test]
    fn try_catch_without_binding_drops_error_and_routes_throw() {
        let mut hir = HirFunction::new("throw_to_catch");
        hir.is_function = true;
        hir.constants = vec![Value::None];
        hir.body = Region::new(vec![HirStmt::Try { line: Line::INTERNAL,
            try_region: Region::new(vec![stmt(
                HirInstKind::Throw(Operand::Const(ConstId(0))),
                &[],
                3,
            )]),
            catch_binding: None,
            catch_region: Some(Region::default()),
            finally_region: None,
        }]);
        let function = build_and_verify(&hir);
        let entry = &function.blocks[0];
        assert_eq!(entry.term, Terminator::Unreachable);
        let throw_inst = entry
            .insts
            .iter()
            .find(|inst| matches!(inst.kind, InstKind::Throw(_)))
            .expect("throw instruction");
        let landing_id = throw_inst.error_edge.expect("throw error edge");
        let landing = &function.blocks[landing_id.index()];
        assert_eq!(landing.params.len(), 1);
        assert_eq!(
            landing.insts[0].kind,
            InstKind::Drop(Operand::Value(landing.params[0]))
        );
        assert!(
            function
                .blocks
                .iter()
                .all(|block| !matches!(block.term, Terminator::Throw { .. }))
        );
    }

    #[test]
    fn lowers_try_finally_on_normal_and_return_paths() {
        let mut normal = HirFunction::new("finally_normal");
        normal.local_decls = local_decls(1);
        normal.constants = vec![Value::Bool(true)];
        ann(
            &mut normal,
            &[
                (0, ValueClass::Scalar),
                (1, ValueClass::Scalar),
                (2, ValueClass::Scalar),
            ],
        );
        normal.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 1),
            HirStmt::Try { line: Line::INTERNAL,
                try_region: Region::new(vec![stmt(
                    HirInstKind::StoreLocal {
                        local: LocalId(0),
                        value: Operand::Value(ValueId(0)),
                    },
                    &[],
                    2,
                )]),
                catch_binding: None,
                catch_region: None,
                finally_region: Some(Region::new(vec![stmt(const_kind(), &[ValueId(1)], 5)])),
            },
            stmt(const_kind(), &[ValueId(2)], 7),
        ]);
        let normal_fn = build_and_verify(&normal);
        let finally_defs: Vec<_> = normal_fn
            .blocks
            .iter()
            .flat_map(|block| block.insts.iter())
            .filter(|inst| inst.line == Line::new(5))
            .collect();
        assert_eq!(finally_defs.len(), 1);
        assert!(normal_fn.blocks.iter().any(|block| {
            block
                .insts
                .iter()
                .any(|inst| inst.kind == InstKind::Const(ConstId(0)) && inst.line == Line::new(7))
        }));

        let mut ret = HirFunction::new("finally_return");
        ret.is_function = true;
        ret.constants = vec![Value::Bool(true)];
        ret.cleanups = vec![CleanupPoint {
            line: Line::new(6),
            base: 0,
            end: 2,
        }];
        ann(&mut ret, &[(0, ValueClass::Owned), (1, ValueClass::Scalar)]);
        ret.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 2),
            HirStmt::Try { line: Line::INTERNAL,
                try_region: Region::new(vec![HirStmt::Return{ value: Some(Operand::Value(ValueId(0))), line: Line::INTERNAL }]),
                catch_binding: None,
                catch_region: None,
                finally_region: Some(Region::new(vec![
                    HirStmt::Cleanup(CleanupId(0)),
                    stmt(const_kind(), &[ValueId(1)], 6),
                ])),
            },
        ]);
        let ret_fn = build_and_verify(&ret);
        let entry = &ret_fn.blocks[0];
        let clone_id = match &entry.term {
            Terminator::Jump(target, args) => {
                assert_eq!(*args, vec![Operand::Value(ValueId(0))]);
                *target
            }
            other => panic!("expected Jump into finally clone, got {other:?}"),
        };
        let clone = &ret_fn.blocks[clone_id.index()];
        assert_eq!(clone.params.len(), 1);
        assert_eq!(ret_fn.value_class(clone.params[0]), Some(ValueClass::Owned));
        assert_eq!(clone.insts[0].kind, InstKind::CleanupPoint(CleanupId(0)));
        assert_eq!(clone.insts[0].line, Line::new(6));
        assert!(
            clone.insts.iter().any(|inst| inst.line == Line::new(6)
                && matches!(inst.kind, InstKind::Const(ConstId(0))))
        );
        assert_eq!(
            clone.term,
            Terminator::Return(Some(Operand::Value(clone.params[0])))
        );
        assert!(
            !ret_fn
                .blocks
                .iter()
                .flat_map(|block| block.insts.iter())
                .any(|inst| matches!(inst.kind, InstKind::Drop(_)))
        );
    }

    #[test]
    fn finally_override_drops_pending_owned_value() {
        let mut hir = HirFunction::new("finally_override");
        hir.is_function = true;
        hir.constants = vec![Value::Bool(true), Value::Bool(false)];
        ann(
            &mut hir,
            &[
                (0, ValueClass::Owned),
                (1, ValueClass::Scalar),
                (2, ValueClass::Scalar),
            ],
        );
        hir.body = Region::new(vec![
            stmt(HirInstKind::Const(ConstId(0)), &[ValueId(0)], 1),
            stmt(HirInstKind::Const(ConstId(1)), &[ValueId(1)], 2),
            stmt(HirInstKind::Const(ConstId(0)), &[ValueId(2)], 3),
            HirStmt::Try { line: Line::INTERNAL,
                try_region: Region::new(vec![HirStmt::Return{ value: Some(Operand::Value(ValueId(0))), line: Line::INTERNAL }]),
                catch_binding: None,
                catch_region: None,
                finally_region: Some(Region::new(vec![HirStmt::If { line: Line::INTERNAL,
                    cond: Operand::Value(ValueId(2)),
                    then_region: Region::new(vec![HirStmt::Return{ value: Some(Operand::Value(ValueId(
                        1,
                    ))), line: Line::INTERNAL }]),
                    else_region: Region::default(),
                }])),
            },
        ]);

        let function = build_and_verify(&hir);
        let entry = &function.blocks[0];
        let clone_id = match &entry.term {
            Terminator::Jump(target, args) => {
                assert_eq!(args.len(), 1);
                *target
            }
            other => panic!("expected Jump into finally clone, got {other:?}"),
        };
        let clone = &function.blocks[clone_id.index()];
        assert_eq!(clone.params.len(), 1);
        let pending = clone.params[0];
        let (then_target, _) = match &clone.term {
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => (then_target.0, else_target.0),
            other => panic!("expected Branch inside finally clone, got {other:?}"),
        };
        let then_block = &function.blocks[then_target.index()];
        assert!(
            then_block
                .insts
                .iter()
                .any(|inst| inst.kind == InstKind::Drop(Operand::Value(pending)))
        );
        assert_eq!(
            then_block.term,
            Terminator::Return(Some(Operand::Value(ValueId(1))))
        );
        let join_return = function
            .blocks
            .iter()
            .any(|block| block.term == Terminator::Return(Some(Operand::Value(pending))));
        assert!(join_return);
    }

    #[test]
    fn try_finally_error_propagation_throws_after_finally() {
        let mut hir = HirFunction::new("finally_error");
        hir.local_decls = local_decls(1);
        hir.constants = vec![Value::Bool(true)];
        ann(
            &mut hir,
            &[
                (0, ValueClass::Scalar),
                (1, ValueClass::Scalar),
                (2, ValueClass::Scalar),
                (3, ValueClass::Scalar),
            ],
        );
        hir.body = Region::new(vec![
            HirStmt::Try { line: Line::INTERNAL,
                try_region: Region::new(vec![
                    stmt(HirInstKind::LoadLocal(LocalId(0)), &[ValueId(0)], 2),
                    stmt(const_kind(), &[ValueId(1)], 3),
                ]),
                catch_binding: None,
                catch_region: None,
                finally_region: Some(Region::new(vec![stmt(const_kind(), &[ValueId(2)], 5)])),
            },
            stmt(const_kind(), &[ValueId(3)], 7),
        ]);
        let function = build_and_verify(&hir);
        let entry = &function.blocks[0];
        let load = entry
            .insts
            .iter()
            .find(|inst| matches!(inst.kind, InstKind::LoadSlot(_)))
            .expect("load instruction");
        let error_exit_id = load.error_edge.expect("load error edge");
        let error_exit = &function.blocks[error_exit_id.index()];
        assert_eq!(error_exit.params.len(), 1);
        let clone_id = match &error_exit.term {
            Terminator::Jump(target, args) => {
                assert_eq!(*args, vec![Operand::Value(error_exit.params[0])]);
                *target
            }
            other => panic!("expected Jump into finally clone, got {other:?}"),
        };
        let clone = &function.blocks[clone_id.index()];
        assert_eq!(clone.params.len(), 1);
        assert!(matches!(
            clone.term,
            Terminator::Throw { value: Operand::Value(value), .. } if value == clone.params[0]
        ));
        let finally_defs: Vec<_> = function
            .blocks
            .iter()
            .flat_map(|block| block.insts.iter())
            .filter(|inst| inst.line == Line::new(5))
            .collect();
        assert_eq!(finally_defs.len(), 2);
    }

    #[test]
    fn break_and_continue_run_cloned_finally_with_fresh_values() {
        let mut hir = HirFunction::new("loop_finally");
        hir.constants = vec![Value::Bool(true)];
        ann(
            &mut hir,
            &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
        );
        hir.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 1),
            HirStmt::While { line: Line::INTERNAL,
                cond: Operand::Value(ValueId(0)),
                body: Region::new(vec![HirStmt::Try { line: Line::INTERNAL,
                    try_region: Region::new(vec![HirStmt::If { line: Line::INTERNAL,
                        cond: Operand::Value(ValueId(0)),
                        then_region: Region::new(vec![HirStmt::Break { line: Line::INTERNAL }]),
                        else_region: Region::new(vec![HirStmt::Continue { line: Line::INTERNAL }]),
                    }]),
                    catch_binding: None,
                    catch_region: None,
                    finally_region: Some(Region::new(vec![stmt(const_kind(), &[ValueId(1)], 6)])),
                }]),
            },
        ]);

        let function = build_and_verify(&hir);
        let finally_consts: Vec<_> = function
            .blocks
            .iter()
            .flat_map(|block| block.insts.iter())
            .filter(|inst| inst.line == Line::new(6) && matches!(inst.kind, InstKind::Const(_)))
            .collect();
        assert_eq!(finally_consts.len(), 2, "finally should be cloned per exit");
        let first = finally_consts[0].results[0];
        let second = finally_consts[1].results[0];
        assert_ne!(first, second, "clone definitions must get fresh value ids");
        assert_ne!(first, ValueId(1));
        assert_ne!(second, ValueId(1));
        assert_eq!(function.value_class(first), Some(ValueClass::Scalar));
        assert_eq!(function.value_class(second), Some(ValueClass::Scalar));

        let header_id = match &function.blocks[0].term {
            Terminator::Jump(header, _) => *header,
            other => panic!("expected header Jump, got {other:?}"),
        };
        let header = &function.blocks[header_id.index()];
        let (body_id, exit_id) = match &header.term {
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => (then_target.0, else_target.0),
            other => panic!("expected header Branch, got {other:?}"),
        };
        let body = &function.blocks[body_id.index()];
        let (then_id, else_id) = match &body.term {
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => (then_target.0, else_target.0),
            other => panic!("expected try Branch, got {other:?}"),
        };
        let break_clone_id = match &function.blocks[then_id.index()].term {
            Terminator::Jump(target, _) => *target,
            other => panic!("expected Jump into break finally clone, got {other:?}"),
        };
        let break_clone = &function.blocks[break_clone_id.index()];
        match &break_clone.term {
            Terminator::Jump(target, args) => {
                assert_eq!(*target, exit_id);
                assert!(args.is_empty());
            }
            other => panic!("expected break Jump to exit, got {other:?}"),
        }
        let continue_clone_id = match &function.blocks[else_id.index()].term {
            Terminator::Jump(target, _) => *target,
            other => panic!("expected Jump into continue finally clone, got {other:?}"),
        };
        let continue_clone = &function.blocks[continue_clone_id.index()];
        assert!(
            continue_clone
                .insts
                .iter()
                .any(|inst| inst.kind == InstKind::Safepoint)
        );
        match &continue_clone.term {
            Terminator::Jump(target, args) => {
                assert_eq!(*target, header_id);
                assert_eq!(args.len(), 1);
                assert_eq!(args[0], Operand::Value(header.params[0]));
            }
            other => panic!("expected continue Jump to header, got {other:?}"),
        }
    }

    #[test]
    fn lowers_await_to_terminator_with_resume_param_and_error_edge() {
        let mut plain = HirFunction::new("await_plain");
        plain.is_function = true;
        plain.is_async = true;
        plain.constants = vec![Value::Bool(true)];
        ann(
            &mut plain,
            &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
        );
        plain.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 1),
            stmt(
                HirInstKind::Await(Operand::Value(ValueId(0))),
                &[ValueId(1)],
                2,
            ),
            HirStmt::Return{ value: Some(Operand::Value(ValueId(1))), line: Line::INTERNAL },
        ]);
        let function = build_and_verify(&plain);
        let entry = &function.blocks[0];
        let resume_id = match &entry.term {
            Terminator::Await {
                task,
                resume,
                error_edge,
                line,
            } => {
                assert_eq!(*task, Operand::Value(ValueId(0)));
                assert_eq!(error_edge, &None);
                assert_eq!(*line, Line::new(2));
                assert_eq!(resume.1, ValueId(1));
                resume.0
            }
            other => panic!("expected Await terminator, got {other:?}"),
        };
        let resume = &function.blocks[resume_id.index()];
        assert_eq!(resume.params, vec![ValueId(1)]);
        assert_eq!(
            resume.term,
            Terminator::Return(Some(Operand::Value(ValueId(1))))
        );

        let mut guarded = HirFunction::new("await_try");
        guarded.is_function = true;
        guarded.is_async = true;
        guarded.constants = vec![Value::Bool(true)];
        ann(
            &mut guarded,
            &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
        );
        guarded.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 1),
            HirStmt::Try { line: Line::INTERNAL,
                try_region: Region::new(vec![
                    stmt(
                        HirInstKind::Await(Operand::Value(ValueId(0))),
                        &[ValueId(1)],
                        4,
                    ),
                    HirStmt::Return{ value: Some(Operand::Value(ValueId(1))), line: Line::INTERNAL },
                ]),
                catch_binding: None,
                catch_region: Some(Region::default()),
                finally_region: None,
            },
        ]);
        let guarded_fn = build_and_verify(&guarded);
        let entry = &guarded_fn.blocks[0];
        let (resume_id, landing_id) = match &entry.term {
            Terminator::Await {
                resume,
                error_edge,
                line,
                ..
            } => {
                assert_eq!(*line, Line::new(4));
                (resume.0, error_edge.expect("await error edge inside try"))
            }
            other => panic!("expected Await terminator, got {other:?}"),
        };
        let resume = &guarded_fn.blocks[resume_id.index()];
        assert_eq!(resume.params, vec![ValueId(1)]);
        assert_eq!(
            resume.term,
            Terminator::Return(Some(Operand::Value(ValueId(1))))
        );
        let landing = &guarded_fn.blocks[landing_id.index()];
        assert_eq!(landing.params.len(), 1);
        assert_eq!(
            landing.insts[0].kind,
            InstKind::Drop(Operand::Value(landing.params[0]))
        );
    }

    #[test]
    fn lowers_binds_and_read_place_chains() {
        let mut hir = HirFunction::new("places");
        hir.local_decls = local_decls(2);
        hir.constants = vec![Value::None];
        hir.names = vec!["field".into()];
        hir.patterns = vec![Pattern::Bind(ValueTarget::Local(LocalId(1)))];
        ann(
            &mut hir,
            &[
                (0, ValueClass::Scalar),
                (1, ValueClass::Scalar),
                (4, ValueClass::Owned),
                (5, ValueClass::Owned),
                (6, ValueClass::Scalar),
            ],
        );
        hir.body = Region::new(vec![
            HirStmt::Bind { line: Line::INTERNAL,
                target: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
                value_insts: vec![inst(const_kind(), &[ValueId(0)], 2)],
            },
            stmt(
                HirInstKind::ReadPlace(Place {
                    root: SlotRef::Local(LocalId(0)),
                    segments: vec![
                        PlaceSegment::Attr(NameId(0)),
                        PlaceSegment::Index(Operand::Const(ConstId(0))),
                    ],
                }),
                &[ValueId(1)],
                4,
            ),
            HirStmt::Bind { line: Line::INTERNAL,
                target: BindTarget::Pattern(PatternId(0)),
                value_insts: vec![inst(const_kind(), &[ValueId(4)], 6)],
            },
            HirStmt::Bind { line: Line::INTERNAL,
                target: BindTarget::Slot(ValueTarget::Import {
                    slot: ImportSlot(0),
                    name: NameId(0),
                }),
                value_insts: vec![inst(const_kind(), &[ValueId(5)], 7)],
            },
            HirStmt::Bind { line: Line::INTERNAL,
                target: BindTarget::Slot(ValueTarget::Global(GlobalSlot(0))),
                value_insts: vec![inst(const_kind(), &[ValueId(6)], 8)],
            },
        ]);

        let function = build_and_verify(&hir);
        assert_eq!(function.patterns.len(), 2);
        assert_eq!(
            function.patterns[1],
            Pattern::Bind(ValueTarget::Import {
                slot: ImportSlot(0),
                name: NameId(0),
            })
        );

        let entry = &function.blocks[0];
        assert!(entry.insts.iter().any(|inst| matches!(
            &inst.kind,
            InstKind::StoreSlot {
                slot: SlotRef::Local(LocalId(0)),
                value: Operand::Value(ValueId(0)),
            } if inst.line == Line::new(2)
        )));
        let load = entry
            .insts
            .iter()
            .find(|inst| {
                matches!(
                    &inst.kind,
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0)))
                        if inst.results.len() == 1 && inst.results[0] != ValueId(0)
                )
            })
            .expect("synthetic read-place root load");
        let root_value = load.results[0];
        assert_eq!(function.value_class(root_value), Some(ValueClass::Owned));
        let get_attr = entry
            .insts
            .iter()
            .find(|inst| {
                matches!(
                    &inst.kind,
                    InstKind::GetAttr { base: Operand::Value(value), attr: NameId(0), export: None }
                        if *value == root_value
                )
            })
            .expect("get attr segment");
        let attr_value = get_attr.results[0];
        assert_eq!(function.value_class(attr_value), Some(ValueClass::Owned));
        assert!(
            entry
                .insts
                .iter()
                .any(|inst| inst.kind == InstKind::Drop(Operand::Value(root_value)))
        );
        assert!(entry.insts.iter().any(|inst| matches!(
            &inst.kind,
            InstKind::Index {
                base: Operand::Value(value),
                key: Operand::Const(ConstId(0)),
            } if *value == attr_value
        ) && inst.results == vec![ValueId(1)]
            && inst.line == Line::new(4)));
        assert!(entry.insts.iter().any(|inst| {
            inst.kind == InstKind::Drop(Operand::Value(attr_value)) && inst.line == Line::new(4)
        }));

        assert!(entry.insts.iter().any(|inst| matches!(
            &inst.kind,
            InstKind::BindPattern {
                pattern: PatternId(0),
                value: Operand::Value(ValueId(4)),
            }
        )));
        assert!(entry.insts.iter().any(|inst| matches!(
            &inst.kind,
            InstKind::BindPattern {
                pattern: PatternId(1),
                value: Operand::Value(ValueId(5)),
            }
        )));
        assert!(entry.insts.iter().any(|inst| matches!(
            &inst.kind,
            InstKind::StoreSlot {
                slot: SlotRef::Global(GlobalSlot(0)),
                value: Operand::Value(ValueId(6)),
            } if inst.line == Line::new(8)
        )));

        let mut import_only = HirFunction::new("import_bind");
        import_only.constants = vec![Value::None];
        import_only.names = vec!["imp".into()];
        ann(&mut import_only, &[(0, ValueClass::Owned)]);
        import_only.body = Region::new(vec![HirStmt::Bind { line: Line::INTERNAL,
            target: BindTarget::Slot(ValueTarget::Import {
                slot: ImportSlot(1),
                name: NameId(0),
            }),
            value_insts: vec![inst(const_kind(), &[ValueId(0)], 3)],
        }]);
        let import_fn = build_and_verify(&import_only);
        assert_eq!(import_fn.patterns.len(), 1);
        assert!(import_fn.blocks[0].insts.iter().any(|inst| matches!(
            &inst.kind,
            InstKind::BindPattern {
                pattern: PatternId(0),
                value: Operand::Value(ValueId(0)),
            }
        )));
    }

    #[test]
    fn lowers_cleanup_and_inline_region_markers() {
        let mut hir = HirFunction::new("markers");
        hir.names = vec!["inlined".into()];
        hir.constants = vec![Value::None];
        hir.cleanups = vec![
            CleanupPoint {
                line: Line::new(5),
                base: 2,
                end: 7,
            },
            CleanupPoint {
                line: Line::new(8),
                base: 1,
                end: 4,
            },
        ];
        ann(&mut hir, &[(0, ValueClass::Scalar)]);
        hir.body = Region::new(vec![
            HirStmt::Cleanup(CleanupId(0)),
            HirStmt::InlineRegion {
                callee: NameId(0),
                body: Region::new(vec![stmt(const_kind(), &[ValueId(0)], 6)]),
                cleanup: CleanupId(1),
            },
        ]);
        let function = build_and_verify(&hir);
        let entry = &function.blocks[0];
        assert_eq!(entry.insts.len(), 4);
        assert_eq!(entry.insts[0].kind, InstKind::CleanupPoint(CleanupId(0)));
        assert_eq!(entry.insts[0].line, Line::new(5));
        assert_eq!(entry.insts[1].kind, InstKind::CleanupPoint(CleanupId(1)));
        assert_eq!(entry.insts[1].line, Line::new(8));
        assert_eq!(entry.insts[2].results, vec![ValueId(0)]);
        assert_eq!(entry.insts[2].line, Line::new(6));
        assert_eq!(
            entry.insts[3].kind,
            InstKind::ClearRange { base: 1, end: 4 }
        );
        assert_eq!(entry.insts[3].line, Line::new(8));
    }

    #[test]
    fn checks_new_ops_and_rejects_unnormalized_and_error_shapes() {
        let base = || {
            let mut hir = HirFunction::new("bad");
            hir.constants = vec![Value::None];
            hir
        };

        let mut range_fn = base();
        range_fn.body = Region::new(vec![HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
            target: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
            start: Operand::Const(ConstId(0)),
            stop: Operand::Const(ConstId(0)),
            step: None,
            body: Region::default(),
        }]);
        assert_eq!(
            build_err(&range_fn),
            Err(BuildError::UnnormalizedHirStmt { kind: "ForRange" })
        );

        let mut enum_fn = base();
        enum_fn.body = Region::new(vec![HirStmt::ForEnumerate {
            line: Line::INTERNAL,
            iter_line: Line::INTERNAL,
            bind: crate::hir::EnumerateBind::Direct {
                index: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
                value: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
            },
            iter: Operand::Const(ConstId(0)),
            body: Region::default(),
        }]);
        assert_eq!(
            build_err(&enum_fn),
            Err(BuildError::UnnormalizedHirStmt {
                kind: "ForEnumerate"
            })
        );

        let mut match_fn = base();
        match_fn.body = Region::new(vec![HirStmt::Match { line: Line::INTERNAL, result: None,
            scrutinee: Operand::Const(ConstId(0)),
            arms: vec![HirMatchArm { result_line: Line::INTERNAL,
                pattern: PatternId(0),
                guard: None,
                body: Region::default(),
                result: None,
            }],
        }]);
        assert_eq!(
            build_err(&match_fn),
            Err(BuildError::UnnormalizedHirStmt { kind: "Match" })
        );

        let mut for_fn = base();
        for_fn.patterns = vec![Pattern::Wildcard];
        for_fn.body = Region::new(vec![HirStmt::For {
            line: Line::new(3),
            pattern: PatternId(0),
            iter: Operand::Const(ConstId(0)),
            body: Region::default(),
        }]);
        let function = build_and_verify(&for_fn);
        let entry = &function.blocks[0];
        assert!(entry.insts.iter().any(|inst| matches!(
            inst.kind,
            InstKind::IterPrepare { .. }
        ) && inst.line == Line::new(3)));

        let mut raise_fn = base();
        raise_fn.names = vec!["value".into(), "boom".into()];
        raise_fn.body = Region::new(vec![stmt(
            HirInstKind::Raise {
                kind: NameId(0),
                message: NameId(1),
            },
            &[],
            4,
        )]);
        let function = build_and_verify(&raise_fn);
        assert_eq!(function.blocks[0].term, Terminator::Unreachable);
        assert!(function.blocks[0].insts.iter().any(|inst| matches!(
            inst.kind,
            InstKind::Raise {
                kind: NameId(0),
                message: NameId(1)
            }
        ) && inst.line == Line::new(4)));

        let mut undef = base();
        undef.names = vec!["missing".into()];
        ann(&mut undef, &[(0, ValueClass::Scalar)]);
        undef.body = Region::new(vec![stmt(
            HirInstKind::LoadUndefined(NameId(0)),
            &[ValueId(0)],
            7,
        )]);
        let function = build_and_verify(&undef);
        assert_eq!(function.blocks[0].term, Terminator::Unreachable);
        assert!(function.blocks[0].insts.iter().any(|inst| matches!(
            inst.kind,
            InstKind::LoadUndefined(NameId(0))
        ) && inst.line == Line::new(7)));

        let mut brk = base();
        brk.body = Region::new(vec![HirStmt::Break { line: Line::INTERNAL }]);
        let brk_fn = build_and_verify(&brk);
        assert_eq!(
            brk_fn.blocks[0].term,
            Terminator::Flow {
                kind: FlowKind::Break,
                line: Line::INTERNAL,
            }
        );

        let mut cont = base();
        cont.body = Region::new(vec![HirStmt::Continue { line: Line::INTERNAL }]);
        let cont_fn = build_and_verify(&cont);
        assert_eq!(
            cont_fn.blocks[0].term,
            Terminator::Flow {
                kind: FlowKind::Continue,
                line: Line::INTERNAL,
            }
        );

        let mut missing_class = base();
        missing_class.body = Region::new(vec![stmt(const_kind(), &[ValueId(0)], 2)]);
        assert_eq!(
            build_err(&missing_class),
            Err(BuildError::MissingValueClass(ValueId(0)))
        );

        let mut arity = base();
        arity.body = Region::new(vec![stmt(const_kind(), &[], 3)]);
        assert_eq!(
            build_err(&arity),
            Err(BuildError::ResultCountMismatch {
                op: "Const",
                expected: 1,
                found: 0,
                line: Line::new(3),
            })
        );

        let mut bind = base();
        bind.local_decls = local_decls(1);
        bind.body = Region::new(vec![HirStmt::Bind { line: Line::INTERNAL,
            target: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
            value_insts: vec![inst(
                HirInstKind::StoreLocal {
                    local: LocalId(0),
                    value: Operand::Const(ConstId(0)),
                },
                &[],
                5,
            )],
        }]);
        assert_eq!(
            build_err(&bind),
            Err(BuildError::BindMissingValue { line: Line::new(5) })
        );

        let mut cleanup = base();
        cleanup.body = Region::new(vec![HirStmt::Cleanup(CleanupId(0))]);
        assert_eq!(
            build_err(&cleanup),
            Err(BuildError::CleanupOutOfRange(CleanupId(0)))
        );
    }
}
