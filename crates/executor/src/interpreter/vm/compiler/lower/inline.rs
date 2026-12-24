//! AST re-lowering for tiny eligible callees into the caller's bytecode.
//!
//! Inlined callee locals and body temporaries are mapped into fresh caller
//! register slots above any register the current statement has touched, so
//! stale dead caller temporaries are never overwritten or dropped early.
//! The callee's return expression writes a clean result register; a
//! no-safepoint clear then drops every callee-local/body-temp value at the
//! exact return point (mirroring callee frame recycling), and a register
//! move writes the result into the caller destination (dropping the old
//! destination value afterwards, in the same order as a real call return).
//! A loop-jump safepoint at the original call line preserves synchronous
//! call-boundary cancellation delivery.
//!
//! Error/unwind drop order is preserved by recording an [InlineRangeMeta]
//! for each expansion; the runtime drops active ranges innermost-first
//! before clearing a caller handler waterline or recycling the frame.
//! Mutable module globals (entry module 0, which later REPL chunks can
//! rebind) use an OP_INLINE_GUARD_GLOBAL fast-path guard with an ordinary
//! OP_CALL_STATIC fallback using the same argument sources.

use super::*;

pub(crate) struct InlineCallSite<'i> {
    pub(crate) func: Rc<InlineFn<'i>>,
    /// (global slot, expected function proto id) when a runtime guard is
    /// required because module globals can be rebound after compile.
    pub(crate) guard: Option<(u16, u32)>,
}

