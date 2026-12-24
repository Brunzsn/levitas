//! VM place/root/segment representation, assignment, destructuring, and
//! pattern matching helpers.

use super::*;

#[derive(Clone, Copy)]
pub(in crate::interpreter) enum RootStorage {
    Local(usize),
    Global(usize),
    None,
}

/// Root resolution for one Place access. The name is borrowed
/// from the proto metadata (`local_names`/`capture_names`) or from the
/// `RootRef::Name` itself, so resolving a root allocates no name
/// String on the success path; the name is only formatted into an
/// owned String when constructing an error. Resolved once per Place
/// call and threaded through the read/mutate helpers below instead of
/// re-deriving it, avoiding repeated name lookups and clones per method call.
pub(in crate::interpreter) struct RootInfo<'a> {
    pub(in crate::interpreter) name: &'a str,
    pub(in crate::interpreter) kind: RootKind,
    pub(in crate::interpreter) value: Option<Value>,
    pub(in crate::interpreter) storage: RootStorage,
}

impl<'a> RootInfo<'a> {
    /// The borrowable identity of this root (name/kind/storage),
    /// extracted before the cloned `value` is dropped so no alias
    /// survives into a mutating `make_*_mut` call. The returned meta
    /// borrows the proto/`RootRef` name (`'a`), not this `info`, so
    /// `info` can be dropped while the meta lives on.
    pub(in crate::interpreter) fn meta(&self) -> RootMeta<'a> {
        RootMeta { name: self.name, kind: self.kind, storage: self.storage }
    }
}

/// Copyable root identity carried across a mutation (and across any
/// user code such as a sort comparator) without holding the root
/// value itself.
#[derive(Clone, Copy)]
pub(in crate::interpreter) struct RootMeta<'a> {
    pub(in crate::interpreter) name: &'a str,
    pub(in crate::interpreter) kind: RootKind,
    pub(in crate::interpreter) storage: RootStorage,
}

pub(in crate::interpreter) struct MutableRoot {
    pub(in crate::interpreter) value: Value,
    pub(in crate::interpreter) storage: RootStorage,
}

/// One resolved place segment: key segments borrow the compiled
/// name from proto `SegmentDesc` metadata; index segments hold the
/// already-read register value (a `Value` clone is an Rc bump or a
/// scalar copy, never a fresh heap buffer). Building these clones
/// allocates no key String.
pub(in crate::interpreter) enum SegView<'a> {
    Key(&'a str),
    Index(Value),
}

impl SegView<'_> {
    pub(in crate::interpreter) fn seg_ref(&self) -> SegRef<'_> {
        match self {
            SegView::Key(k) => SegRef::Key(k),
            SegView::Index(v) => SegRef::Index(v),
        }
    }
}

/// Resolved place segments for one Place access: the
/// dominant empty/one/two-segment shapes (a bare receiver such as
/// `xs.append`, a single index/key step such as `s[0] = …` or
/// `m.k = …`) carry only the views they use, so no 8-slot stack
/// array is initialized for them. Three to eight segments live in a
/// stack array; longer paths fall back to a heap Vec (still with
/// borrowed keys). Index registers are read in `SegmentDesc` order
/// while building, before any root read or segment traversal runs
/// user/host code.
pub(in crate::interpreter) enum SegViews<'a> {
    Empty,
    One(SegView<'a>),
    Two(SegView<'a>, SegView<'a>),
    Stack { buf: [Option<SegView<'a>>; 8], len: usize },
    Heap(Vec<SegView<'a>>),
}

impl<'a> SegViews<'a> {
    pub(in crate::interpreter) fn len(&self) -> usize {
        match self {
            SegViews::Empty => 0,
            SegViews::One(_) => 1,
            SegViews::Two(..) => 2,
            SegViews::Stack { len, .. } => *len,
            SegViews::Heap(v) => v.len(),
        }
    }

    pub(in crate::interpreter) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(in crate::interpreter) fn get(&self, i: usize) -> &SegView<'a> {
        match self {
            SegViews::Empty => panic!("segview slot"),
            SegViews::One(seg) => {
                assert_eq!(i, 0, "segview slot");
                seg
            }
            SegViews::Two(first, second) => match i {
                0 => first,
                1 => second,
                _ => panic!("segview slot"),
            },
            SegViews::Stack { buf, .. } => buf[i].as_ref().expect("segview slot"),
            SegViews::Heap(v) => &v[i],
        }
    }

    pub(in crate::interpreter) fn first(&self) -> Option<&SegView<'a>> {
        if self.is_empty() {
            None
        } else {
            Some(self.get(0))
        }
    }
}

/// Borrowed-or-owned outcome of a context-free place walk used for
/// compound-assignment prior values. Pure list/map/record/index steps
/// keep the final value borrowed from the root (no clone); steps that
/// materialize a scalar or need interpreter context fall back to the
/// existing owned walk.
enum PurePlaceValue<'a> {
    Borrowed(&'a Value),
    Owned(Value),
}

impl PurePlaceValue<'_> {
    #[inline]
    fn as_value(&self) -> &Value {
        match self {
            PurePlaceValue::Borrowed(v) => v,
            PurePlaceValue::Owned(v) => v,
        }
    }
}

enum PureKeyStep<'a> {
    Value(PurePlaceValue<'a>),
    NeedsCtx,
}

/// One index read that preserves `index_value`'s exact errors while
/// borrowing list/map elements instead of cloning them.
#[inline]
fn pure_index_step<'a>(base: &'a Value, key: &Value, line: usize) -> IResult<PurePlaceValue<'a>> {
    match base {
        Value::List(items) => {
            let pos = resolve_index(key, items.len(), line)?;
            Ok(PurePlaceValue::Borrowed(&items[pos]))
        }
        Value::Map(_) => {
            validate_map_key(key, line)?;
            match base.map_get(key) {
                Some(v) => Ok(PurePlaceValue::Borrowed(v)),
                None => Err(err_kind(line, "key", format!("key not found: {}", key.repr()))),
            }
        }
        _ => Ok(PurePlaceValue::Owned(index_value(base, key, line)?)),
    }
}

