//! Record and enum construction helpers for the register VM.

use super::*;
use std::rc::Weak;

pub(in crate::interpreter) fn enum_type_requires_variant(
    line: usize,
    decl: &EnumTypeVal,
) -> RuntimeError {
    let first = decl.variants().first().map(|v| v.name()).unwrap_or("Variant");
    err_kind(
        line,
        "type",
        format!(
            "enum type {} requires a variant name (write {}.{} {{ ... }})",
            decl.name(),
            decl.name(),
            first
        ),
    )
}

pub(in crate::interpreter) fn record_type_has_no_variants(
    line: usize,
    name: &str,
) -> RuntimeError {
    err_kind(line, "type", format!("record type {} has no variants", name))
}

pub(in crate::interpreter) fn cannot_construct_record(
    line: usize,
    value: &Value,
) -> RuntimeError {
    err_kind(
        line,
        "type",
        format!("cannot construct record from {} (type {})", value.repr(), value.type_name()),
    )
}

pub(in crate::interpreter) fn enum_has_no_variant(
    line: usize,
    enum_name: &str,
    variant: &str,
) -> RuntimeError {
    err_kind(line, "type", format!("enum {} has no variant '{}'", enum_name, variant))
}

pub(in crate::interpreter) fn variant_has_no_field(
    line: usize,
    enum_name: &str,
    variant: &str,
    field: &str,
) -> RuntimeError {
    err_kind(line, "type", format!("variant {}.{} has no field '{}'", enum_name, variant, field))
}

/// Per-type field-order indexes for record/enum construction,
/// cached on the interpreter so repeated constructions do not rescan
/// the declared fields (or, for enums, the declared variants) on
/// every execution.
///
/// Keys are allocation addresses of the type values (nominal identity
/// is the Rc allocation, as in the collector registries); the stored
/// Weak keeps no type alive and is checked with Rc::ptr_eq on every
/// hit, so a descriptor is only reused for the exact allocation it was
/// built from, and a dead entry is rebuilt (and replaced) instead of
/// ever being trusted for a different allocation.
#[derive(Debug, Default)]
pub(crate) struct ConstructIndexCache {
    pub(in crate::interpreter) records: HashMap<usize, (Weak<RecordTypeVal>, Rc<RecordConstructIndex>)>,
    pub(in crate::interpreter) enums: HashMap<usize, (Weak<EnumTypeVal>, Rc<EnumConstructIndex>)>,
}

/// Declared-field lookup for one record type: each field name maps to
/// every declared slot carrying that name (exactly one for ordinary
/// declarations; parser-built types cannot repeat a name, but filling
/// every matching slot matches the per-declared field lookup for that
/// degenerate case too).
#[derive(Debug)]
pub(crate) struct RecordConstructIndex {
    pub(in crate::interpreter) slots_by_field: HashMap<String, Rc<[usize]>>,
}

impl RecordConstructIndex {
    pub(crate) fn declared_slots(&self, name: &str) -> Option<&[usize]> {
        self.slots_by_field.get(name).map(|slots| &**slots)
    }
}

/// Declared variant/field lookup for one enum type. The variant map
/// keeps the first variant of a given name, matching
/// EnumTypeVal::variant linear find; field maps are parallel to
/// EnumTypeVal::variants and follow the same multi-slot rule as
/// records.
#[derive(Debug)]
pub(crate) struct EnumConstructIndex {
    pub(in crate::interpreter) variant_by_name: HashMap<String, usize>,
    pub(in crate::interpreter) slots_by_variant_field: Vec<HashMap<String, Rc<[usize]>>>,
}

impl EnumConstructIndex {
    pub(crate) fn variant_index(&self, name: &str) -> Option<usize> {
        self.variant_by_name.get(name).copied()
    }

    pub(crate) fn declared_slots(&self, variant: usize, name: &str) -> Option<&[usize]> {
        self.slots_by_variant_field[variant].get(name).map(|slots| &**slots)
    }
}

