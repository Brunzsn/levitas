//! VM value-source resolution, argument collection, global lookup helpers,
//! loop-target writes, and destination-register stores.

use super::*;

impl Interpreter {
    pub(in crate::interpreter) fn vm_write_loop_target(
        &mut self,
        fi: usize,
        meta: &ForMeta,
        base: usize,
        value: Value,
        line: usize,
    ) -> IResult<()> {
        if let Some(slot) = meta.target_global {
            let module_id = self.vm_frames[fi].module_id;
            let slots = &mut self.loader.modules[module_id].global_slots;
            let slot_idx = slot as usize;
            if slot_idx >= slots.len() {
                return Err(err_kind(line, "value", "internal error: global slot out of range"));
            }
            slots[slot_idx] = Some(value);
        } else {
            let target = meta.target_slot.map(|s| s as usize).unwrap_or(base + 3);
            self.vm_frames[fi].registers[target] = Some(value);
        }
        Ok(())
    }

    /// Write one directly bound enumerate-loop component to its
    /// compile-time-resolved local/global destination. Mirrors
    /// vm_assign_binding's local growth and global out-of-range error.
    pub(in crate::interpreter) fn vm_write_loop_binding_target(
        &mut self,
        fi: usize,
        target: LoopBindingTarget,
        value: Value,
        line: usize,
    ) -> IResult<()> {
        match target {
            LoopBindingTarget::Local(slot) => {
                let slot = slot as usize;
                let registers = &mut self.vm_frames[fi].registers;
                if slot >= registers.len() {
                    registers.resize(slot + 1, None);
                }
                registers[slot] = Some(value);
                Ok(())
            }
            LoopBindingTarget::Global(slot) => {
                let module_id = self.vm_frames[fi].module_id;
                let slots = &mut self.loader.modules[module_id].global_slots;
                let slot = slot as usize;
                if slot >= slots.len() {
                    return Err(err_kind(line, "value", "internal error: global slot out of range"));
                }
                slots[slot] = Some(value);
                Ok(())
            }
        }
    }

    /// Clear temporaries in `base..end` and run the statement-boundary
    /// cycle collector safepoint when due (shared by CLEAR_TEMPS and
    /// fused loop bottoms). `end == 0` means an unbounded range (frame
    /// end); compiler-emitted clears always carry the precise exclusive
    /// end: the highest temp slot the emitting statement/loop body could
    /// have written plus one, so slots above it (which this statement
    /// cannot have dirtied; earlier boundaries and the exception-handler
    /// waterline clear own those) are never touched. Empty slots are not
    /// rewritten (matching frame recycling). The collector safepoint is
    /// attempted at every boundary, but the call is skipped unless
    /// `scoped_sweep_armed` proves a sweep is due: below the per-kind
    /// threshold of 16 no creation count can arm a sweep, and the armed
    /// bool is set at precisely the creations that cross the threshold.
    pub(in crate::interpreter) fn vm_clear_temps_range(&mut self, fi: usize, base: usize, end: usize) {
        Self::vm_clear_temps_range_raw(&mut self.vm_frames[fi].registers, base, end);
        if self.collector.scoped_sweep_armed() {
            self.scoped_cycle_safepoint();
        }
    }

    /// Clear a register range without running the statement-boundary cycle
    /// collector safepoint. Used by inlined-callee return cleanup, which
    /// mirrors frame recycling (plain drops, no collector boundary).
    pub(in crate::interpreter) fn vm_clear_temps_range_raw(
        registers: &mut [Option<Value>],
        base: usize,
        end: usize,
    ) {
        let end = if end == 0 {
            registers.len()
        } else {
            end.min(registers.len())
        };
        if base < end {
            for slot in &mut registers[base..end] {
                if slot.is_some() {
                    *slot = None;
                }
            }
        }
    }