/// One key/attribute read that preserves `get_attribute`'s exact errors
/// while borrowing map/record fields. Module exports and host properties
/// require interpreter context and signal fallback.
#[inline]
fn pure_key_step<'a>(base: &'a Value, name: &str, line: usize) -> IResult<PureKeyStep<'a>> {
    match base {
        Value::Module(_) | Value::Host(_) => Ok(PureKeyStep::NeedsCtx),
        Value::Map(_) => match base.map_get_str(name) {
            Some(v) => Ok(PureKeyStep::Value(PurePlaceValue::Borrowed(v))),
            None => Err(err_kind(line, "key", format!("key not found: {:?}", name))),
        },
        Value::Record(rec) => {
            let pos = rec.typ.field_position(name).ok_or_else(|| {
                err_kind(
                    line,
                    "key",
                    format!("record {} has no field '{}'", rec.typ.name(), name),
                )
            })?;
            Ok(PureKeyStep::Value(PurePlaceValue::Borrowed(&rec.fields[pos])))
        }
        _ => Ok(PureKeyStep::Value(PurePlaceValue::Owned(get_attribute(
            base, name, line,
        )?))),
    }
}

/// Walk a place without calling interpreter/host code. Returns `None`
/// when a module/host key needs interpreter context so the caller can
/// use the owned walk with its existing reentrancy semantics.
fn walk_place_old_pure<'a>(
    base: &'a Value,
    segments: &SegViews<'_>,
    line: usize,
) -> IResult<Option<PurePlaceValue<'a>>> {
    let mut cur = PurePlaceValue::Borrowed(base);
    for i in 0..segments.len() {
        let seg = segments.get(i).seg_ref();
        cur = match cur {
            PurePlaceValue::Borrowed(v) => match seg {
                SegRef::Index(key) => pure_index_step(v, key, line)?,
                SegRef::Key(name) => match pure_key_step(v, name, line)? {
                    PureKeyStep::Value(value) => value,
                    PureKeyStep::NeedsCtx => return Ok(None),
                },
            },
            PurePlaceValue::Owned(owner) => match seg {
                SegRef::Index(key) => PurePlaceValue::Owned(index_value(&owner, key, line)?),
                SegRef::Key(name) => match &owner {
                    Value::Module(_) | Value::Host(_) => return Ok(None),
                    _ => PurePlaceValue::Owned(get_attribute(&owner, name, line)?),
                },
            },
        };
    }
    Ok(Some(cur))
}

impl Interpreter {
    pub(in crate::interpreter) fn vm_root_info<'a>(&self, fi: usize, proto: &'a Proto, root: &'a RootRef) -> RootInfo<'a> {
        match root {
            RootRef::Local(slot) => {
                let idx = *slot as usize;
                let name = proto.local_names.get(idx).map(|s| s.as_str()).unwrap_or("<local>");
                match self.vm_frames[fi].registers.get(idx).and_then(|v| v.clone()) {
                    Some(v) => RootInfo {
                        name,
                        kind: RootKind::Local,
                        value: Some(v),
                        storage: RootStorage::Local(idx),
                    },
                    None => RootInfo {
                        name,
                        kind: RootKind::LocalUninitialized,
                        value: None,
                        storage: RootStorage::Local(idx),
                    },
                }
            }
            RootRef::Capture(idx) => {
                let i = *idx as usize;
                let name = proto.capture_names.get(i).map(|s| s.as_str()).unwrap_or("<capture>");
                match self.vm_frames[fi].captures.get(i).and_then(|v| v.clone()) {
                    Some(v) => RootInfo {
                        name,
                        kind: RootKind::Captured,
                        value: Some(v),
                        storage: RootStorage::None,
                    },
                    None => RootInfo {
                        name,
                        kind: RootKind::CapturedUninitialized,
                        value: None,
                        storage: RootStorage::None,
                    },
                }
            }
            RootRef::Import { slot, name } => {
                let name: &'a str = name.as_str();
                if let Some(slot) = *slot {
                    let module_id = self.vm_frames[fi].module_id;
                    if let Some(env) = self.loader.modules.get(module_id) {
                        if let Some(v) = env.import_get_slot_named(slot, name) {
                            return RootInfo {
                                name,
                                kind: RootKind::Imported,
                                value: Some(v.clone()),
                                storage: RootStorage::None,
                            };
                        }
                    }
                }
                self.vm_root_info_named(fi, name)
            }
            RootRef::Name(name) => self.vm_root_info_named(fi, name.as_str()),
        }
    }