fn construct_field_slots(fields: &[String]) -> HashMap<String, Rc<[usize]>> {
    let mut slots_by_field: HashMap<String, Vec<usize>> = HashMap::new();
    for (slot, name) in fields.iter().enumerate() {
        slots_by_field.entry(name.clone()).or_default().push(slot);
    }
    slots_by_field
        .into_iter()
        .map(|(name, slots)| (name, Rc::from(slots)))
        .collect()
}

impl ConstructIndexCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn record_index(&mut self, typ: &Rc<RecordTypeVal>) -> Rc<RecordConstructIndex> {
        let key = Rc::as_ptr(typ) as usize;
        if let Some((live, index)) = self.records.get(&key) {
            if live.upgrade().is_some_and(|current| Rc::ptr_eq(&current, typ)) {
                return index.clone();
            }
        }
        let index = Rc::new(RecordConstructIndex {
            slots_by_field: construct_field_slots(typ.fields()),
        });
        self.records.insert(key, (Rc::downgrade(typ), index.clone()));
        index
    }

    pub(crate) fn enum_index(&mut self, decl: &Rc<EnumTypeVal>) -> Rc<EnumConstructIndex> {
        let key = Rc::as_ptr(decl) as usize;
        if let Some((live, index)) = self.enums.get(&key) {
            if live.upgrade().is_some_and(|current| Rc::ptr_eq(&current, decl)) {
                return index.clone();
            }
        }
        let mut variant_by_name: HashMap<String, usize> = HashMap::new();
        let mut slots_by_variant_field = Vec::with_capacity(decl.variants().len());
        for (variant, vdecl) in decl.variants().iter().enumerate() {
            variant_by_name.entry(vdecl.name().to_string()).or_insert(variant);
            slots_by_variant_field.push(construct_field_slots(vdecl.fields()));
        }
        let index = Rc::new(EnumConstructIndex {
            variant_by_name,
            slots_by_variant_field,
        });
        self.enums.insert(key, (Rc::downgrade(decl), index.clone()));
        index
    }
}

impl Interpreter {
    /// Move a construct head temp without cloning; a hand-built head
    /// naming a local slot keeps the checked cloned read.
    fn vm_take_construct_head(
        &mut self,
        fi: usize,
        proto: &Proto,
        reg: u16,
        line: usize,
    ) -> IResult<Value> {
        if (reg as usize) >= proto.local_count as usize {
            self.reg_take(fi, reg as u32)
        } else {
            self.reg_get_named(fi, proto, reg as u32, line)
        }
    }

    /// Validate all construct field operand sources in supplied order
    /// without cloning or consuming temps. Field initializers are
    /// conceptually evaluated before construction validation, so source
    /// read errors must win over field-name validation and must leave
    /// fallback temps in place for the normal frame/error cleanup.
    fn vm_validate_construct_field_sources(
        &self,
        fi: usize,
        proto: &Proto,
        fields: &[ConstructField],
        line: usize,
    ) -> IResult<()> {
        for field in fields {
            self.vm_check_operand_source(fi, proto, &field.source, line)?;
        }
        Ok(())
    }

    /// Ensure the per-(site, enum declaration) construction plan is
    /// cached and the variant exists, preserving OP_CONSTRUCT_PREPARE's
    /// unknown-variant-before-fields precedence for source-lowered
    /// dotted heads. Field-name validation stays deferred to
    /// `vm_construct_enum_meta`.
    fn vm_construct_ensure_enum_plan(
        &mut self,
        fi: usize,
        proto: &Proto,
        prepare_idx: usize,
        decl: &Rc<EnumTypeVal>,
        variant: &str,
        line: usize,
    ) -> IResult<()> {
        let proto_id = self.vm_frames[fi].proto_id;
        if !self.construct_plan_cache.is_valid(proto_id, prepare_idx, decl) {
            let index = self.construct_index_cache.enum_index(decl);
            let prepare_fields = proto
                .prepare_fields
                .get(prepare_idx)
                .map(|fields| fields.as_slice())
                .unwrap_or(&[]);
            let plan = resolve_construct_plan(
                decl,
                variant,
                prepare_fields.iter().map(|name| name.as_str()),
                &index,
                line,
            )?;
            self.construct_plan_cache
                .store(proto_id, prepare_idx, decl, Rc::new(plan));
        }
        Ok(())
    }

