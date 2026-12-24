//! HIR-to-SSA CFG construction with block parameters (IR.md).
//!
//! Lowers the structured HIR in `crate::interpreter::vm::ir::hir` into a
//! `CFunction` whose joins carry values through **block parameters** rather
//! than phi instructions:
//!
//! * `If` lowers to a `Branch` with two branch blocks and a join block.
//! * `While` lowers to a header block parameterised by the loop condition,
//!   a body block, and an exit block. Backedges carry a `Safepoint` marker and
//!   pass the header parameter again; `Break`/`Continue` jump to the exit and
//!   header targets respectively (running any enclosing `finally` clones).
//! * `Try`/`Catch`/`Finally` lower to explicit landing blocks with a single
//!   error block parameter. Every potentially throwing instruction inside a
//!   protected region gets an `error_edge` to the active landing block.
//!   `finally` regions are expanded per distinct exit continuation (normal
//!   fallthrough, `Return`, `Break`, `Continue`, and error propagation) so no
//!   completion-dispatch operation appears in the CFG. Pending return/error
//!   values flow through block parameters of the expanded finally entry, and
//!   owned pending values are dropped when a nested `finally`/handler
//!   overrides the pending completion.
//! * `Await` (both `HirInstKind::Await` and `Unary { op: Await, .. }`) splits
//!   the block with an `Await` terminator whose resume block has one block
//!   parameter for the awaited result and whose error edge follows the active
//!   try region.
//! * HIR value ids are preserved as SSA value ids. Cloned `finally` bodies get
//!   fresh value ids for values defined inside the clone (and rewrite uses of
//!   those definitions accordingly). HIR constants, names, patterns, cleanups,
//!   locals, capture sources and value classes are carried into the function.
//! * Lines follow IR.md: real operations keep their HIR line, synthetic
//!   cleanup markers use the source-derived cleanup line, and other synthetic
//!   plumbing uses `Line::INTERNAL`.
//!
//! Unreachable blocks created by terminated regions (for example a join after
//! two returning branches, or a catch landing block never targeted by an error
//! edge) are removed and remaining block ids are compacted before returning.
//!
//! # Staged subset / explicit failures
//!
//! The committed SSA operation set has no primitive iteration operation, so
//! `HirStmt::For` is rejected with `BuildError::UnsupportedHirStmt` rather
//! than emitting unfaithful code. High-level HIR forms that IR.md requires
//! normalization to remove first (`HirStmt::ForRange`,
//! `HirStmt::ForEnumerate`, `HirStmt::Match`) are rejected with
//! `BuildError::UnnormalizedHirStmt`. Likewise `HirInstKind::Raise` and
//! `HirInstKind::LoadUndefined` have no faithful SSA operation in the
//! committed data model and fail with `BuildError::UnsupportedOperation`.
//! `ReadPlace` is lowered to a `LoadSlot` followed by `GetAttr`/`Index`
//! segments; binding an import target is lowered through a synthetic
//! `BindPattern` because SSA `StoreSlot` is only writable for locals and
//! module globals.

use super::*;
use crate::interpreter::vm::ir::hir::{
    BindTarget, HirFunction, HirInst, HirInstKind, HirStmt, Region,
};
use levitas_core::ops::UnaryOp;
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
    BlockOverflow,
    PatternOverflow,
    /// A reachable block was never terminated (internal consistency guard).
    UnterminatedBlock(BlockId),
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
            Self::BlockOverflow => write!(f, "exhausted SSA block ids"),
            Self::PatternOverflow => write!(f, "exhausted SSA pattern ids"),
            Self::UnterminatedBlock(block) => {
                write!(f, "reachable block {} was not terminated", block.0)
            }
        }
    }
}

impl std::error::Error for BuildError {}

/// Build a block-parameter SSA `CFunction` from one HIR function.
///
/// Child functions in `hir.children` are built separately by calling this
/// function on each child; `CFunction` references children by `FunctionId`
/// (for example through `MakeClosure`).
pub fn build_function(hir: &HirFunction) -> Result<CFunction, BuildError> {
    Builder::new(hir)?.build()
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
    /// Innermost active error landing block (always has one block parameter).
    error_target: Option<BlockId>,
    /// Prefix length of `pending` whose scopes contain `error_target`; pending
    /// entries at or after this index are exited when transferring to it.
    error_pending_depth: usize,
}

