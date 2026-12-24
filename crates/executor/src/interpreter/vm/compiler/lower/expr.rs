//! Expression, operand, and construction lowering.

use super::*;

impl<'a, 'i> FunctionBuilder<'a, 'i> {
    /// Compile a read-only expression into either a direct local slot (no
    /// copy) or a freshly allocated temporary register. The caller releases
    /// back to its saved mark after consuming the operand.
    pub(crate) fn compile_operand(&mut self, shared: &SharedCtx<'_>, expr: &Expr) -> IResult<u16> {
        let mut e = expr;
        while let ExprKind::Paren(inner) = &e.kind {
            e = inner;
        }
        if let ExprKind::Var(name) = &e.kind {
            if let Some(slot) = shared.scope.local_slot(name) {
                return Ok(slot);
            }
        }
        let r = self.alloc_temp();
        self.compile_expr(shared, expr, r)?;
        Ok(r)
    }

    /// Resolve a simple variable name to a direct operand source.
    /// Priority matches `emit_load_name`: local, capture, import, global.
    /// Unknown/builtin/dynamic names return None so the caller falls
    /// back to ordinary instruction lowering with exact diagnostics.
    fn simple_name_source(
        &mut self,
        shared: &SharedCtx<'_>,
        name: &str,
        line: u32,
    ) -> Option<OperandSource> {
        if let Some(slot) = shared.scope.local_slot(name) {
            return Some(OperandSource::Local { slot, line });
        }
        if let Some(idx) = shared.scope.capture_map.get(name) {
            return Some(OperandSource::Capture { idx: *idx, line });
        }
        if !shared.module.imports.is_empty() && shared.module.imports.contains(name) {
            let name_idx = self.add_name(name);
            let slot = shared.import_slot(name);
            return Some(OperandSource::ImportSlot { slot, name: name_idx, line });
        }
        if let Some(slot) = shared.module.globals.get(name) {
            return Some(OperandSource::Global { slot: *slot, line });
        }
        None
    }

    /// Classify a collection/construction operand expression into a
    /// direct metadata source without emitting instructions. Constants
    /// and simple local/capture/import/global reads qualify; complex
    /// expressions and unresolved/dynamic names return None for the
    /// safe temporary-register fallback.
    pub(crate) fn simple_operand_source(
        &mut self,
        shared: &SharedCtx<'_>,
        expr: &Expr,
    ) -> Option<OperandSource> {
        let const_value = try_const_eval(expr);
        self.simple_operand_source_with_const(shared, expr, const_value)
    }

    fn simple_operand_source_with_const(
        &mut self,
        shared: &SharedCtx<'_>,
        expr: &Expr,
        const_value: Option<Value>,
    ) -> Option<OperandSource> {
        if let Some(value) = const_value {
            return Some(OperandSource::Const(self.add_const(value)));
        }
        let e = strip_parens(expr);
        if let ExprKind::Var(name) = &e.kind {
            return self.simple_name_source(shared, name, e.line as u32);
        }
        None
    }

    /// Classify a simple place-assignment operand into an ArgSource.
    /// Constants, locals, captures, module globals, and imports carry
    /// their source line so runtime resolution preserves exact error
    /// line/precedence. Unknown or dynamic names keep the temp fallback.
    pub(crate) fn simple_assign_source(&mut self, shared: &SharedCtx<'_>, expr: &Expr) -> Option<ArgSource> {
        if let Some(value) = try_const_eval(expr) {
            return Some(ArgSource::Const(self.add_const(value)));
        }
        let e = strip_parens(expr);
        if let ExprKind::Var(name) = &e.kind {
            if let Some(slot) = shared.scope.local_slot(name) {
                return Some(ArgSource::Local { slot, line: e.line as u32 });
            }
            if let Some(idx) = shared.scope.capture_map.get(name) {
                return Some(ArgSource::Capture { idx: *idx, line: e.line as u32 });
            }
            if shared.module.imports.contains(name) {
                let name_idx = self.add_name(name);
                let slot = shared.import_slot(name);
                return Some(ArgSource::ImportSlot { slot, name: name_idx, line: e.line as u32 });
            }
            if let Some(slot) = shared.module.globals.get(name) {
                return Some(ArgSource::Global { slot: *slot, line: e.line as u32 });
            }
        }
        None
    }

    /// Lower place-operand expressions already ordered by evaluation
    /// (RHS first, then index segments left to right) into ArgSource
    /// metadata while preserving runtime order. Direct sources are
    /// deferred only until a later operand needs a temp fallback; pending
    /// direct loads are then emitted in source order before compiling that
    /// fallback. Constants remain direct because they have no runtime work,
    /// errors, or side effects.
    pub(crate) fn lower_place_operand_sources(
        &mut self,
        shared: &SharedCtx<'_>,
        exprs: &[&Expr],
        index_start: usize,
    ) -> IResult<Vec<PlaceOperand>> {
        let mut sources: Vec<PlaceOperand> = Vec::with_capacity(exprs.len());
        let mut pending: Vec<usize> = Vec::new();
        for (idx, &expr) in exprs.iter().enumerate() {
            let direct = self.simple_assign_source(shared, expr).map(PlaceOperand::Arg);
            let operand = if direct.is_some() {
                direct
            } else if idx >= index_start {
                self.simple_computed_index(shared, expr)
            } else {
                None
            };
            if let Some(op) = operand {
                let defer = !matches!(op, PlaceOperand::Arg(ArgSource::Const(_)));
                if defer {
                    pending.push(idx);
                }
                sources.push(op);
            } else {
                for pending_idx in pending.drain(..) {
                    let temp = self.alloc_temp();
                    self.compile_expr(shared, exprs[pending_idx], temp)?;
                    sources[pending_idx] = PlaceOperand::Arg(ArgSource::Reg(temp));
                }
                let temp = self.alloc_temp();
                self.compile_expr(shared, expr, temp)?;
                sources.push(PlaceOperand::Arg(ArgSource::Reg(temp)));
            }
        }
        Ok(sources)
    }

