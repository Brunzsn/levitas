//! Call and method-call lowering.

use super::*;

impl<'a, 'i> FunctionBuilder<'a, 'i> {
    /// Statically resolved callees whose load is pure and always defined:
    /// builtins and already-bound imports. Locals/captures/globals are left
    /// dynamic so their uninitialized/undefined errors keep exact
    /// left-to-right ordering before argument evaluation.
    pub(crate) fn static_callee(
        &self,
        shared: &SharedCtx<'_>,
        callee: &Expr,
        allow_global: bool,
    ) -> Option<StaticCallee> {
        let mut e = callee;
        while let ExprKind::Paren(inner) = &e.kind {
            e = inner;
        }
        let ExprKind::Var(name) = &e.kind else {
            return None;
        };
        if let Some(slot) = shared.scope.local_slot(name) {
            if self.safe_locals_ready && self.direct_call_locals.contains(&slot) {
                return Some(StaticCallee::Local(slot));
            }
            return None;
        }
        if shared.scope.capture_map.contains_key(name) {
            return None;
        }
        if shared.module.imports.contains(name) {
            return Some(StaticCallee::ImportSlot {
                slot: shared.import_slot(name),
                name: name.clone(),
            });
        }
        if let Some(slot) = shared.module.globals.get(name) {
            if allow_global {
                return Some(StaticCallee::Global(*slot));
            }
            return None;
        }
        builtin_static(name).map(|(id, _)| StaticCallee::Builtin(id))
    }

    fn arg_is_pure_read(&self, shared: &SharedCtx<'_>, expr: &Expr) -> bool {
        let mut e = expr;
        while let ExprKind::Paren(inner) = &e.kind {
            e = inner;
        }
        if let ExprKind::Var(name) = &e.kind {
            shared.scope.local_slot(name).is_some()
                || shared.scope.capture_map.contains_key(name)
        } else {
            false
        }
    }

    fn prepare_call_arg_consts(&self, args: &[CallArg]) -> Vec<Option<Value>> {
        args.iter().map(|arg| try_const_eval(&arg.expr)).collect()
    }

    fn call_args_all_pure(
        &self,
        shared: &SharedCtx<'_>,
        args: &[CallArg],
        consts: &[Option<Value>],
    ) -> bool {
        args.iter()
            .enumerate()
            .all(|(i, arg)| consts[i].is_some() || self.arg_is_pure_read(shared, &arg.expr))
    }

    /// Compile call arguments to compact value sources. Constant expressions
    /// and a trailing plain local/capture read emit no instruction at all;
    /// all other expressions evaluate into temporaries left-to-right.
    pub(crate) fn compile_call_args(
        &mut self,
        shared: &SharedCtx<'_>,
        args: &[CallArg],
        allow_defer_locals: bool,
    ) -> IResult<(Vec<ArgSource>, Vec<(u16, String)>)> {
        let mut consts = self.prepare_call_arg_consts(args);
        let all_pure = allow_defer_locals && self.call_args_all_pure(shared, args, &consts);
        self.compile_call_args_prepared(shared, args, allow_defer_locals, all_pure, &mut consts)
    }

    fn compile_call_args_prepared(
        &mut self,
        shared: &SharedCtx<'_>,
        args: &[CallArg],
        allow_defer_locals: bool,
        all_pure: bool,
        consts: &mut [Option<Value>],
    ) -> IResult<(Vec<ArgSource>, Vec<(u16, String)>)> {
        let mut sources = Vec::with_capacity(args.len());
        let mut keywords = Vec::new();
        let last = args.len().saturating_sub(1);
        // When every argument is a constant or a direct local/capture read,
        // no argument emits instructions, so deferring all reads to the call
        // preserves evaluation order (including container mutations between
        // arguments) and avoids argument temp copies.
        for (i, arg) in args.iter().enumerate() {
            if let Some(k) = &arg.keyword {
                keywords.push((i as u16, k.clone()));
            }
            if let Some(value) = consts[i].take() {
                sources.push(ArgSource::Const(self.add_const(value)));
                continue;
            }
            if allow_defer_locals && (all_pure || i == last) {
                let mut e = &arg.expr;
                while let ExprKind::Paren(inner) = &e.kind {
                    e = inner;
                }
                if let ExprKind::Var(name) = &e.kind {
                    if let Some(slot) = shared.scope.local_slot(name) {
                        sources.push(ArgSource::Local { slot, line: arg.expr.line as u32 });
                        continue;
                    }
                    if let Some(idx) = shared.scope.capture_map.get(name) {
                        sources.push(ArgSource::Capture { idx: *idx, line: arg.expr.line as u32 });
                        continue;
                    }
                }
            }
            let r = self.alloc_temp();
            self.compile_expr(shared, &arg.expr, r)?;
            sources.push(ArgSource::Reg(r));
        }
        Ok((sources, keywords))
    }