impl<'a> FlowCtx<'a> {
    fn root() -> Self {
        Self {
            loops: Vec::new(),
            finallys: Vec::new(),
            pending: Vec::new(),
            error_target: None,
            error_pending_depth: 0,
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
    },
    Return {
        drop_from: usize,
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
            | Self::Return { drop_from }
            | Self::PropagateError { drop_from, .. } => *drop_from,
        }
    }
}

struct Builder<'a> {
    hir: &'a HirFunction,
    function: CFunction,
    blocks: Vec<Block>,
    terminated: Vec<bool>,
    entry: BlockId,
    current: Option<BlockId>,
    next_value: u32,
    /// Value-id remapping frames for cloned `finally` bodies. The top frame is
    /// the innermost clone; an empty stack preserves HIR value ids unchanged.
    renames: Vec<HashMap<ValueId, ValueId>>,
}

impl<'a> Builder<'a> {
    fn new(hir: &'a HirFunction) -> Result<Self, BuildError> {
        let max_value = max_hir_value_id(hir);
        let next_value = match max_value {
            Some(value) => value.0.checked_add(1).ok_or(BuildError::ValueIdOverflow)?,
            None => 0,
        };

        let mut function = CFunction::new(hir.name.clone());
        function.is_function = hir.is_function;
        function.is_async = hir.is_async;
        function.locals = hir.local_decls.clone();
        function.captures = hir.capture_sources.clone();
        function.constants = hir.constants.clone();
        function.names = hir.names.clone();
        function.patterns = hir.patterns.clone();
        function.cleanups = hir.cleanups.clone();
        function.value_classes = hir.value_classes.clone();

        let mut builder = Self {
            hir,
            function,
            blocks: Vec::new(),
            terminated: Vec::new(),
            entry: BlockId(0),
            current: None,
            next_value,
            renames: Vec::new(),
        };

        let mut entry_params = Vec::with_capacity(hir.params.len());
        for _ in &hir.params {
            entry_params.push(builder.fresh_value(ValueClass::Owned)?);
        }
        let entry = builder.new_block(entry_params.clone())?;
        builder.entry = entry;
        builder.current = Some(entry);

        let root = FlowCtx::root();
        for (param, value) in hir.params.iter().zip(entry_params) {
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
        Ok(builder)
    }

    fn build(mut self) -> Result<CFunction, BuildError> {
        let hir = self.hir;
        let root = FlowCtx::root();
        self.lower_region(&hir.body, &root)?;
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

        self.function.blocks = std::mem::take(&mut self.blocks);
        self.function.entry = self.entry;
        self.function.params = self.function.blocks[self.entry.index()].params.clone();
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
            .hir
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
                target,
                value_insts,
            } => self.lower_bind(target, value_insts, ctx),
            HirStmt::If {
                cond,
                then_region,
                else_region,
            } => self.lower_if(*cond, then_region, else_region, ctx),
            HirStmt::While { cond, body } => self.lower_while(*cond, body, ctx),
            HirStmt::For { .. } => Err(BuildError::UnsupportedHirStmt { kind: "For" }),
            HirStmt::ForRange { .. } => Err(BuildError::UnnormalizedHirStmt { kind: "ForRange" }),
            HirStmt::ForEnumerate { .. } => Err(BuildError::UnnormalizedHirStmt {
                kind: "ForEnumerate",
            }),
            HirStmt::Match { .. } => Err(BuildError::UnnormalizedHirStmt { kind: "Match" }),
            HirStmt::Try {
                try_region,
                catch_binding,
                catch_region,
                finally_region,
            } => self.lower_try(
                try_region,
                catch_binding.as_ref(),
                catch_region.as_ref(),
                finally_region.as_ref(),
                ctx,
            ),
            HirStmt::Return(value) => {
                let value = value.map(|operand| self.resolve_operand(operand));
                self.emit_return(value, ctx)
            }
            HirStmt::Break => self.emit_break(ctx),
            HirStmt::Continue => self.emit_continue(ctx),
            HirStmt::Throw(value) => {
                let value = self.resolve_operand(*value);
                self.emit_throw(value, Line::INTERNAL, ctx);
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
        self.apply_bind_target(target, value, last.line, ctx)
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
                self.emit_inst(
                    InstKind::BindPattern {
                        pattern: *pattern,
                        value,
                    },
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
        cond: Operand,
        body: &'a Region,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let resolved_cond = self.resolve_operand(cond);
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
            self.emit_pure(InstKind::Safepoint, Vec::new(), Line::INTERNAL);
            self.set_term(Terminator::Jump(header, vec![Operand::Value(cond_param)]));
        }

        self.current = Some(exit_block);
        Ok(())
    }

    fn lower_try(
        &mut self,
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
                Some(target) => self.apply_bind_target(
                    target,
                    Operand::Value(err_param),
                    Line::INTERNAL,
                    &catch_ctx,
                )?,
                None => self.emit_pure(
                    InstKind::Drop(Operand::Value(err_param)),
                    Vec::new(),
                    Line::INTERNAL,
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
                },
                Line::INTERNAL,
            )
        } else {
            self.set_term(Terminator::Jump(join, Vec::new()));
            Ok(())
        }
    }

    // ---- abrupt transfers --------------------------------------------------

    fn emit_return(&mut self, value: Option<Operand>, ctx: &FlowCtx<'a>) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let frames: Vec<FinallyFrame<'a>> = ctx.finallys.iter().rev().cloned().collect();
        let active = ctx.pending.clone();
        self.run_finally_chain(
            &frames,
            active,
            value,
            FinalAction::Return { drop_from: 0 },
            Line::INTERNAL,
        )
    }

    fn emit_break(&mut self, ctx: &FlowCtx<'a>) -> Result<(), BuildError> {
        let Some(target) = ctx.loops.last().cloned() else {
            return Err(BuildError::BreakOutsideLoop);
        };
        if self.current.is_none() {
            return Ok(());
        }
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
            },
            Line::INTERNAL,
        )
    }

    fn emit_continue(&mut self, ctx: &FlowCtx<'a>) -> Result<(), BuildError> {
        let Some(target) = ctx.loops.last().cloned() else {
            return Err(BuildError::ContinueOutsideLoop);
        };
        if self.current.is_none() {
            return Ok(());
        }
        let depth = target.finally_depth.min(ctx.finallys.len());
        let frames: Vec<FinallyFrame<'a>> = ctx.finallys[depth..].iter().rev().cloned().collect();
        let active = ctx.pending.clone();
        let drop_from = target.pending_depth.min(active.len());
        self.run_finally_chain(
            &frames,
            active,
            None,
            FinalAction::Jump {
                target: target.continue_target,
                args: target.continue_args,
                drop_from,
                safepoint: true,
            },
            Line::INTERNAL,
        )
    }

    fn emit_throw(&mut self, value: Operand, line: Line, ctx: &FlowCtx<'a>) {
        if let Some(handler) = ctx.error_target {
            self.set_term(Terminator::Jump(handler, vec![value]));
            return;
        }
        if !ctx.pending.is_empty() {
            self.emit_pending_drops(&ctx.pending, 0, Line::INTERNAL);
        }
        self.set_term(Terminator::Throw { value, line });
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
                    ..
                } => {
                    if safepoint {
                        self.emit_pure(InstKind::Safepoint, Vec::new(), line);
                    }
                    self.set_term(Terminator::Jump(target, args));
                }
                FinalAction::Return { .. } => {
                    self.set_term(Terminator::Return(payload));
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
            let next_payload = payload_param.map(Operand::Value);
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
            HirInstKind::Raise { .. } => Err(BuildError::UnsupportedOperation {
                op: "Raise",
                line: inst.line,
            }),
            HirInstKind::LoadUndefined(_) => Err(BuildError::UnsupportedOperation {
                op: "LoadUndefined",
                line: inst.line,
            }),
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
            HirInstKind::Construct { head, fields } => InstKind::Construct {
                head: self.resolve_operand(*head),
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
                args,
                kwargs,
            } => InstKind::MethodCall {
                receiver: self.resolve_operand(*receiver),
                method: *method,
                args: self.resolve_operands(args),
                kwargs: kwargs
                    .iter()
                    .map(|(name, value)| (*name, self.resolve_operand(*value)))
                    .collect(),
            },
            HirInstKind::AssignPlace { place, value, op } => InstKind::AssignPlace {
                place: Place {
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
                },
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
            HirInstKind::ResolveVariantHead { head, variant } => InstKind::ResolveVariantHead {
                head: self.resolve_operand(*head),
                variant: *variant,
            },
            HirInstKind::NoMatch(value) => InstKind::NoMatch(self.resolve_operand(*value)),
            HirInstKind::Await(_)
            | HirInstKind::ReadPlace(_)
            | HirInstKind::Raise { .. }
            | HirInstKind::Throw(_)
            | HirInstKind::LoadUndefined(_) => return None,
        })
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
                Terminator::Return(_) | Terminator::Throw { .. } | Terminator::Unreachable => {}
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
        Terminator::Return(_) | Terminator::Throw { .. } | Terminator::Unreachable => {}
    }
    for inst in &block.insts {
        if let Some(target) = inst.error_edge {
            out.push(target);
        }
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
        HirInstKind::Unary { .. } => "Unary",
        HirInstKind::Binary { .. } => "Binary",
        HirInstKind::Truthy(_) => "Truthy",
        HirInstKind::Index { .. } => "Index",
        HirInstKind::GetAttr { .. } => "GetAttr",
        HirInstKind::Slice { .. } => "Slice",
        HirInstKind::Format(_) => "Format",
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
            scan_operand(max, *head);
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
            scan_operand(max, *receiver);
            for &arg in args {
                scan_operand(max, arg);
            }
            for &(_, value) in kwargs {
                scan_operand(max, value);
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
            } => {
                scan_operand(max, *cond);
                scan_region(max, then_region);
                scan_region(max, else_region);
            }
            HirStmt::While { cond, body } => {
                scan_operand(max, *cond);
                scan_region(max, body);
            }
            HirStmt::For {
                pattern: _,
                iter,
                body,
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
                target,
                iter,
                index_target,
                body,
            } => {
                let _ = (target, index_target);
                scan_operand(max, *iter);
                scan_region(max, body);
            }
            HirStmt::Match { scrutinee, arms } => {
                scan_operand(max, *scrutinee);
                for arm in arms {
                    if let Some(guard) = arm.guard {
                        scan_operand(max, guard);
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
            HirStmt::Return(Some(value)) => scan_operand(max, *value),
            HirStmt::Return(None) | HirStmt::Break | HirStmt::Continue => {}
            HirStmt::Throw(value) => scan_operand(max, *value),
            HirStmt::Cleanup(_) => {}
            HirStmt::InlineRegion { body, .. } => scan_region(max, body),
        }
    }
}

fn max_hir_value_id(hir: &HirFunction) -> Option<ValueId> {
    let mut max = hir.value_classes.keys().copied().max();
    scan_region(&mut max, &hir.body);
    max
}

// ---- tests -------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::vm::ir::hir::HirMatchArm;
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
        hir.params = vec![ParamDecl {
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
            HirStmt::Bind {
                target: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
                value_insts: vec![inst(const_kind(), &[ValueId(1)], 3)],
            },
            HirStmt::Return(Some(Operand::Value(ValueId(0)))),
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
            HirStmt::If {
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
            HirStmt::While {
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
            HirStmt::While {
                cond: Operand::Value(ValueId(0)),
                body: Region::new(vec![
                    HirStmt::If {
                        cond: Operand::Value(ValueId(0)),
                        then_region: Region::new(vec![HirStmt::Break]),
                        else_region: Region::default(),
                    },
                    HirStmt::Continue,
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
        hir.constants = vec![Value::Bool(true)];
        ann(&mut hir, &[(0, ValueClass::Scalar)]);
        hir.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 4),
            HirStmt::Return(Some(Operand::Value(ValueId(0)))),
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
            HirStmt::Throw(Operand::Value(ValueId(0))),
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
            HirStmt::Try {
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
        hir.constants = vec![Value::None];
        hir.body = Region::new(vec![HirStmt::Try {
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
        let landing_id = match &entry.term {
            Terminator::Jump(landing, args) => {
                assert_eq!(*args, vec![Operand::Const(ConstId(0))]);
                *landing
            }
            other => panic!("expected throw routed to catch landing, got {other:?}"),
        };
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
            HirStmt::Try {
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
        ret.constants = vec![Value::Bool(true)];
        ret.cleanups = vec![CleanupPoint {
            line: Line::new(6),
            base: 0,
            end: 2,
        }];
        ann(&mut ret, &[(0, ValueClass::Owned), (1, ValueClass::Scalar)]);
        ret.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 2),
            HirStmt::Try {
                try_region: Region::new(vec![HirStmt::Return(Some(Operand::Value(ValueId(0))))]),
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
            HirStmt::Try {
                try_region: Region::new(vec![HirStmt::Return(Some(Operand::Value(ValueId(0))))]),
                catch_binding: None,
                catch_region: None,
                finally_region: Some(Region::new(vec![HirStmt::If {
                    cond: Operand::Value(ValueId(2)),
                    then_region: Region::new(vec![HirStmt::Return(Some(Operand::Value(ValueId(
                        1,
                    ))))]),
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
            HirStmt::Try {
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
            HirStmt::While {
                cond: Operand::Value(ValueId(0)),
                body: Region::new(vec![HirStmt::Try {
                    try_region: Region::new(vec![HirStmt::If {
                        cond: Operand::Value(ValueId(0)),
                        then_region: Region::new(vec![HirStmt::Break]),
                        else_region: Region::new(vec![HirStmt::Continue]),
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
            HirStmt::Return(Some(Operand::Value(ValueId(1)))),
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
        guarded.is_async = true;
        guarded.constants = vec![Value::Bool(true)];
        ann(
            &mut guarded,
            &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
        );
        guarded.body = Region::new(vec![
            stmt(const_kind(), &[ValueId(0)], 1),
            HirStmt::Try {
                try_region: Region::new(vec![
                    stmt(
                        HirInstKind::Await(Operand::Value(ValueId(0))),
                        &[ValueId(1)],
                        4,
                    ),
                    HirStmt::Return(Some(Operand::Value(ValueId(1)))),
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
            HirStmt::Bind {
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
            HirStmt::Bind {
                target: BindTarget::Pattern(PatternId(0)),
                value_insts: vec![inst(const_kind(), &[ValueId(4)], 6)],
            },
            HirStmt::Bind {
                target: BindTarget::Slot(ValueTarget::Import {
                    slot: ImportSlot(0),
                    name: NameId(0),
                }),
                value_insts: vec![inst(const_kind(), &[ValueId(5)], 7)],
            },
            HirStmt::Bind {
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
        import_only.body = Region::new(vec![HirStmt::Bind {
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
    fn rejects_unsupported_and_unnormalized_forms_explicitly() {
        let base = || {
            let mut hir = HirFunction::new("bad");
            hir.constants = vec![Value::None];
            hir
        };

        let mut for_fn = base();
        for_fn.body = Region::new(vec![HirStmt::For {
            pattern: PatternId(0),
            iter: Operand::Const(ConstId(0)),
            body: Region::default(),
        }]);
        assert_eq!(
            build_err(&for_fn),
            Err(BuildError::UnsupportedHirStmt { kind: "For" })
        );

        let mut range_fn = base();
        range_fn.body = Region::new(vec![HirStmt::ForRange {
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
            target: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
            iter: Operand::Const(ConstId(0)),
            index_target: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
            body: Region::default(),
        }]);
        assert_eq!(
            build_err(&enum_fn),
            Err(BuildError::UnnormalizedHirStmt {
                kind: "ForEnumerate"
            })
        );

        let mut match_fn = base();
        match_fn.body = Region::new(vec![HirStmt::Match {
            scrutinee: Operand::Const(ConstId(0)),
            arms: vec![HirMatchArm {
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

        let mut raise_fn = base();
        raise_fn.body = Region::new(vec![stmt(
            HirInstKind::Raise {
                kind: NameId(0),
                message: NameId(0),
            },
            &[],
            4,
        )]);
        assert_eq!(
            build_err(&raise_fn),
            Err(BuildError::UnsupportedOperation {
                op: "Raise",
                line: Line::new(4),
            })
        );

        let mut undef = base();
        ann(&mut undef, &[(0, ValueClass::Scalar)]);
        undef.body = Region::new(vec![stmt(
            HirInstKind::LoadUndefined(NameId(0)),
            &[ValueId(0)],
            7,
        )]);
        assert_eq!(
            build_err(&undef),
            Err(BuildError::UnsupportedOperation {
                op: "LoadUndefined",
                line: Line::new(7),
            })
        );

        let mut brk = base();
        brk.body = Region::new(vec![HirStmt::Break]);
        assert_eq!(build_err(&brk), Err(BuildError::BreakOutsideLoop));

        let mut cont = base();
        cont.body = Region::new(vec![HirStmt::Continue]);
        assert_eq!(build_err(&cont), Err(BuildError::ContinueOutsideLoop));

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
        bind.body = Region::new(vec![HirStmt::Bind {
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