impl<'a, 'i> FunctionBuilder<'a, 'i> {
    /// Resolve an eligible static user-function declaration for a direct
    /// call. Returns None for every unproven/dynamic/unsafe case so the
    /// caller falls back to the ordinary call lowering unchanged.
    pub(crate) fn inline_candidate(
        &self,
        shared: &SharedCtx<'_>,
        callee: &Expr,
        args: &[CallArg],
    ) -> Option<InlineCallSite<'i>> {
        let inline = self.inline?;
        if inline.is_empty() || shared.module.dynamic {
            return None;
        }
        if args.iter().any(|arg| arg.keyword.is_some()) {
            return None;
        }
        let mut e = callee;
        while let ExprKind::Paren(inner) = &e.kind {
            e = inner;
        }
        let ExprKind::Var(name) = &e.kind else {
            return None;
        };
        let (func, guard) = if let Some(slot) = shared.scope.local_slot(name) {
            // Local callables inside an inlined callee body are parameters or
            // callee locals, never nested function declarations (those are
            // rejected), so only real caller-scope local declarations inline.
            if !self.inline_returns.is_empty() || !self.inline_ready_locals.contains(&slot) {
                return None;
            }
            (inline.lookup(self.scope_id, name)?, None)
        } else if shared.scope.capture_map.contains_key(name) {
            return None;
        } else if !shared.module.imports.is_empty() && shared.module.imports.contains(name) {
            return None;
        } else if let Some(&slot) = shared.module.globals.get(name) {
            let Some(&expected_proto) = self.inline_ready_globals.get(&slot) else {
                return None;
            };
            let guard = if shared.module.mutable_globals {
                Some((slot, expected_proto))
            } else {
                None
            };
            (inline.lookup(0, name)?, guard)
        } else {
            return None;
        };
        if args.len() != func.param_slots.len() {
            return None;
        }
        if self.inline_depth >= MAX_INLINE_DEPTH
            || self.inline_stack.len() >= MAX_INLINE_DEPTH
        {
            return None;
        }
        if self.inline_stack.contains(&func.scope_id) {
            return None;
        }
        let cost = inline_cost(func.body_node_count, func.param_slots.len());
        if self
            .inline_expansion_cost
            .saturating_add(cost)
            > MAX_INLINE_EXPANSION_WORDS
        {
            return None;
        }
        Some(InlineCallSite { func, guard })
    }

    pub(crate) fn compile_inline_call(
        &mut self,
        shared: &SharedCtx<'_>,
        site: InlineCallSite<'i>,
        args: &[CallArg],
        line: usize,
        dest: u16,
    ) -> IResult<()> {
        // Reserve depth and expansion budget before compiling arguments so
        // nested inline calls inside argument expressions observe the
        // enclosing expansion rather than seeing zero depth/budget.
        let cost = inline_cost(
            site.func.body_node_count,
            site.func.param_slots.len(),
        );
        self.inline_depth += 1;
        self.inline_expansion_cost = self.inline_expansion_cost.saturating_add(cost);
        let result = self.compile_inline_call_inner(shared, site, args, line, dest);
        self.inline_depth -= 1;
        result
    }

    fn compile_inline_call_inner(
        &mut self,
        shared: &SharedCtx<'_>,
        site: InlineCallSite<'i>,
        args: &[CallArg],
        line: usize,
        dest: u16,
    ) -> IResult<()> {
        let candidate = site.func;
        let mark = self.next_reg;
        let (arg_sources, keywords) = self.compile_call_args(shared, args, true)?;
        debug_assert!(keywords.is_empty());
        let pre_used = self.stmt_used_temp;
        let pre_high = self.stmt_temp_high;
        // Slots at or above this point have not been written in the current
        // statement (or are above its precise written peak), so using them
        // for the inlined frame never drops a stale caller temporary early.
        let clean_base = self.next_reg.max(self.stmt_temp_high);
        let local_count = candidate.local_names.len() as u32;
        let local_base = clean_base + 1;
        let local_end = local_base + local_count;
        if local_end > u16::MAX as u32 || clean_base > u16::MAX as u32 {
            return Err(err_kind(0, "value", "internal error: inline register range overflow"));
        }
        let res_reg = clean_base as u16;
        let param_base = local_base as u16;
        self.max_regs = self.max_regs.max(local_end);
        let inline_scope = ScopeInfo {
            parent: None,
            is_function: true,
            node_count: 0,
            local_names: RefCell::new(candidate.local_names.clone()),
            locals_sorted: candidate.locals_sorted.clone(),
            local_base: param_base,
            self_slot: candidate.self_slot,
            self_used: Cell::new(false),
            captures: Vec::new(),
            capture_map: HashMap::new(),
            capture_sources: Vec::new(),
        };
        let range_start = self.code.len() as u32;
        // For mutable module globals, verify the binding still holds the
        // exact function proto that was compiled inline; otherwise branch to
        // the ordinary call fallback below.
        let mut fallback = None;
        if let Some((global_slot, expected_proto)) = site.guard {
            let fallback_label = self.add_label();
            let meta_idx = self.inline_guards.len() as u32;
            self.inline_guards.push(CInlineGuard {
                global_slot,
                expected_proto,
                fallback_label,
            });
            self.emit(OP_INLINE_GUARD_GLOBAL, meta_idx, 0, 0, line);
            fallback = Some((fallback_label, global_slot));
        }
        // Bind parameters into fresh callee-local registers. Deferred
        // local/capture sources are validated/read here before the
        // cancellation safepoint, matching OP_CALL's deferred-arg validation
        // error precedence; constants and arity are already proven safe.
        for (src, raw_slot) in arg_sources.iter().zip(candidate.param_slots.iter()) {
            let dst = param_base
                .checked_add(*raw_slot)
                .ok_or_else(|| err_kind(0, "value", "internal error: inline parameter slot overflow"))?;
            self.emit_inline_arg_load(src, dst, line);
        }
        // Synchronous VM-function call boundary cancellation safepoint at
        // the original call line (immediate forward jump; delivery only).
        let safe_label = self.add_label();
        self.emit_loop_jump(safe_label, line);
        self.place_label(safe_label);
        let inline_shared = SharedCtx {
            scope: &inline_scope,
            module: shared.module,
            base_proto_id: shared.base_proto_id,
        };
        // Common single-return shape: lower the return expression straight
        // into the result register with no return jump/cleanup label.
        let single_return = match candidate.body {
            [stmt] => match &stmt.kind {
                StmtKind::Return(Some(expr)) => Some(Some(expr)),
                StmtKind::Return(None) => Some(None),
                _ => None,
            },
            _ => None,
        };
        let mut end_label = None;
        self.inline_stack.push(candidate.scope_id);
        self.next_reg = local_end;
        self.stmt_temp_high = local_end;
        self.stmt_used_temp = false;
        let body_result: IResult<bool> = if let Some(return_expr) = single_return {
            self.inline_returns.push(InlineReturnCtx {
                result_reg: res_reg,
                end_label: usize::MAX,
            });
            let result = match return_expr {
                Some(expr) => self.compile_expr(&inline_shared, expr, res_reg).map(|()| false),
                None => {
                    self.emit(OP_LOAD_NONE, res_reg as u32, 0, 0, 0);
                    Ok(false)
                }
            };
            self.inline_returns.pop();
            result
        } else {
            let end = self.add_label();
            end_label = Some(end);
            self.inline_returns.push(InlineReturnCtx { result_reg: res_reg, end_label: end });
            let result = self.compile_block(&inline_shared, candidate.body);
            self.inline_returns.pop();
            result
        };
        self.inline_stack.pop();
        let falls = body_result?;
        if falls {
            let last_line = candidate.body.last().map(|s| s.line).unwrap_or(0);
            self.emit(OP_LOAD_NONE, res_reg as u32, 0, 0, last_line);
        }
        if let Some(end_label) = end_label {
            self.place_label(end_label);
        }
        let body_high = self.stmt_temp_high.max(local_end);
        // Drop every callee local/parameter/body temporary at the return
        // point without running a statement-boundary collector safepoint
        // (frame recycling does not run one either).
        self.emit(OP_CLEAR_INLINE_TEMPS, local_base, body_high, 0, line);
        // Move the result into the caller destination; src becomes None and
        // the old destination value drops after callee locals already did.
        self.emit(OP_MOVE_REG, dest as u32, res_reg as u32, 0, line);
        let range_end = self.code.len() as u32;
        self.inline_ranges.push(InlineRangeMeta {
            start: range_start,
            end: range_end,
            clear_base: local_base as u16,
            clear_end: body_high as u16,
            res_reg,
        });
        if let Some((fallback_label, global_slot)) = fallback {
            let done_label = self.add_label();
            self.emit_jump(done_label, line);
            self.place_label(fallback_label);
            let has_deferred_args = arg_sources
                .iter()
                .any(|a| matches!(a, ArgSource::Local { .. } | ArgSource::Capture { .. }));
            let meta_idx = self.calls.len() as u32;
            self.calls.push(CallMeta {
                callee: Some(StaticCallee::Global(global_slot)),
                callee_line: line as u32,
                args: arg_sources.clone(),
                has_deferred_args,
                positional_count: arg_sources.len() as u16,
                keywords: Vec::new(),
            });
            self.emit(OP_CALL_STATIC, dest as u32, meta_idx, 0, line);
            self.place_label(done_label);
        }
        self.next_reg = mark;
        self.stmt_temp_high = pre_high;
        self.stmt_used_temp = pre_used;
        Ok(())
    }

    fn emit_inline_arg_load(&mut self, src: &ArgSource, dst: u16, call_line: usize) {
        match src {
            ArgSource::Reg(r) => {
                self.emit(OP_LOAD_LOCAL, dst as u32, *r as u32, 0, call_line)
            }
            ArgSource::Const(k) => {
                self.emit(OP_LOAD_CONST, dst as u32, *k, 0, call_line)
            }
            ArgSource::Local { slot, line } => {
                self.emit(OP_LOAD_LOCAL, dst as u32, *slot as u32, 0, *line as usize)
            }
            ArgSource::Capture { idx, line } => {
                self.emit(OP_LOAD_CAPTURE, dst as u32, *idx as u32, 0, *line as usize)
            }
            ArgSource::Global { slot, line } => {
                self.emit(OP_LOAD_GLOBAL, dst as u32, *slot as u32, 0, *line as usize)
            }
            ArgSource::ImportSlot { slot, name, line } => {
                let slot = slot.unwrap_or(IMPORT_SLOT_NONE) as u32;
                self.emit(OP_LOAD_IMPORT, dst as u32, slot, *name, *line as usize)
            }
        }
    }
}