    /// Execute OP_CONSTRUCT_PREPARE: resolve a dotted prefix, validate
    /// an enum variant/record-attribute head before fields, and store
    /// the resolved head value back in `prefix_reg`. The head value
    /// kind itself distinguishes enum (variant string applies) from
    /// record (attribute already resolved), so no separate flag
    /// register is written or cloned.
    pub(in crate::interpreter) fn vm_construct_prepare(
        &mut self,
        fi: usize,
        proto: &Proto,
        prefix_reg: u16,
        prepare_idx: u32,
        line: usize,
    ) -> IResult<()> {
        let variant: &str = &proto.prepares[prepare_idx as usize];
        let proto_id = self.vm_frames[fi].proto_id;
        let other = {
            let prefix = self.vm_frames[fi]
                .registers
                .get(prefix_reg as usize)
                .ok_or_else(|| err_kind(0, "value", "internal error: read of unset VM register"))?;
            match prefix {
                Some(Value::EnumType(decl)) => {
                    let idx = prepare_idx as usize;
                    if !self.construct_plan_cache.is_valid(proto_id, idx, decl) {
                        let index = self.construct_index_cache.enum_index(decl);
                        let prepare_fields = proto
                            .prepare_fields
                            .get(idx)
                            .map(|fields| fields.as_slice())
                            .unwrap_or(&[]);
                        let plan = resolve_construct_plan(
                            decl,
                            variant,
                            prepare_fields.iter().map(|name| name.as_str()),
                            &index,
                            line,
                        )?;
                        self.construct_plan_cache
                            .store(proto_id, idx, decl, Rc::new(plan));
                    }
                    return Ok(());
                }
                Some(Value::RecordType(rt)) => {
                    return Err(record_type_has_no_variants(line, rt.name()));
                }
                Some(other) => other.clone(),
                None => {
                    return Err(err_kind(
                        0,
                        "value",
                        "internal error: read of unset VM register",
                    ));
                }
            }
        };
        let head_value = match &other {
            Value::Module(mv) => self.module_export_value(mv, variant, line)?,
            Value::Host(_) => self.host_property(&other, variant, line)?,
            _ => get_attribute(&other, variant, line)?,
        };
        match head_value {
            Value::RecordType(_) => {
                self.vm_frames[fi].registers[prefix_reg as usize] = Some(head_value);
                Ok(())
            }
            Value::EnumType(decl) => Err(enum_type_requires_variant(line, &decl)),
            other => Err(cannot_construct_record(line, &other)),
        }
    }

