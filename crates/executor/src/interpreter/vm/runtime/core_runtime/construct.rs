//! Core record/enum construction (CheckHead / PrepareHead / Construct modes).

use super::*;
use levitas_core::value::{EnumVal, RecordVal};

impl Interpreter {
    pub(in crate::interpreter) fn vm_core_construct_check_head(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        head: &CoreValue,
        line: usize,
    ) -> IResult<()> {
        let head_value = self.core_value_clone(fi, proto, head, line)?;
        match head_value {
            Value::RecordType(_) => Ok(()),
            Value::EnumType(decl) => Err(enum_type_requires_variant(line, &decl)),
            other => Err(cannot_construct_record(line, &other)),
        }
    }

    pub(in crate::interpreter) fn vm_core_construct_prepare(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        head: &CoreValue,
        name_idx: u32,
        variant_selected: u16,
        dst_reg: u32,
        line: usize,
    ) -> IResult<()> {
        let name = proto
            .names
            .get(name_idx as usize)
            .map(|s| s.as_str())
            .unwrap_or("");
        let head_value = self.core_value_take_operand(fi, proto, head, line)?;
        match head_value {
            Value::EnumType(decl) => {
                if decl.variant_position(name).is_none() {
                    return Err(enum_has_no_variant(line, decl.name(), name));
                }
                self.reg_set(fi, dst_reg, Value::EnumType(decl));
                self.reg_set(fi, variant_selected as u32, Value::Bool(true));
                Ok(())
            }
            Value::RecordType(rt) => Err(record_type_has_no_variants(line, rt.name())),
            other => {
                let resolved = match &other {
                    Value::Module(mv) => {
                        let mv = mv.clone();
                        self.module_export_value(&mv, name, line)?
                    }
                    Value::Host(_) => {
                        let base = other.clone();
                        self.host_property(&base, name, line)?
                    }
                    _ => get_attribute(&other, name, line)?,
                };
                match resolved {
                    Value::RecordType(rt) => {
                        self.reg_set(fi, dst_reg, Value::RecordType(rt));
                        self.reg_set(fi, variant_selected as u32, Value::Bool(false));
                        Ok(())
                    }
                    Value::EnumType(decl) => Err(enum_type_requires_variant(line, &decl)),
                    other => Err(cannot_construct_record(line, &other)),
                }
            }
        }
    }

    fn core_validate_construct_fields(
        &self,
        fi: usize,
        proto: &CoreProto,
        fields: &[(u32, CoreValue)],
        line: usize,
    ) -> IResult<()> {
        for (_, source) in fields {
            self.core_check_value(fi, proto, source, line)?;
        }
        Ok(())
    }

    fn core_construct_from_head(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        head: Value,
        fields: &[(u32, CoreValue)],
        line: usize,
    ) -> IResult<Value> {
        match head {
            Value::EnumType(decl) => Err(enum_type_requires_variant(line, &decl)),
            Value::RecordType(rt) => {
                self.vm_core_construct_record(rt, fi, proto, fields, line)
            }
            other => Err(cannot_construct_record(line, &other)),
        }
    }

    fn vm_core_construct_record(
        &mut self,
        record_type: Rc<RecordTypeVal>,
        fi: usize,
        proto: &CoreProto,
        fields: &[(u32, CoreValue)],
        line: usize,
    ) -> IResult<Value> {
        let declared = record_type.fields();
        let unique_declared = declared
            .iter()
            .enumerate()
            .all(|(idx, decl)| !declared[..idx].contains(decl));
        if fields.len() == declared.len()
            && fields.iter().zip(declared.iter()).all(|((name_idx, _), decl)| {
                proto
                    .names
                    .get(*name_idx as usize)
                    .map(|name| name == decl)
                    .unwrap_or(false)
            })
            && unique_declared
        {
            self.core_validate_construct_fields(fi, proto, fields, line)?;
            let mut values = Vec::with_capacity(declared.len());
            for (_, source) in fields {
                values.push(self.core_value_take_operand(fi, proto, source, line)?);
            }
            return Ok(Value::Record(Rc::new(RecordVal {
                typ: record_type,
                fields: values,
            })));
        }
        self.core_validate_construct_fields(fi, proto, fields, line)?;
        let index = self.construct_index_cache.record_index(&record_type);
        for (supplied_idx, (name_idx, _)) in fields.iter().enumerate() {
            let name = proto
                .names
                .get(*name_idx as usize)
                .map(|s| s.as_str())
                .unwrap_or("");
            match index.declared_slots(name) {
                Some(_) => {
                    let duplicate = fields[..supplied_idx].iter().any(|(prev_idx, _)| {
                        proto
                            .names
                            .get(*prev_idx as usize)
                            .map(|prev| prev == name)
                            .unwrap_or(false)
                    });
                    if duplicate {
                        return Err(err_kind(
                            line,
                            "value",
                            format!(
                                "duplicate field '{}' in record {}",
                                name,
                                record_type.name()
                            ),
                        ));
                    }
                }
                None => {
                    return Err(err_kind(
                        line,
                        "key",
                        format!("record {} has no field '{}'", record_type.name(), name),
                    ));
                }
            }
        }
        let mut values = Vec::with_capacity(declared.len());
        for decl in declared {
            let field = fields
                .iter()
                .find(|(name_idx, _)| {
                    proto
                        .names
                        .get(*name_idx as usize)
                        .map(|name| name == decl)
                        .unwrap_or(false)
                })
                .ok_or_else(|| {
                    err_kind(
                        line,
                        "value",
                        format!("missing field '{}' for record {}", decl, record_type.name()),
                    )
                })?;
            let value = if unique_declared {
                self.core_value_take_operand(fi, proto, &field.1, line)?
            } else {
                self.core_value_clone(fi, proto, &field.1, line)?
            };
            values.push(value);
        }
        Ok(Value::Record(Rc::new(RecordVal {
            typ: record_type,
            fields: values,
        })))
    }