    /// Recognise a computed index operand `lhs op const` where the left
    /// side is itself a simple direct source. Evaluation is deferred to
    /// the consumer in segment order, preserving the binary expression's
    /// line and avoiding a temp REM/op instruction.
    fn simple_computed_index(&mut self, shared: &SharedCtx<'_>, expr: &Expr) -> Option<PlaceOperand> {
        let e = strip_parens(expr);
        let ExprKind::Binary(op, lhs, rhs) = &e.kind else {
            return None;
        };
        if matches!(op, BinaryOp::And | BinaryOp::Or) {
            return None;
        }
        let value = try_const_eval(rhs)?;
        let lhs_src = self.simple_assign_source(shared, lhs)?;
        let k = self.add_const(value);
        Some(PlaceOperand::IndexComputed {
            op: *op,
            lhs: lhs_src,
            k,
            line: e.line as u32,
        })
    }

    /// Classify a pure operand expression into a metadata value source
    /// without emitting instructions. Qualifying shapes: constants,
    /// locals/captures/imports/globals, chained index reads with pure
    /// base/keys, and unshadowed builtin `length(arg)` with a simple
    /// argument. Anything else returns None so the caller falls back to
    /// the ordinary operand/register lowering.
    pub(crate) fn simple_value_source(&mut self, shared: &SharedCtx<'_>, expr: &Expr) -> Option<ValueSource> {
        if let Some(value) = try_const_eval(expr) {
            return Some(ValueSource::Const(self.add_const(value)));
        }
        let e = strip_parens(expr);
        if let ExprKind::Var(name) = &e.kind {
            if let Some(slot) = shared.scope.local_slot(name) {
                return Some(ValueSource::Reg(slot));
            }
            if let Some(idx) = shared.scope.capture_map.get(name) {
                return Some(ValueSource::Capture { idx: *idx, line: e.line as u32 });
            }
            if shared.module.imports.contains(name) {
                let name_idx = self.add_name(name);
                let slot = shared.import_slot(name);
                return Some(ValueSource::ImportSlot { slot, name: name_idx, line: e.line as u32 });
            }
            if let Some(slot) = shared.module.globals.get(name) {
                return Some(ValueSource::Global { slot: *slot, line: e.line as u32 });
            }
            return None;
        }
        if let Some((arg_expr, call_line)) = self.builtin_length_arg(shared, e) {
            if let Some(arg) = self.simple_assign_source(shared, arg_expr) {
                return Some(ValueSource::Length { arg, call_line });
            }
            return None;
        }
        if let ExprKind::Index(_, _) = &e.kind {
            let (base_expr, raw_steps) = index_chain_parts(e)?;
            let base_src = self.simple_value_source(shared, base_expr)?;
            let mut steps = Vec::with_capacity(raw_steps.len());
            for (key_expr, step_line) in raw_steps {
                let key_src = self.simple_value_source(shared, key_expr)?;
                // A deferred length() key could reorder its call errors
                // relative to the base read; keep it on the generic path.
                if matches!(key_src, ValueSource::Length { .. }) {
                    return None;
                }
                steps.push(IndexStep {
                    key: key_src,
                    line: step_line,
                });
            }
            let idx = self.index_paths.len() as u32;
            self.index_paths.push(IndexPathMeta {
                base: base_src,
                steps,
            });
            return Some(ValueSource::Index(idx));
        }
        None
    }

    pub(crate) fn emit_binary_src(
        &mut self,
        dest: u16,
        op: BinaryOp,
        lhs: ValueSource,
        rhs: ValueSource,
        rhs_first: bool,
        line: usize,
    ) {
        let meta_idx = self.binary_srcs.len() as u32;
        let opcode = binary_opcode(op).expect("binary source op is not short-circuiting");
        self.binary_srcs.push(BinarySrcMeta { op, opcode, lhs, rhs, rhs_first });
        self.emit(OP_BINARY_SRC, dest as u32, meta_idx, 0, line);
    }