    pub(in crate::interpreter) fn vm_construct(
        &mut self,
        fi: usize,
        proto: &Proto,
        meta: &ConstructMeta,
        line: usize,
    ) -> IResult<Value> {
        match &meta.head {
            ConstructHead::Prepared {
                reg,
                variant,
                prepare_idx,
            } => {
                let head = self.vm_take_construct_head(fi, proto, *reg, line)?;
                match head {
                    Value::EnumType(decl) => self.vm_construct_enum_meta(
                        &decl,
                        variant,
                        fi,
                        proto,
                        &meta.fields,
                        line,
                        Some(*prepare_idx),
                    ),
                    Value::RecordType(rt) => {
                        self.vm_construct_record_meta(rt, fi, proto, &meta.fields, line)
                    }
                    _ => Err(err_kind(
                        line,
                        "type",
                        "internal error: prepared construct head",
                    )),
                }
            }
            ConstructHead::Prefix { reg, last } => {
                let prefix = self.reg_get(fi, *reg as u32)?;
                match prefix {
                    Value::EnumType(decl) => self.vm_construct_enum_meta(
                        &decl,
                        last,
                        fi,
                        proto,
                        &meta.fields,
                        line,
                        None,
                    ),
                    Value::RecordType(rt) => Err(record_type_has_no_variants(line, rt.name())),
                    other => {
                        let head_value = match &other {
                            Value::Module(mv) => self.module_export_value(mv, last, line)?,
                            Value::Host(_) => self.host_property(&other, last, line)?,
                            _ => get_attribute(&other, last, line)?,
                        };
                        self.vm_construct_from_value_meta(
                            head_value,
                            fi,
                            proto,
                            &meta.fields,
                            line,
                        )
                    }
                }
            }
            ConstructHead::Value(reg) => {
                let head_value = self.vm_take_construct_head(fi, proto, *reg, line)?;
                self.vm_construct_from_value_meta(head_value, fi, proto, &meta.fields, line)
            }
            ConstructHead::Source(src) => {
                let head_value = self.vm_operand_value(fi, proto, src, line, true)?;
                self.vm_construct_from_value_meta(head_value, fi, proto, &meta.fields, line)
            }
            ConstructHead::Dotted {
                root,
                steps,
                last,
                prepare_idx,
            } => {
                let mut value = self.vm_operand_value(fi, proto, root, line, true)?;
                for (i, step) in steps.iter().enumerate() {
                    let step_line = step.line as usize;
                    value = if i == 0 {
                        if let Some(slot) = step.export_slot {
                            self.vm_attr_lookup_export_slot(
                                value,
                                slot,
                                &step.name,
                                step_line,
                            )?
                        } else {
                            self.vm_attr_lookup(value, &step.name, step_line)?
                        }
                    } else {
                        self.vm_attr_lookup(value, &step.name, step_line)?
                    };
                }
                match value {
                    Value::EnumType(decl) => {
                        self.vm_construct_ensure_enum_plan(
                            fi,
                            proto,
                            *prepare_idx as usize,
                            &decl,
                            last,
                            line,
                        )?;
                        self.vm_construct_enum_meta(
                            &decl,
                            last,
                            fi,
                            proto,
                            &meta.fields,
                            line,
                            Some(*prepare_idx),
                        )
                    }
                    Value::RecordType(rt) => {
                        Err(record_type_has_no_variants(line, rt.name()))
                    }
                    other => {
                        let head_value = match &other {
                            Value::Module(mv) => self.module_export_value(mv, last, line)?,
                            Value::Host(_) => self.host_property(&other, last, line)?,
                            _ => get_attribute(&other, last, line)?,
                        };
                        self.vm_construct_from_value_meta(
                            head_value,
                            fi,
                            proto,
                            &meta.fields,
                            line,
                        )
                    }
                }
            }
        }
    }

    pub(in crate::interpreter) fn vm_construct_from_value_meta(
        &mut self,
        head_value: Value,
        fi: usize,
        proto: &Proto,
        fields: &[ConstructField],
        line: usize,
    ) -> IResult<Value> {
        match head_value {
            Value::EnumType(decl) => Err(enum_type_requires_variant(line, &decl)),
            Value::RecordType(rt) => self.vm_construct_record_meta(rt, fi, proto, fields, line),
            other => Err(cannot_construct_record(line, &other)),
        }
    }