    /// Resolve a fused global-arithmetic rhs by reusing the
    /// value-source reader: a deferred source produces the same kind,
    /// message, and line as a direct register read, with DirectReg
    /// carrying its binary-expression
    /// line and an evaluated Reg temp using the instruction line.
    pub(in crate::interpreter) fn vm_global_rhs_value(
        &self,
        fi: usize,
        proto: &Proto,
        rhs: &GlobalRhs,
        instr_line: usize,
    ) -> IResult<Value> {
        let (source, op_line) = match rhs {
            GlobalRhs::Const(k) => (ValueSource::Const(*k), instr_line),
            GlobalRhs::Reg(r) => (ValueSource::Reg(*r), instr_line),
            GlobalRhs::DirectReg { reg, line } => {
                (ValueSource::Reg(*reg), *line as usize)
            }
            GlobalRhs::Global { slot, line } => {
                (ValueSource::Global { slot: *slot, line: *line }, instr_line)
            }
            GlobalRhs::ImportSlot { slot, name, line } => {
                (
                    ValueSource::ImportSlot { slot: *slot, name: *name, line: *line },
                    instr_line,
                )
            }
            GlobalRhs::Capture { idx, line } => {
                (ValueSource::Capture { idx: *idx, line: *line }, instr_line)
            }
        };
        self.vm_value_source(fi, proto, &source, op_line)
    }

    /// Undefined prior-value reader for fused global arithmetic: direct
    /// slot read, with the error at the meta lhs line.
    pub(in crate::interpreter) fn vm_global_old_value(
        &self,
        module_id: usize,
        slot: usize,
        lhs_line: usize,
    ) -> IResult<Value> {
        match self.loader.modules[module_id].global_slots.get(slot).and_then(|v| v.clone()) {
            Some(v) => Ok(v),
            None => {
                let name = self.loader.modules[module_id]
                    .global_names
                    .get(slot)
                    .cloned()
                    .unwrap_or_else(|| "<global>".to_string());
                Err(err_kind(
                    lhs_line,
                    "undefined",
                    format!("undefined variable '{}'", name),
                ))
            }
        }
    }

