//! Core-frame place resolution, assignment, and pattern matching/binding.
//!
//! These helpers implement place/pattern semantics directly from
//! `CoreProto` descriptor metadata.

use super::*;
use crate::interpreter::vm::bytecode::core::CoreSlotRef;
use crate::interpreter::vm::bytecode::IMPORT_SLOT_NONE;
use levitas_core::value::{EnumTypeVal, TaskVal};
use levitas_core::Number;

/// Compact reference to a root binding's diagnostic name, resolved lazily on
/// error paths so hot place/method paths never clone a name String.
#[derive(Clone, Copy)]
pub(in crate::interpreter) enum CoreRootName {
    Local(u16),
    Capture(u16),
    Global(usize),
    Import(u32),
    Name(u32),
}

pub(in crate::interpreter) struct CoreRootInfo {
    pub(in crate::interpreter) name: CoreRootName,
    pub(in crate::interpreter) kind: RootKind,
    pub(in crate::interpreter) value: Option<Value>,
    pub(in crate::interpreter) storage: RootStorage,
}

#[derive(Clone)]
pub(in crate::interpreter) struct CoreRootMeta {
    pub(in crate::interpreter) name: CoreRootName,
    pub(in crate::interpreter) kind: RootKind,
    pub(in crate::interpreter) storage: RootStorage,
}

impl CoreRootInfo {
    pub(in crate::interpreter) fn meta(&self) -> CoreRootMeta {
        CoreRootMeta {
            name: self.name,
            kind: self.kind,
            storage: self.storage,
        }
    }
}

impl Interpreter {
    pub(in crate::interpreter) fn core_root_name(
        &self,
        fi: usize,
        proto: &CoreProto,
        name: CoreRootName,
    ) -> String {
        match name {
            CoreRootName::Local(slot) => proto
                .local_names
                .get(slot as usize)
                .cloned()
                .unwrap_or_else(|| "<local>".to_string()),
            CoreRootName::Capture(idx) => proto
                .capture_names
                .get(idx as usize)
                .cloned()
                .unwrap_or_else(|| "<capture>".to_string()),
            CoreRootName::Global(slot) => {
                let module_id = self.vm_frames[fi].module_id;
                self.loader
                    .modules
                    .get(module_id)
                    .and_then(|env| env.global_names.get(slot))
                    .cloned()
                    .unwrap_or_else(|| "<global>".to_string())
            }
            CoreRootName::Import(idx) => proto
                .names
                .get(idx as usize)
                .cloned()
                .unwrap_or_else(|| "<import>".to_string()),
            CoreRootName::Name(idx) => proto
                .names
                .get(idx as usize)
                .cloned()
                .unwrap_or_else(|| "<name>".to_string()),
        }
    }

    pub(in crate::interpreter) fn core_root_info(
        &self,
        fi: usize,
        proto: &CoreProto,
        root: &CoreSlotRef,
    ) -> CoreRootInfo {
        match root {
            CoreSlotRef::Local(slot) => {
                let idx = *slot as usize;
                match self.vm_frames[fi].registers.get(idx).and_then(|v| v.clone()) {
                    Some(v) => CoreRootInfo {
                        name: CoreRootName::Local(*slot),
                        kind: RootKind::Local,
                        value: Some(v),
                        storage: RootStorage::Local(idx),
                    },
                    None => CoreRootInfo {
                        name: CoreRootName::Local(*slot),
                        kind: RootKind::LocalUninitialized,
                        value: None,
                        storage: RootStorage::Local(idx),
                    },
                }
            }
            CoreSlotRef::Capture(idx) => {
                let i = *idx as usize;
                match self.vm_frames[fi].captures.get(i).and_then(|v| v.clone()) {
                    Some(v) => CoreRootInfo {
                        name: CoreRootName::Capture(*idx),
                        kind: RootKind::Captured,
                        value: Some(v),
                        storage: RootStorage::None,
                    },
                    None => CoreRootInfo {
                        name: CoreRootName::Capture(*idx),
                        kind: RootKind::CapturedUninitialized,
                        value: None,
                        storage: RootStorage::None,
                    },
                }
            }
            CoreSlotRef::Global(slot) => {
                let module_id = self.vm_frames[fi].module_id;
                let env = &self.loader.modules[module_id];
                let idx = *slot as usize;
                if let Some(v) = env.global_slots.get(idx).and_then(|v| v.as_ref()) {
                    let v = v.clone();
                    CoreRootInfo {
                        name: CoreRootName::Global(idx),
                        kind: RootKind::Global,
                        value: Some(v),
                        storage: RootStorage::Global(idx),
                    }
                } else {
                    // A declared but not-yet-assigned global must not fall
                    // through to a same-named import or builtin.
                    CoreRootInfo {
                        name: CoreRootName::Global(idx),
                        kind: RootKind::Undefined,
                        value: None,
                        storage: RootStorage::Global(idx),
                    }
                }
            }
            CoreSlotRef::Import { slot, name } => {
                let name_str = proto
                    .names
                    .get(*name as usize)
                    .map(String::as_str)
                    .unwrap_or("<import>");
                if *slot != IMPORT_SLOT_NONE {
                    let module_id = self.vm_frames[fi].module_id;
                    if let Some(env) = self.loader.modules.get(module_id) {
                        if let Some(v) = env.import_get_slot_named(*slot, name_str) {
                            return CoreRootInfo {
                                name: CoreRootName::Import(*name),
                                kind: RootKind::Imported,
                                value: Some(v.clone()),
                                storage: RootStorage::None,
                            };
                        }
                    }
                }
                self.core_root_info_named(fi, name_str, CoreRootName::Import(*name))
            }
            CoreSlotRef::Name(name_idx) => {
                let name_str = proto
                    .names
                    .get(*name_idx as usize)
                    .map(String::as_str)
                    .unwrap_or("<name>");
                self.core_root_info_named(fi, name_str, CoreRootName::Name(*name_idx))
            }
        }
    }

    fn core_root_info_named(
        &self,
        fi: usize,
        name: &str,
        origin: CoreRootName,
    ) -> CoreRootInfo {
        let module_id = self.vm_frames[fi].module_id;
        let env = &self.loader.modules[module_id];
        if let Some(&slot) = env.global_index.get(name) {
            let slot = slot as usize;
            if let Some(v) = env.global_slots.get(slot).and_then(|v| v.as_ref()) {
                return CoreRootInfo {
                    name: CoreRootName::Global(slot),
                    kind: RootKind::Global,
                    value: Some(v.clone()),
                    storage: RootStorage::Global(slot),
                };
            }
            // The binding exists in this module but its slot is still unset:
            // report it undefined instead of resolving a same-named builtin
            // or import from the fallback chain.
            return CoreRootInfo {
                name: CoreRootName::Global(slot),
                kind: RootKind::Undefined,
                value: None,
                storage: RootStorage::Global(slot),
            };
        }
        if let Some(v) = env.import_get(name) {
            CoreRootInfo {
                name: origin,
                kind: RootKind::Imported,
                value: Some(v.clone()),
                storage: RootStorage::None,
            }
        } else if let Some((_, s)) = builtin_static(name) {
            CoreRootInfo {
                name: origin,
                kind: RootKind::BuiltinOnly,
                value: Some(Value::BuiltinRef(s)),
                storage: RootStorage::None,
            }
        } else {
            CoreRootInfo {
                name: origin,
                kind: RootKind::Undefined,
                value: None,
                storage: RootStorage::None,
            }
        }
    }