    pub(in crate::interpreter) fn vm_construct_record_meta(
        &mut self,
        record_type: Rc<RecordTypeVal>,
        fi: usize,
        proto: &Proto,
        fields: &[ConstructField],
        line: usize,
    ) -> IResult<Value> {
        // No per-literal slot_regs heap Vec at any field count, and no
        // construct-index cache work for the common declaration-order
        // literal form.
        let declared = record_type.fields();
        // Fast path: supplied fields already appear in declaration
        // order and the declared names are unique, so supplied
        // order is declaration order and no field can be duplicate,
        // unknown, or missing; fill the values buffer directly in
        // supplied order. Uniqueness matters: a degenerate
        // declaration repeating a name (only host-built types can;
        // parser-built ones cannot) makes the second supplied
        // occurrence of that name a duplicate in the general path,
        // so such types must not take this path.
        if fields.len() == declared.len()
            && fields.iter().zip(declared.iter()).all(|(field, decl)| field.name == *decl)
            && declared.iter().enumerate().all(|(idx, decl)| !declared[..idx].contains(decl))
        {
            self.vm_validate_construct_field_sources(fi, proto, fields, line)?;
            let mut values: Vec<Value> = Vec::with_capacity(declared.len());
            for field in fields {
                values.push(self.vm_operand_value(
                    fi,
                    proto,
                    &field.source,
                    line,
                    true,
                )?);
            }
            return Ok(Value::Record(Rc::new(RecordVal { typ: record_type, fields: values })));
        }
        // Field initializers evaluate before construction validation;
        // check deferred source reads in supplied order without
        // consuming temps or cloning values.
        self.vm_validate_construct_field_sources(fi, proto, fields, line)?;
        // General path: validation/reordering re-scans the
        // compile-time supplied list instead of tracking filled
        // slots in a heap Vec. Precedence is unchanged: looping in
        // supplied order,
        // duplicate before unknown for each name, then missing in
        // declaration order. A supplied name is a duplicate
        // exactly when an earlier supplied entry declared the same
        // slots (the declared_slots fill test);
        // distinct declared names own disjoint slot sets because
        // each declared slot carries exactly one name, so slot
        // intersection is non-empty iff the earlier name is the
        // same name. Multi-slot declared names are covered: a
        // repeated name intersects its own slots.
        let index = self.construct_index_cache.record_index(&record_type);
        for (supplied_idx, field) in fields.iter().enumerate() {
            let name = &field.name;
            match index.declared_slots(name) {
                Some(_slots) => {
                    if fields[..supplied_idx].iter().any(|prev| prev.name == *name) {
                        return Err(err_kind(line, "value", format!("duplicate field '{}' in record {}", name, record_type.name())));
                    }
                }
                None => {
                    return Err(err_kind(line, "key", format!("record {} has no field '{}'", record_type.name(), name)));
                }
            }
        }
        // Build in declaration order in a single pass; the first
        // declared field no supplied entry fills is the missing
        // error (a declared slot is filled iff its declared name
        // was supplied, multi-slot names included).
        let declared_unique = declared
            .iter()
            .enumerate()
            .all(|(idx, decl)| !declared[..idx].contains(decl));
        let mut values: Vec<Value> = Vec::with_capacity(declared.len());
        for decl in declared {
            let field = fields
                .iter()
                .find(|field| field.name == *decl)
                .ok_or_else(|| err_kind(line, "value", format!("missing field '{}' for record {}", decl, record_type.name())))?;
            let value = self.vm_operand_value(
                fi,
                proto,
                &field.source,
                line,
                declared_unique,
            )?;
            values.push(value);
        }
        Ok(Value::Record(Rc::new(RecordVal { typ: record_type, fields: values })))
    }

