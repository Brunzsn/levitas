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

use super::*;

impl<'a, 'i> FunctionBuilder<'a, 'i> {
    /// Resolve an eligible static user-function declaration for a direct
    /// call. Returns None for every unproven/dynamic/unsafe case so the
    /// caller falls back to the ordinary call lowering unchanged.
    pub(crate) fn inline_candidate(
        &self,
        shared: &SharedCtx<'_>,
        callee: &Expr,
        args: &[CallArg],
    ) -> Option<Rc<InlineFn<'i>>> {
        let inline = self.inline?;
        if shared.module.dynamic {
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
        let candidate = if let Some(slot) = shared.scope.local_slot(name) {
            // Local callables inside an inlined callee body are parameters or
            // callee locals, never nested function declarations (those are
            // rejected), so only real caller-scope local declarations inline.
            if !self.inline_returns.is_empty() || !self.inline_ready_locals.contains(&slot) {
                return None;
            }
            inline.lookup(self.scope_id, name)?
        } else if shared.scope.capture_map.contains_key(name) {
            return None;
        } else if !shared.module.imports.is_empty() && shared.module.imports.contains(name) {
            return None;
        } else if let Some(&slot) = shared.module.globals.get(name) {
            if !self.inline_ready_globals.contains(&slot) {
                return None;
            }
            inline.lookup(0, name)?
        } else {
            return None;
        };
        if args.len() != candidate.param_slots.len() {
            return None;
        }
        if self.inline_stack.contains(&candidate.scope_id) {
            return None;
        }
        Some(candidate)
    }

    pub(crate) fn compile_inline_call(
        &mut self,
        shared: &SharedCtx<'_>,
        candidate: Rc<InlineFn<'i>>,
        args: &[CallArg],
        line: usize,
        dest: u16,
    ) -> IResult<()> {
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
                StmtKind::Return(Some(expr)) => Some(Some((expr, stmt.line))),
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
                Some((expr, _)) => self.compile_expr(&inline_shared, expr, res_reg).map(|()| false),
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
        }
    }
}
