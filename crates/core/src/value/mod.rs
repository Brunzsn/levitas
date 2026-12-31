use crate::channel::ChannelInner;
use crate::host::{HostError, HostValue, NativeFnVal};
use crate::number::{numbers_eq, write_number, Number};
#[cfg(test)]
use crate::number::numbers_cmp;
use std::cell::{Cell as StdCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::fmt;
use std::ops::{Deref, Index};
use std::rc::{Rc, Weak};
use std::sync::Arc;


mod aggregate;
mod captures;
mod equality;
mod handles;
mod map;
mod repr;
mod string;

pub use aggregate::*;
pub use captures::*;
pub use handles::*;
pub use map::*;
pub use repr::*;
pub use string::*;


/// Runtime nominal descriptor exported for a plugin-declared host type.
/// Runtime type tests match host values by defining module and type name,
/// never by a tail-only name comparison.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HostTypeVal {
    pub module: String,
    pub name: String,
}

impl HostTypeVal {
    pub fn new(module: impl Into<String>, name: impl Into<String>) -> Self {
        Self { module: module.into(), name: name.into() }
    }
}

#[derive(Debug, Clone)]
pub enum Value {
    None,
    Bool(bool),
    Number(Number),
    Str(Rc<StrVal>),
    Bytes(Rc<Vec<u8>>),
    List(Rc<Vec<Value>>),
    /// Insertion-ordered map: pairs stay in first-insertion order, and that
    /// order is what `keys()`/`values()`/`items()` and iteration expose.
    /// (Replacing an existing key keeps its original position.)
    Map(Rc<MapVal>),
    VmFunction(Rc<VmFunctionVal>),
    NativeFunction(Rc<NativeFnVal>),
    Host(Rc<HostValue>),
    Builtin(String),
    /// Interned builtin reference used by compiled code (SPEC §13.4); compares
    /// equal to the corresponding owned `Builtin` name.
    BuiltinRef(&'static str),
    EnumType(Rc<EnumTypeVal>),
    EnumValue(Rc<EnumVal>),
    Module(Rc<ModuleVal>),
    RecordType(Rc<RecordTypeVal>),
    HostType(Rc<HostTypeVal>),
    Record(Rc<RecordVal>),
    Error(Rc<ErrorVal>),
    /// std.cell shared box (SPEC 10.5): copies share the same cell.
    Cell(Rc<CellVal>),
    /// Cooperative task shared handle (SPEC 6.7): copies share the same task.
    Task(Rc<TaskVal>),
    /// Channel shared handle (SPEC 10.7): copies share the same channel.
    Channel(Rc<ChannelVal>),
}

/// Borrowed classification behind Value::type_name and type_name_value:
/// one match is the single source of the exact label strings, so the
/// borrowed view and the materialized type() result cannot diverge.
enum TypeName<'a> {
    /// One of the sixteen fixed labels (none, bool, int, float, string,
    /// bytes, list, map, function, host, cell, task, channel, module,
    /// error, type); eligible for the intern cache below.
    Static(&'static str),
    /// A record/enum declaration name borrowed from the descriptor Rc
    /// held by the value; unbounded, never interned.
    Dynamic(&'a str),
}

thread_local! {
    // Interned Value::Str payloads for the fixed static type labels.
    // Bounded by construction: interned_static_type_name is called
    // only with TypeName::Static payloads (the sixteen literals in
    // type_name_parts), so dynamic record/enum names are never
    // inserted and the map holds at most sixteen entries per thread.
    // Thread-local because the cached Rc<StrVal> payloads are not
    // Send and Value itself is Rc-based (not Send/Sync): a cached
    // clone is only ever produced and consumed on the thread that
    // built it, each thread lazily builds (and at thread exit drops)
    // its own copies, and thread_local! gives that lazy per-thread
    // initialization with no unsafe and no Sync bound.
    static STATIC_TYPE_NAME_STRINGS: RefCell<[Option<Rc<StrVal>>; 16]> =
        RefCell::new([None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None]);
}

thread_local! {
    // Bounded per-thread cache of single-character string payloads
    // for ASCII scalars:
    // one lazily built Rc<StrVal> per ASCII byte value 0x00..=0x7F
    // (each a 1-byte inline StrVal built once via
    // StrVal::from_borrowed), so at most 128 payloads are ever
    // retained per thread and the cache never grows beyond that no
    // matter how many distinct strings a thread processes --
    // retained memory is therefore bounded by construction, with
    // no eviction policy needed. Thread-local for the same reason
    // as STATIC_TYPE_NAME_STRINGS above: the cached Rc<StrVal>
    // payloads are not Send, Value itself is Rc-based, each thread
    // lazily builds (and at thread exit drops) its own copies, and
    // thread_local! gives that per-thread initialization with no
    // unsafe and no Sync bound. Non-ASCII scalars are never
    // inserted, so they cannot grow this cache.
    static ASCII_CHAR_STRINGS: RefCell<[Option<Rc<StrVal>>; 128]> =
        RefCell::new(std::array::from_fn(|_| None));
}

/// The interned Value::Str for a static type label: the first call for
/// a label builds its Rc<StrVal> payload, later calls clone that Rc
/// (a refcount bump, no allocation).
fn interned_static_type_name(label: &'static str) -> Value {
    let index = match label {
        "none" => 0,
        "bool" => 1,
        "int" => 2,
        "float" => 3,
        "string" => 4,
        "bytes" => 5,
        "list" => 6,
        "map" => 7,
        "function" => 8,
        "host" => 9,
        "cell" => 10,
        "task" => 11,
        "channel" => 12,
        "module" => 13,
        "error" => 14,
        "type" => 15,
        _ => unreachable!("static type label must be one of the fixed labels"),
    };
    let payload = STATIC_TYPE_NAME_STRINGS.with(|cache| {
        let mut cache = cache.borrow_mut();
        match &cache[index] {
            Some(payload) => payload.clone(),
            None => {
                let payload = Rc::new(StrVal::from_borrowed(label));
                cache[index] = Some(payload.clone());
                payload
            }
        }
    });
    Value::Str(payload)
}

const ERROR_KIND_CACHE_LIMIT: usize = 64;
const ERROR_KIND_MAX_LEN: usize = 64;

thread_local! {
    // Bounded per-thread cache of error-kind text. Error kinds are a
    // small repeated vocabulary on hot throw/catch paths; caching their
    // Rc<StrVal> removes a String allocation per raised error and a
    // fresh Rc per `.kind` attribute read. Capped so arbitrary dynamic
    // host kinds cannot grow it without bound; entries past the limit
    // fall back to owned text.
    static ERROR_KIND_TEXTS: RefCell<HashMap<String, Rc<StrVal>>> =
        RefCell::new(HashMap::new());
}

/// Shared text for an error kind: returns a cached `Rc<StrVal>` for small
/// repeated kinds, or owned text when the cache is full or the kind is
/// unusually long.
pub fn error_kind_text(kind: &str) -> ErrorText {
    ERROR_KIND_TEXTS.with(|cache| {
        let hit = cache.borrow().get(kind).cloned();
        if let Some(text) = hit {
            return ErrorText::Shared(text);
        }
        let cache_len = cache.borrow().len();
        if cache_len >= ERROR_KIND_CACHE_LIMIT || kind.len() > ERROR_KIND_MAX_LEN {
            return ErrorText::Owned(kind.to_owned());
        }
        let text = Rc::new(StrVal::from_borrowed(kind));
        cache.borrow_mut().insert(kind.to_owned(), text.clone());
        ErrorText::Shared(text)
    })
}

/// Upper bound on the spare slots a COW clone carries.
///
/// The bound caps the retained-capacity waste a clone can leave
/// behind (capacity above length is otherwise unobservable: no
/// language operation exposes it, only allocation/retained-byte
/// accounting does). 64 slots retain at most 64 spare elements --
/// 1,536 bytes for a list (24-byte `Value` elements), 3,072 bytes
/// for a map (48-byte pairs), 64 bytes for bytes -- per cloned
/// container, while still covering the append bursts that follow a
/// typical shared mutation of a small-to-medium container.
const COW_SPARE_CAP: usize = 64;

/// Spare slots allocated beyond `len` when a shared container is
/// cloned for mutation: `clamp(len / 2, 1, COW_SPARE_CAP)` for
/// non-empty containers, and 0 for an empty one. The `len / 2`
/// growth amortizes a burst of appends on the copy (the first
/// appends after the clone need no realloc, and Vec's own doubling
/// takes over afterwards); the minimum of 1 guarantees a single
/// append/insert after cloning a 1-element container does not
/// immediately reallocate. An empty shared clone stays exact: it
/// allocates no buffer at all, and the following push grows from
/// empty by Vec's normal amortized policy -- reserving one slot
/// there would trade the push allocation for an equal clone
/// allocation and churn retained capacity on every empty clone.
fn cow_spare_capacity(len: usize) -> usize {
    if len == 0 {
        0
    } else {
        (len / 2).clamp(1, COW_SPARE_CAP)
    }
}

/// Custom `Rc::make_mut` for the growable containers: a
/// uniquely owned `Rc` (no other strong or weak pointers, exactly
/// `Rc::get_mut`'s condition) is returned untouched; otherwise the
/// elements are cloned into a fresh `Vec` with `spare` extra slots,
/// the `Rc` is repointed at it, and the fresh allocation (strong
/// count 1, no weaks) is returned. The source buffer is cloned
/// fully before the `Rc` is replaced, so existing aliases keep
/// observing the untouched original -- identical COW isolation to
/// `Rc::make_mut`, whose `Clone`-based copy cannot reserve the
/// spare capacity.
fn cow_make_mut<T: Clone>(rc: &mut Rc<Vec<T>>, spare: usize) -> &mut Vec<T> {
    // `strong_count == 1 && weak_count == 0` is exactly the condition
    // under which `Rc::get_mut` returns `Some` (it fails when any
    // other strong OR weak pointer exists); testing the counts first
    // keeps the clone branch free of the `get_mut` borrow.
    if Rc::strong_count(rc) == 1 && Rc::weak_count(rc) == 0 {
        return Rc::get_mut(rc).expect("strong=1 and weak=0 means uniquely owned");
    }
    let capacity = rc
        .len()
        .checked_add(spare)
        .expect("capacity overflow");
    let mut cloned = Vec::with_capacity(capacity);
    cloned.extend_from_slice(rc);
    *rc = Rc::new(cloned);
    Rc::get_mut(rc).expect("a freshly allocated Rc is uniquely owned")
}


/// COW-unique access to a map payload with the same spare-capacity
/// clone policy as cow_make_mut, except the result is the
/// MapVal itself: a shared payload is cloned into a fresh MapVal
/// (pairs cloned with len+spare capacity, side-index dropped -- the
/// clone rebuilds lazily), while a uniquely owned payload is
/// returned with its side-index state intact. Callers that hand the
/// pairs out as a raw mutable Vec must invalidate the index
/// themselves (make_map_mut_reserve does); maintained mutators keep
/// or update it via MapVal methods.
fn cow_make_map_unique(rc: &mut Rc<MapVal>, spare: usize) -> &mut MapVal {
    if Rc::strong_count(rc) == 1 && Rc::weak_count(rc) == 0 {
        return Rc::get_mut(rc).expect("strong=1 and weak=0 means uniquely owned");
    }
    let capacity = rc
        .pairs
        .len()
        .checked_add(spare)
        .expect("capacity overflow");
    let mut cloned = Vec::with_capacity(capacity);
    cloned.extend_from_slice(&rc.pairs);
    *rc = Rc::new(MapVal {
        pairs: cloned,
        index: RefCell::new(None),
    });
    Rc::get_mut(rc).expect("a freshly allocated Rc is uniquely owned")
}

fn map_value_key_hash(map: &MapVal, key: &Value) -> Option<u64> {
    if map.pairs.len() > MAP_INDEX_THRESHOLD {
        value_equality_hash(key)
    } else {
        None
    }
}

fn map_str_key_hash(map: &MapVal, key: &str) -> Option<u64> {
    if map.pairs.len() > MAP_INDEX_THRESHOLD {
        Some(str_equality_hash(key))
    } else {
        None
    }
}

fn cow_insert_at(
    rc: &mut Rc<MapVal>,
    pos: Option<usize>,
    hash: Option<u64>,
    make_key: impl FnOnce() -> Value,
    value: Value,
) {
    let spare = cow_spare_capacity(rc.pairs.len()).max(1);
    cow_make_map_unique(rc, spare).insert_at(pos, hash, make_key, value);
}

impl Value {
    #[inline]
    pub fn int(n: i64) -> Value { Value::Number(Number::Int(n)) }
    #[inline]
    pub fn float(n: f64) -> Value { Value::Number(Number::Float(n)) }
    /// String value from a borrowed slice: short slices (<= 16 bytes,
    /// the common case) cost exactly one allocation (the `Rc<StrVal>`
    /// box with its bytes inline); longer slices cost two (a heap
    /// `String` copy plus the box) -- the measured trade-off for
    /// carrying cached `is_ascii`/char-count metadata in the payload.
    /// `is_ascii` is computed once here so later indexing/length are O(1).
    pub fn str(s: &str) -> Value { Value::Str(Rc::new(StrVal::from_borrowed(s))) }
    /// String value from an already-owned `String`: a non-empty caller's
    /// buffer (already built, e.g. `format!`/`to_lowercase`) plus the
    /// `Rc<StrVal>` box -- two allocations in total when the buffer is
    /// built in the measured window, with no extra copy for long
    /// strings (the buffer moves into the payload) and no shrink
    /// realloc. Short buffers are copied inline into the box and then
    /// freed; an empty `String` allocates no buffer, so only the box is
    /// allocated.
    pub fn str_owned(s: String) -> Value { Value::Str(Rc::new(StrVal::from_owned(s))) }
    /// Single-character string value for `ch`. ASCII chars (0x00..=0x7F)
    /// return a clone of the
    /// bounded thread-local cached Rc<StrVal> for that byte (built
    /// once per thread on first use via the inline
    /// StrVal::from_borrowed path), so repeated indexing/iteration
    /// over the same ASCII characters allocates nothing per
    /// character. Non-ASCII scalars are not cached (they cannot
    /// grow the bounded cache) and fall back to a fresh Value::str,
    /// exactly one (inline, <= 4-byte) Rc<StrVal> box per char as
    /// `Value::str` would. Either way the result is an ordinary
    /// immutable `Value::Str` holding exactly the one scalar `ch`,
    /// so equality, hashing, repr and transfer snapshots (all
    /// content-based) are unchanged.
    pub fn char_str(ch: char) -> Value {
        if ch.is_ascii() {
            // `is_ascii` guarantees the code point is 0x00..=0x7F, so
            // the cast is a valid index into the 128-entry cache.
            let payload = ASCII_CHAR_STRINGS.with(|cache| {
                let mut cache = cache.borrow_mut();
                let slot = &mut cache[ch as usize];
                if slot.is_none() {
                    // Building the entry allocates the one inline
                    // Rc<StrVal> box while the cache is borrowed;
                    // allocation cannot re-enter this cache, so the
                    // borrow stays sound.
                    let mut buf = [0u8; 4];
                    *slot = Some(Rc::new(StrVal::from_borrowed(ch.encode_utf8(&mut buf))));
                }
                slot.as_ref().expect("ASCII char cache slot just filled").clone()
            });
            Value::Str(payload)
        } else {
            let mut buf = [0u8; 4];
            Value::str(ch.encode_utf8(&mut buf))
        }
    }
    pub fn bytes(data: Vec<u8>) -> Value { Value::Bytes(Rc::new(data)) }
    pub fn error(kind: impl Into<String>, message: impl Into<String>) -> Value {
        Value::Error(Rc::new(ErrorVal::new(kind, message)))
    }
    pub fn cell(initial: Value) -> Value { Value::Cell(Rc::new(CellVal::new(initial))) }
    /// New task shared handle with the given opaque runtime id (SPEC 6.7).
    /// Identity is the allocation, not `id`.
    pub fn task(id: u64) -> Value { Value::Task(Rc::new(TaskVal::new(id))) }
    /// New channel shared handle with the given opaque runtime id (SPEC 10.7).
    /// Identity is the shared-core allocation, not `id`.
    pub fn channel(id: u64) -> Value { Value::Channel(Rc::new(ChannelVal::new(id))) }
    /// New channel value with an exact capacity (0 = rendezvous) and a
    /// fresh shared identity (SPEC 10.7).
    pub fn channel_with_capacity(id: u64, capacity: usize) -> Value { Value::Channel(Rc::new(ChannelVal::new_with_capacity(id, capacity))) }
    /// Channel handle to an existing shared channel core (SPEC 10.7
    /// transfer materialization): the result compares equal to every other
    /// handle wrapping the same `Arc<ChannelShared>`, even though each
    /// materialization gets its own local `Rc` wrapper.
    pub fn channel_with_shared(shared: Arc<ChannelShared>) -> Value {
        Value::Channel(Rc::new(ChannelVal::from_shared(shared)))
    }
    /// Strong shared-handle reference to this value's channel core, for
    /// transfer snapshots and the channel runtime/graph collector.
    /// `None` unless this value is a channel.
    pub fn as_channel_shared(&self) -> Option<Arc<ChannelShared>> {
        match self {
            Value::Channel(ch) => Some(ch.shared_handle()),
            _ => None,
        }
    }
    pub fn list(items: Vec<Value>) -> Value { Value::List(Rc::new(items)) }
    /// Checked map construction (SPEC 4.8/10.6): rejects keys that are or
    /// contain NaN and folds duplicate equal keys (first position, last value;
    /// the first key object is retained, exactly as `map_insert` leaves it).
    /// Checked map constructor; never panics.
    ///
    /// Small inputs, and inputs with any non-indexable key (see
    /// `value_equality_hash`: host values, duplicate-key inner maps, ...),
    /// use the linear fold (`map_checked_linear`). Large all-indexable
    /// inputs use one temporary hash index (`map_fold_indexed`), making
    /// construction expected-linear while producing identical pair lists.
    ///
    /// Every path folds in place on the owned input Vec: no second
    /// pair-buffer Vec is allocated on any path (linear, indexed, or
    /// indexed-to-linear fallback), so construction costs the caller's
    /// buffer plus, for large inputs, the indexed fold's temporary hash
    /// index, plus the `Rc` box. The input buffer's capacity is retained
    /// after duplicate compaction (no `shrink_to_fit` realloc); see
    /// `map_checked_linear`.
    pub fn map(pairs: Vec<(Value, Value)>) -> Result<Value, HostError> {
        if pairs.len() <= MAP_CONSTRUCTION_LINEAR_THRESHOLD {
            return map_checked_linear(pairs);
        }
        // NaN validation first, in input order: the first bad key wins,
        // with the same kind and message as the linear fold. (This is the
        // only error construction can return and it carries no position,
        // so validating up front cannot change the observable error.)
        // The indexed fold is only entered for NaN-free keys; the linear
        // fallback re-checks standalone.
        for (key, _) in &pairs {
            if contains_nan(key) {
                return Err(HostError::value(NAN_MAP_KEY_MESSAGE));
            }
        }
        match map_fold_indexed(pairs) {
            Ok(built) => Ok(Value::Map(Rc::new(MapVal::new(built)))),
            Err(pairs) => map_checked_linear(pairs),
        }
    }

    fn type_name_parts(&self) -> TypeName<'_> {
        match self {
            Value::None => TypeName::Static("none"),
            Value::Bool(_) => TypeName::Static("bool"),
            Value::Number(Number::Int(_)) => TypeName::Static("int"),
            Value::Number(Number::Float(_)) => TypeName::Static("float"),
            Value::Str(_) => TypeName::Static("string"),
            Value::Bytes(_) => TypeName::Static("bytes"),
            Value::List(_) => TypeName::Static("list"),
            Value::Map(_) => TypeName::Static("map"),
            Value::VmFunction(_) | Value::NativeFunction(_) | Value::Builtin(_) | Value::BuiltinRef(_) => TypeName::Static("function"),
            Value::Host(_) => TypeName::Static("host"),
            Value::Cell(_) => TypeName::Static("cell"),
            Value::Task(_) => TypeName::Static("task"),
            Value::Channel(_) => TypeName::Static("channel"),
            Value::Module(_) => TypeName::Static("module"),
            Value::Error(_) => TypeName::Static("error"),
            Value::EnumType(_) | Value::RecordType(_) | Value::HostType(_) => {
                TypeName::Static("type")
            }
            Value::EnumValue(v) => TypeName::Dynamic(v.enum_type().name()),
            Value::Record(rec) => TypeName::Dynamic(rec.typ.name()),
        }
    }

    /// Borrowed type name: static labels are &'static str;
    /// enum/record names borrow the name from the declaration Rc held by
    /// self, so no allocation is made. Callers that format immediately can
    /// use the &str directly; callers that store the name must copy it
    /// (to_owned()).
    pub fn type_name(&self) -> &str {
        match self.type_name_parts() {
            TypeName::Static(label) => label,
            TypeName::Dynamic(name) => name,
        }
    }

    /// The type() builtin result for this value: static labels return a
    /// clone of the interned Value::Str; dynamic enum/record names return a
    /// per-declaration cached Value::Str. Both paths are allocation-free
    /// after their one-time per-label/per-declaration warm-up.
    pub fn type_name_value(&self) -> Value {
        match self.type_name_parts() {
            TypeName::Static(label) => interned_static_type_name(label),
            TypeName::Dynamic(_) => match self {
                Value::Record(rec) => rec.typ.type_name_value(),
                Value::EnumValue(ev) => ev.enum_type().type_name_value(),
                _ => unreachable!("dynamic type names come from records/enums"),
            },
        }
    }

    /// Declaration-order index of a record field, if this is a record declaring it.
    pub fn record_field_position(&self, name: &str) -> Option<usize> {
        match self {
            Value::Record(rec) => rec.typ.field_position(name),
            _ => None,
        }
    }

    pub fn make_record_mut(&mut self) -> Result<&mut RecordVal, String> {
        match self {
            Value::Record(rc) => Ok(Rc::make_mut(rc)),
            other => Err(format!("expected record, got {}", other.type_name())),
        }
    }

    /// Deep NaN scan for map-key validation (SPEC 4.8): delegates to
    /// the free contains_nan below, which covers records as well.
    pub fn contains_nan(&self) -> bool { contains_nan(self) }
    /// Only `false` and `none` are falsy (Lua-like); `0`, `""`, `[]` are truthy.
    pub fn truthy(&self) -> bool {
        !matches!(self, Value::None | Value::Bool(false))
    }

    pub fn list_items(&self) -> Result<&Vec<Value>, String> {
        match self { Value::List(v) => Ok(v), other => Err(format!("expected list, got {}", other.type_name())) }
    }
    pub fn map_pairs(&self) -> Result<&Vec<(Value, Value)>, String> {
        match self { Value::Map(v) => Ok(&v.pairs), other => Err(format!("expected map, got {}", other.type_name())) }
    }
    pub fn bytes_items(&self) -> Result<&Vec<u8>, String> {
        match self { Value::Bytes(v) => Ok(v), other => Err(format!("expected bytes, got {}", other.type_name())) }
    }

    /// Copy-on-write access to a list: when the `Rc` is shared the
    /// vector is cloned into a buffer with spare capacity (see
    /// `cow_spare_capacity`) instead of `Vec::clone`'s exact-length
    /// capacity, so the append/insert that typically follows the clone
    /// does not immediately reallocate and copy the whole vector a
    /// second time. When the `Rc` is uniquely owned the existing
    /// buffer is returned as-is with its retained capacity.
    #[inline]
    pub fn make_list_mut(&mut self) -> Result<&mut Vec<Value>, String> {
        self.make_list_mut_reserve(0)
    }
    /// Copy-on-write list access guaranteeing at least `extra` spare
    /// slots after a shared clone: the clone capacity is
    /// `len + max(cow_spare_capacity(len), extra)`, so growth callers
    /// (append/insert `extra = 1`, extend `extra = source.len()`) never
    /// reallocate on the immediately following growth. A uniquely owned
    /// list is returned untouched, as in `make_list_mut`.
    #[inline]
    pub fn make_list_mut_reserve(&mut self, extra: usize) -> Result<&mut Vec<Value>, String> {
        match self {
            Value::List(rc) => Ok(cow_make_mut(rc, cow_spare_capacity(rc.len()).max(extra))),
            other => Err(format!("expected list, got {}", other.type_name())),
        }
    }
    /// Copy-on-write access to bytes: spare-capacity clone iff
    /// shared, untouched buffer iff unique; see `make_list_mut`.
    pub fn make_bytes_mut(&mut self) -> Result<&mut Vec<u8>, String> {
        self.make_bytes_mut_reserve(0)
    }
    /// Copy-on-write bytes access guaranteeing at least `extra` spare
    /// slots after a shared clone; see `make_list_mut_reserve`.
    pub fn make_bytes_mut_reserve(&mut self, extra: usize) -> Result<&mut Vec<u8>, String> {
        match self {
            Value::Bytes(rc) => Ok(cow_make_mut(rc, cow_spare_capacity(rc.len()).max(extra))),
            other => Err(format!("expected bytes, got {}", other.type_name())),
        }
    }
    /// Copy-on-write access to a map: spare-capacity clone iff
    /// shared, untouched buffer iff unique; see `make_list_mut`. The
    /// spare slot makes the common insert-a-new-key-after-COW pattern
    /// realloc-free; replacing an existing key needs none of it.
    pub fn make_map_mut(&mut self) -> Result<&mut Vec<(Value, Value)>, String> {
        self.make_map_mut_reserve(0)
    }
    /// Copy-on-write map access guaranteeing at least `extra` spare
    /// slots after a shared clone; see `make_list_mut_reserve`.
    pub fn make_map_mut_reserve(&mut self, extra: usize) -> Result<&mut Vec<(Value, Value)>, String> {
        match self {
            Value::Map(rc) => {
                let map = cow_make_map_unique(rc, cow_spare_capacity(rc.pairs.len()).max(extra));
                // Raw-Vec escape hatch: the caller may push,
                // remove, clear or assign through this slice with no
                // index bookkeeping, so any side-index is discarded
                // up front and rebuilt lazily by the next indexed
                // search. A shared original keeps its index (the
                // clone starts with none).
                map.invalidate_index();
                Ok(&mut map.pairs)
            }
            other => Err(format!("expected map, got {}", other.type_name())),
        }
    }


    fn map_position_matching(
        &self,
        hash: impl FnOnce(&MapVal) -> Option<u64>,
        build: bool,
        matches: impl FnMut(&Value) -> bool,
    ) -> Option<usize> {
        let Value::Map(rc) = self else { return None };
        let hash = hash(rc);
        rc.position_with_build(hash, build, matches)
    }

    fn map_rc_mut(&mut self) -> Result<&mut Rc<MapVal>, String> {
        match self {
            Value::Map(rc) => Ok(rc),
            other => Err(format!("expected map, got {}", other.type_name())),
        }
    }

    /// First-entry map lookup: the indexed analogue of the free map_get
    /// over map_pairs -- returns the first entry whose key equals `key`
    /// (existing key on the left of ==), expected O(1) for a large
    /// indexable map, and the identical linear scan for small maps,
    /// non-indexable search keys, and maps containing a non-indexable
    /// key. None for a non-map value, as with record_field_position.
    pub fn map_get(&self, key: &Value) -> Option<&Value> {
        let pos = self.map_position_matching(
            |rc| map_value_key_hash(rc, key),
            true,
            |existing| existing == key,
        )?;
        match self {
            Value::Map(rc) => Some(&rc.pairs[pos].1),
            _ => None,
        }
    }

    /// First-entry map position: see map_get. Used by place descent
    /// (descend_mut) to resolve a segment before COW, so the position is
    /// the indexed one and stays valid across the clone.
    pub fn map_position(&self, key: &Value) -> Option<usize> {
        self.map_position_matching(
            |rc| map_value_key_hash(rc, key),
            true,
            |existing| existing == key,
        )
    }

    /// Position search preceding a COW mutation (place descent in the
    /// executor): uses an already-built Ready index if one is present,
    /// otherwise the linear scan -- it never builds an index, because
    /// the make_map_mut that follows discards the index anyway (building
    /// would allocate only to throw away). The result is identical to
    /// map_position; only the index side effect (and its allocation)
    /// differs.
    pub fn map_position_for_mutation(&self, key: &Value) -> Option<usize> {
        self.map_position_matching(
            |rc| map_value_key_hash(rc, key),
            false,
            |existing| existing == key,
        )
    }

    /// Borrowed-string-key variant of map_position_for_mutation.
    pub fn map_position_str_for_mutation(&self, key: &str) -> Option<usize> {
        self.map_position_matching(
            |rc| map_str_key_hash(rc, key),
            false,
            |existing| matches!(existing, Value::Str(s) if s.eq_str(key)),
        )
    }

    /// Borrowed string-key lookup: see map_get_str (free fn) for the
    /// semantics; the hash is computed from the borrowed slice, so a
    /// large-map dot read allocates no temporary string key.
    pub fn map_get_str(&self, key: &str) -> Option<&Value> {
        let pos = self.map_position_matching(
            |rc| map_str_key_hash(rc, key),
            true,
            |existing| matches!(existing, Value::Str(s) if s.eq_str(key)),
        )?;
        match self {
            Value::Map(rc) => Some(&rc.pairs[pos].1),
            _ => None,
        }
    }

    /// Borrowed string-key position: see map_get_str.
    pub fn map_position_str(&self, key: &str) -> Option<usize> {
        self.map_position_matching(
            |rc| map_str_key_hash(rc, key),
            true,
            |existing| matches!(existing, Value::Str(s) if s.eq_str(key)),
        )
    }

    /// Maintained insert-or-replace: the Value analogue of the free
    /// map_insert over map_pairs (first equal key keeps its position and
    /// key object; only its value is replaced), through the COW-unique
    /// payload so aliases are isolated. A Ready side-index is maintained
    /// across an append; after a COW clone the fresh payload simply
    /// rebuilds lazily. Err (type name) when self is not a map, matching
    /// make_map_mut*.
    pub fn map_insert(&mut self, key: Value, value: Value) -> Result<(), String> {
        let rc = self.map_rc_mut()?;
        let hash = map_value_key_hash(rc, &key);
        // Build a missing index only on a uniquely owned payload
        // (insert_at maintains it); on a shared one the COW clone would
        // drop it, so search linearly (or reuse an existing index)
        // instead.
        let pos = rc.position_with_build(hash, Rc::strong_count(rc) == 1, |existing| {
            existing == &key
        });
        cow_insert_at(rc, pos, hash, || key, value);
        Ok(())
    }

    /// Maintained borrowed-string-key insert-or-replace: see
    /// map_insert_str (free fn); allocates a string key only when
    /// appending a genuinely new key.
    pub fn map_insert_str(&mut self, key: &str, value: Value) -> Result<(), String> {
        let rc = self.map_rc_mut()?;
        let hash = map_str_key_hash(rc, key);
        let pos = rc.position_with_build(hash, Rc::strong_count(rc) == 1, |existing| {
            matches!(existing, Value::Str(s) if s.eq_str(key))
        });
        cow_insert_at(rc, pos, hash, || Value::str(key), value);
        Ok(())
    }

    /// Maintained removal by key (the map pop/remove methods): removes
    /// the first equal entry and returns its value, COWing a shared
    /// payload first. An existing Ready side-index stays valid across
    /// the removal (the removed bucket entry is dropped and later
    /// positions shift down); Ok(None) when the key is absent -- in
    /// which case no COW clone is made.
    pub fn map_remove(&mut self, key: &Value) -> Result<Option<Value>, String> {
        // Never build an index just to remove; reuse one if present.
        let pos = self.map_position_for_mutation(key);
        let rc = self.map_rc_mut()?;
        match pos {
            Some(pos) => {
                let spare = cow_spare_capacity(rc.pairs.len());
                Ok(Some(cow_make_map_unique(rc, spare).remove_at(pos)))
            }
            None => Ok(None),
        }
    }

    /// Maintained clear: empties the map through its COW-unique payload
    /// and discards the side-index.
    pub fn map_clear(&mut self) -> Result<(), String> {
        let rc = self.map_rc_mut()?;
        let spare = cow_spare_capacity(rc.pairs.len());
        cow_make_map_unique(rc, spare).clear();
        Ok(())
    }

    /// Nested (repr) rendering used inside containers and by the REPL: strings are quoted.
    /// Single pass through write_repr into one String: each output byte is
    /// written exactly once, however deeply the value is nested.
    pub fn repr(&self) -> String {
        let mut out = String::new();
        // Writing to a String is infallible.
        let _ = write_repr(self, &mut out);
        out
    }
}


/// Map sizes at or below this use the linear `map_get` scan: at most
/// 256 key comparisons, cheaper than hashing every key on both sides and
/// sorting an index. Larger maps use `maps_equal_indexed` (falling back
/// to the same linear scan when a key is not indexable).
const MAP_EQ_LINEAR_THRESHOLD: usize = 16;

/// Like `MAP_EQ_LINEAR_THRESHOLD`, but for construction: `Value::map`
/// uses the linear checked fold at or below this many pairs (cheaper than
/// building a temporary hash index for tiny maps) and uses the indexed
/// fold above it when every key is indexable.
const MAP_CONSTRUCTION_LINEAR_THRESHOLD: usize = 16;

/// Like the thresholds above, but for the lookup side-index: maps
/// with at most this many pairs always use the linear
/// scan (cheaper than hashing, and no index allocation is retained
/// for the small maps that dominate most programs); above it, the
/// first indexed search builds a hash side-index (see MapVal).
const MAP_INDEX_THRESHOLD: usize = 16;

fn eq_hash_add(seed: &mut u64, word: u64) {
    // boost::hash_combine-style mixing of one word into the seed.
    *seed ^= word
        .wrapping_add(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(*seed << 6)
        .wrapping_add(*seed >> 2);
}

fn eq_hash_finish(mut seed: u64) -> u64 {
    // MurmurHash3 fmix64 finalizer: spreads sequential seeds (small
    // integer keys, raw pointers) across the full u64 range so distinct
    // keys do not pile into one index bucket.
    seed ^= seed >> 33;
    seed = seed.wrapping_mul(0xff51_afd7_ed55_8ccd);
    seed ^= seed >> 33;
    seed = seed.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    seed ^= seed >> 33;
    seed
}

fn eq_hash_bytes(bytes: &[u8]) -> u64 {
    // FNV-1a over the content, length folded in by the caller-visible mix.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^ (bytes.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

/// String-content equality hash: the Str arm of
/// value_equality_hash factored out so borrowed-&str map searches
/// (dot access, map_insert_str) hash identically without allocating
/// a temporary string key value.
fn str_equality_hash(key: &str) -> u64 {
    str_bytes_equality_hash(key.as_bytes())
}

fn str_bytes_equality_hash(bytes: &[u8]) -> u64 {
    const TAG_STR: u64 = 0x04;
    let mut seed = TAG_STR;
    eq_hash_add(&mut seed, eq_hash_bytes(bytes));
    eq_hash_finish(seed)
}

fn number_equality_hash(number: Number) -> Option<u64> {
    // Split numeric hash compatible with `numbers_eq`: int and float are
    // distinct runtime types and hash under distinct tags, so `1` and `1.0`
    // are distinct map keys. Equal floats have identical bits except for
    // 0.0/-0.0, which both normalize to +0.0's bits because `-0.0 == 0.0`.
    // NaN is unequal to everything, including itself, so it is not
    // indexable.
    const TAG_INT: u64 = 0x51_7c_c1_b7_27_22_0a_95;
    const TAG_FLOAT: u64 = 0x27_22_0a_95_51_7c_c1_b7;
    match number {
        Number::Int(i) => {
            let mut seed = TAG_INT;
            eq_hash_add(&mut seed, i as u64);
            Some(eq_hash_finish(seed))
        }
        Number::Float(f) => {
            if f.is_nan() {
                None
            } else {
                let bits = if f == 0.0 { 0.0f64.to_bits() } else { f.to_bits() };
                let mut seed = TAG_FLOAT;
                eq_hash_add(&mut seed, bits);
                Some(eq_hash_finish(seed))
            }
        }
    }
}

/// Hash compatible with `Value` equality, or `None` when no such hash is
/// provable for this value. Contract for `Some`: whenever two values
/// compare equal under `PartialEq` *in either direction*, their hashes
/// are equal. Callers still verify candidates with the real `==`, so
/// hash collisions can only cost time, never change the result. `None` propagates out
/// of containers, so any key containing a non-indexable part is
/// non-indexable as a whole — except inside identity leaves (cell,
/// task, channel, functions), whose equality never descends into the
/// interior, exactly as `contains_nan` treats cells/tasks/channels.
///
/// Non-indexable cases, and why:
/// - Host values: equality is `Rc::ptr_eq` or the descriptor's
///   `values_equal_to`, which also fires for distinct handles wrapping
///   the same shared resource and otherwise runs author-supplied eq
///   code paired with (but not proven consistent by) a hash function.
///   No hash provably agrees with every host descriptor.
/// - NaN numbers (above), hence any list/record/enum/map key
///   containing one in a compared position.
/// - Maps with duplicate keys: raw-map equality is asymmetric there
///   (`[(1, a), (1, a)]` equals `[(1, a), (2, b)]` but not vice versa,
///   because later entries only ever match the *first* entry for their
///   key while the length still counts shadowed entries), so no
///   order-insensitive hash of the entries is consistent for all
///   equal pairs. A map hashes only when it is *normalized* — no two
///   entries have equal keys (checked in either direction among
///   same-hash entries) — in which case equal normalized maps are
///   permutations of the same key/value pairs and the wrapping sum of
///   per-entry hashes is order-insensitive and consistent.
///
/// Identity leaves hash by allocation identity, which is live for the
/// whole comparison (both operands are borrowed): `Rc` pointer for
/// functions/types/cells/tasks, the shared `Arc` pointer for channels
/// (rematerialized handles of one channel must hash alike), record /
/// enum type `Rc` pointers for records/enums. Modules hash by exactly
/// their equality fields (`interpreter_id`, `identity`), errors by
/// kind+message, and `Builtin`/`BuiltinRef` share one tag so the
/// cross-variant equality hashes alike.
fn value_equality_hash(value: &Value) -> Option<u64> {
    const TAG_NONE: u64 = 0x01;
    const TAG_BOOL: u64 = 0x02;
    const TAG_NUMBER: u64 = 0x03;
    const TAG_BYTES: u64 = 0x05;
    const TAG_LIST: u64 = 0x06;
    const TAG_MAP: u64 = 0x07;
    const TAG_MAP_ENTRY: u64 = 0x08;
    const TAG_VM_FUNCTION: u64 = 0x09;
    const TAG_NATIVE_FUNCTION: u64 = 0x0a;
    const TAG_BUILTIN: u64 = 0x0b;
    const TAG_ENUM_TYPE: u64 = 0x0c;
    const TAG_MODULE: u64 = 0x0d;
    const TAG_RECORD_TYPE: u64 = 0x0e;
    const TAG_RECORD: u64 = 0x0f;
    const TAG_ENUM_VALUE: u64 = 0x10;
    const TAG_ERROR: u64 = 0x11;
    const TAG_CELL: u64 = 0x12;
    const TAG_TASK: u64 = 0x13;
    const TAG_CHANNEL: u64 = 0x14;
    match value {
        Value::None => {
            let mut seed = TAG_NONE;
            eq_hash_add(&mut seed, 0);
            Some(eq_hash_finish(seed))
        }
        Value::Bool(b) => {
            let mut seed = TAG_BOOL;
            eq_hash_add(&mut seed, u64::from(*b));
            Some(eq_hash_finish(seed))
        }
        Value::Number(n) => {
            let mut seed = TAG_NUMBER;
            eq_hash_add(&mut seed, number_equality_hash(*n)?);
            Some(eq_hash_finish(seed))
        }
        Value::Str(s) => Some(str_bytes_equality_hash(s.as_bytes())),
        Value::Bytes(data) => {
            let mut seed = TAG_BYTES;
            eq_hash_add(&mut seed, eq_hash_bytes(data));
            Some(eq_hash_finish(seed))
        }
        Value::List(items) => {
            let mut seed = TAG_LIST;
            eq_hash_add(&mut seed, items.len() as u64);
            for item in items.iter() {
                eq_hash_add(&mut seed, value_equality_hash(item)?);
            }
            Some(eq_hash_finish(seed))
        }
        Value::Map(pairs) => {
            let mut entry_hashes: Vec<u64> = Vec::with_capacity(pairs.len());
            let mut key_hashes: Vec<(u64, usize)> = Vec::with_capacity(pairs.len());
            for (index, (k, v)) in pairs.iter().enumerate() {
                let key_hash = value_equality_hash(k)?;
                let value_hash = value_equality_hash(v)?;
                let mut entry_seed = TAG_MAP_ENTRY;
                eq_hash_add(&mut entry_seed, key_hash);
                eq_hash_add(&mut entry_seed, value_hash);
                entry_hashes.push(eq_hash_finish(entry_seed));
                key_hashes.push((key_hash, index));
            }
            // Normalized check: equal keys hash alike, so duplicates are
            // adjacent after sorting by key hash; verify with real ==
            // (both directions, conservatively) inside each hash group.
            key_hashes.sort_unstable();
            let mut group_start = 0;
            while group_start < key_hashes.len() {
                let mut group_end = group_start + 1;
                while group_end < key_hashes.len()
                    && key_hashes[group_end].0 == key_hashes[group_start].0
                {
                    group_end += 1;
                }
                for earlier_index in group_start..group_end {
                    for later_index in (earlier_index + 1)..group_end {
                        let earlier = &pairs[key_hashes[earlier_index].1].0;
                        let later = &pairs[key_hashes[later_index].1].0;
                        if earlier == later || later == earlier {
                            return None;
                        }
                    }
                }
                group_start = group_end;
            }
            let entry_sum = entry_hashes
                .iter()
                .fold(0u64, |sum, &hash| sum.wrapping_add(hash));
            let mut seed = TAG_MAP;
            eq_hash_add(&mut seed, pairs.len() as u64);
            eq_hash_add(&mut seed, entry_sum);
            Some(eq_hash_finish(seed))
        }
        Value::VmFunction(func) => {
            let mut seed = TAG_VM_FUNCTION;
            eq_hash_add(&mut seed, Rc::as_ptr(func) as usize as u64);
            Some(eq_hash_finish(seed))
        }
        Value::NativeFunction(func) => {
            let mut seed = TAG_NATIVE_FUNCTION;
            eq_hash_add(&mut seed, Rc::as_ptr(func) as usize as u64);
            Some(eq_hash_finish(seed))
        }
        Value::Host(_) => None,
        Value::Builtin(name) => {
            let mut seed = TAG_BUILTIN;
            eq_hash_add(&mut seed, eq_hash_bytes(name.as_bytes()));
            Some(eq_hash_finish(seed))
        }
        Value::BuiltinRef(name) => {
            let mut seed = TAG_BUILTIN;
            eq_hash_add(&mut seed, eq_hash_bytes(name.as_bytes()));
            Some(eq_hash_finish(seed))
        }
        Value::EnumType(typ) => {
            let mut seed = TAG_ENUM_TYPE;
            eq_hash_add(&mut seed, Rc::as_ptr(typ) as usize as u64);
            Some(eq_hash_finish(seed))
        }
        Value::Module(module) => {
            let mut seed = TAG_MODULE;
            eq_hash_add(&mut seed, module.interpreter_id);
            eq_hash_add(&mut seed, eq_hash_bytes(module.identity.as_bytes()));
            Some(eq_hash_finish(seed))
        }
        Value::RecordType(typ) => {
            let mut seed = TAG_RECORD_TYPE;
            eq_hash_add(&mut seed, Rc::as_ptr(typ) as usize as u64);
            Some(eq_hash_finish(seed))
        }
        Value::HostType(typ) => {
            let mut seed = TAG_RECORD_TYPE;
            eq_hash_add(&mut seed, eq_hash_bytes(typ.module.as_bytes()));
            eq_hash_add(&mut seed, eq_hash_bytes(typ.name.as_bytes()));
            Some(eq_hash_finish(seed))
        }
        Value::Record(record) => {
            let mut seed = TAG_RECORD;
            eq_hash_add(&mut seed, Rc::as_ptr(&record.typ) as usize as u64);
            eq_hash_add(&mut seed, record.fields.len() as u64);
            for field in record.fields.iter() {
                eq_hash_add(&mut seed, value_equality_hash(field)?);
            }
            Some(eq_hash_finish(seed))
        }
        Value::EnumValue(enum_value) => {
            // Hash over the normalized sequence: variant name plus
            // (field name, value) pairs in stored order, so a Declared
            // and a Custom value with identical normalized sequences
            // hash equal.
            let mut seed = TAG_ENUM_VALUE;
            eq_hash_add(&mut seed, Rc::as_ptr(enum_value.enum_type()) as usize as u64);
            eq_hash_add(&mut seed, eq_hash_bytes(enum_value.variant().as_bytes()));
            eq_hash_add(&mut seed, enum_value.field_count() as u64);
            for (name, field) in enum_value.iter_fields() {
                eq_hash_add(&mut seed, eq_hash_bytes(name.as_bytes()));
                eq_hash_add(&mut seed, value_equality_hash(field)?);
            }
            Some(eq_hash_finish(seed))
        }
        Value::Error(payload) => {
            let mut seed = TAG_ERROR;
            eq_hash_add(&mut seed, eq_hash_bytes(payload.kind.as_bytes()));
            eq_hash_add(&mut seed, eq_hash_bytes(payload.message.as_bytes()));
            Some(eq_hash_finish(seed))
        }
        Value::Cell(cell) => {
            let mut seed = TAG_CELL;
            eq_hash_add(&mut seed, Rc::as_ptr(cell) as usize as u64);
            Some(eq_hash_finish(seed))
        }
        Value::Task(task) => {
            let mut seed = TAG_TASK;
            eq_hash_add(&mut seed, Rc::as_ptr(task) as usize as u64);
            Some(eq_hash_finish(seed))
        }
        Value::Channel(channel) => {
            let mut seed = TAG_CHANNEL;
            eq_hash_add(&mut seed, Arc::as_ptr(channel.shared()) as usize as u64);
            Some(eq_hash_finish(seed))
        }
    }
}

/// Linear map equality, used for small maps and as the fallback whenever
/// any key is not indexable. This is the semantic reference: equal
/// lengths, and every entry of `a` matching the value of the *first*
/// entry of `b` whose key equals it (`b_key == a_key`, the direction
/// `map_get` tests).
fn maps_equal_linear(a: &[(Value, Value)], b: &[(Value, Value)]) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(k, v)| matches!(map_get(b, k), Some(w) if w == v))
}

/// Indexed map equality: sort one temporary `(key_hash, b_index)` index
/// for `b` (O(N log N)), then each entry of `a` binary-searches its
/// hash range instead of scanning all of `b`. Returns `None` — caller
/// falls back to `maps_equal_linear` — when any key on either side is
/// not indexable per `value_equality_hash`, so the fast path only ever
/// runs when hash-consistency makes it exact:
/// - any `b` entry whose key equals an `a` key (in the `map_get`
///   direction) lies in that key's hash range, in ascending `b` order;
/// - the first entry in the range with `b_key == a_key` is therefore
///   exactly `map_get(b, a_key)` (hash-collision non-matches are
///   skipped by the real `==`, later duplicates never consulted);
/// - only that first match's value is compared, mirroring the linear
///   scan, including for duplicate keys in `b` or `a`.
fn maps_equal_indexed(a: &[(Value, Value)], b: &[(Value, Value)]) -> Option<bool> {
    if a.len() != b.len() {
        return Some(false);
    }
    let mut a_hashes: Vec<u64> = Vec::with_capacity(a.len());
    for (key, _) in a.iter() {
        a_hashes.push(value_equality_hash(key)?);
    }
    let mut indexed: Vec<(u64, usize)> = Vec::with_capacity(b.len());
    for (index, (key, _)) in b.iter().enumerate() {
        indexed.push((value_equality_hash(key)?, index));
    }
    indexed.sort_unstable();
    for ((key, value), hash) in a.iter().zip(a_hashes.iter()) {
        let lo = indexed.partition_point(|&(entry_hash, _)| entry_hash < *hash);
        let hi = indexed.partition_point(|&(entry_hash, _)| entry_hash <= *hash);
        let mut first_match: Option<&Value> = None;
        for &(_, index) in &indexed[lo..hi] {
            let (b_key, b_value) = &b[index];
            if b_key == key {
                first_match = Some(b_value);
                break;
            }
        }
        match first_match {
            Some(matched) if matched == value => {}
            _ => return Some(false),
        }
    }
    Some(true)
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::None, Value::None) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => numbers_eq(*a, *b),
            (Value::Str(a), Value::Str(b)) => **a == **b,
            (Value::Bytes(a), Value::Bytes(b)) => **a == **b,
            (Value::List(a), Value::List(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x == y)
            }
            (Value::Map(a), Value::Map(b)) => {
                if a.len() != b.len() {
                    false
                } else if a.len() <= MAP_EQ_LINEAR_THRESHOLD {
                    maps_equal_linear(a, b)
                } else {
                    maps_equal_indexed(a, b).unwrap_or_else(|| maps_equal_linear(a, b))
                }
            }
            (Value::VmFunction(a), Value::VmFunction(b)) => Rc::ptr_eq(a, b),
            (Value::NativeFunction(a), Value::NativeFunction(b)) => Rc::ptr_eq(a, b),
            (Value::Host(a), Value::Host(b)) => Rc::ptr_eq(a, b) || a.values_equal_to(b),
            (Value::Builtin(a), Value::Builtin(b)) => a == b,
            (Value::BuiltinRef(a), Value::BuiltinRef(b)) => a == b,
            (Value::Builtin(a), Value::BuiltinRef(b)) | (Value::BuiltinRef(b), Value::Builtin(a)) => a.as_str() == *b,
            (Value::EnumType(a), Value::EnumType(b)) => Rc::ptr_eq(a, b),
            (Value::Module(a), Value::Module(b)) => {
                a.interpreter_id == b.interpreter_id && a.identity == b.identity
            }
            (Value::RecordType(a), Value::RecordType(b)) => Rc::ptr_eq(a, b),
            (Value::HostType(a), Value::HostType(b)) => a.module == b.module && a.name == b.name,
            (Value::Record(a), Value::Record(b)) => {
                Rc::ptr_eq(&a.typ, &b.typ)
                    && a.fields.len() == b.fields.len()
                    && a.fields.iter().zip(b.fields.iter()).all(|(x, y)| x == y)
            }
            (Value::EnumValue(a), Value::EnumValue(b)) => {
                // Normalized equality: same declaration, same variant
                // name, and identical (name, value) sequences — a
                // Declared and a Custom value with the same normalized
                // sequence are equal.
                Rc::ptr_eq(a.enum_type(), b.enum_type())
                    && a.variant() == b.variant()
                    && a.field_count() == b.field_count()
                    && a.iter_fields().zip(b.iter_fields()).all(|((an, av), (bn, bv))| an == bn && av == bv)
            }
            (Value::Error(a), Value::Error(b)) => a.kind == b.kind && a.message == b.message,
            (Value::Cell(a), Value::Cell(b)) => Rc::ptr_eq(a, b),
            (Value::Task(a), Value::Task(b)) => Rc::ptr_eq(a, b),
            // Channel identity is the thread-safe shared core, so handles
            // materialized independently in different isolates compare equal.
            (Value::Channel(a), Value::Channel(b)) => a.same_channel(b),
            _ => false,
        }
    }
}

#[cfg(test)]
#[cfg(test)]
mod tests;