    pub(in crate::interpreter) fn vm_construct_enum_meta(
        &mut self,
        decl: &Rc<EnumTypeVal>,
        variant_name: &str,
        fi: usize,
        proto: &Proto,
        fields: &[ConstructField],
        line: usize,
        prepare_idx: Option<u32>,
    ) -> IResult<Value> {
        // Prefer the full validation/index plan resolved at
        // OP_CONSTRUCT_PREPARE (or the source-dotted head's plan
        // ensure) for this (site, enum type allocation): zero
        // name/hash lookups on the steady-state path. Rebuild the
        // plan on a miss (hand-built/prepare-less heads, or a reentrant
        // site whose same-type plan was not yet cached) using the
        // cached per-type index. Error precedence is unchanged:
        // unknown variant first (at prepare when present), then,
        // looping in supplied order, duplicate before unknown for each
        // name, then missing in declaration order; field source reads
        // happen before field validation, matching evaluated
        // initializers.
        let proto_id = self.vm_frames[fi].proto_id;
        let cached = prepare_idx.and_then(|idx| {
            self.construct_plan_cache
                .plan_rc(proto_id, idx as usize, decl)
                .filter(|plan| plan.supplied.len() == fields.len())
        });
        let plan = match cached {
            Some(plan) => plan,
            None => {
                let index = self.construct_index_cache.enum_index(decl);
                let plan = Rc::new(resolve_construct_plan(
                    decl,
                    variant_name,
                    fields.iter().map(|field| field.name.as_str()),
                    &index,
                    line,
                )?);
                if let Some(idx) = prepare_idx {
                    self.construct_plan_cache
                        .store(proto_id, idx as usize, decl, plan.clone());
                }
                plan
            }
        };
        let variant_idx = plan.variant_index;
        let Some(vdecl) = decl.variants().get(variant_idx) else {
            return Err(enum_has_no_variant(line, decl.name(), variant_name));
        };
        self.vm_validate_construct_field_sources(fi, proto, fields, line)?;
        // No slot_regs Vec and no (name, value) buffer on this path —
        // payload variants allocate only the declaration-order values
        // Vec and the Rc<EnumVal> box (2 total); a zero-field variant
        // reuses the declaration's weak-cached nullary value (no
        // per-evaluation Rc allocation while a value is live). The
        // pre-resolved plan supplies declared slots, duplicate flags,
        // missing-slot map and declaration-slot -> supplied source map,
        // so validation and ordering perform no name lookups or rescans.
        for (supplied, field) in plan.supplied.iter().zip(fields.iter()) {
            let name = &field.name;
            let Some(_slots) = &supplied.slots else {
                return Err(variant_has_no_field(line, decl.name(), variant_name, name));
            };
            if supplied.duplicate {
                return Err(err_kind(
                    line,
                    "value",
                    format!("duplicate field '{}' in variant {}.{}", name, decl.name(), variant_name),
                ));
            }
        }
        for (slot, f) in vdecl.fields().iter().enumerate() {
            if plan.slot_sources.get(slot).and_then(|source| *source).is_none() {
                return Err(err_kind(
                    line,
                    "value",
                    format!("missing field '{}' for variant {}.{}", f, decl.name(), variant_name),
                ));
            }
        }
        if vdecl.fields().is_empty() {
            // Zero-field variant: reuse the declaration's weak-cached
            // nullary value (no fresh Rc<EnumVal> per evaluation).
            return Ok(decl.nullary_value(variant_idx));
        }
        let declared_unique = vdecl
            .fields()
            .iter()
            .enumerate()
            .all(|(idx, decl)| !vdecl.fields()[..idx].contains(decl));
        let mut values: Vec<Value> = Vec::with_capacity(vdecl.fields().len());
        for slot in 0..vdecl.fields().len() {
            let supplied_idx = plan.slot_sources[slot].expect("missing checked");
            let field = fields
                .get(supplied_idx)
                .expect("resolved construction field source");
            let value = self.vm_operand_value(
                fi,
                proto,
                &field.source,
                line,
                declared_unique,
            )?;
            values.push(value);
        }
        Ok(Value::EnumValue(Rc::new(EnumVal::new_declared(decl.clone(), variant_idx, values))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::vm::Frame;
    use levitas_core::value::{Captures, RecordTypeVal};

    #[test]
    fn unset_construct_field_register_reports_uninitialized_local() {
        let stmts = levitas_syntax::parse_source(
            "function f(first, second) { return first + second }\n",
        )
        .expect("parse");
        let (protos, _) =
            crate::interpreter::vm::disasm::compile_for_disassembly(&stmts).expect("compile");
        let proto = protos
            .iter()
            .find(|p| p.local_count >= 2 && p.local_names.len() >= 2)
            .expect("function proto");
        let mut interp = Interpreter::new();
        interp.vm_frames.push(Frame {
            proto_id: 0,
            module_id: 0,
            ip: 0,
            last_ip: 0,
            registers: vec![None; proto.local_count as usize],
            loop_states: Vec::new(),
            captures: Captures::Empty,
            bound_params: Vec::new(),
            try_states: Vec::new(),
            caught_error: None,
            return_reg: None,
            call_line: 0,
            is_external_root: false,
            is_core: false,
        });
        let typ = Rc::new(RecordTypeVal::new("P", vec!["x".to_string()]));
        let fields = [ConstructField {
            name: "x".to_string(),
            source: OperandSource::Reg(1),
        }];
        let err = interp
            .vm_construct_record_meta(typ, 0, proto, &fields, 5)
            .expect_err("unset field register must be an error");
        assert_eq!(err.kind(), "undefined");
        assert_eq!(
            err.msg(),
            format!(
                "local variable '{}' is used before assignment",
                proto.local_names[1]
            )
        );
        assert_eq!(err.line(), 5);
    }
}