    pub(in crate::interpreter) fn core_read_place(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        info: &CoreRootInfo,
        segments: &SegViews<'_>,
        line: usize,
    ) -> IResult<Value> {
        let root = match info.kind {
            RootKind::Local
            | RootKind::Captured
            | RootKind::Global
            | RootKind::Imported
            | RootKind::BuiltinOnly => info.value.as_ref().ok_or_else(|| {
                err_kind(
                    line,
                    "undefined",
                    format!(
                        "undefined variable '{}'",
                        self.core_root_name(fi, proto, info.name)
                    ),
                )
            })?,
            RootKind::LocalUninitialized | RootKind::CapturedUninitialized => {
                let name = self.core_root_name(fi, proto, info.name);
                return Err(uninitialized_error(line, &name));
            }
            RootKind::Undefined => {
                return Err(err_kind(
                    line,
                    "undefined",
                    format!(
                        "undefined variable '{}'",
                        self.core_root_name(fi, proto, info.name)
                    ),
                ));
            }
        };
        self.vm_walk_segments_ref(root, segments, line)
    }

    fn core_place_value_segment(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        value: &CoreValue,
        line: usize,
    ) -> IResult<Value> {
        match value {
            CoreValue::Register(reg) => {
                if (*reg as usize) >= proto.local_count as usize {
                    let r = *reg;
                    self.vm_frames[fi]
                        .registers
                        .get_mut(r as usize)
                        .and_then(core_take_temp_slot)
                        .ok_or_else(|| {
                            err_kind(0, "value", "internal error: read of unset VM register")
                        })
                } else {
                    self.core_reg_get_line0(fi, *reg as u32)
                }
            }
            CoreValue::Const(idx) => core_const(proto, *idx, line).cloned(),
        }
    }