    fn vm_core_construct_enum(
        &mut self,
        decl: &Rc<EnumTypeVal>,
        variant_name_idx: u32,
        fi: usize,
        proto: &CoreProto,
        fields: &[(u32, CoreValue)],
        line: usize,
    ) -> IResult<Value> {
        let variant_name = proto
            .names
            .get(variant_name_idx as usize)
            .map(|s| s.as_str())
            .unwrap_or("");
        let index = self.construct_index_cache.enum_index(decl);
        let Some(variant_idx) = index.variant_index(variant_name) else {
            return Err(enum_has_no_variant(line, decl.name(), variant_name));
        };
        let Some(vdecl) = decl.variants().get(variant_idx) else {
            return Err(enum_has_no_variant(line, decl.name(), variant_name));
        };
        let field_name = |name_idx: &u32| -> &str {
            proto
                .names
                .get(*name_idx as usize)
                .map(|s| s.as_str())
                .unwrap_or("")
        };
        self.core_validate_construct_fields(fi, proto, fields, line)?;
        // Validate supplied fields in order (unknown name, then duplicate)
        // without building the legacy per-construction plan vectors.
        for (supplied_idx, (name_idx, _)) in fields.iter().enumerate() {
            let name = field_name(name_idx);
            let Some(slots) = index.declared_slots(variant_idx, name) else {
                return Err(variant_has_no_field(
                    line,
                    decl.name(),
                    variant_name,
                    name,
                ));
            };
            let duplicate = fields[..supplied_idx].iter().any(|(prev_idx, _)| {
                let prev = field_name(prev_idx);
                index
                    .declared_slots(variant_idx, prev)
                    .is_some_and(|prev_slots| {
                        prev_slots.iter().any(|slot| slots.contains(slot))
                    })
            });
            if duplicate {
                return Err(err_kind(
                    line,
                    "value",
                    format!(
                        "duplicate field '{}' in variant {}.{}",
                        name,
                        decl.name(),
                        variant_name
                    ),
                ));
            }
        }
        let declared_len = vdecl.fields().len();
        // First supplied occurrence for each declared slot, computed on demand.
        let slot_source = |slot: usize| -> Option<usize> {
            fields.iter().position(|(name_idx, _)| {
                index
                    .declared_slots(variant_idx, field_name(name_idx))
                    .is_some_and(|slots| slots.contains(&slot))
            })
        };
        for (slot, field) in vdecl.fields().iter().enumerate() {
            if slot_source(slot).is_none() {
                return Err(err_kind(
                    line,
                    "value",
                    format!(
                        "missing field '{}' for variant {}.{}",
                        field,
                        decl.name(),
                        variant_name
                    ),
                ));
            }
        }
        if declared_len == 0 {
            return Ok(decl.nullary_value(variant_idx));
        }
        let declared_unique = vdecl
            .fields()
            .iter()
            .enumerate()
            .all(|(idx, name)| !vdecl.fields()[..idx].contains(name));
        let mut values = Vec::with_capacity(declared_len);
        for slot in 0..declared_len {
            let supplied_idx = slot_source(slot).expect("missing checked");
            let field = fields
                .get(supplied_idx)
                .expect("resolved construction field source");
            let value = if declared_unique {
                self.core_value_take_operand(fi, proto, &field.1, line)?
            } else {
                self.core_value_clone(fi, proto, &field.1, line)?
            };
            values.push(value);
        }
        Ok(Value::EnumValue(Rc::new(EnumVal::new_declared(
            decl.clone(),
            variant_idx,
            values,
        ))))
    }

    pub(in crate::interpreter) fn vm_core_construct(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        desc: &CoreConstructDesc,
        line: usize,
    ) -> IResult<Option<Value>> {
        match desc {
            CoreConstructDesc::CheckHead { head } => {
                self.vm_core_construct_check_head(fi, proto, head, line)?;
                Ok(None)
            }
            CoreConstructDesc::PrepareHead {
                head,
                name,
                variant_selected,
            } => {
                // CheckHead/PrepareHead encode through CONSTRUCT with the
                // destination register in A; PrepareHead is handled directly
                // by the instruction arm (it needs the A operand).
                let _ = (head, name, variant_selected);
                Err(err_kind(line, "value", "internal error: misplaced PrepareHead"))
            }
            CoreConstructDesc::Construct { head, fields } => match head {
                CoreConstructHead::Value(value) => {
                    let head_value = self.core_value_take_operand(fi, proto, value, line)?;
                    let out = self.core_construct_from_head(fi, proto, head_value, fields, line)?;
                    Ok(Some(out))
                }
                CoreConstructHead::Dotted {
                    head,
                    variant_selected,
                    variant,
                } => {
                    let head_value = self.core_value_take_operand(fi, proto, head, line)?;
                    let _selected = self.core_value_take_operand(fi, proto, variant_selected, line)?;
                    let out = match head_value {
                        Value::EnumType(decl) => {
                            self.vm_core_construct_enum(&decl, *variant, fi, proto, fields, line)?
                        }
                        Value::RecordType(rt) => {
                            self.vm_core_construct_record(rt, fi, proto, fields, line)?
                        }
                        _ => {
                            return Err(err_kind(
                                line,
                                "type",
                                "internal error: prepared construct head",
                            ))
                        }
                    };
                    Ok(Some(out))
                }
            },
        }
    }
}