    fn vm_root_info_named<'a>(&self, fi: usize, name: &'a str) -> RootInfo<'a> {
        let module_id = self.vm_frames[fi].module_id;
        let env = &self.loader.modules[module_id];
        // One `global_index` lookup for the global case;
        // re-looking up the name to recover the slot of the value
        // `global_get` just found is unnecessary.
        // A declared slot that is still `None` falls through
        // to imports/builtin/undefined resolution.
        let global_slot = env.global_index.get(name).copied().filter(|&slot| {
            env.global_slots.get(slot).and_then(|v| v.as_ref()).is_some()
        });
        if let Some(slot) = global_slot {
            let v = env
                .global_slots
                .get(slot)
                .and_then(|v| v.as_ref())
                .expect("assigned global slot");
            RootInfo {
                name,
                kind: RootKind::Global,
                value: Some(v.clone()),
                storage: RootStorage::Global(slot),
            }
        } else if let Some(v) = env.import_get(name) {
            RootInfo {
                name,
                kind: RootKind::Imported,
                value: Some(v.clone()),
                storage: RootStorage::None,
            }
        } else if let Some((_, s)) = builtin_static(name) {
            RootInfo {
                name,
                kind: RootKind::BuiltinOnly,
                value: Some(Value::BuiltinRef(s)),
                storage: RootStorage::None,
            }
        } else {
            RootInfo {
                name,
                kind: RootKind::Undefined,
                value: None,
                storage: RootStorage::None,
            }
        }
    }

    /// One step of a place read from an already-resolved base value:
    /// index segments use `index_value`, key segments use
    /// module-export lookup on modules and `get_attribute_ctx`
    /// elsewhere.
    pub(in crate::interpreter) fn vm_step_segment(&mut self, base: &Value, seg: &SegView<'_>, line: usize) -> IResult<Value> {
        match seg {
            SegView::Index(v) => index_value(base, v, line),
            SegView::Key(k) => match base {
                Value::Module(mv) => {
                    let mv = mv.clone();
                    self.module_export_value(&mv, k, line)
                }
                _ => self.get_attribute_ctx(base, k, line),
            },
        }
    }

    /// Walk resolved segments starting from a borrowed base:
    /// the base itself is cloned only for an empty segment list;
    /// otherwise each step produces the owned next value directly, so
    /// a segmented read does not clone the whole root first.
    pub(in crate::interpreter) fn vm_walk_segments_ref(
        &mut self,
        root: &Value,
        segments: &SegViews<'_>,
        line: usize,
    ) -> IResult<Value> {
        if segments.is_empty() {
            return Ok(root.clone());
        }
        let mut cur = self.vm_step_segment(root, segments.get(0), line)?;
        for i in 1..segments.len() {
            cur = self.vm_step_segment(&cur, segments.get(i), line)?;
        }
        Ok(cur)
    }

    /// Walk resolved segments starting from an already-cloned base
    /// (module-global compound assignment): the owned base is
    /// returned as-is for an empty segment list instead of cloned again.
    pub(in crate::interpreter) fn vm_walk_segments_owned(
        &mut self,
        mut cur: Value,
        segments: &SegViews<'_>,
        line: usize,
    ) -> IResult<Value> {
        for i in 0..segments.len() {
            cur = self.vm_step_segment(&cur, segments.get(i), line)?;
        }
        Ok(cur)
    }

    pub(in crate::interpreter) fn vm_index_path(
        &self,
        fi: usize,
        proto: &Proto,
        path: &IndexPathMeta,
        op_line: usize,
    ) -> IResult<Value> {
        let first_line = path
            .steps
            .first()
            .map(|s| s.line as usize)
            .unwrap_or(op_line);
        let mut value = self.vm_value_source(fi, proto, &path.base, first_line)?;
        for step in &path.steps {
            let line = step.line as usize;
            let key = self.vm_value_source(fi, proto, &step.key, line)?;
            value = index_value(&value, &key, line)?;
        }
        Ok(value)
    }

    pub(in crate::interpreter) fn vm_place_seg_view<'a>(
        &mut self,
        fi: usize,
        proto: &Proto,
        seg: &'a SegmentDesc,
        line: usize,
    ) -> IResult<SegView<'a>> {
        Ok(match seg {
            SegmentDesc::Key(k) => SegView::Key(k.as_str()),
            // Fallback temps are consumed once by this place operation:
            // take the value instead of cloning it out of the register.
            SegmentDesc::Index(r) => SegView::Index(self.vm_take_place_seg_temp(fi, proto, *r)?),
            SegmentDesc::IndexArg(src) => {
                SegView::Index(self.vm_take_place_operand(fi, proto, src, line)?)
            }
            SegmentDesc::IndexComputed { op, lhs, k, line: inner_line } => {
                let inner_line = *inner_line as usize;
                let lhs_value = match lhs {
                    // Direct local reads in a constant-op binary instruction
                    // report their diagnostics at the enclosing binary line.
                    ArgSource::Local { slot, .. } => {
                        self.reg_get_named(fi, proto, *slot as u32, inner_line)?
                    }
                    _ => self.vm_take_place_operand(fi, proto, lhs, inner_line)?,
                };
                let value = apply_binary(*op, &lhs_value, &proto.constants[*k as usize], inner_line)?;
                SegView::Index(value)
            }
        })
    }

    pub(in crate::interpreter) fn vm_place_seg_views<'a>(
        &mut self,
        fi: usize,
        proto: &Proto,
        desc: &'a PlaceDesc,
        line: usize,
    ) -> IResult<SegViews<'a>> {
        // Empty/one/two-segment places carry only the views
        // they use — no 8-slot stack array is initialized for the
        // dominant `xs.method()`, `s[0] = …`, and `m.k = …` shapes.
        // Three to eight segments keep the reused stack buffer;
        // longer paths heap-allocate. Index registers are read in
        // `SegmentDesc` order in every arm, before any root read or
        // mutation.
        match desc.segments.len() {
            0 => Ok(SegViews::Empty),
            1 => Ok(SegViews::One(self.vm_place_seg_view(fi, proto, &desc.segments[0], line)?)),
            2 => {
                let first = self.vm_place_seg_view(fi, proto, &desc.segments[0], line)?;
                let second = self.vm_place_seg_view(fi, proto, &desc.segments[1], line)?;
                Ok(SegViews::Two(first, second))
            }
            len if len <= 8 => {
                let mut buf: [Option<SegView<'_>>; 8] = std::array::from_fn(|_| None);
                for (i, seg) in desc.segments.iter().enumerate() {
                    buf[i] = Some(self.vm_place_seg_view(fi, proto, seg, line)?);
                }
                Ok(SegViews::Stack { buf, len: desc.segments.len() })
            }
            _ => {
                let mut segments = Vec::with_capacity(desc.segments.len());
                for seg in &desc.segments {
                    segments.push(self.vm_place_seg_view(fi, proto, seg, line)?);
                }
                Ok(SegViews::Heap(segments))
            }
        }
    }

    pub(in crate::interpreter) fn vm_read_place(
        &mut self,
        info: &RootInfo<'_>,
        segments: &SegViews<'_>,
        line: usize,
    ) -> IResult<Value> {
        // Root-kind resolution errors apply, but a valid root is
        // borrowed for the walk instead of cloned first: segmented
        // reads clone only the values the steps produce.
        let root = match info.kind {
            RootKind::Local
            | RootKind::Captured
            | RootKind::Global
            | RootKind::Imported
            | RootKind::BuiltinOnly => info.value.as_ref().ok_or_else(|| {
                err_kind(line, "undefined", format!("undefined variable '{}'", info.name))
            })?,
            RootKind::LocalUninitialized | RootKind::CapturedUninitialized => {
                return Err(uninitialized_error(line, info.name))
            }
            RootKind::Undefined => {
                return Err(err_kind(
                    line,
                    "undefined",
                    format!("undefined variable '{}'", info.name),
                ))
            }
        };
        self.vm_walk_segments_ref(root, segments, line)
    }

    /// Take the mutable root value for a place mutation. The
    /// name/kind/storage identity comes from the caller-resolved
    /// `RootMeta` (borrowed name, no re-derivation or clone); only the
    /// storage extraction itself re-reads the current slot value, so a
    /// value reassigned by intervening user code (e.g. a sort
    /// comparator) is the one mutated, matching fresh resolution.
    /// Local/Global values are still `take()`n
    /// out of their slot so no alias survives into the mutation.
    pub(in crate::interpreter) fn vm_take_mutable_root(
        &mut self,
        fi: usize,
        root: &RootRef,
        meta: RootMeta<'_>,
        line: usize,
    ) -> IResult<MutableRoot> {
        match root {
            RootRef::Local(slot) => {
                let slot = *slot as usize;
                let value = self.vm_frames[fi].registers.get_mut(slot)
                    .and_then(|v| v.take())
                    .ok_or_else(|| uninitialized_error(line, meta.name))?;
                Ok(MutableRoot { value, storage: RootStorage::Local(slot) })
            }
            RootRef::Capture(idx) => {
                let idx = *idx as usize;
                let value = self.vm_frames[fi].captures.get(idx).and_then(|v| v.clone())
                    .ok_or_else(|| uninitialized_error(line, meta.name))?;
                if matches!(value, Value::Module(_)) {
                    Ok(MutableRoot { value, storage: RootStorage::None })
                } else {
                    Err(captured_mutation_error(line, meta.name))
                }
            }
            RootRef::Import { slot, name } => {
                let module_id = self.vm_frames[fi].module_id;
                if let RootStorage::Global(slot) = meta.storage {
                    let value = self.loader.modules[module_id].global_slots[slot].take()
                        .ok_or_else(|| err_kind(line, "undefined", format!("undefined variable '{}'", meta.name)))?;
                    return Ok(MutableRoot { value, storage: RootStorage::Global(slot) });
                }
                if meta.kind == RootKind::Imported {
                    let value = slot
                        .and_then(|s| {
                            self.loader.modules[module_id]
                                .import_get_slot_named(s, name)
                                .cloned()
                        })
                        .or_else(|| self.loader.modules[module_id].import_get(name).cloned());
                    if let Some(value) = value {
                        if matches!(value, Value::Module(_)) {
                            return Ok(MutableRoot { value, storage: RootStorage::None });
                        }
                        return Err(err_kind(line, "immutable", format!("cannot mutate imported binding '{}' (read-only)", meta.name)));
                    }
                }
                Err(err_kind(line, "undefined", format!("undefined variable '{}'", meta.name)))
            }
            RootRef::Name(name) => {
                let module_id = self.vm_frames[fi].module_id;
                if let RootStorage::Global(slot) = meta.storage {
                    let value = self.loader.modules[module_id].global_slots[slot].take()
                        .ok_or_else(|| err_kind(line, "undefined", format!("undefined variable '{}'", meta.name)))?;
                    return Ok(MutableRoot { value, storage: RootStorage::Global(slot) });
                }
                if meta.kind == RootKind::Imported {
                    if let Some(value) = self.loader.modules[module_id].import_get(name).cloned() {
                        if matches!(value, Value::Module(_)) {
                            return Ok(MutableRoot { value, storage: RootStorage::None });
                        }
                        return Err(err_kind(line, "immutable", format!("cannot mutate imported binding '{}' (read-only)", meta.name)));
                    }
                }
                Err(err_kind(line, "undefined", format!("undefined variable '{}'", meta.name)))
            }
        }
    }

    pub(in crate::interpreter) fn vm_put_root(&mut self, fi: usize, storage: &RootStorage, value: Value) {
        match storage {
            RootStorage::Local(slot) => {
                if *slot < self.vm_frames[fi].registers.len() {
                    self.vm_frames[fi].registers[*slot] = Some(value);
                }
            }
            RootStorage::Global(slot) => {
                let module_id = self.vm_frames[fi].module_id;
                if *slot < self.loader.modules[module_id].global_slots.len() {
                    self.loader.modules[module_id].global_slots[*slot] = Some(value);
                }
            }
            RootStorage::None => {}
        }
    }

    pub(in crate::interpreter) fn vm_mutate_root<R>(
        &mut self,
        fi: usize,
        root: &RootRef,
        meta: RootMeta<'_>,
        line: usize,
        op: impl FnOnce(&mut Interpreter, &mut Value) -> IResult<R>,
    ) -> IResult<R> {
        let mut mutable = self.vm_take_mutable_root(fi, root, meta, line)?;
        let result = op(self, &mut mutable.value);
        let value = std::mem::replace(&mut mutable.value, Value::None);
        self.vm_put_root(fi, &mutable.storage, value);
        result
    }

    pub(in crate::interpreter) fn vm_assign_place(&mut self, fi: usize, proto: &Proto, meta: &AssignMeta, line: usize) -> IResult<()> {
        // Resolve RHS and index operands in source order, before
        // any root resolution/take so lowered simple-source errors keep
        // the original evaluation order and lines. Fallback temporary
        // operands are consumed (taken) instead of cloned; direct
        // constant/binding sources resolve exactly once.
        let rhs = self.vm_take_place_operand(fi, proto, &meta.rhs, line)?;
        let segments = self.vm_place_seg_views(fi, proto, &meta.place, line)?;
        // Fast path for local-rooted place updates: take the unique local
        // value, read/write its path without heap-allocated segment lists,
        // and put it back. This preserves copy-on-write and avoids holding
        // extra aliases during mutation.
        if let RootRef::Local(slot) = meta.place.root {
            let slot = slot as usize;
            let mut root = match self.vm_frames[fi].registers.get_mut(slot).and_then(|v| v.take()) {
                Some(v) => v,
                None => {
                    let name = proto.local_names.get(slot).map(|s| s.as_str()).unwrap_or("<local>");
                    return Err(uninitialized_error(line, name));
                }
            };
            let result = (|| -> IResult<()> {
                // Compound updates resolve the segment views once
                // and walk the prior value by reference through pure
                // container steps (no old-value clone); context-needing
                // module/host steps use the owned walk. `old` is scoped
                // to the computed block so no alias survives into the
                // mutation. Plain updates follow the flow below using
                // the same once-resolved views and the owned RHS.
                if let Some(bop) = meta.op {
                    let computed = match walk_place_old_pure(&root, &segments, line)? {
                        Some(old) => apply_binary(bop, old.as_value(), &rhs, line)?,
                        None => {
                            let old = self.vm_walk_segments_ref(&root, &segments, line)?;
                            apply_binary(bop, &old, &rhs, line)?
                        }
                    };
                    if segments.is_empty() {
                        return Err(err_kind(line, "value", "invalid assignment target"));
                    }
                    let last = segments.len() - 1;
                    let mut parent: &mut Value = &mut root;
                    for i in 0..last {
                        parent = descend_mut(parent, segments.get(i).seg_ref(), line)?;
                    }
                    return set_final(parent, segments.get(last).seg_ref(), computed, line);
                }
                if segments.is_empty() {
                    return Err(err_kind(line, "value", "invalid assignment target"));
                }
                let last = segments.len() - 1;
                let mut parent: &mut Value = &mut root;
                for i in 0..last {
                    parent = descend_mut(parent, segments.get(i).seg_ref(), line)?;
                }
                set_final(parent, segments.get(last).seg_ref(), rhs, line)
            })();
            self.vm_frames[fi].registers[slot] = Some(root);
            return result;
        }
        // Fast path for module-global-rooted place updates:
        // `name` resolves to an assigned global slot (one lookup via
        // `vm_global_assigned_slot`; an unassigned/missing/imported/
        // builtin name falls through to the generic path below with
        // its exact errors). Segment views are built first (index
        // registers in order), mirroring the generic path. Pure
        // container compound reads borrow the prior value directly;
        // module/host key steps clone the slot value first, apply, then
        // take the current slot value and mutate it — the same
        // take-after-read flow as `vm_mutate_root`, so a value
        // reassigned by a host getter during the read is the one
        // mutated. Plain updates take the slot directly. Empty segments
        // keep the generic invalid-target errors (after the compound
        // read/apply, before any mutation).
        if let RootRef::Name(global_name) = &meta.place.root {
            if let Some(slot) = self.vm_global_assigned_slot(fi, global_name) {
                let module_id = self.vm_frames[fi].module_id;
                if let Some(bop) = meta.op {
                    let pure = {
                        let base_ref = self.loader.modules[module_id]
                            .global_slots
                            .get(slot)
                            .and_then(|v| v.as_ref())
                            .ok_or_else(|| {
                                err_kind(
                                    line,
                                    "undefined",
                                    format!("undefined variable '{}'", global_name),
                                )
                            })?;
                        match walk_place_old_pure(base_ref, &segments, line)? {
                            Some(old) => Some(apply_binary(bop, old.as_value(), &rhs, line)?),
                            None => None,
                        }
                    };
                    let computed = match pure {
                        Some(computed) => computed,
                        None => {
                            // A module/host key can re-enter the host during
                            // the walk; clone the slot value first and take the
                            // post-walk slot value for mutation, matching the
                            // existing reentrancy semantics.
                            let base = self.loader.modules[module_id]
                                .global_slots
                                .get(slot)
                                .and_then(|v| v.clone())
                                .ok_or_else(|| {
                                    err_kind(
                                        line,
                                        "undefined",
                                        format!("undefined variable '{}'", global_name),
                                    )
                                })?;
                            let old = self.vm_walk_segments_owned(base, &segments, line)?;
                            apply_binary(bop, &old, &rhs, line)?
                        }
                    };
                    if segments.is_empty() {
                        return Err(err_kind(line, "value", "invalid assignment target"));
                    }
                    let mut root = match self.loader.modules[module_id]
                        .global_slots
                        .get_mut(slot)
                        .and_then(|v| v.take())
                    {
                        Some(v) => v,
                        None => {
                            return Err(err_kind(
                                line,
                                "undefined",
                                format!("undefined variable '{}'", global_name),
                            ))
                        }
                    };
                    let result = (|| -> IResult<()> {
                        let last = segments.len() - 1;
                        let mut parent: &mut Value = &mut root;
                        for i in 0..last {
                            parent = descend_mut(parent, segments.get(i).seg_ref(), line)?;
                        }
                        set_final(parent, segments.get(last).seg_ref(), computed, line)
                    })();
                    if slot < self.loader.modules[module_id].global_slots.len() {
                        self.loader.modules[module_id].global_slots[slot] = Some(root);
                    }
                    return result;
                }
                if segments.is_empty() {
                    return Err(err_kind(line, "value", "invalid assignment target"));
                }
                let mut root = match self.loader.modules[module_id]
                    .global_slots
                    .get_mut(slot)
                    .and_then(|v| v.take())
                {
                    Some(v) => v,
                    None => {
                        return Err(err_kind(
                            line,
                            "undefined",
                            format!("undefined variable '{}'", global_name),
                        ))
                    }
                };
                let result = (|| -> IResult<()> {
                    let last = segments.len() - 1;
                    let mut parent: &mut Value = &mut root;
                    for i in 0..last {
                        parent = descend_mut(parent, segments.get(i).seg_ref(), line)?;
                    }
                    set_final(parent, segments.get(last).seg_ref(), rhs, line)
                })();
                if slot < self.loader.modules[module_id].global_slots.len() {
                    self.loader.modules[module_id].global_slots[slot] = Some(root);
                }
                return result;
            }
        }
        // Resolve the root once: `info` serves the compound read,
        // its borrowed name/kind/storage (`meta_root`) serve the
        // mutation, and the cloned root value is dropped before mutating
        // so no alias survives into a `make_*_mut` call. Segment index
        // registers are still read (in order) before the read/mutation.
        let info = self.vm_root_info(fi, proto, &meta.place.root);
        if let Some(bop) = meta.op {
            // `info.kind` already encodes the builtin-only case from
            // the single root resolution above (`is_builtin` is
            // exactly `builtin_static(name).is_some()`), so a second
            // global/imports lookup is unnecessary.
            if info.kind == RootKind::BuiltinOnly {
                return Err(err_kind(line, "undefined", format!("undefined variable '{}'", info.name)));
            }
            let old = self.vm_read_place(&info, &segments, line)?;
            let computed = apply_binary(bop, &old, &rhs, line)?;
            if segments.is_empty() {
                return Err(err_kind(line, "value", "invalid assignment target"));
            }
            let meta_root = info.meta();
            drop(info);
            let last = segments.len() - 1;
            self.vm_mutate_root(fi, &meta.place.root, meta_root, line, |_interp, root_value| {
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
            self.vm_mutate_root(fi, &meta.place.root, meta_root, line, |_interp, root_value| {
                let mut parent: &mut Value = root_value;
                for i in 0..last {
                    parent = descend_mut(parent, segments.get(i).seg_ref(), line)?;
                }
                set_final(parent, segments.get(last).seg_ref(), rhs, line)
            })?;
        }
        Ok(())
    }

    pub(in crate::interpreter) fn vm_bind_destructure(
        &mut self,
        fi: usize,
        proto: &Proto,
        desc: &PatternDesc,
        value: &Value,
        line: usize,
    ) -> IResult<()> {
        match desc {
            PatternDesc::Binding { target } => self.vm_assign_binding(fi, target, value.clone(), line),
            PatternDesc::List(elems) => {
                let Value::List(items) = value else {
                    return Err(err_kind(
                        line,
                        "type",
                        format!("cannot destructure {} (type {}) as a list", value.repr(), value.type_name()),
                    ));
                };
                if items.len() != elems.len() {
                    return Err(err_kind(
                        line,
                        "value",
                        format!(
                            "cannot destructure list of length {} into {} names",
                            items.len(),
                            elems.len()
                        ),
                    ));
                }
                for (sub, item) in elems.iter().zip(items.iter()) {
                    self.vm_bind_destructure(fi, proto, sub, item, line)?;
                }
                Ok(())
            }
            PatternDesc::Invalid
            | PatternDesc::Wildcard
            | PatternDesc::Literal(_)
            | PatternDesc::Variant { .. } => {
                Err(err_kind(line, "value", "invalid destructuring pattern"))
            }
        }
    }

    /// Test desc against the scrutinee register and, only on a full
    /// match, perform its bindings.
    ///
    /// Two passes keep this allocation-free on both paths: the shape
    /// pass (vm_pattern_matches) performs no binding writes and no
    /// heap allocation, so a failed arm -- including one whose deep
    /// subpattern fails after earlier fields would have bound -- leaves
    /// every destination untouched (failure atomicity). Only when the
    /// whole pattern matched does the binding pass (vm_bind_pattern)
    /// walk the tree again writing each binding directly, in the same
    /// depth-first field order of the collected-bindings assignment.
    /// Nothing runs user code between the passes (the
    /// shape pass only reads registers, enum fields, and compares
    /// literals), so the binding pass cannot newly fail on shape; its
    /// only errors are the assignment errors themselves (e.g. an
    /// imported target), raised in order after the same preceding
    /// assignments. Assignments happen before any guard is evaluated by
    /// the caller.
    ///
    /// The shape pass borrows the scrutinee register directly (never
    /// cloning the value). A matching arm then moves the scrutinee out
    /// for the mutating binding pass and restores it unless a binding
    /// wrote that same slot, matching the previous clone-then-bind
    /// semantics without cloning. `unset_line`: `None` preserves
    /// `reg_get`'s line-0 error; `Some(line)` preserves
    /// `reg_get_named`'s direct-local unset error line.
    pub(in crate::interpreter) fn vm_test_pattern_reg(
        &mut self,
        fi: usize,
        proto: &Proto,
        desc: &PatternDesc,
        reg: u32,
        line: usize,
        unset_line: Option<usize>,
    ) -> IResult<bool> {
        let matched = {
            let value = match unset_line {
                Some(unset_line) => self.reg_ref_named(fi, proto, reg, unset_line)?,
                None => self.reg_ref(fi, reg)?,
            };
            self.vm_pattern_matches(fi, proto, desc, value, line)?
        };
        if !matched {
            return Ok(false);
        }
        let value = match unset_line {
            Some(unset_line) => self.reg_take_named(fi, proto, reg, unset_line)?,
            None => self.reg_take(fi, reg)?,
        };
        let result = self.vm_bind_pattern(fi, proto, desc, &value, line);
        self.reg_restore_if_unset(fi, reg, value);
        result?;
        Ok(true)
    }

    /// Shape-only pattern test: no binding writes, no allocation.
    pub(in crate::interpreter) fn vm_pattern_matches(
        &self,
        fi: usize,
        proto: &Proto,
        desc: &PatternDesc,
        value: &Value,
        line: usize,
    ) -> IResult<bool> {
        match desc {
            PatternDesc::Wildcard => Ok(true),
            PatternDesc::Literal(lit) => Ok(lit == value),
            PatternDesc::Invalid | PatternDesc::List(_) => Ok(false),
            PatternDesc::Binding { .. } => Ok(true),
            PatternDesc::Variant {
                head_reg,
                variant,
                fields,
                meta_idx,
                check_idx,
            } => {
                let Value::EnumValue(ev) = value else {
                    return Ok(false);
                };
                let head = self.reg_ref(fi, *head_reg as u32)?;
                let Value::EnumType(decl) = head else {
                    return Err(err_kind(line, "type", "internal error: unresolved enum head"));
                };
                if !Rc::ptr_eq(ev.enum_type(), decl) {
                    return Ok(false);
                }
                let proto_id = self.vm_frames[fi].proto_id;
                if let Some(check) = self.pattern_plan_cache.check(
                    proto_id,
                    *meta_idx as usize,
                    *check_idx as usize,
                    ev.enum_type(),
                ) {
                    if let Some(variant_index) = ev.variant_index() {
                        if variant_index == check.variant_index
                            && check.field_indices.len() == fields.len()
                        {
                            for ((_fname, sub), &field_index) in
                                fields.iter().zip(check.field_indices.iter())
                            {
                                let Some(fv) = ev.declared_field_value(field_index) else {
                                    return Ok(false);
                                };
                                if !self.vm_pattern_matches(fi, proto, sub, fv, line)? {
                                    return Ok(false);
                                }
                            }
                            return Ok(true);
                        }
                    }
                }
                // Name/field_value fallback for Custom/host-built
                // values (including duplicate declared variant slots
                // whose matched name is not the resolved first index),
                // and for any missing/stale plan.
                if ev.variant() != variant.as_str() {
                    return Ok(false);
                }
                for (fname, sub) in fields {
                    let Some(fv) = ev.field_value(fname) else {
                        return Ok(false);
                    };
                    if !self.vm_pattern_matches(fi, proto, sub, fv, line)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    /// Write a pattern's bindings directly to their destinations.
    /// Callers must have established vm_pattern_matches for the same
    /// pattern and value first; the shape re-checks here therefore
    /// cannot fail (no user code runs between the passes), and any
    /// mismatch is an internal error rather than a silent partial
    /// bind. Traversal order matches the collected-binding order.
    pub(in crate::interpreter) fn vm_bind_pattern(
        &mut self,
        fi: usize,
        proto: &Proto,
        desc: &PatternDesc,
        value: &Value,
        line: usize,
    ) -> IResult<()> {
        match desc {
            PatternDesc::Wildcard | PatternDesc::Literal(_) | PatternDesc::Invalid | PatternDesc::List(_) => {
                Ok(())
            }
            PatternDesc::Binding { target } => self.vm_assign_binding(fi, target, value.clone(), line),
            PatternDesc::Variant {
                head_reg,
                variant,
                fields,
                meta_idx,
                check_idx,
            } => {
                let Value::EnumValue(ev) = value else {
                    return Err(err_kind(line, "type", "internal error: pattern binding out of sync with match"));
                };
                let head_matches = {
                    let head = self.reg_ref(fi, *head_reg as u32)?;
                    let Value::EnumType(decl) = head else {
                        return Err(err_kind(line, "type", "internal error: unresolved enum head"));
                    };
                    Rc::ptr_eq(ev.enum_type(), decl)
                };
                if !head_matches {
                    return Err(err_kind(line, "type", "internal error: pattern binding out of sync with match"));
                }
                let proto_id = self.vm_frames[fi].proto_id;
                if let Some(plan) = self.pattern_plan_cache.plan_rc(
                    proto_id,
                    *meta_idx as usize,
                    ev.enum_type(),
                ) {
                    if let Some(check) = plan.check(*check_idx as usize) {
                        if let Some(variant_index) = ev.variant_index() {
                            if variant_index == check.variant_index
                                && check.field_indices.len() == fields.len()
                            {
                                for ((_fname, sub), &field_index) in
                                    fields.iter().zip(check.field_indices.iter())
                                {
                                    let Some(fv) = ev.declared_field_value(field_index) else {
                                        return Err(err_kind(
                                            line,
                                            "type",
                                            "internal error: pattern binding out of sync with match",
                                        ));
                                    };
                                    self.vm_bind_pattern(fi, proto, sub, fv, line)?;
                                }
                                return Ok(());
                            }
                        }
                    }
                }
                // Name/field_value fallback for Custom/host-built
                // values, duplicate declared variant slots, and any
                // missing/stale plan.
                if ev.variant() != variant.as_str() {
                    return Err(err_kind(line, "type", "internal error: pattern binding out of sync with match"));
                }
                for (fname, sub) in fields {
                    let Some(fv) = ev.field_value(fname) else {
                        return Err(err_kind(line, "type", "internal error: pattern binding out of sync with match"));
                    };
                    self.vm_bind_pattern(fi, proto, sub, fv, line)?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::vm::Frame;
    use levitas_core::value::Captures;

    fn test_proto() -> Rc<Proto> {
        let stmts = levitas_syntax::parse_source("function f(a) { return a }\n").expect("parse");
        let (protos, _) =
            crate::interpreter::vm::disasm::compile_for_disassembly(&stmts).expect("compile");
        protos
            .into_iter()
            .find(|p| p.is_function && p.local_count >= 1)
            .expect("function proto")
    }

    fn interp_with_frame(registers: Vec<Option<Value>>) -> Interpreter {
        let mut interp = Interpreter::new();
        interp.vm_frames.push(Frame {
            proto_id: 0,
            module_id: 0,
            ip: 0,
            last_ip: 0,
            registers,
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
        interp
    }

    fn test_frame(registers: usize) -> Frame {
        Frame {
            proto_id: 0,
            module_id: 0,
            ip: 0,
            last_ip: 0,
            registers: vec![None; registers],
            loop_states: Vec::new(),
            captures: Captures::Empty,
            bound_params: Vec::new(),
            try_states: Vec::new(),
            caught_error: None,
            return_reg: None,
            call_line: 0,
            is_external_root: false,
            is_core: false,
        }
    }

    #[test]
    fn fallback_temp_unset_errors_keep_exact_kind_message_line() {
        let proto = test_proto();
        let local_count = proto.local_count as u16;
        let temp = local_count;
        let reg_count = proto.local_count as usize + 2;

        // RHS fallback temp register: unset_reg_error at the instruction line.
        let mut interp = interp_with_frame(vec![None; reg_count]);
        let err = interp
            .vm_take_place_operand(0, &proto, &ArgSource::Reg(temp), 9)
            .expect_err("unset fallback RHS temp must error");
        assert_eq!(err.kind(), "value");
        assert_eq!(err.msg(), "internal error: unset VM register");
        assert_eq!(err.line(), 9);

        // Index fallback temp register: old reg_get error at line 0.
        let mut interp = interp_with_frame(vec![None; reg_count]);
        let err = interp
            .vm_take_place_seg_temp(0, &proto, temp)
            .expect_err("unset fallback index temp must error");
        assert_eq!(err.kind(), "value");
        assert_eq!(err.msg(), "internal error: read of unset VM register");
        assert_eq!(err.line(), 0);

        // A source Local still reports the regular uninitialized-local error
        // at the operand line, not the fallback temp error.
        let mut interp = interp_with_frame(vec![None; reg_count]);
        let err = interp
            .vm_take_place_operand(0, &proto, &ArgSource::Local { slot: 0, line: 4 }, 9)
            .expect_err("unset local operand must error");
        assert_eq!(err.kind(), "undefined");
        assert_eq!(
            err.msg(),
            format!("local variable '{}' is used before assignment", proto.local_names[0])
        );
        assert_eq!(err.line(), 4);

        // Taking a set fallback temp consumes it into the result.
        let mut interp = interp_with_frame(vec![Some(Value::int(3)); reg_count]);
        assert_eq!(
            interp.vm_take_place_operand(0, &proto, &ArgSource::Reg(temp), 9).expect("set temp"),
            Value::int(3)
        );
        assert!(interp.vm_frames[0].registers[temp as usize].is_none());
    }

    #[test]
    fn fallback_place_temporaries_are_taken_not_cloned() {
        let proto = test_proto();
        let local_count = proto.local_count as usize;
        assert!(local_count >= 2, "function proto needs self + param locals");
        let target_slot = 1usize;
        let rhs_slot = local_count;
        let idx_slot = local_count + 1;
        let mut registers = vec![None; local_count + 2];
        registers[target_slot] = Some(Value::list(vec![Value::int(0)]));
        let rhs_rc = match Value::list(vec![Value::int(42)]) {
            Value::List(rc) => rc,
            _ => unreachable!(),
        };
        registers[rhs_slot] = Some(Value::List(rhs_rc.clone()));
        registers[idx_slot] = Some(Value::int(0));
        // External probe + the RHS temp register hold two strong refs.
        assert_eq!(Rc::strong_count(&rhs_rc), 2);

        let mut interp = interp_with_frame(registers);
        let meta = AssignMeta {
            rhs: ArgSource::Reg(rhs_slot as u16),
            place: PlaceDesc {
                root: RootRef::Local(target_slot as u16),
                segments: vec![SegmentDesc::Index(idx_slot as u16)],
            },
            op: None,
        };
        interp
            .vm_assign_place(0, &proto, &meta, 1)
            .expect("fallback place assignment");

        // Both fallback temporaries were consumed, not cloned: the stale
        // register slots are empty and no third RHS Rc clone survives.
        assert!(interp.vm_frames[0].registers[rhs_slot].is_none());
        assert!(interp.vm_frames[0].registers[idx_slot].is_none());
        assert_eq!(Rc::strong_count(&rhs_rc), 2);
        let target = interp.vm_frames[0].registers[target_slot]
            .as_ref()
            .expect("target local");
        let Value::List(items) = target else { unreachable!() };
        let Some(Value::List(stored)) = items.first() else { unreachable!() };
        assert!(Rc::ptr_eq(stored, &rhs_rc));
    }

    #[test]
    fn pattern_scrutinee_unset_register_reports_exact_kind_line_and_message() {
        let stmts = levitas_syntax::parse_source(
            "function f(x) { return match x { _ => 1 } }\n",
        )
        .expect("parse");
        let (protos, _) =
            crate::interpreter::vm::disasm::compile_for_disassembly(&stmts).expect("compile");
        let proto = protos
            .iter()
            .find(|p| p.is_function)
            .expect("function proto");
        let desc = proto.patterns.first().expect("pattern");
        let local_slot = 0u32;
        let mut interp = Interpreter::new();
        interp
            .vm_frames
            .push(test_frame(proto.local_count.max(1) as usize));

        // OP_TEST_PATTERN_JUMP style: a direct-local scrutinee read uses
        // reg_ref_named, producing the standard uninitialized-local
        // kind/message at the caller's read line.
        let err = interp
            .vm_test_pattern_reg(0, proto, desc, local_slot, 4, Some(7))
            .expect_err("unset direct-local scrutinee");
        assert_eq!(err.kind(), "undefined");
        assert_eq!(
            err.msg(),
            format!(
                "local variable '{}' is used before assignment",
                proto.local_names[local_slot as usize]
            )
        );
        assert_eq!(err.line(), 7);

        // OP_TEST_PATTERN style (reg_ref): line-0 internal unset-register
        // diagnostic, including an out-of-range register slot.
        let absent_slot = proto.local_count as u32 + 1;
        let err = interp
            .vm_test_pattern_reg(0, proto, desc, absent_slot, 4, None)
            .expect_err("unset internal scrutinee");
        assert_eq!(err.kind(), "value");
        assert_eq!(err.msg(), "internal error: read of unset VM register");
        assert_eq!(err.line(), 0);

        // The take-side helpers used by the binding pass keep the same
        // diagnostics as their borrowed counterparts.
        let err = interp.reg_take(0, absent_slot).expect_err("unset take");
        assert_eq!(err.kind(), "value");
        assert_eq!(err.msg(), "internal error: read of unset VM register");
        assert_eq!(err.line(), 0);
        let err = interp
            .reg_take_named(0, proto, local_slot, 11)
            .expect_err("unset named take");
        assert_eq!(err.kind(), "undefined");
        assert_eq!(
            err.msg(),
            format!(
                "local variable '{}' is used before assignment",
                proto.local_names[local_slot as usize]
            )
        );
        assert_eq!(err.line(), 11);
    }
}