    pub(crate) fn emit_load_name(&mut self, shared: &SharedCtx<'_>, name: &str, dest: u16, line: usize) -> IResult<()> {
        if let Some(slot) = shared.scope.local_slot(name) {
            self.emit(OP_LOAD_LOCAL, dest as u32, slot as u32, 0, line);
            return Ok(());
        }
        if !shared.scope.capture_map.is_empty() {
            if let Some(idx) = shared.scope.capture_map.get(name) {
                self.emit(OP_LOAD_CAPTURE, dest as u32, *idx as u32, 0, line);
                return Ok(());
            }
        }
        if !shared.module.imports.is_empty() && shared.module.imports.contains(name) {
            let n = self.add_name(name);
            let slot = shared
                .import_slot(name)
                .map(|s| s as u32)
                .unwrap_or(IMPORT_SLOT_NONE as u32);
            self.emit(OP_LOAD_IMPORT, dest as u32, slot, n, line);
            return Ok(());
        }
        if let Some(slot) = shared.module.globals.get(name) {
            self.emit(OP_LOAD_GLOBAL, dest as u32, *slot as u32, 0, line);
            return Ok(());
        }
        if let Some((_, s)) = builtin_static(name) {
            let idx = self.add_const(Value::BuiltinRef(s));
            self.emit(OP_LOAD_CONST, dest as u32, idx, 0, line);
            return Ok(());
        }
        let n = self.add_name(name);
        if shared.module.dynamic {
            self.emit(OP_LOAD_NAME, dest as u32, n, 0, line);
        } else {
            self.emit(OP_LOAD_UNDEFINED, n, 0, 0, line);
        }
        Ok(())
    }

    pub(crate) fn emit_root_ref(&self, shared: &SharedCtx<'_>, name: &str) -> RootRef {
        if let Some(slot) = shared.scope.local_slot(name) {
            RootRef::Local(slot)
        } else if let Some(idx) = shared.scope.capture_map.get(name) {
            RootRef::Capture(*idx)
        } else if !shared.module.imports.is_empty() && shared.module.imports.contains(name) {
            RootRef::Import { slot: shared.import_slot(name), name: name.to_string() }
        } else {
            RootRef::Name(name.to_string())
        }
    }

