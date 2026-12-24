//! Shared place/segment views used by the core VM's place read/mutation paths.

use super::*;

#[derive(Clone, Copy)]
pub(in crate::interpreter) enum RootStorage {
    Local(usize),
    Global(usize),
    None,
}

pub(in crate::interpreter) struct MutableRoot {
    pub(in crate::interpreter) value: Value,
    pub(in crate::interpreter) storage: RootStorage,
}

/// One resolved place segment: key segments borrow the compiled
/// name from `CoreProto::names`; index segments hold the already-read
/// `Value`. Building these views allocates no key String.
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

/// Resolved place segments for one access: the dominant empty/one/two-segment
/// shapes carry only the views they use; three to eight segments live in a
/// stack array; longer paths fall back to a heap Vec.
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

impl Interpreter {
    /// One step of a place read from an already-resolved base value:
    /// index segments use `index_value`, key segments use module-export
    /// lookup on modules and `get_attribute_ctx` elsewhere.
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

    /// Walk resolved segments starting from a borrowed base: the base itself
    /// is cloned only for an empty segment list; otherwise each step produces
    /// the owned next value directly.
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
}