    /// Static builtin call resolved to its compile-time `BuiltinId`.
    /// Keyword calls evaluate every argument in source order on the generic
    /// owned path (preserving error precedence) and then reject keywords by
    /// id without matching the builtin name; plain calls resolve argument
    /// sources to borrowed references so read-only operands are never cloned
    /// into `SmallArgs`, falling back to the owned path only to produce the
    /// exact unset-register/capture errors.
    pub(in crate::interpreter) fn vm_call_static_builtin(
        &mut self,
        fi: usize,
        proto: &Proto,
        meta: &CallMeta,
        id: BuiltinId,
        dest: u16,
        line: usize,
    ) -> IResult<()> {
        if meta.has_deferred_args {
            self.vm_validate_deferred_args(fi, proto, &meta.args)?;
        }
        if !meta.keywords.is_empty() {
            let _args = self.vm_build_args(fi, proto, meta, line)?;
            return Err(levitas_stdlib::builtin_keyword_error(id.name(), line));
        }
        let borrowed_result = {
            // Split borrows: frame registers/captures and module globals stay
            // immutably borrowed while stdio/script_args are read from other fields.
            let frame = &self.vm_frames[fi];
            let (global_slots, imports): (&[Option<Value>], FastImports<'_>) = self
                .loader
                .modules
                .get(frame.module_id)
                .map(|env| {
                    (
                        env.global_slots.as_slice(),
                        FastImports {
                            slots: env.import_slots.as_slice(),
                            names: env.import_slot_names.as_slice(),
                        },
                    )
                })
                .unwrap_or((&[], FastImports::EMPTY));
            match fast_arg_refs(
                &frame.registers,
                &frame.captures,
                global_slots,
                proto,
                imports,
                &meta.args,
            ) {
                Some(borrowed) => Some(call_builtin_id_borrowed_on_stdio(
                    &mut self.stdio,
                    id,
                    borrowed.as_slice(),
                    line,
                    &self.script_args,
                )?),
                None => None,
            }
        };
        let result = match borrowed_result {
            Some(result) => result,
            None => {
                let small_args = self.vm_small_args(fi, proto, &meta.args, line)?;
                call_builtin_id_on_stdio(
                    &mut self.stdio,
                    id,
                    small_args.as_slice(),
                    line,
                    &self.script_args,
                )?
            }
        };
        self.reg_set(fi, dest as u32, result);
        Ok(())
    }

    /// Dense import slot read without diagnostics: returns None for a
    /// sentinel/stale slot so the cold helper resolves by name with the
    /// exact undefined-variable error.
    #[inline(always)]
    fn vm_import_slot_value(&self, module_id: usize, slot: u16, name: &str) -> Option<Value> {
        let env = self.loader.modules.get(module_id)?;
        let idx = slot as usize;
        if env.import_slot_names.get(idx).map(|n| n == name) != Some(true) {
            return None;
        }
        env.import_slots.get(idx).and_then(|v| v.as_ref()).cloned()
    }

    #[cold]
    fn vm_import_value_by_name(&self, module_id: usize, name: &str, line: usize) -> IResult<Value> {
        let value = self
            .loader
            .modules
            .get(module_id)
            .and_then(|env| env.import_get(name))
            .cloned();
        value.ok_or_else(|| err_kind(line, "undefined", format!("undefined variable '{}'", name)))
    }

    /// Resolve an immutable import binding from its dense slot, falling
    /// back to the name index for stale/sentinel slots so missing-binding
    /// diagnostics keep the exact kind, message, and line.
    #[inline]
    pub(in crate::interpreter) fn vm_import_value(
        &self,
        module_id: usize,
        slot: Option<u16>,
        name: &str,
        line: usize,
    ) -> IResult<Value> {
        if let Some(slot) = slot {
            if let Some(value) = self.vm_import_slot_value(module_id, slot, name) {
                return Ok(value);
            }
        }
        self.vm_import_value_by_name(module_id, name, line)
    }

    pub(in crate::interpreter) fn vm_value_source(
        &self,
        fi: usize,
        proto: &Proto,
        source: &ValueSource,
        op_line: usize,
    ) -> IResult<Value> {
        match source {
            ValueSource::Reg(reg) => self.reg_get_named(fi, proto, *reg as u32, op_line),
            ValueSource::Const(idx) => Ok(proto.constants[*idx as usize].clone()),
            ValueSource::Capture { idx, line } => self.vm_frames[fi]
                .captures
                .get(*idx as usize)
                .and_then(|v| v.clone())
                .ok_or_else(|| {
                    uninitialized_error(
                        *line as usize,
                        proto.capture_names.get(*idx as usize).map(|s| s.as_str()).unwrap_or("<capture>"),
                    )
                }),
            ValueSource::Global { slot, line } => {
                let module_id = self.vm_frames[fi].module_id;
                match self.loader.modules[module_id].global_slots.get(*slot as usize).and_then(|v| v.clone()) {
                    Some(v) => Ok(v),
                    None => {
                        let name = self.loader.modules[module_id]
                            .global_names
                            .get(*slot as usize)
                            .cloned()
                            .unwrap_or_else(|| "<global>".to_string());
                        Err(err_kind(*line as usize, "undefined", format!("undefined variable '{}'", name)))
                    }
                }
            }
            ValueSource::ImportSlot { slot, name, line } => {
                let name = &proto.names[*name as usize];
                let module_id = self.vm_frames[fi].module_id;
                self.vm_import_value(module_id, *slot, name, *line as usize)
            }
            ValueSource::Index(idx) => {
                let path = &proto.index_paths[*idx as usize];
                self.vm_index_path(fi, proto, path, op_line)
            }
            ValueSource::Length { arg, call_line } => {
                let call_line = *call_line as usize;
                let value = self.vm_arg_value(fi, proto, arg, call_line)?;
                let n = match &value {
                    Value::Str(s) => s.char_len(),
                    Value::Bytes(data) => data.len(),
                    Value::List(items) => items.len(),
                    Value::Map(pairs) => pairs.len(),
                    other => {
                        return Err(err_kind(
                            call_line,
                            "type",
                            format!("length() of {} (type {})", other.repr(), other.type_name()),
                        ))
                    }
                };
                Ok(Value::int(n as i64))
            }
            ValueSource::BinaryConst { op, reg, k, line } => {
                let inner_line = *line as usize;
                let lhs = self.reg_get_named(fi, proto, *reg as u32, inner_line)?;
                apply_binary(*op, &lhs, &proto.constants[*k as usize], inner_line)
            }
        }
    }

    /// Borrow an immutable import binding without cloning, matching
    /// `vm_import_value`'s dense-slot-then-name fallback. Used by
    /// operand-source validation and map-key checks.
    #[inline]
    fn vm_import_ref<'a>(
        &'a self,
        module_id: usize,
        slot: Option<u16>,
        name: &str,
    ) -> Option<&'a Value> {
        let env = self.loader.modules.get(module_id)?;
        if let Some(slot) = slot {
            let idx = slot as usize;
            if env.import_slot_names.get(idx).map(|n| n == name) == Some(true) {
                if let Some(value) = env.import_slots.get(idx).and_then(|v| v.as_ref()) {
                    return Some(value);
                }
            }
        }
        env.import_get(name)
    }

    /// Validate that one operand source currently resolves without
    /// cloning its value, producing the exact read error (kind, message,
    /// source line) the old LOAD_* instruction would have raised.
    pub(in crate::interpreter) fn vm_check_operand_source(
        &self,
        fi: usize,
        proto: &Proto,
        src: &OperandSource,
        op_line: usize,
    ) -> IResult<()> {
        match src {
            OperandSource::Reg(reg) => {
                if self.vm_frames[fi]
                    .registers
                    .get(*reg as usize)
                    .and_then(|v| v.as_ref())
                    .is_some()
                {
                    Ok(())
                } else {
                    Err(unset_reg_error(proto, *reg as u32, op_line))
                }
            }
            OperandSource::Const(idx) => {
                if proto.constants.get(*idx as usize).is_some() {
                    Ok(())
                } else {
                    Err(err_kind(op_line, "value", "internal error: missing constant"))
                }
            }
            OperandSource::Local { slot, line } => {
                if self.vm_frames[fi]
                    .registers
                    .get(*slot as usize)
                    .and_then(|v| v.as_ref())
                    .is_some()
                {
                    Ok(())
                } else {
                    Err(unset_reg_error(proto, *slot as u32, *line as usize))
                }
            }
            OperandSource::Capture { idx, line } => {
                if self.vm_frames[fi]
                    .captures
                    .get(*idx as usize)
                    .and_then(|v| v.as_ref())
                    .is_some()
                {
                    Ok(())
                } else {
                    Err(uninitialized_error(
                        *line as usize,
                        proto
                            .capture_names
                            .get(*idx as usize)
                            .map(|s| s.as_str())
                            .unwrap_or("<capture>"),
                    ))
                }
            }
            OperandSource::Global { slot, line } => {
                let module_id = self.vm_frames[fi].module_id;
                if self.loader.modules[module_id]
                    .global_slots
                    .get(*slot as usize)
                    .and_then(|v| v.as_ref())
                    .is_some()
                {
                    Ok(())
                } else {
                    let name = self.loader.modules[module_id]
                        .global_names
                        .get(*slot as usize)
                        .cloned()
                        .unwrap_or_else(|| "<global>".to_string());
                    Err(err_kind(
                        *line as usize,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    ))
                }
            }
            OperandSource::ImportSlot { slot, name, line } => {
                let module_id = self.vm_frames[fi].module_id;
                let name = &proto.names[*name as usize];
                if self.vm_import_ref(module_id, *slot, name).is_some() {
                    Ok(())
                } else {
                    Err(err_kind(
                        *line as usize,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    ))
                }
            }
        }
    }

    /// Validate one map key operand in place without cloning: source
    /// read errors use the source expression line; NaN rejection uses
    /// the key expression line (`key_line`), matching
    /// OP_VALIDATE_MAP_KEY.
    pub(in crate::interpreter) fn vm_validate_map_key_operand(
        &self,
        fi: usize,
        proto: &Proto,
        src: &OperandSource,
        op_line: usize,
        key_line: usize,
    ) -> IResult<()> {
        let key: &Value = match src {
            OperandSource::Reg(reg) => self
                .vm_frames[fi]
                .registers
                .get(*reg as usize)
                .and_then(|v| v.as_ref())
                .ok_or_else(|| unset_reg_error(proto, *reg as u32, op_line))?,
            OperandSource::Const(idx) => proto.constants.get(*idx as usize).ok_or_else(|| {
                err_kind(op_line, "value", "internal error: missing constant")
            })?,
            OperandSource::Local { slot, line } => self
                .vm_frames[fi]
                .registers
                .get(*slot as usize)
                .and_then(|v| v.as_ref())
                .ok_or_else(|| unset_reg_error(proto, *slot as u32, *line as usize))?,
            OperandSource::Capture { idx, line } => self.vm_frames[fi]
                .captures
                .get(*idx as usize)
                .and_then(|v| v.as_ref())
                .ok_or_else(|| {
                    uninitialized_error(
                        *line as usize,
                        proto
                            .capture_names
                            .get(*idx as usize)
                            .map(|s| s.as_str())
                            .unwrap_or("<capture>"),
                    )
                })?,
            OperandSource::Global { slot, line } => {
                let module_id = self.vm_frames[fi].module_id;
                self.loader.modules[module_id]
                    .global_slots
                    .get(*slot as usize)
                    .and_then(|v| v.as_ref())
                    .ok_or_else(|| {
                        let name = self.loader.modules[module_id]
                            .global_names
                            .get(*slot as usize)
                            .cloned()
                            .unwrap_or_else(|| "<global>".to_string());
                        err_kind(
                            *line as usize,
                            "undefined",
                            format!("undefined variable '{}'", name),
                        )
                    })?
            }
            OperandSource::ImportSlot { slot, name, line } => {
                let module_id = self.vm_frames[fi].module_id;
                let name = &proto.names[*name as usize];
                self.vm_import_ref(module_id, *slot, name).ok_or_else(|| {
                    err_kind(
                        *line as usize,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    )
                })?
            }
        };
        validate_map_key(key, key_line)
    }

    /// Resolve one operand source into an owned value. A compiler
    /// fallback temporary register (`Reg` beyond `local_count`) is the
    /// only owner of its value and is taken when `take_temp` is set;
    /// direct bindings/constants clone once. Source read errors carry
    /// the source line; `Reg` diagnostics use `op_line` (matching
    /// reg_get_named on field/collection instruction lines).
    pub(in crate::interpreter) fn vm_operand_value(
        &mut self,
        fi: usize,
        proto: &Proto,
        src: &OperandSource,
        op_line: usize,
        take_temp: bool,
    ) -> IResult<Value> {
        match src {
            OperandSource::Reg(reg) => {
                if take_temp && (*reg as usize) >= proto.local_count as usize {
                    self.reg_take(fi, *reg as u32)
                } else {
                    self.reg_get_named(fi, proto, *reg as u32, op_line)
                }
            }
            OperandSource::Const(idx) => proto
                .constants
                .get(*idx as usize)
                .cloned()
                .ok_or_else(|| err_kind(op_line, "value", "internal error: missing constant")),
            OperandSource::Local { slot, line } => {
                self.reg_get_named(fi, proto, *slot as u32, *line as usize)
            }
            OperandSource::Capture { idx, line } => self.vm_frames[fi]
                .captures
                .get(*idx as usize)
                .and_then(|v| v.clone())
                .ok_or_else(|| {
                    uninitialized_error(
                        *line as usize,
                        proto
                            .capture_names
                            .get(*idx as usize)
                            .map(|s| s.as_str())
                            .unwrap_or("<capture>"),
                    )
                }),
            OperandSource::Global { slot, line } => {
                let module_id = self.vm_frames[fi].module_id;
                match self.loader.modules[module_id]
                    .global_slots
                    .get(*slot as usize)
                    .and_then(|v| v.clone())
                {
                    Some(v) => Ok(v),
                    None => {
                        let name = self.loader.modules[module_id]
                            .global_names
                            .get(*slot as usize)
                            .cloned()
                            .unwrap_or_else(|| "<global>".to_string());
                        Err(err_kind(
                            *line as usize,
                            "undefined",
                            format!("undefined variable '{}'", name),
                        ))
                    }
                }
            }
            OperandSource::ImportSlot { slot, name, line } => {
                let name = &proto.names[*name as usize];
                let module_id = self.vm_frames[fi].module_id;
                self.vm_import_value(module_id, *slot, name, *line as usize)
            }
        }
    }

    pub(in crate::interpreter) fn vm_binary_src_value(
        &self,
        fi: usize,
        proto: &Proto,
        meta: &BinarySrcMeta,
        line: usize,
    ) -> IResult<Value> {
        let (lhs, rhs) = if meta.rhs_first {
            let rhs = self.vm_value_source(fi, proto, &meta.rhs, line)?;
            let lhs = self.vm_value_source(fi, proto, &meta.lhs, line)?;
            (lhs, rhs)
        } else {
            let lhs = self.vm_value_source(fi, proto, &meta.lhs, line)?;
            let rhs = self.vm_value_source(fi, proto, &meta.rhs, line)?;
            (lhs, rhs)
        };
        match fast_binary_value(meta.opcode, &lhs, &rhs) {
            Some(out) => Ok(out),
            None => apply_binary(meta.op, &lhs, &rhs, line),
        }
    }

    pub(in crate::interpreter) fn vm_cmp_chain_truthy(
        &self,
        fi: usize,
        proto: &Proto,
        meta: &CmpChainMeta,
    ) -> IResult<bool> {
        let mut out = meta.all;
        for term in &meta.terms {
            let term_line = term.line as usize;
            let lhs = self.vm_value_source(fi, proto, &term.lhs, term_line)?;
            let rhs = self.vm_value_source(fi, proto, &term.rhs, term_line)?;
            let truthy = apply_binary(term.op, &lhs, &rhs, term_line)?.truthy();
            if meta.all {
                if !truthy {
                    out = false;
                    break;
                }
            } else if truthy {
                out = true;
                break;
            }
        }
        Ok(out)
    }

    pub(in crate::interpreter) fn vm_arg_value(
        &self,
        fi: usize,
        proto: &Proto,
        arg: &ArgSource,
        line: usize,
    ) -> IResult<Value> {
        match arg {
            ArgSource::Reg(reg) => self.reg_get_named(fi, proto, *reg as u32, line),
            ArgSource::Const(idx) => Ok(proto.constants[*idx as usize].clone()),
            ArgSource::Local { slot, line: arg_line } => {
                self.reg_get_named(fi, proto, *slot as u32, *arg_line as usize)
            }
            ArgSource::Capture { idx, line: arg_line } => self.vm_frames[fi]
                .captures
                .get(*idx as usize)
                .and_then(|v| v.clone())
                .ok_or_else(|| {
                    uninitialized_error(
                        *arg_line as usize,
                        proto.capture_names.get(*idx as usize).map(|s| s.as_str()).unwrap_or("<capture>"),
                    )
                }),
            ArgSource::Global { slot, line: arg_line } => {
                let module_id = self.vm_frames[fi].module_id;
                match self.loader.modules[module_id]
                    .global_slots
                    .get(*slot as usize)
                    .and_then(|v| v.clone())
                {
                    Some(v) => Ok(v),
                    None => {
                        let name = self.loader.modules[module_id]
                            .global_names
                            .get(*slot as usize)
                            .cloned()
                            .unwrap_or_else(|| "<global>".to_string());
                        Err(err_kind(
                            *arg_line as usize,
                            "undefined",
                            format!("undefined variable '{}'", name),
                        ))
                    }
                }
            }
            ArgSource::ImportSlot { slot, name, line: arg_line } => {
                let name = &proto.names[*name as usize];
                let module_id = self.vm_frames[fi].module_id;
                self.vm_import_value(module_id, *slot, name, *arg_line as usize)
            }
        }
    }

    /// Resolve a place RHS operand into an owned value. A fallback
    /// temporary register (`ArgSource::Reg`) is the only owner of its
    /// value, so it is taken instead of cloned; direct constants and
    /// binding sources clone once with their exact diagnostic line.
    #[inline(always)]
    pub(in crate::interpreter) fn vm_take_place_operand(
        &mut self,
        fi: usize,
        proto: &Proto,
        src: &ArgSource,
        line: usize,
    ) -> IResult<Value> {
        match src {
            ArgSource::Reg(reg) if (*reg as usize) >= proto.local_count as usize => {
                let reg = *reg;
                self.vm_frames[fi]
                    .registers
                    .get_mut(reg as usize)
                    .and_then(|v| v.take())
                    .ok_or_else(|| unset_reg_error(proto, reg as u32, line))
            }
            _ => self.vm_arg_value(fi, proto, src, line),
        }
    }

    /// Consume a fallback place-index temporary register directly,
    /// preserving `reg_get`'s exact unset-register error when the temp
    /// was never written. A hand-built index register naming a local
    /// slot keeps the old cloned `reg_get` behavior.
    #[inline]
    pub(in crate::interpreter) fn vm_take_place_seg_temp(
        &mut self,
        fi: usize,
        proto: &Proto,
        reg: u16,
    ) -> IResult<Value> {
        if (reg as usize) < proto.local_count as usize {
            return self.reg_get(fi, reg as u32);
        }
        self.vm_frames[fi]
            .registers
            .get_mut(reg as usize)
            .and_then(|v| v.take())
            .ok_or_else(|| {
                err_kind(0, "value", "internal error: read of unset VM register")
            })
    }

    /// Evaluate positional argument sources in source order into
    /// sized stack storage: zero to four arguments initialise
    /// exactly the supplied slots (no unused Value::None slots, no
    /// heap allocation); more fall back to a Vec pre-sized to the
    /// argument count. Evaluation order and error precedence are
    /// unchanged: each source is read strictly left to right, and
    /// on error the already-evaluated arguments drop as this helper
    /// returns.
    pub(in crate::interpreter) fn vm_small_args(
        &self,
        fi: usize,
        proto: &Proto,
        arg_sources: &[ArgSource],
        line: usize,
    ) -> IResult<SmallArgs> {
        match arg_sources.len() {
            0 => Ok(SmallArgs::Empty),
            1 => Ok(SmallArgs::One(
                self.vm_arg_value(fi, proto, &arg_sources[0], line)?,
            )),
            2 => {
                let first = self.vm_arg_value(fi, proto, &arg_sources[0], line)?;
                let second = self.vm_arg_value(fi, proto, &arg_sources[1], line)?;
                Ok(SmallArgs::Two([first, second]))
            }
            3 => {
                let first = self.vm_arg_value(fi, proto, &arg_sources[0], line)?;
                let second = self.vm_arg_value(fi, proto, &arg_sources[1], line)?;
                let third = self.vm_arg_value(fi, proto, &arg_sources[2], line)?;
                Ok(SmallArgs::Three([first, second, third]))
            }
            4 => {
                let first = self.vm_arg_value(fi, proto, &arg_sources[0], line)?;
                let second = self.vm_arg_value(fi, proto, &arg_sources[1], line)?;
                let third = self.vm_arg_value(fi, proto, &arg_sources[2], line)?;
                let fourth = self.vm_arg_value(fi, proto, &arg_sources[3], line)?;
                Ok(SmallArgs::Four([first, second, third, fourth]))
            }
            _ => {
                let mut values = Vec::with_capacity(arg_sources.len());
                for arg in arg_sources {
                    values.push(self.vm_arg_value(fi, proto, arg, line)?);
                }
                Ok(SmallArgs::Many(values))
            }
        }
    }

    pub(in crate::interpreter) fn vm_attr_lookup(&mut self, value: Value, name: &str, line: usize) -> IResult<Value> {
        if let Value::Module(mv) = &value {
            return self.module_export_value(mv, name, line);
        }
        if matches!(&value, Value::Host(_)) {
            return self.host_property(&value, name, line);
        }
        get_attribute(&value, name, line)
    }

    /// Attribute read with a statically linked dense export slot: module
    /// receivers hit the slot after the exact interpreter/identity checks
    /// (falling back to the name-keyed path for stale/missing slots), and
    /// non-module receivers keep their ordinary attribute semantics.
    pub(in crate::interpreter) fn vm_attr_lookup_export_slot(
        &mut self,
        value: Value,
        slot: u16,
        name: &str,
        line: usize,
    ) -> IResult<Value> {
        if let Value::Module(mv) = &value {
            return self.module_export_slot(mv, slot, name, line);
        }
        if matches!(&value, Value::Host(_)) {
            return self.host_property(&value, name, line);
        }
        get_attribute(&value, name, line)
    }

    pub(in crate::interpreter) fn vm_validate_deferred_args(
        &self,
        fi: usize,
        proto: &Proto,
        args: &[ArgSource],
    ) -> IResult<()> {
        for arg in args {
            match arg {
                ArgSource::Local { slot, line } => {
                    if self.vm_frames[fi]
                        .registers
                        .get(*slot as usize)
                        .and_then(|v| v.as_ref())
                        .is_none()
                    {
                        return Err(unset_reg_error(proto, *slot as u32, *line as usize));
                    }
                }
                ArgSource::Capture { idx, line } => {
                    if self.vm_frames[fi]
                        .captures
                        .get(*idx as usize)
                        .and_then(|v| v.as_ref())
                        .is_none()
                    {
                        return Err(uninitialized_error(
                            *line as usize,
                            proto.capture_names.get(*idx as usize).map(|s| s.as_str()).unwrap_or("<capture>"),
                        ));
                    }
                }
                ArgSource::Global { slot, line } => {
                    let module_id = self.vm_frames[fi].module_id;
                    if self.loader.modules[module_id]
                        .global_slots
                        .get(*slot as usize)
                        .and_then(|v| v.as_ref())
                        .is_none()
                    {
                        let name = self.loader.modules[module_id]
                            .global_names
                            .get(*slot as usize)
                            .cloned()
                            .unwrap_or_else(|| "<global>".to_string());
                        return Err(err_kind(
                            *line as usize,
                            "undefined",
                            format!("undefined variable '{}'", name),
                        ));
                    }
                }
                ArgSource::ImportSlot { slot, name, line } => {
                    let module_id = self.vm_frames[fi].module_id;
                    let name = &proto.names[*name as usize];
                    self.vm_import_value(module_id, *slot, name, *line as usize)?;
                }
                ArgSource::Reg(_) | ArgSource::Const(_) => {}
            }
        }
        Ok(())
    }

    pub(in crate::interpreter) fn vm_collect_args(
        &self,
        fi: usize,
        proto: &Proto,
        arg_sources: &[ArgSource],
        kw_specs: &[(u16, String)],
        line: usize,
    ) -> IResult<EvaluatedArgs> {
        // Dense arg-position -> keyword-name table built once, so each
        // argument resolves in O(1): O(args + keywords) overall,
        // avoiding an O(args * keywords) per-argument scan. First entry
        // wins for a repeated position and out-of-range positions are
        // ignored.
        // The empty-keyword common case allocates no table. Evaluation
        // still happens once per argument in source order.
        let kw_at: Vec<Option<&str>> = if kw_specs.is_empty() {
            Vec::new()
        } else {
            let mut table = vec![None; arg_sources.len()];
            for (pos, name) in kw_specs {
                if let Some(slot) = table.get_mut(*pos as usize) {
                    if slot.is_none() {
                        *slot = Some(name.as_str());
                    }
                }
            }
            table
        };
        let mut positional = Vec::with_capacity(arg_sources.len());
        let mut keywords = Vec::with_capacity(kw_specs.len());
        for (i, arg) in arg_sources.iter().enumerate() {
            let value = self.vm_arg_value(fi, proto, arg, line)?;
            match kw_at.get(i).copied().flatten() {
                Some(name) => keywords.push((name.to_string(), value)),
                None => positional.push(value),
            }
        }
        Ok(EvaluatedArgs { positional, keywords })
    }

    pub(in crate::interpreter) fn vm_build_args(&self, fi: usize, proto: &Proto, meta: &CallMeta, line: usize) -> IResult<EvaluatedArgs> {
        self.vm_collect_args(fi, proto, &meta.args, &meta.keywords, line)
    }

    /// Assigned module-global slot for `name` in this frame's module:
    /// one `global_index` lookup, `Some` only when the slot
    /// currently holds a value — exactly the condition under which
    /// `vm_root_info` resolves a name as `RootKind::Global` (a
    /// declared but unassigned slot still falls through to
    /// imported/builtin/undefined resolution in the generic paths).
    pub(in crate::interpreter) fn vm_global_assigned_slot(&self, fi: usize, name: &str) -> Option<usize> {
        let module_id = self.vm_frames[fi].module_id;
        let env = &self.loader.modules[module_id];
        env.global_index.get(name).copied().filter(|&slot| {
            env.global_slots.get(slot).and_then(|v| v.as_ref()).is_some()
        })
    }

    pub(in crate::interpreter) fn vm_assign_binding(&mut self, fi: usize, target: &BindingTarget, value: Value, line: usize) -> IResult<()> {
        match target {
            BindingTarget::Local(slot) => {
                let slot = *slot as usize;
                if slot >= self.vm_frames[fi].registers.len() {
                    self.vm_frames[fi].registers.resize(slot + 1, None);
                }
                self.vm_frames[fi].registers[slot] = Some(value);
                Ok(())
            }
            BindingTarget::Global(slot) => {
                let module_id = self.vm_frames[fi].module_id;
                let slot = *slot as usize;
                if slot >= self.loader.modules[module_id].global_slots.len() {
                    return Err(err_kind(line, "value", "internal error: global slot out of range"));
                }
                self.loader.modules[module_id].global_slots[slot] = Some(value);
                Ok(())
            }
            BindingTarget::Imported(name) => {
                Err(err_kind(line, "immutable", format!("cannot assign to imported binding '{}'", name)))
            }
        }
    }

    pub(in crate::interpreter) fn vm_store_dest(&mut self, fi: usize, dest: u16, value: Value) {
        self.reg_set(fi, dest as u32, value);
    }
}