    pub(crate) fn compile_expr(&mut self, shared: &SharedCtx<'_>, expr: &Expr, dest: u16) -> IResult<()> {
        let line = expr.line;
        if matches!(
            &expr.kind,
            ExprKind::Unary(_, _)
                | ExprKind::Binary(_, _, _)
                | ExprKind::Paren(_)
                | ExprKind::List(_)
                | ExprKind::Map(_)
        ) {
            if let Some(value) = try_const_eval(expr) {
                self.load_const(dest, value, line);
                return Ok(());
            }
        }
        match &expr.kind {
            ExprKind::NoneLit => self.emit(OP_LOAD_NONE, dest as u32, 0, 0, line),
            ExprKind::BoolLit(b) => {
                let op = if *b { OP_LOAD_TRUE } else { OP_LOAD_FALSE };
                self.emit(op, dest as u32, 0, 0, line);
            }
            ExprKind::NumberLit(n) => self.load_const(dest, Value::Number(*n), line),
            ExprKind::StrLit(s) => self.load_const(dest, Value::str(s), line),
            ExprKind::BytesLit(data) => self.load_const(dest, Value::bytes(data.clone()), line),
            ExprKind::FormattedString(parts) => {
                let mark = self.next_reg;
                let mut metas = Vec::with_capacity(parts.len());
                for part in parts {
                    match part {
                        FormattedPart::Text(t) => metas.push(FormatPartMeta::Text(t.clone())),
                        FormattedPart::Expr(e) => {
                            let r = self.compile_operand(shared, e)?;
                            metas.push(FormatPartMeta::Reg(r));
                        }
                    }
                }
                let idx = self.formats.len() as u32;
                self.formats.push(FormatMeta::new(metas));
                self.emit(OP_FORMAT, dest as u32, idx, 0, line);
                self.release_to(mark);
            }
            ExprKind::Var(name) => {
                self.emit_load_name(shared, name, dest, line)?;
            }
            ExprKind::Paren(inner) => self.compile_expr(shared, inner, dest)?,
            ExprKind::List(items) => {
                self.compile_list_literal(shared, items, dest, line)?;
            }
            ExprKind::Map(pairs) => {
                self.compile_map_literal(shared, pairs, dest, line)?;
            }
            ExprKind::Unary(op, operand) => {
                let mark = self.next_reg;
                // Suspension point (SPEC 6.7): the scheduler saves the whole
                // frame segment and resumes at the next instruction once the
                // target task completes.
                let r = self.compile_operand(shared, operand)?;
                let opc = match op {
                    UnaryOp::Neg => OP_UNARY_NEG,
                    UnaryOp::Not => OP_UNARY_NOT,
                    UnaryOp::BitNot => OP_UNARY_BITNOT,
                    UnaryOp::Await => OP_AWAIT,
                };
                self.emit(opc, dest as u32, r as u32, 0, line);
                self.release_to(mark);
            }
            ExprKind::Binary(BinaryOp::And, left, right) => {
                let mark = self.next_reg;
                let l = self.compile_operand(shared, left)?;
                let false_label = self.add_label();
                let end = self.add_label();
                self.emit_jump_if_false(l, false_label, line);
                if is_known_bool_expr(right) {
                    self.compile_expr(shared, right, dest)?;
                } else {
                    let r = self.alloc_temp();
                    self.compile_expr(shared, right, r)?;
                    self.emit(OP_TRUTHY, dest as u32, r as u32, 0, line);
                }
                self.emit_jump(end, line);
                self.place_label(false_label);
                self.emit(OP_LOAD_FALSE, dest as u32, 0, 0, line);
                self.place_label(end);
                self.release_to(mark);
            }
            ExprKind::Binary(BinaryOp::Or, left, right) => {
                let mark = self.next_reg;
                let l = self.compile_operand(shared, left)?;
                let right_label = self.add_label();
                let end = self.add_label();
                self.emit_jump_if_false(l, right_label, line);
                self.emit(OP_LOAD_TRUE, dest as u32, 0, 0, line);
                self.emit_jump(end, line);
                self.place_label(right_label);
                if is_known_bool_expr(right) {
                    self.compile_expr(shared, right, dest)?;
                } else {
                    let r = self.alloc_temp();
                    self.compile_expr(shared, right, r)?;
                    self.emit(OP_TRUTHY, dest as u32, r as u32, 0, line);
                }
                self.place_label(end);
                self.release_to(mark);
            }
            ExprKind::Binary(op, left, right) => {
                let mark = self.next_reg;
                let right_src = self.simple_value_source(shared, right);
                let left_src = if right_src.is_some() {
                    self.simple_value_source(shared, left)
                } else {
                    None
                };
                match (right_src, left_src) {
                    (Some(ValueSource::Const(cidx)), Some(ValueSource::Reg(l))) => {
                        let opc = binary_const_opcode(*op).expect("short-circuit handled");
                        self.emit(opc, dest as u32, l as u32, cidx, line);
                    }
                    (Some(ValueSource::Const(cidx)), Some(ls)) => {
                        self.emit_binary_src(dest, *op, ls, ValueSource::Const(cidx), false, line);
                    }
                    (Some(ValueSource::Const(cidx)), None) => {
                        let l = self.compile_operand(shared, left)?;
                        let opc = binary_const_opcode(*op).expect("short-circuit handled");
                        self.emit(opc, dest as u32, l as u32, cidx, line);
                    }
                    (Some(ValueSource::Reg(r)), Some(ValueSource::Reg(l))) => {
                        let opc = binary_opcode(*op).expect("short-circuit handled");
                        self.emit(opc, dest as u32, l as u32, r as u32, line);
                    }
                    (Some(ValueSource::Reg(r)), Some(ls)) => {
                        self.emit_binary_src(dest, *op, ls, ValueSource::Reg(r), false, line);
                    }
                    (Some(ValueSource::Reg(r)), None) => {
                        let l = self.compile_operand(shared, left)?;
                        let opc = binary_opcode(*op).expect("short-circuit handled");
                        self.emit(opc, dest as u32, l as u32, r as u32, line);
                    }
                    (Some(rs), Some(ls)) => {
                        self.emit_binary_src(dest, *op, ls, rs, false, line);
                    }
                    (Some(rs), None) => {
                        let l = self.compile_operand(shared, left)?;
                        self.emit_binary_src(dest, *op, ValueSource::Reg(l), rs, false, line);
                    }
                    (None, _) => {
                        let l = self.compile_operand(shared, left)?;
                        let r = self.compile_operand(shared, right)?;
                        let opc = binary_opcode(*op).expect("short-circuit handled");
                        self.emit(opc, dest as u32, l as u32, r as u32, line);
                    }
                }
                self.release_to(mark);
            }
            ExprKind::IfExpr { cond, then_expr, else_expr } => {
                let mark = self.next_reg;
                let else_label = self.add_label();
                let end = self.add_label();
                self.compile_jump_if_false(shared, cond, else_label, line)?;
                self.release_to(mark);
                self.compile_expr(shared, then_expr, dest)?;
                self.emit_jump(end, line);
                self.place_label(else_label);
                self.compile_expr(shared, else_expr, dest)?;
                self.place_label(end);
                self.release_to(mark);
            }
            ExprKind::Index(obj, idx) => {
                // Fuse chained indexing `base[k0][k1]...` when every key
                // is a pure metadata source so deferred resolution keeps
                // source evaluation order. Single-index reads keep the
                // specialized GET_INDEX/GET_INDEX_CONST/GET_INDEX_COMPUTED
                // forms.
                if let Some((base_expr, raw_steps)) = index_chain_parts(expr) {
                    if raw_steps.len() >= 2 {
                        let key_sources: Option<Vec<ValueSource>> = raw_steps
                            .iter()
                            .map(|(key_expr, _)| {
                                let src = self.simple_value_source(shared, key_expr)?;
                                if matches!(src, ValueSource::Length { .. }) {
                                    None
                                } else {
                                    Some(src)
                                }
                            })
                            .collect();
                        if let Some(key_sources) = key_sources {
                            let mark = self.next_reg;
                            let base_src = if let Some(src) = self.simple_value_source(shared, base_expr) {
                                src
                            } else {
                                let r = self.compile_operand(shared, base_expr)?;
                                ValueSource::Reg(r)
                            };
                            let steps = raw_steps
                                .into_iter()
                                .zip(key_sources)
                                .map(|((_, step_line), key)| IndexStep { key, line: step_line })
                                .collect();
                            let meta_idx = self.index_paths.len() as u32;
                            self.index_paths.push(IndexPathMeta { base: base_src, steps });
                            self.emit(OP_GET_INDEX_PATH, dest as u32, meta_idx, 0, line);
                            self.release_to(mark);
                            return Ok(());
                        }
                    }
                }
                let mark = self.next_reg;
                let o = self.compile_operand(shared, obj)?;
                if let Some(value) = try_const_eval(idx) {
                    let cidx = self.add_const(value);
                    self.emit(OP_GET_INDEX_CONST, dest as u32, o as u32, cidx, line);
                } else {
                    let mut idx_e = idx;
                    while let ExprKind::Paren(inner) = &idx_e.kind {
                        idx_e = inner;
                    }
                    let computed = if let ExprKind::Binary(inner_op, inner_left, inner_right) = &idx_e.kind {
                        if !matches!(inner_op, BinaryOp::And | BinaryOp::Or) {
                            try_const_eval(inner_right).map(|value| (*inner_op, inner_left, value))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some((inner_op, inner_left, value)) = computed {
                        use levitas_core::Number;
                        let offset = match (inner_op, &value) {
                            (BinaryOp::Add, Value::Number(Number::Int(y))) => Some(*y),
                            (BinaryOp::Sub, Value::Number(Number::Int(y))) => y.checked_neg(),
                            _ => None,
                        };
                        let lhs = self.compile_operand(shared, inner_left)?;
                        let k = self.add_const(value);
                        let meta_idx = self.index_computed.len() as u32;
                        self.index_computed.push(IndexComputedMeta {
                            op: inner_op,
                            lhs,
                            k,
                            inner_line: idx_e.line as u32,
                            offset,
                        });
                        self.emit(OP_GET_INDEX_COMPUTED, dest as u32, o as u32, meta_idx, line);
                    } else {
                        let i = self.compile_operand(shared, idx)?;
                        self.emit(OP_GET_INDEX, dest as u32, o as u32, i as u32, line);
                    }
                }
                self.release_to(mark);
            }
            ExprKind::Slice { object, start, stop, step } => {
                let mark = self.next_reg;
                let o = self.compile_operand(shared, object)?;
                let eval = |c: &mut Self, e: &Option<Box<Expr>>| -> IResult<Option<SliceBoundMeta>> {
                    match e {
                        Some(e) => {
                            // Constant-foldable bounds (literals and pure
                            // literal arithmetic) go straight into
                            // the constant pool: no temp-register load at
                            // execution and no operand clone. Folding is
                            // exact: try_const_eval only succeeds for
                            // expressions whose runtime evaluation is
                            // pure and cannot fail, so every erroring or
                            // non-constant bound still compiles to a
                            // register operand evaluated in the same
                            // object -> start -> stop -> step order.
                            if let Some(value) = try_const_eval(e) {
                                let idx = c.add_const(value);
                                Ok(Some(SliceBoundMeta::Const(idx)))
                            } else {
                                Ok(Some(SliceBoundMeta::Reg(c.compile_operand(shared, e)?)))
                            }
                        }
                        None => Ok(None),
                    }
                };
                let s = eval(self, start)?;
                let t = eval(self, stop)?;
                let p = eval(self, step)?;
                let idx = self.slices.len() as u32;
                self.slices.push(SliceMeta { start: s, stop: t, step: p });
                self.emit(OP_SLICE, dest as u32, o as u32, idx, line);
                self.release_to(mark);
            }
            ExprKind::Get(obj, name) => {
                let mark = self.next_reg;
                let mut steps = Vec::new();
                let mut cur = expr;
                while let ExprKind::Get(inner, seg) = &cur.kind {
                    steps.push(AttrStep { name: seg.clone(), line: cur.line as u32, export_slot: None });
                    cur = inner;
                }
                if steps.len() >= 2 {
                    let o = self.compile_operand(shared, cur)?;
                    steps.reverse();
                    let first_name = steps[0].name.clone();
                    steps[0].export_slot = shared.export_slot_for_expr(cur, &first_name);
                    let idx = self.attr_paths.len() as u32;
                    self.attr_paths.push(AttrPathMeta { steps });
                    self.emit(OP_GET_ATTR_PATH, dest as u32, o as u32, idx, line);
                } else {
                    let o = self.compile_operand(shared, obj)?;
                    let export_slot = shared.export_slot_for_expr(obj, name);
                    self.emit_get_attr(dest, o, name, export_slot, line);
                }
                self.release_to(mark);
            }
            ExprKind::Function { name, params, body, is_async } => {
                let mark = self.next_reg;
                let child_id = self.compile_child(shared, expr as *const Expr as usize, name.as_deref(), params, body, *is_async)?;
                let global_child = (shared.base_proto_id + child_id) as u32;
                self.children.push(global_child as usize);
                self.emit(OP_MAKE_CLOSURE, dest as u32, global_child, 0, line);
                self.release_to(mark);
            }
            ExprKind::Call(callee, args) => {
                if let ExprKind::Get(receiver, method) = &callee.kind {
                    self.compile_method_call(shared, receiver, method, args, line, dest)?;
                } else {
                    self.compile_call(shared, callee, args, line, dest)?;
                }
            }
            ExprKind::Construct { head, fields } => {
                self.compile_construct(shared, head, fields, line, dest)?;
            }
            ExprKind::Match { scrutinee, arms } => {
                self.compile_match(shared, scrutinee, arms, line, dest)?;
            }
        }
        Ok(())
    }

    /// Lower a non-empty dynamic list literal. Constants always stay
    /// in metadata; a simple binding read stays in metadata only when
    /// no complex expression follows it (matching call-argument
    /// deferral). Any binding before a complex expression is
    /// materialized into a temp in source order so left-to-right
    /// evaluation, error precedence, and COW snapshots are unchanged.
    fn compile_list_literal(
        &mut self,
        shared: &SharedCtx<'_>,
        items: &[Expr],
        dest: u16,
        line: usize,
    ) -> IResult<()> {
        let mark = self.next_reg;
        if items.is_empty() {
            self.emit(OP_MAKE_LIST, dest as u32, 0, 0, line);
            self.release_to(mark);
            return Ok(());
        }
        let mut simple: Vec<Option<OperandSource>> = Vec::with_capacity(items.len());
        for item in items {
            simple.push(self.simple_operand_source(shared, item));
        }
        let complex_last = simple.iter().rposition(|s| s.is_none());
        let mut sources: Vec<OperandSource> = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let defer = match simple[i] {
                Some(OperandSource::Const(_)) => true,
                Some(_) => complex_last.map_or(true, |last| i > last),
                None => false,
            };
            if defer {
                sources.push(simple[i].expect("deferred simple source"));
            } else {
                let r = self.alloc_temp();
                self.compile_expr(shared, item, r)?;
                sources.push(OperandSource::Reg(r));
            }
        }
        // All-fallback lists (complex expressions or leading simple
        // reads before a complex expression) allocate contiguous temps
        // in source order: keep the legacy register MAKE_LIST form so
        // the existing fast arm/branch stays optimal.
        let all_contiguous_regs = sources.iter().enumerate().all(|(i, src)| {
            matches!(src, OperandSource::Reg(r) if *r as usize == mark as usize + i)
        });
        if all_contiguous_regs {
            self.emit(
                OP_MAKE_LIST,
                dest as u32,
                mark,
                items.len() as u32,
                line,
            );
        } else {
            let meta_idx = self.list_srcs.len() as u32;
            self.list_srcs.push(ListSrcMeta { items: sources });
            self.emit(OP_MAKE_LIST_SRC, dest as u32, meta_idx, 0, line);
        }
        self.release_to(mark);
        Ok(())
    }

    /// Lower a non-empty dynamic map literal with operand sources.
    /// Pair order is preserved: each fallback key compiles and validates
    /// before its value (exactly as the old temp lowering); deferred
    /// binding keys are validated at runtime in MAKE_MAP_SRC before
    /// their value source is resolved. Compile-time-valid constant
    /// keys skip validation as before; invalid constant keys stay on
    /// the eager temp+validate path so they fail before later effects.
    fn compile_map_literal(
        &mut self,
        shared: &SharedCtx<'_>,
        pairs: &[(Expr, Expr)],
        dest: u16,
        line: usize,
    ) -> IResult<()> {
        let mark = self.next_reg;
        if pairs.is_empty() {
            self.emit(OP_MAKE_MAP, dest as u32, 0, 0, line);
            self.release_to(mark);
            return Ok(());
        }
        let n = pairs.len();
        let mut key_simple: Vec<Option<OperandSource>> = Vec::with_capacity(n);
        let mut val_simple: Vec<Option<OperandSource>> = Vec::with_capacity(n);
        let mut key_valid_const: Vec<bool> = Vec::with_capacity(n);
        let mut key_complex: Vec<bool> = Vec::with_capacity(n);
        let mut val_complex: Vec<bool> = Vec::with_capacity(n);
        let mut complex_last: Option<usize> = None;
        for (i, (k, v)) in pairs.iter().enumerate() {
            let k_const = try_const_eval(k);
            let valid_const = k_const
                .as_ref()
                .map(|key| validate_map_key(key, k.line).is_ok())
                .unwrap_or(false);
            let ks = self.simple_operand_source_with_const(shared, k, k_const);
            let vs = self.simple_operand_source(shared, v);
            let kc = match ks {
                None => true,
                Some(OperandSource::Const(_)) => !valid_const,
                Some(_) => false,
            };
            let vc = vs.is_none();
            if kc {
                complex_last = Some(i * 2);
            }
            if vc {
                complex_last = Some(i * 2 + 1);
            }
            key_simple.push(ks);
            val_simple.push(vs);
            key_valid_const.push(valid_const);
            key_complex.push(kc);
            val_complex.push(vc);
        }
        let mut entries: Vec<MapSrcEntry> = Vec::with_capacity(n);
        for (i, (k, v)) in pairs.iter().enumerate() {
            let key_pos = i * 2;
            let val_pos = key_pos + 1;
            let mut deferred_key = false;
            let mut key_src = OperandSource::Const(0);
            let mut validate_key = false;
            if let Some(src) = key_simple[i] {
                if !key_complex[i] {
                    let can_defer = match src {
                        OperandSource::Const(_) => true,
                        _ => complex_last.map_or(true, |last| key_pos > last),
                    };
                    if can_defer {
                        validate_key = !matches!(src, OperandSource::Const(_));
                        key_src = src;
                        deferred_key = true;
                    }
                }
            }
            if !deferred_key {
                let kreg = self.alloc_temp();
                self.compile_expr(shared, k, kreg)?;
                if !key_valid_const[i] {
                    self.emit(OP_VALIDATE_MAP_KEY, kreg as u32, 0, 0, k.line);
                }
                key_src = OperandSource::Reg(kreg);
                validate_key = false;
            }
            let mut deferred_val = false;
            let mut val_src = OperandSource::Const(0);
            if let Some(src) = val_simple[i] {
                let can_defer = match src {
                    OperandSource::Const(_) => true,
                    _ => complex_last.map_or(true, |last| val_pos > last),
                };
                if can_defer {
                    val_src = src;
                    deferred_val = true;
                }
            }
            if !deferred_val {
                let vreg = self.alloc_temp();
                self.compile_expr(shared, v, vreg)?;
                val_src = OperandSource::Reg(vreg);
            }
            entries.push(MapSrcEntry {
                key: key_src,
                key_line: k.line as u32,
                validate_key,
                value: val_src,
            });
        }
        let meta_idx = self.map_srcs.len() as u32;
        self.map_srcs.push(MapSrcMeta { entries });
        self.emit(OP_MAKE_MAP_SRC, dest as u32, meta_idx, 0, line);
        self.release_to(mark);
        Ok(())
    }

    pub(crate) fn compile_construct(
        &mut self,
        shared: &SharedCtx<'_>,
        head: &Expr,
        fields: &[(String, Expr)],
        line: usize,
        dest: u16,
    ) -> IResult<()> {
        let mark = self.next_reg;
        let mut segs: Vec<&str> = Vec::new();
        let is_dotted = !matches!(&head.kind, ExprKind::Var(_))
            && collect_dotted_path_borrowed(head, &mut segs)
            && segs.len() >= 2;
        let mut field_simple: Vec<Option<OperandSource>> = Vec::with_capacity(fields.len());
        for (_fname, fexpr) in fields {
            field_simple.push(self.simple_operand_source(shared, fexpr));
        }
        let complex_last = field_simple.iter().rposition(|s| s.is_none());

        // A head/field set with no complex field expressions can defer
        // the whole construction to OP_CONSTRUCT metadata: runtime
        // resolves/validates the head first, then field sources left to
        // right, then validates/builds. This emits no head/field temps.
        let pure_head: Option<ConstructHead> = if complex_last.is_none() {
            if is_dotted {
                let line_u32 = line as u32;
                self.simple_name_source(shared, segs[0], line_u32).map(|root| {
                    let prefix_len = segs.len() - 1;
                    let mut steps = Vec::with_capacity(prefix_len.saturating_sub(1));
                    for (offset, seg) in segs[1..prefix_len].iter().enumerate() {
                        let export_slot = if offset == 0 {
                            shared.namespace_export_slot(&segs[0], seg)
                        } else {
                            None
                        };
                        steps.push(AttrStep {
                            name: (*seg).to_string(),
                            line: line_u32,
                            export_slot,
                        });
                    }
                    let last = segs[prefix_len];
                    let prep_idx = self.prepares.len() as u32;
                    self.prepares.push(Rc::from(last));
                    self.prepare_fields
                        .push(fields.iter().map(|(name, _)| name.clone()).collect());
                    ConstructHead::Dotted {
                        root,
                        steps,
                        last: last.to_string(),
                        prepare_idx: prep_idx,
                    }
                })
            } else {
                self.simple_operand_source(shared, head)
                    .map(ConstructHead::Source)
            }
        } else {
            None
        };

        let head_meta = if let Some(head_meta) = pure_head {
            head_meta
        } else if is_dotted {
            let prefix_reg = self.alloc_temp();
            let prefix_len = segs.len() - 1;
            self.emit_load_name(shared, segs[0], prefix_reg, line)?;
            for (offset, seg) in segs[1..prefix_len].iter().enumerate() {
                let export_slot = if offset == 0 {
                    shared.namespace_export_slot(&segs[0], seg)
                } else {
                    None
                };
                self.emit_get_attr(prefix_reg, prefix_reg, seg, export_slot, line);
            }
            let last = segs[prefix_len];
            let prep_idx = self.prepares.len() as u32;
            self.prepares.push(Rc::from(last));
            self.prepare_fields
                .push(fields.iter().map(|(name, _)| name.clone()).collect());
            self.emit(OP_CONSTRUCT_PREPARE, prefix_reg as u32, prep_idx, 0, line);
            ConstructHead::Prepared {
                reg: prefix_reg,
                variant: last.to_string(),
                prepare_idx: prep_idx,
            }
        } else {
            let r = self.alloc_temp();
            self.compile_expr(shared, head, r)?;
            self.emit(OP_CONSTRUCT_CHECK, r as u32, 0, 0, line);
            ConstructHead::Value(r)
        };

        let mut fmeta = Vec::with_capacity(fields.len());
        for (i, (fname, fexpr)) in fields.iter().enumerate() {
            let defer = match field_simple[i] {
                Some(OperandSource::Const(_)) => true,
                Some(_) => complex_last.map_or(true, |last| i > last),
                None => false,
            };
            let source = if defer {
                field_simple[i].expect("deferred simple field source")
            } else {
                let r = self.alloc_temp();
                self.compile_expr(shared, fexpr, r)?;
                OperandSource::Reg(r)
            };
            fmeta.push(ConstructField {
                name: fname.clone(),
                source,
            });
        }
        let meta_idx = self.constructs.len() as u32;
        self.constructs
            .push(ConstructMeta { head: head_meta, fields: fmeta });
        self.emit(OP_CONSTRUCT, dest as u32, meta_idx, 0, line);
        self.release_to(mark);
        Ok(())
    }

    pub(crate) fn emit_return_expr(
        &mut self,
        shared: &SharedCtx<'_>,
        expr: &Expr,
        flow_line: usize,
    ) -> IResult<()> {
        let mut norm = expr;
        while let ExprKind::Paren(inner) = &norm.kind {
            norm = inner;
        }
        if matches!(norm.kind, ExprKind::NoneLit) {
            self.emit(OP_RETURN_NONE, 0, 0, 0, flow_line);
        } else if let Some(value) = try_const_eval(expr) {
            let idx = self.add_const(value);
            self.emit(OP_RETURN_CONST, idx, 0, 0, flow_line);
        } else {
            let val_reg = self.compile_operand(shared, expr)?;
            self.emit(OP_RETURN, val_reg as u32, 0, 0, flow_line);
        }
        Ok(())
    }

    /// Detect `range(...)` calls that resolve unambiguously to the
    /// builtin (not shadowed by locals/captures/imports/globals and not
    /// in a dynamic module): the for loop can then run a counted loop
    /// without materializing the intermediate list. Keyword/arity-error
    /// cases fall back to the ordinary call path to preserve diagnostics.
    pub(crate) fn builtin_range_call<'b>(
        &self,
        shared: &SharedCtx<'_>,
        iter: &'b Expr,
    ) -> Option<(&'b [CallArg], usize)> {
        let mut expr = iter;
        while let ExprKind::Paren(inner) = &expr.kind {
            expr = inner;
        }
        let ExprKind::Call(callee, args) = &expr.kind else {
            return None;
        };
        let mut callee_expr = callee.as_ref();
        while let ExprKind::Paren(inner) = &callee_expr.kind {
            callee_expr = inner;
        }
        let ExprKind::Var(name) = &callee_expr.kind else {
            return None;
        };
        if !self.builtin_unshadowed(shared, name, BuiltinId::Range) {
            return None;
        }
        if args.is_empty() || args.len() > 3 || args.iter().any(|a| a.keyword.is_some()) {
            return None;
        }
        Some((args.as_slice(), expr.line))
    }