    fn core_place_seg_view<'a>(
        &mut self,
        fi: usize,
        proto: &'a CoreProto,
        seg: &CorePlaceSegment,
        line: usize,
    ) -> IResult<SegView<'a>> {
        Ok(match seg {
            CorePlaceSegment::Attr(name_idx) => {
                let name = proto
                    .names
                    .get(*name_idx as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("<attr>");
                SegView::Key(name)
            }
            CorePlaceSegment::Index(value) => {
                let v = self.core_place_value_segment(fi, proto, value, line)?;
                SegView::Index(v)
            }
        })
    }

    pub(in crate::interpreter) fn core_place_seg_views<'a>(
        &mut self,
        fi: usize,
        proto: &'a CoreProto,
        desc: &CorePlace,
        line: usize,
    ) -> IResult<SegViews<'a>> {
        match desc.segments.len() {
            0 => Ok(SegViews::Empty),
            1 => Ok(SegViews::One(
                self.core_place_seg_view(fi, proto, &desc.segments[0], line)?,
            )),
            2 => {
                let first = self.core_place_seg_view(fi, proto, &desc.segments[0], line)?;
                let second = self.core_place_seg_view(fi, proto, &desc.segments[1], line)?;
                Ok(SegViews::Two(first, second))
            }
            len if len <= 8 => {
                let mut buf: [Option<SegView<'a>>; 8] = std::array::from_fn(|_| None);
                for (i, seg) in desc.segments.iter().enumerate() {
                    buf[i] = Some(self.core_place_seg_view(fi, proto, seg, line)?);
                }
                Ok(SegViews::Stack { buf, len })
            }
            _ => {
                let mut segments = Vec::with_capacity(desc.segments.len());
                for seg in &desc.segments {
                    segments.push(self.core_place_seg_view(fi, proto, seg, line)?);
                }
                Ok(SegViews::Heap(segments))
            }
        }
    }

    pub(in crate::interpreter) fn core_take_mutable_root(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        root: &CoreSlotRef,
        meta: &CoreRootMeta,
        line: usize,
    ) -> IResult<MutableRoot> {
        match root {
            CoreSlotRef::Local(slot) => {
                let slot = *slot as usize;
                let Some(value) = self.vm_frames[fi]
                    .registers
                    .get_mut(slot)
                    .and_then(|v| v.take())
                else {
                    let name = self.core_root_name(fi, proto, meta.name);
                    return Err(uninitialized_error(line, &name));
                };
                Ok(MutableRoot {
                    value,
                    storage: RootStorage::Local(slot),
                })
            }
            CoreSlotRef::Capture(idx) => {
                let idx = *idx as usize;
                let Some(value) = self.vm_frames[fi]
                    .captures
                    .get(idx)
                    .and_then(|v| v.clone())
                else {
                    let name = self.core_root_name(fi, proto, meta.name);
                    return Err(uninitialized_error(line, &name));
                };
                if matches!(value, Value::Module(_)) {
                    Ok(MutableRoot {
                        value,
                        storage: RootStorage::None,
                    })
                } else {
                    let name = self.core_root_name(fi, proto, meta.name);
                    Err(captured_mutation_error(line, &name))
                }
            }
            CoreSlotRef::Global(slot) => {
                if let RootStorage::Global(storage_slot) = meta.storage {
                    let module_id = self.vm_frames[fi].module_id;
                    let Some(value) = self.loader.modules[module_id]
                        .global_slots
                        .get_mut(storage_slot)
                        .and_then(|v| v.take())
                    else {
                        let name = self.core_root_name(fi, proto, meta.name);
                        return Err(err_kind(
                            line,
                            "undefined",
                            format!("undefined variable '{}'", name),
                        ));
                    };
                    return Ok(MutableRoot {
                        value,
                        storage: RootStorage::Global(storage_slot),
                    });
                }
                let module_id = self.vm_frames[fi].module_id;
                let idx = *slot as usize;
                let Some(value) = self.loader.modules[module_id]
                    .global_slots
                    .get_mut(idx)
                    .and_then(|v| v.take())
                else {
                    let name = self.core_root_name(fi, proto, meta.name);
                    return Err(err_kind(
                        line,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    ));
                };
                Ok(MutableRoot {
                    value,
                    storage: RootStorage::Global(idx),
                })
            }
            CoreSlotRef::Import { slot, name } => {
                let name_idx = *name as usize;
                let name_str = proto
                    .names
                    .get(name_idx)
                    .map(|s| s.as_str())
                    .unwrap_or("<import>");
                if let RootStorage::Global(storage_slot) = meta.storage {
                    let module_id = self.vm_frames[fi].module_id;
                    let Some(value) = self.loader.modules[module_id]
                        .global_slots
                        .get_mut(storage_slot)
                        .and_then(|v| v.take())
                    else {
                        let name = self.core_root_name(fi, proto, meta.name);
                        return Err(err_kind(
                            line,
                            "undefined",
                            format!("undefined variable '{}'", name),
                        ));
                    };
                    return Ok(MutableRoot {
                        value,
                        storage: RootStorage::Global(storage_slot),
                    });
                }
                if meta.kind == RootKind::Imported {
                    let module_id = self.vm_frames[fi].module_id;
                    let value = if *slot != IMPORT_SLOT_NONE {
                        self.loader.modules[module_id]
                            .import_get_slot_named(*slot, name_str)
                            .cloned()
                    } else {
                        None
                    }
                    .or_else(|| self.loader.modules[module_id].import_get(name_str).cloned());
                    if let Some(value) = value {
                        if matches!(value, Value::Module(_)) {
                            return Ok(MutableRoot {
                                value,
                                storage: RootStorage::None,
                            });
                        }
                        let name = self.core_root_name(fi, proto, meta.name);
                        return Err(err_kind(
                            line,
                            "immutable",
                            format!("cannot mutate imported binding '{}' (read-only)", name),
                        ));
                    }
                }
                let name = self.core_root_name(fi, proto, meta.name);
                Err(err_kind(
                    line,
                    "undefined",
                    format!("undefined variable '{}'", name),
                ))
            }
            CoreSlotRef::Name(name_idx) => {
                let name_idx = *name_idx as usize;
                let name_str = proto
                    .names
                    .get(name_idx)
                    .map(|s| s.as_str())
                    .unwrap_or("<name>");
                if let RootStorage::Global(storage_slot) = meta.storage {
                    let module_id = self.vm_frames[fi].module_id;
                    let Some(value) = self.loader.modules[module_id]
                        .global_slots
                        .get_mut(storage_slot)
                        .and_then(|v| v.take())
                    else {
                        let name = self.core_root_name(fi, proto, meta.name);
                        return Err(err_kind(
                            line,
                            "undefined",
                            format!("undefined variable '{}'", name),
                        ));
                    };
                    return Ok(MutableRoot {
                        value,
                        storage: RootStorage::Global(storage_slot),
                    });
                }
                if meta.kind == RootKind::Imported {
                    let module_id = self.vm_frames[fi].module_id;
                    if let Some(value) = self.loader.modules[module_id].import_get(name_str).cloned()
                    {
                        if matches!(value, Value::Module(_)) {
                            return Ok(MutableRoot {
                                value,
                                storage: RootStorage::None,
                            });
                        }
                        let name = self.core_root_name(fi, proto, meta.name);
                        return Err(err_kind(
                            line,
                            "immutable",
                            format!("cannot mutate imported binding '{}' (read-only)", name),
                        ));
                    }
                }
                let name = self.core_root_name(fi, proto, meta.name);
                Err(err_kind(
                    line,
                    "undefined",
                    format!("undefined variable '{}'", name),
                ))
            }
        }
    }

    pub(in crate::interpreter) fn core_mutate_root<R>(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        root: &CoreSlotRef,
        meta: CoreRootMeta,
        line: usize,
        op: impl FnOnce(&mut Interpreter, &mut Value) -> IResult<R>,
    ) -> IResult<R> {
        let mut mutable = self.core_take_mutable_root(fi, proto, root, &meta, line)?;
        let result = op(self, &mut mutable.value);
        let value = std::mem::replace(&mut mutable.value, Value::None);
        self.vm_put_root(fi, &mutable.storage, value);
        result
    }

    pub(in crate::interpreter) fn vm_core_assign_place(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        meta: &CoreAssignDesc,
        line: usize,
    ) -> IResult<()> {
        // RHS then index operands in source order (consume fallback temps).
        let rhs = self.core_value_take_operand(fi, proto, &meta.value, line)?;
        let segments = self.core_place_seg_views(fi, proto, &meta.place, line)?;
        if segments.is_empty() {
            // Desugared compound assignments lower to ReadPlace -> Binary ->
            // plain AssignPlace with an empty place path; writing the root
            // binding (or rejecting immutable roots) completes the update.
            let value = if let Some(bop) = meta.op {
                let info = self.core_root_info(fi, proto, &meta.place.root);
                if info.kind == RootKind::BuiltinOnly {
                    let name = self.core_root_name(fi, proto, info.name);
                    return Err(err_kind(
                        line,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    ));
                }
                let old = self.core_read_place(fi, proto, &info, &segments, line)?;
                apply_binary(bop, &old, &rhs, line)?
            } else {
                rhs
            };
            return self.core_write_root(fi, proto, &meta.place.root, value, line);
        }
        let info = self.core_root_info(fi, proto, &meta.place.root);
        if let Some(bop) = meta.op {
            if info.kind == RootKind::BuiltinOnly {
                let name = self.core_root_name(fi, proto, info.name);
                return Err(err_kind(
                    line,
                    "undefined",
                    format!("undefined variable '{}'", name),
                ));
            }
            let old = self.core_read_place(fi, proto, &info, &segments, line)?;
            let computed = apply_binary(bop, &old, &rhs, line)?;
            if segments.is_empty() {
                // Core HIR lowers `x += rhs` to a compound ASSIGN_PLACE with
                // an empty place path; assigning the computed value replaces
                // the writable root binding (locals/globals) while captured
                // and imported roots still raise the immutable errors.
                let meta_root = info.meta();
                drop(info);
                let root = meta.place.root;
                self.core_mutate_root(fi, proto, &root, meta_root, line, |_interp, root_value| {
                    *root_value = computed;
                    Ok(())
                })?;
                return Ok(());
            }
            let meta_root = info.meta();
            drop(info);
            let last = segments.len() - 1;
            let root = meta.place.root;
            self.core_mutate_root(fi, proto, &root, meta_root, line, |_interp, root_value| {
                let mut parent: &mut Value = root_value;
                for i in 0..last {
                    parent = descend_mut(parent, segments.get(i).seg_ref(), line)?;
                }
                set_final(parent, segments.get(last).seg_ref(), computed, line)
            })?;
        } else {
            if segments.is_empty() {
                return Err(err_kind(line, "value", "invalid assignment target"));
            }
            let meta_root = info.meta();
            drop(info);
            let last = segments.len() - 1;
            let root = meta.place.root;
            self.core_mutate_root(fi, proto, &root, meta_root, line, |_interp, root_value| {
                let mut parent: &mut Value = root_value;
                for i in 0..last {
                    parent = descend_mut(parent, segments.get(i).seg_ref(), line)?;
                }
                set_final(parent, segments.get(last).seg_ref(), rhs, line)
            })?;
        }
        Ok(())
    }

    fn core_write_root(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        root: &CoreSlotRef,
        value: Value,
        line: usize,
    ) -> IResult<()> {
        match root {
            CoreSlotRef::Local(slot) => {
                let slot = *slot as usize;
                if slot >= self.vm_frames[fi].registers.len() {
                    self.vm_frames[fi].registers.resize(slot + 1, None);
                }
                self.vm_frames[fi].registers[slot] = Some(value);
                Ok(())
            }
            CoreSlotRef::Global(slot) => {
                let module_id = self.vm_frames[fi].module_id;
                let slot_idx = *slot as usize;
                if slot_idx >= self.loader.modules[module_id].global_slots.len() {
                    return Err(err_kind(
                        line,
                        "value",
                        "internal error: global slot out of range",
                    ));
                }
                self.loader.modules[module_id].global_slots[slot_idx] = Some(value);
                Ok(())
            }
            CoreSlotRef::Capture(idx) => {
                let name = proto
                    .capture_names
                    .get(*idx as usize)
                    .cloned()
                    .unwrap_or_else(|| "<capture>".to_string());
                Err(captured_mutation_error(line, &name))
            }
            CoreSlotRef::Import { name, .. } => {
                let name = proto
                    .names
                    .get(*name as usize)
                    .cloned()
                    .unwrap_or_else(|| "<import>".to_string());
                Err(err_kind(
                    line,
                    "immutable",
                    format!("cannot assign to imported binding '{}'", name),
                ))
            }
            CoreSlotRef::Name(_) => {
                let info = self.core_root_info(fi, proto, root);
                match (info.kind, info.storage) {
                    (RootKind::Global, RootStorage::Global(slot)) => {
                        let module_id = self.vm_frames[fi].module_id;
                        if slot >= self.loader.modules[module_id].global_slots.len() {
                            return Err(err_kind(
                                line,
                                "value",
                                "internal error: global slot out of range",
                            ));
                        }
                        self.loader.modules[module_id].global_slots[slot] = Some(value);
                        Ok(())
                    }
                    (RootKind::Imported, _) => {
                        let name = self.core_root_name(fi, proto, info.name);
                        Err(err_kind(
                            line,
                            "immutable",
                            format!("cannot mutate imported binding '{}' (read-only)", name),
                        ))
                    }
                    _ => {
                        let name = self.core_root_name(fi, proto, info.name);
                        Err(err_kind(
                            line,
                            "undefined",
                            format!("undefined variable '{}'", name),
                        ))
                    }
                }
            }
        }
    }

    pub(in crate::interpreter) fn core_assign_binding_value(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        target: &CoreBindingTarget,
        value: Value,
        line: usize,
    ) -> IResult<()> {
        match target {
            CoreBindingTarget::Register(slot) => {
                let slot = *slot as usize;
                if slot >= self.vm_frames[fi].registers.len() {
                    self.vm_frames[fi].registers.resize(slot + 1, None);
                }
                self.vm_frames[fi].registers[slot] = Some(value);
                Ok(())
            }
            CoreBindingTarget::Global(slot) => {
                let module_id = self.vm_frames[fi].module_id;
                let slot = *slot as usize;
                if slot >= self.loader.modules[module_id].global_slots.len() {
                    return Err(err_kind(
                        line,
                        "value",
                        "internal error: global slot out of range",
                    ));
                }
                self.loader.modules[module_id].global_slots[slot] = Some(value);
                Ok(())
            }
            CoreBindingTarget::Import { name, .. } => {
                let name = proto
                    .names
                    .get(*name as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("<import>");
                Err(err_kind(
                    line,
                    "immutable",
                    format!("cannot assign to imported binding '{}'", name),
                ))
            }
        }
    }

    fn core_pattern_slot_value(
        &self,
        fi: usize,
        proto: &CoreProto,
        root: &CoreSlotRef,
        line: usize,
    ) -> IResult<Value> {
        match root {
            CoreSlotRef::Local(slot) => self.core_reg_get_named(fi, proto, *slot as u32, line),
            CoreSlotRef::Capture(idx) => {
                let i = *idx as usize;
                self.vm_frames[fi]
                    .captures
                    .get(i)
                    .and_then(|v| v.clone())
                    .ok_or_else(|| {
                        uninitialized_error(
                            line,
                            proto
                                .capture_names
                                .get(i)
                                .map(|s| s.as_str())
                                .unwrap_or("<capture>"),
                        )
                    })
            }
            CoreSlotRef::Global(slot) => {
                let module_id = self.vm_frames[fi].module_id;
                let env = &self.loader.modules[module_id];
                let idx = *slot as usize;
                env.global_slots
                    .get(idx)
                    .and_then(|v| v.clone())
                    .ok_or_else(|| {
                        let name = env
                            .global_names
                            .get(idx)
                            .cloned()
                            .unwrap_or_else(|| "<global>".to_string());
                        err_kind(line, "undefined", format!("undefined variable '{}'", name))
                    })
            }
            CoreSlotRef::Import { slot, name } => {
                let module_id = self.vm_frames[fi].module_id;
                let name_str = proto
                    .names
                    .get(*name as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("<import>");
                let slot_opt = if *slot == IMPORT_SLOT_NONE { None } else { Some(*slot) };
                self.vm_import_value(module_id, slot_opt, name_str, line)
            }
            CoreSlotRef::Name(name_idx) => {
                let name = proto
                    .names
                    .get(*name_idx as usize)
                    .cloned()
                    .unwrap_or_else(|| "<name>".to_string());
                let module_id = self.vm_frames[fi].module_id;
                let env = &self.loader.modules[module_id];
                if let Some(v) = env.global_get(&name) {
                    Ok(v.clone())
                } else if let Some(v) = env.import_get(&name) {
                    Ok(v.clone())
                } else if let Some((_, s)) = builtin_static(&name) {
                    Ok(Value::BuiltinRef(s))
                } else {
                    Err(err_kind(
                        line,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    ))
                }
            }
        }
    }

    fn core_pattern_root_value(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        root: &CorePatternHeadRoot,
        line: usize,
    ) -> IResult<Value> {
        match root {
            CorePatternHeadRoot::Slot(slot) => {
                self.core_pattern_slot_value(fi, proto, slot, line)
            }
            CorePatternHeadRoot::Const(id) => Ok(core_const(proto, *id, line)?.clone()),
            CorePatternHeadRoot::Undefined(name_idx) => {
                let name = proto
                    .names
                    .get(*name_idx as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("<name>");
                Err(err_kind(
                    line,
                    "undefined",
                    format!("undefined variable '{}'", name),
                ))
            }
        }
    }

    fn core_pattern_path_value(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        root: &CorePatternHeadRoot,
        head_segments: &[u32],
        line: usize,
    ) -> IResult<Value> {
        let mut current = self.core_pattern_root_value(fi, proto, root, line)?;
        for &segment in head_segments.iter().skip(1) {
            let name = proto
                .names
                .get(segment as usize)
                .map(|s| s.as_str())
                .unwrap_or("<attr>");
            current = self.vm_attr_lookup(current, name, line)?;
        }
        Ok(current)
    }

    fn core_pattern_head_decl(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        root: &CorePatternHeadRoot,
        head_segments: &[u32],
        resolved_head: &Option<CoreValue>,
        line: usize,
    ) -> IResult<Rc<EnumTypeVal>> {
        if let Some(head_value) = resolved_head {
            let value = self.core_value_clone(fi, proto, head_value, line)?;
            return match value {
                Value::EnumType(decl) => Ok(decl),
                _ => Err(err_kind(line, "type", "internal error: unresolved enum head")),
            };
        }
        // Fallback for hand-built protos without a pre-resolved head operand:
        // resolve the root and walk the remaining head path attributes.
        let current = self.core_pattern_path_value(fi, proto, root, head_segments, line)?;
        match current {
            Value::EnumType(decl) => Ok(decl),
            _ => Err(err_kind(line, "type", "internal error: unresolved enum head")),
        }
    }

    /// Whether pattern head resolved_head/root.path resolves to the exact
    /// enum type allocation expected. The resolved-head path only borrows
    /// the head value for the pointer comparison, avoiding an
    /// Rc<EnumTypeVal> clone per pattern arm attempt.
    fn core_pattern_head_is_type(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        root: &CorePatternHeadRoot,
        head_segments: &[u32],
        resolved_head: &Option<CoreValue>,
        expected: &Rc<EnumTypeVal>,
        line: usize,
    ) -> IResult<bool> {
        if let Some(head_value) = resolved_head {
            let regs = &self.vm_frames[fi].registers;
            let head = core_value_ref(proto, regs, *head_value, line)?;
            return match head {
                Value::EnumType(decl) => Ok(Rc::ptr_eq(decl, expected)),
                _ => Err(err_kind(line, "type", "internal error: unresolved enum head")),
            };
        }
        let decl =
            self.core_pattern_head_decl(fi, proto, root, head_segments, resolved_head, line)?;
        Ok(Rc::ptr_eq(&decl, expected))
    }

/// Pure type-test fast path for descriptors that need no interpreter state
/// (no nominal path resolution or async-function classification). Returns
/// `None` when the generic matcher must run.
pub(in crate::interpreter) fn core_fast_type_test_matches(
    proto: &CoreProto,
    desc: &CoreTypeTestDesc,
    value: &Value,
) -> Option<bool> {
    match desc {
        CoreTypeTestDesc::Any => Some(true),
        CoreTypeTestDesc::Never => Some(false),
        CoreTypeTestDesc::None => Some(matches!(value, Value::None)),
        CoreTypeTestDesc::Bool => Some(matches!(value, Value::Bool(_))),
        CoreTypeTestDesc::Int => Some(matches!(value, Value::Number(Number::Int(_)))),
        CoreTypeTestDesc::Float => Some(matches!(value, Value::Number(Number::Float(_)))),
        CoreTypeTestDesc::String => Some(matches!(value, Value::Str(_))),
        CoreTypeTestDesc::Bytes => Some(matches!(value, Value::Bytes(_))),
        CoreTypeTestDesc::Error => Some(matches!(value, Value::Error(_))),
        CoreTypeTestDesc::Function { is_async } => match value {
            Value::VmFunction(_) => None,
            Value::NativeFunction(nf) => Some(nf.is_async() == *is_async),
            Value::Builtin(_) | Value::BuiltinRef(_) => Some(!*is_async),
            _ => Some(false),
        },
        CoreTypeTestDesc::List(inner) => Some(match value {
            Value::List(items) => {
                for item in items.iter() {
                    if !Self::core_fast_type_test_matches(proto, inner, item)? {
                        return Some(false);
                    }
                }
                true
            }
            _ => false,
        }),
        CoreTypeTestDesc::Map(k_desc, v_desc) => Some(match value {
            Value::Map(pairs) => {
                for (key, val) in pairs.iter() {
                    if !Self::core_fast_type_test_matches(proto, k_desc, key)? {
                        return Some(false);
                    }
                    if !Self::core_fast_type_test_matches(proto, v_desc, val)? {
                        return Some(false);
                    }
                }
                true
            }
            _ => false,
        }),
        CoreTypeTestDesc::Task(inner) => match value {
            Value::Task(_) if !matches!(**inner, CoreTypeTestDesc::Any) => None,
            Value::Task(_) => Some(true),
            _ => Some(false),
        },
        CoreTypeTestDesc::Channel(_) => Some(matches!(value, Value::Channel(_))),
        CoreTypeTestDesc::Cell(inner) => match value {
            Value::Cell(_) if !matches!(**inner, CoreTypeTestDesc::Any) => None,
            Value::Cell(_) => Some(true),
            _ => Some(false),
        },
        CoreTypeTestDesc::Iterator(_) => Some(match value {
            Value::Host(host) => host.descriptor().is_iterator(),
            _ => false,
        }),
        CoreTypeTestDesc::Optional(inner) => match value {
            Value::None => Some(true),
            other => Self::core_fast_type_test_matches(proto, inner, other),
        },
        CoreTypeTestDesc::Host(name_idx) => {
            let expected = proto
                .names
                .get(*name_idx as usize)
                .map(|s| s.as_str())
                .unwrap_or("");
            Some(match value {
                Value::Host(host) => host.type_name() == expected,
                _ => false,
            })
        }
        CoreTypeTestDesc::Nominal { .. } => None,
    }
}

    pub(in crate::interpreter) fn core_type_test_matches(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        desc: &CoreTypeTestDesc,
        value: &Value,
        line: usize,
    ) -> IResult<bool> {
        match desc {
            CoreTypeTestDesc::Any => Ok(true),
            CoreTypeTestDesc::Never => Ok(false),
            CoreTypeTestDesc::None => Ok(matches!(value, Value::None)),
            CoreTypeTestDesc::Bool => Ok(matches!(value, Value::Bool(_))),
            CoreTypeTestDesc::Int => Ok(matches!(value, Value::Number(Number::Int(_)))),
            CoreTypeTestDesc::Float => Ok(matches!(value, Value::Number(Number::Float(_)))),
            CoreTypeTestDesc::String => Ok(matches!(value, Value::Str(_))),
            CoreTypeTestDesc::Bytes => Ok(matches!(value, Value::Bytes(_))),
            CoreTypeTestDesc::Error => Ok(matches!(value, Value::Error(_))),
            CoreTypeTestDesc::Function { is_async } => Ok(match value {
                Value::VmFunction(func) => self.core_is_async_function(func) == *is_async,
                Value::NativeFunction(nf) => nf.is_async() == *is_async,
                Value::Builtin(_) | Value::BuiltinRef(_) => !*is_async,
                _ => false,
            }),
            CoreTypeTestDesc::List(inner) => match value {
                Value::List(items) => {
                    for item in items.iter() {
                        if !self.core_type_test_matches(fi, proto, inner, item, line)? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
                _ => Ok(false),
            },
            CoreTypeTestDesc::Map(k_desc, v_desc) => match value {
                Value::Map(pairs) => {
                    for (key, val) in pairs.iter() {
                        if !self.core_type_test_matches(fi, proto, k_desc, key, line)? {
                            return Ok(false);
                        }
                        if !self.core_type_test_matches(fi, proto, v_desc, val, line)? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
                _ => Ok(false),
            },
            CoreTypeTestDesc::Task(inner) => match value {
                Value::Task(task) => {
                    if matches!(**inner, CoreTypeTestDesc::Any) {
                        Ok(true)
                    } else {
                        self.core_task_type_matches(fi, proto, inner, task, line)
                    }
                }
                _ => Ok(false),
            },
            CoreTypeTestDesc::Channel(_) => Ok(matches!(value, Value::Channel(_))),
            CoreTypeTestDesc::Cell(inner) => match value {
                Value::Cell(cell) => {
                    let interior = cell.get();
                    self.core_type_test_matches(fi, proto, inner, &interior, line)
                }
                _ => Ok(false),
            },
            CoreTypeTestDesc::Iterator(_) => Ok(match value {
                Value::Host(host) => host.descriptor().is_iterator(),
                _ => false,
            }),
            CoreTypeTestDesc::Optional(inner) => match value {
                Value::None => Ok(true),
                other => self.core_type_test_matches(fi, proto, inner, other, line),
            },
            CoreTypeTestDesc::Host(name_idx) => {
                let expected = proto
                    .names
                    .get(*name_idx as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("");
                Ok(match value {
                    Value::Host(host) => host.type_name() == expected,
                    _ => false,
                })
            }
            CoreTypeTestDesc::Nominal { root, head } => {
                // Path-resolution failures (missing exports, private names,
                // undefined/uninitialized heads) propagate instead of turning
                // into a false result or a tail-only host fallback.
                let head_value = self.core_pattern_path_value(fi, proto, root, head, line)?;
                match head_value {
                    Value::RecordType(rt) => Ok(match value {
                        Value::Record(rec) => Rc::ptr_eq(&rec.typ, &rt),
                        _ => false,
                    }),
                    Value::EnumType(decl) => Ok(match value {
                        Value::EnumValue(ev) => Rc::ptr_eq(ev.enum_type(), &decl),
                        _ => false,
                    }),
                    Value::HostType(expected) => Ok(match value {
                        Value::Host(host) => {
                            host.type_name() == expected.name
                                && host.descriptor().module() == Some(expected.module.as_str())
                        }
                        _ => false,
                    }),
                    other => Err(err_kind(
                        line,
                        "type",
                        format!(
                            "type test head must be a record, enum, or host type, got {} (type {})",
                            other.repr(),
                            other.type_name()
                        ),
                    )),
                }
            }
        }
    }

    /// Verify a dynamic `task<T>` test without losing precision: a completed
    /// task's cached outcome is checked directly; otherwise the task's
    /// source-derived result descriptor is compared structurally with the
    /// expected inner descriptor. Unknown result shapes fail conservatively
    /// instead of matching indiscriminately.
    fn core_task_type_matches(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        expected: &CoreTypeTestDesc,
        task: &Rc<TaskVal>,
        line: usize,
    ) -> IResult<bool> {
        let key = Rc::as_ptr(task) as usize;
        let Some(runtime) = self.vm_task_runtime_opt(key) else {
            // A bare task shell completes with `none`.
            return self.core_type_test_matches(fi, proto, expected, &Value::None, line);
        };
        let (completed, actual_type, actual_proto_id, actual_module_id) = {
            let runtime = runtime.borrow();
            let completed = if matches!(runtime.state, crate::interpreter::vm::TaskState::Completed)
            {
                match &runtime.outcome {
                    Some(Ok(value)) => Some(value.clone()),
                    _ => None,
                }
            } else {
                None
            };
            (
                completed,
                runtime.result_type.clone(),
                runtime.result_type_proto,
                runtime.result_type_module_id,
            )
        };
        if let Some(value) = completed {
            return self.core_type_test_matches(fi, proto, expected, &value, line);
        }
        let Some(actual) = actual_type else {
            return Ok(false);
        };
        let actual_proto = actual_proto_id
            .and_then(|id| self.vm_core_protos.get(id))
            .cloned();
        self.core_type_desc_matches(
            fi,
            proto,
            line,
            expected,
            &actual,
            actual_proto.as_deref(),
            actual_module_id,
        )
    }

    /// Resolve a nominal type-path descriptor outside a live frame, using the
    /// defining module environment (type paths never refer to locals or
    /// captures).
    fn core_desc_path_value_no_frame(
        &mut self,
        proto: &CoreProto,
        module_id: usize,
        root: &CorePatternHeadRoot,
        head: &[u32],
        line: usize,
    ) -> Option<Value> {
        let mut current = match root {
            CorePatternHeadRoot::Slot(slot) => match slot {
                CoreSlotRef::Global(slot) => self
                    .loader
                    .modules
                    .get(module_id)?
                    .global_slots
                    .get(*slot as usize)?
                    .clone()?,
                CoreSlotRef::Import { slot, name } => {
                    let name_str = proto.names.get(*name as usize)?.as_str();
                    let slot_opt = if *slot == IMPORT_SLOT_NONE {
                        None
                    } else {
                        Some(*slot)
                    };
                    self.vm_import_value(module_id, slot_opt, name_str, line).ok()?
                }
                CoreSlotRef::Name(name_idx) => {
                    let name = proto.names.get(*name_idx as usize)?;
                    let env = self.loader.modules.get(module_id)?;
                    if let Some(value) = env.global_get(name) {
                        value.clone()
                    } else if let Some(value) = env.import_get(name) {
                        value.clone()
                    } else {
                        return None;
                    }
                }
                CoreSlotRef::Local(_) | CoreSlotRef::Capture(_) => return None,
            },
            CorePatternHeadRoot::Const(id) => core_const(proto, *id, line).ok()?.clone(),
            CorePatternHeadRoot::Undefined(_) => return None,
        };
        for &segment in head.iter().skip(1) {
            let name = proto.names.get(segment as usize)?.as_str();
            current = self.vm_attr_lookup(current, name, line).ok()?;
        }
        Some(current)
    }

    /// Structural compatibility between an expected runtime type-test
    /// descriptor and a task's actual result descriptor. Optional targets
    /// accept `none` and their inner type, matching runtime value-test
    /// semantics; unknown (`any`) actual descriptors never satisfy a
    /// concrete expectation. Nominal declarations are resolved to their
    /// runtime type descriptors so identity is exact across modules.
    fn core_type_desc_matches(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        line: usize,
        expected: &CoreTypeTestDesc,
        actual: &CoreTypeTestDesc,
        actual_proto: Option<&CoreProto>,
        actual_module_id: Option<usize>,
    ) -> IResult<bool> {
        if matches!(expected, CoreTypeTestDesc::Any) {
            return Ok(true);
        }
        if matches!(actual, CoreTypeTestDesc::Any) {
            return Ok(false);
        }
        if let CoreTypeTestDesc::Optional(expected_inner) = expected {
            return match actual {
                CoreTypeTestDesc::None => Ok(true),
                CoreTypeTestDesc::Optional(actual_inner) => self.core_type_desc_matches(
                    fi,
                    proto,
                    line,
                    expected_inner,
                    actual_inner,
                    actual_proto,
                    actual_module_id,
                ),
                other => self.core_type_desc_matches(
                    fi,
                    proto,
                    line,
                    expected_inner,
                    other,
                    actual_proto,
                    actual_module_id,
                ),
            };
        }
        if matches!(actual, CoreTypeTestDesc::Optional(_)) {
            return Ok(false);
        }
        match (expected, actual) {
            (CoreTypeTestDesc::None, CoreTypeTestDesc::None)
            | (CoreTypeTestDesc::Never, CoreTypeTestDesc::Never)
            | (CoreTypeTestDesc::Bool, CoreTypeTestDesc::Bool)
            | (CoreTypeTestDesc::Int, CoreTypeTestDesc::Int)
            | (CoreTypeTestDesc::Float, CoreTypeTestDesc::Float)
            | (CoreTypeTestDesc::String, CoreTypeTestDesc::String)
            | (CoreTypeTestDesc::Bytes, CoreTypeTestDesc::Bytes)
            | (CoreTypeTestDesc::Error, CoreTypeTestDesc::Error) => Ok(true),
            (CoreTypeTestDesc::List(e), CoreTypeTestDesc::List(a))
            | (CoreTypeTestDesc::Task(e), CoreTypeTestDesc::Task(a))
            | (CoreTypeTestDesc::Channel(e), CoreTypeTestDesc::Channel(a))
            | (CoreTypeTestDesc::Cell(e), CoreTypeTestDesc::Cell(a))
            | (CoreTypeTestDesc::Iterator(e), CoreTypeTestDesc::Iterator(a)) => self
                .core_type_desc_matches(
                    fi,
                    proto,
                    line,
                    e,
                    a,
                    actual_proto,
                    actual_module_id,
                ),
            (CoreTypeTestDesc::Map(ek, ev), CoreTypeTestDesc::Map(ak, av)) => {
                let keys = self.core_type_desc_matches(
                    fi,
                    proto,
                    line,
                    ek,
                    ak,
                    actual_proto,
                    actual_module_id,
                )?;
                if !keys {
                    return Ok(false);
                }
                self.core_type_desc_matches(
                    fi,
                    proto,
                    line,
                    ev,
                    av,
                    actual_proto,
                    actual_module_id,
                )
            }
            (
                CoreTypeTestDesc::Function { is_async: e },
                CoreTypeTestDesc::Function { is_async: a },
            ) => Ok(e == a),
            (CoreTypeTestDesc::Host(e), CoreTypeTestDesc::Host(a)) => {
                let Some(actual_proto) = actual_proto else {
                    return Ok(false);
                };
                Ok(proto.names.get(*e as usize).map(String::as_str)
                    == actual_proto.names.get(*a as usize).map(String::as_str)
                    && proto.names.get(*e as usize).is_some())
            }
            (
                CoreTypeTestDesc::Nominal {
                    root: expected_root,
                    head: expected_head,
                },
                CoreTypeTestDesc::Nominal {
                    root: actual_root,
                    head: actual_head,
                },
            ) => {
                let Some(actual_proto) = actual_proto else {
                    return Ok(false);
                };
                let Some(actual_module_id) = actual_module_id else {
                    return Ok(false);
                };
                let expected_decl =
                    self.core_pattern_path_value(fi, proto, expected_root, expected_head, line)?;
                let Some(actual_decl) = self.core_desc_path_value_no_frame(
                    actual_proto,
                    actual_module_id,
                    actual_root,
                    actual_head,
                    line,
                ) else {
                    return Ok(false);
                };
                Ok(match (expected_decl, actual_decl) {
                    (Value::RecordType(expected), Value::RecordType(actual)) => {
                        Rc::ptr_eq(&expected, &actual)
                    }
                    (Value::EnumType(expected), Value::EnumType(actual)) => {
                        Rc::ptr_eq(&expected, &actual)
                    }
                    (Value::HostType(expected), Value::HostType(actual)) => {
                        expected.module == actual.module && expected.name == actual.name
                    }
                    _ => false,
                })
            }
            _ => Ok(false),
        }
    }

    pub(in crate::interpreter) fn core_pattern_matches(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        desc: &CorePattern,
        value: &Value,
        line: usize,
    ) -> IResult<bool> {
        match desc {
            CorePattern::Wildcard => Ok(true),
            CorePattern::Literal(id) => Ok(core_const(proto, *id, line)? == value),
            CorePattern::Bind(_) => Ok(true),
            CorePattern::TypeTest(desc) => {
                self.core_type_test_matches(fi, proto, desc, value, line)
            }
            CorePattern::TypedBind { ty, .. } => {
                self.core_type_test_matches(fi, proto, ty, value, line)
            }
            CorePattern::List(_) => Ok(false),
            CorePattern::Variant {
                root,
                head,
                variant,
                fields,
                resolved_head,
                ..
            } => {
                let Value::EnumValue(ev) = value else {
                    return Ok(false);
                };
                let decl = ev.enum_type();
                if !self.core_pattern_head_is_type(
                    fi,
                    proto,
                    root,
                    head,
                    resolved_head,
                    decl,
                    line,
                )? {
                    return Ok(false);
                }
                let variant_name = proto
                    .names
                    .get(*variant as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("");
                let Some(variant_index) = decl.variant_position(variant_name) else {
                    return Ok(false);
                };
                if ev.variant_index() == Some(variant_index) {
                    let Some(vdecl) = decl.variants().get(variant_index) else {
                        return Ok(false);
                    };
                    let mut all_positions = true;
                    for (fname, _) in fields {
                        let name = proto
                            .names
                            .get(*fname as usize)
                            .map(|s| s.as_str())
                            .unwrap_or("");
                        if vdecl.field_position(name).is_none() {
                            all_positions = false;
                            break;
                        }
                    }
                    if all_positions {
                        for (fname, sub) in fields {
                            let name = proto
                                .names
                                .get(*fname as usize)
                                .map(|s| s.as_str())
                                .unwrap_or("");
                            let field_index = vdecl.field_position(name).expect("checked above");
                            let Some(fv) = ev.declared_field_value(field_index) else {
                                return Ok(false);
                            };
                            if !self.core_pattern_matches(fi, proto, sub, fv, line)? {
                                return Ok(false);
                            }
                        }
                        return Ok(true);
                    }
                }
                if ev.variant() != variant_name {
                    return Ok(false);
                }
                for (fname, sub) in fields {
                    let name = proto
                        .names
                        .get(*fname as usize)
                        .map(|s| s.as_str())
                        .unwrap_or("");
                    let Some(fv) = ev.field_value(name) else {
                        return Ok(false);
                    };
                    if !self.core_pattern_matches(fi, proto, sub, fv, line)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    pub(in crate::interpreter) fn core_bind_pattern(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        desc: &CorePattern,
        value: &Value,
        line: usize,
    ) -> IResult<()> {
        match desc {
            CorePattern::Wildcard => Ok(()),
            CorePattern::Bind(target) => {
                self.core_assign_binding_value(fi, proto, target, value.clone(), line)
            }
            CorePattern::TypeTest(_) => Ok(()),
            CorePattern::TypedBind { target, ty } => {
                if !self.core_type_test_matches(fi, proto, ty, value, line)? {
                    return Err(err_kind(line, "value", "invalid destructuring pattern"));
                }
                self.core_assign_binding_value(fi, proto, target, value.clone(), line)
            }
            CorePattern::Literal(id) => {
                if core_const(proto, *id, line)? == value {
                    Ok(())
                } else {
                    Err(err_kind(line, "value", "invalid destructuring pattern"))
                }
            }
            CorePattern::List(items) => {
                let Value::List(list_items) = value else {
                    return Err(err_kind(
                        line,
                        "type",
                        format!(
                            "cannot destructure {} (type {}) as a list",
                            value.repr(),
                            value.type_name()
                        ),
                    ));
                };
                if list_items.len() != items.len() {
                    return Err(err_kind(
                        line,
                        "value",
                        format!(
                            "cannot destructure list of length {} into {} names",
                            list_items.len(),
                            items.len()
                        ),
                    ));
                }
                for (sub, item) in items.iter().zip(list_items.iter()) {
                    self.core_bind_pattern(fi, proto, sub, item, line)?;
                }
                Ok(())
            }
            CorePattern::Variant {
                root,
                head,
                variant,
                fields,
                resolved_head,
                ..
            } => {
                let Value::EnumValue(ev) = value else {
                    return Err(err_kind(
                        line,
                        "type",
                        "internal error: pattern binding out of sync with match",
                    ));
                };
                let decl = ev.enum_type();
                if !self.core_pattern_head_is_type(
                    fi,
                    proto,
                    root,
                    head,
                    resolved_head,
                    decl,
                    line,
                )? {
                    return Err(err_kind(
                        line,
                        "type",
                        "internal error: pattern binding out of sync with match",
                    ));
                }
                let variant_name = proto
                    .names
                    .get(*variant as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("");
                let Some(variant_index) = decl.variant_position(variant_name) else {
                    return Err(enum_has_no_variant(line, decl.name(), variant_name));
                };
                let Some(vdecl) = decl.variants().get(variant_index) else {
                    return Err(enum_has_no_variant(line, decl.name(), variant_name));
                };
                if ev.variant_index() == Some(variant_index) {
                    for (fname, sub) in fields {
                        let name = proto
                            .names
                            .get(*fname as usize)
                            .map(|s| s.as_str())
                            .unwrap_or("");
                        let Some(field_pos) = vdecl.field_position(name) else {
                            return Err(variant_has_no_field(
                                line,
                                decl.name(),
                                variant_name,
                                name,
                            ));
                        };
                        let Some(fv) = ev.declared_field_value(field_pos) else {
                            return Err(err_kind(
                                line,
                                "type",
                                "internal error: pattern binding out of sync with match",
                            ));
                        };
                        self.core_bind_pattern(fi, proto, sub, fv, line)?;
                    }
                    return Ok(());
                }
                if ev.variant() != variant_name {
                    return Err(err_kind(
                        line,
                        "type",
                        "internal error: pattern binding out of sync with match",
                    ));
                }
                for (fname, sub) in fields {
                    let name = proto
                        .names
                        .get(*fname as usize)
                        .map(|s| s.as_str())
                        .unwrap_or("");
                    let Some(fv) = ev.field_value(name) else {
                        return Err(err_kind(
                            line,
                            "type",
                            "internal error: pattern binding out of sync with match",
                        ));
                    };
                    self.core_bind_pattern(fi, proto, sub, fv, line)?;
                }
                Ok(())
            }
        }
    }

    /// Test a pattern against register `reg` and, on a full match, perform
    /// its bindings (two-pass shape-then-bind, failure atomicity).
    pub(in crate::interpreter) fn core_test_pattern_reg(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        desc: &CorePattern,
        reg: u32,
        line: usize,
    ) -> IResult<bool> {
        if let CorePattern::TypeTest(type_desc) = desc {
            let fast = self
                .vm_frames
                .get(fi)
                .and_then(|frame| frame.registers.get(reg as usize))
                .and_then(|slot| slot.as_ref())
                .and_then(|value| Self::core_fast_type_test_matches(proto, type_desc, value));
            if let Some(matched) = fast {
                return Ok(matched);
            }
            let value = self.core_reg_get_line0(fi, reg)?;
            return self.core_type_test_matches(fi, proto, type_desc, &value, line);
        }
        let value = self.core_reg_get_line0(fi, reg)?;
        if !self.core_pattern_matches(fi, proto, desc, &value, line)? {
            return Ok(false);
        }
        self.core_bind_pattern(fi, proto, desc, &value, line)?;
        Ok(true)
    }
}