    pub(crate) fn compile_call(&mut self, shared: &SharedCtx<'_>, callee: &Expr, args: &[CallArg], line: usize, dest: u16) -> IResult<()> {
        if let Some(candidate) = self.inline_candidate(shared, callee, args) {
            return self.compile_inline_call(shared, candidate, args, line, dest);
        }
        let mark = self.next_reg;
        let mut arg_consts = self.prepare_call_arg_consts(args);
        let all_pure_args = self.call_args_all_pure(shared, args, &arg_consts);
        let callee_src = self.static_callee(shared, callee, all_pure_args);
        let callee_reg = if callee_src.is_some() {
            0
        } else {
            let r = self.alloc_temp();
            self.compile_expr(shared, callee, r)?;
            r
        };
        let (arg_sources, keywords) = self.compile_call_args_prepared(
            shared,
            args,
            true,
            all_pure_args,
            &mut arg_consts,
        )?;
        let meta_idx = self.calls.len() as u32;
        let positional_count = (arg_sources.len() - keywords.len()) as u16;
        let is_static = callee_src.is_some();
        let has_deferred_args = arg_sources
            .iter()
            .any(|a| matches!(a, ArgSource::Local { .. } | ArgSource::Capture { .. }));
        self.calls.push(CallMeta {
            callee: callee_src,
            callee_line: callee.line as u32,
            args: arg_sources,
            has_deferred_args,
            positional_count,
            keywords,
        });
        if is_static {
            self.emit(OP_CALL_STATIC, dest as u32, meta_idx, 0, line);
        } else {
            self.emit(OP_CALL, callee_reg as u32, dest as u32, meta_idx, line);
        }
        self.release_to(mark);
        Ok(())
    }

    pub(crate) fn compile_method_call(
        &mut self,
        shared: &SharedCtx<'_>,
        receiver: &Expr,
        method: &str,
        args: &[CallArg],
        line: usize,
        dest: u16,
    ) -> IResult<()> {
        let mark = self.next_reg;
        let decomposed = decompose_place_target(receiver);
        let simple_place_receiver = decomposed
            .as_ref()
            .map(|(_, raw)| raw.is_empty())
            .unwrap_or(false);
        let module_export_slot = if simple_place_receiver {
            decomposed.as_ref().and_then(|(root, _)| {
                if shared.module.imports.contains(root) {
                    shared.namespace_export_slot(root, method)
                } else {
                    None
                }
            })
        } else {
            None
        };
        let (arg_sources, keywords) = self.compile_call_args(shared, args, simple_place_receiver)?;
        let receiver_meta = if let Some((root, raw)) = decomposed {
            let mut operand_exprs: Vec<&Expr> = Vec::with_capacity(raw.len());
            for seg in &raw {
                if let RawSeg::Index(e) = seg {
                    operand_exprs.push(e);
                }
            }
            let sources = self.lower_place_operand_sources(shared, &operand_exprs, 0)?;
            let mut source_idx = 0usize;
            let mut segments = Vec::with_capacity(raw.len());
            for seg in raw {
                match seg {
                    RawSeg::Key(k) => segments.push(SegmentDesc::Key(k.to_string())),
                    RawSeg::Index(_) => {
                        let src = sources[source_idx];
                        source_idx += 1;
                        segments.push(match src {
                            PlaceOperand::Arg(ArgSource::Reg(r)) => SegmentDesc::Index(r),
                            PlaceOperand::Arg(other) => SegmentDesc::IndexArg(other),
                            PlaceOperand::IndexComputed { op, lhs, k, line } => {
                                SegmentDesc::IndexComputed { op, lhs, k, line }
                            }
                        });
                    }
                }
            }
            let place = PlaceDesc { root: self.emit_root_ref(shared, &root), segments };
            MethodReceiver::Place(place)
        } else {
            let r = self.alloc_temp();
            self.compile_expr(shared, receiver, r)?;
            MethodReceiver::Value(r)
        };
        let meta_idx = self.methods.len() as u32;
        // Intern the method identity/flags once at compile time;
        // the original name stays for exact diagnostics and for
        // un-interned (module-export/host) dispatch.
        let id = MethodId::from_name(method);
        self.methods.push(MethodMeta {
            method: method.to_string(),
            id,
            flags: id.flags(),
            args: arg_sources,
            keywords,
            receiver: receiver_meta,
            module_export_slot,
        });
        self.emit(OP_METHOD_CALL, dest as u32, meta_idx, 0, line);
        self.release_to(mark);
        Ok(())
    }
}