    /// Detect `enumerate(source)` calls that resolve unambiguously to
    /// the builtin (unshadowed local/capture/import/global, non-dynamic
    /// module) with exactly one positional argument and no keywords;
    /// returns the source expression and call line. Every other shape
    /// falls back to the ordinary call path so arity/keyword/type
    /// diagnostics and line numbers stay unchanged.
    pub(crate) fn builtin_enumerate_call<'b>(
        &self,
        shared: &SharedCtx<'_>,
        iter: &'b Expr,
    ) -> Option<(&'b Expr, usize)> {
        let mut expr = iter;
        while let ExprKind::Paren(inner) = &expr.kind {
            expr = inner;
        }
        let ExprKind::Call(callee, args) = &expr.kind else {
            return None;
        };
        let mut callee_expr = callee.as_ref();
        while let ExprKind::Paren(inner) = &callee_expr.kind {
            callee_expr = inner;
        };
        let ExprKind::Var(name) = &callee_expr.kind else {
            return None;
        };
        if !self.builtin_unshadowed(shared, name, BuiltinId::Enumerate) {
            return None;
        }
        if args.len() != 1 || args[0].keyword.is_some() {
            return None;
        }
        Some((&args[0].expr, expr.line))
    }

    /// True when `name` resolves statically to the given builtin id in this
    /// module/scope context rather than a local, capture, import, or global.
    fn builtin_unshadowed(&self, shared: &SharedCtx<'_>, name: &str, builtin: BuiltinId) -> bool {
        !shared.module.dynamic
            && builtin_static(name).map(|(id, _)| id) == Some(builtin)
            && shared.scope.local_slot(name).is_none()
            && !shared.scope.capture_map.contains_key(name)
            && !shared.module.imports.contains(name)
            && !shared.module.globals.contains_key(name)
    }

    /// Recognize an unshadowed builtin `length(arg)` call with one
    /// positional argument; returns the argument expression and call line.
    pub(crate) fn builtin_length_arg<'b>(
        &self,
        shared: &SharedCtx<'_>,
        expr: &'b Expr,
    ) -> Option<(&'b Expr, u32)> {
        let mut e = expr;
        while let ExprKind::Paren(inner) = &e.kind {
            e = inner;
        }
        let ExprKind::Call(callee, args) = &e.kind else {
            return None;
        };
        let mut callee_expr = callee.as_ref();
        while let ExprKind::Paren(inner) = &callee_expr.kind {
            callee_expr = inner;
        }
        let ExprKind::Var(name) = &callee_expr.kind else {
            return None;
        };
        if !self.builtin_unshadowed(shared, name, BuiltinId::Length) {
            return None;
        }
        if args.len() != 1 || args[0].keyword.is_some() {
            return None;
        }
        Some((&args[0].expr, e.line as u32))
    }
}
