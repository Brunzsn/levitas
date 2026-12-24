//! Record and enum type descriptors, instances, field-position indexes, and
//! field iteration.

use super::*;
use crate::fast_hash::{FastHashMap, FastHasher};
use levitas_shared::WeakSharedArray;

/// First declaration of a name wins for duplicate names, indexed with the
/// shared deterministic fast hasher.
fn first_positions<T>(items: &[T], name: impl Fn(&T) -> &str) -> FastHashMap<String, usize> {
    let mut positions = FastHashMap::with_capacity_and_hasher(
        items.len(),
        BuildHasherDefault::<FastHasher>::default(),
    );
    for (index, item) in items.iter().enumerate() {
        positions.entry(name(item).to_owned()).or_insert(index);
    }
    positions
}

/// Records with at most this many declared fields resolve field names by a
/// direct linear scan of the fields list instead of a hash lookup. The bound
/// is the probe crossover on this host (short f0.. and common-prefix
/// field_name_0.. names): linear wins on average at 1/2/4 fields, is already
/// losing on last-field access at 8 fields, and loses clearly at 16/64.
/// Records above the bound use the shared deterministic fast-hash index.
const RECORD_LINEAR_FIELD_LIMIT: usize = 4;

/// A record declaration: nominal identity is this allocation (Rc identity),
/// not the name, so two declarations with the same name/fields differ.
/// Storage is private and descriptors are immutable after construction, so
/// the field-name index built by `new` stays in sync with `fields`.
#[derive(Debug, Clone)]
pub struct RecordTypeVal {
    pub(super) name: String,
    pub(super) fields: Vec<String>,
    // Empty for small records (linear scan in field_position);
    // populated with the fast-hash index only above the linear limit.
    pub(super) field_positions: FastHashMap<String, usize>,
}

impl RecordTypeVal {
    pub fn new(name: impl Into<String>, fields: Vec<String>) -> Self {
        let field_positions = if fields.len() <= RECORD_LINEAR_FIELD_LIMIT {
            FastHashMap::default()
        } else {
            first_positions(&fields, |field| field.as_str())
        };
        Self { name: name.into(), fields, field_positions }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn fields(&self) -> &[String] {
        &self.fields
    }

    /// Declaration-order index of name, if declared. Small
    /// records scan the declared names directly (first match wins,
    /// preserving repeated-declaration semantics); larger records
    /// use the fast-hash index built by `new`.
    pub fn field_position(&self, name: &str) -> Option<usize> {
        if self.fields.len() <= RECORD_LINEAR_FIELD_LIMIT {
            self.fields.iter().position(|f| f.as_str() == name)
        } else {
            self.field_positions.get(name).copied()
        }
    }
}

/// Metadata stored in a record allocation: the nominal type handle.
#[derive(Clone)]
struct RecordMeta {
    typ: Rc<RecordTypeVal>,
}

/// A record value: fields are stored in declaration order in a single
/// reference-counted allocation together with the type handle.
/// Copy-on-write field mutation clones the record into one fresh allocation.
pub struct RecordVal {
    inner: SharedArray<RecordMeta, Value>,
}

impl Clone for RecordVal {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone() }
    }
}

impl fmt::Debug for RecordVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordVal")
            .field("typ", self.typ())
            .field("fields", &self.fields())
            .finish()
    }
}

impl RecordVal {
    /// Construct a record from its declaration and declaration-order fields.
    pub fn new(typ: Rc<RecordTypeVal>, fields: Vec<Value>) -> Self {
        let inner = SharedArray::from_vec(RecordMeta { typ }, fields);
        Self { inner }
    }

    /// Single-allocation construction filling fields via `f(i)`.
    pub fn try_from_fn<E>(
        typ: Rc<RecordTypeVal>,
        len: usize,
        f: impl FnMut(usize) -> Result<Value, E>,
    ) -> Result<Self, E> {
        let inner = SharedArray::try_from_fn(RecordMeta { typ }, len, f)?;
        Ok(Self { inner })
    }

    pub fn typ(&self) -> &Rc<RecordTypeVal> {
        &self.inner.meta().typ
    }

    pub fn fields(&self) -> &[Value] {
        self.inner.as_slice()
    }

    /// Copy-on-write mutable field slice: clones the record payload into a
    /// single fresh allocation when aliases exist.
    pub fn fields_mut(&mut self) -> &mut [Value] {
        self.inner.make_mut().as_mut_slice()
    }

    /// Copy-on-write unique access to this record.
    pub fn make_mut(&mut self) -> &mut Self {
        self.inner.make_mut();
        self
    }

    pub fn ptr_id(&self) -> usize {
        self.inner.ptr_id()
    }

    pub fn strong_count(&self) -> usize {
        self.inner.strong_count()
    }
}

/// Text storage for an error kind or message: either an owned
/// `String` (formatted messages, dynamic host kinds) or a shared
/// `Rc<StrVal>` when the text already exists as a string value or an
/// interned kind, so throwing a string reuses its payload and
/// attribute reads can clone the same `Rc` instead of re-allocating.
#[derive(Clone)]
pub enum ErrorText {
    Owned(String),
    Shared(Rc<StrVal>),
}

impl ErrorText {
    pub fn as_str(&self) -> &str {
        match self {
            ErrorText::Owned(text) => text.as_str(),
            ErrorText::Shared(text) => text.as_str(),
        }
    }
    pub fn into_string(self) -> String {
        match self {
            ErrorText::Owned(text) => text,
            ErrorText::Shared(text) => text.as_str().to_owned(),
        }
    }
}

impl Deref for ErrorText {
    type Target = str;
    fn deref(&self) -> &str { self.as_str() }
}

impl PartialEq for ErrorText {
    fn eq(&self, other: &Self) -> bool { self.as_str() == other.as_str() }
}
impl Eq for ErrorText {}
impl PartialEq<&str> for ErrorText {
    fn eq(&self, other: &&str) -> bool { self.as_str() == *other }
}

impl fmt::Display for ErrorText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}
impl fmt::Debug for ErrorText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Debug::fmt(self.as_str(), f) }
}

/// Immutable first-class error payload: a stable kind category plus a message.
/// `kind_value`/`message_value` lazily cache the `Value::Str` forms for
/// owned text so repeated `.kind`/`.message` reads allocate once, while
/// shared text (thrown strings, interned kinds) clones the existing Rc.
pub struct ErrorVal {
    pub kind: ErrorText,
    pub message: ErrorText,
    kind_value: RefCell<Option<Value>>,
    message_value: RefCell<Option<Value>>,
}

impl ErrorVal {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        let kind = kind.into();
        let kind_text = error_kind_text(&kind);
        Self::from_text(kind_text, ErrorText::Owned(message.into()))
    }

    pub fn from_text(kind: ErrorText, message: ErrorText) -> Self {
        Self {
            kind,
            message,
            kind_value: RefCell::new(None),
            message_value: RefCell::new(None),
        }
    }

    pub fn kind_value(&self) -> Value {
        match &self.kind {
            ErrorText::Shared(text) => Value::Str(text.clone()),
            ErrorText::Owned(_) => {
                if let Some(value) = self.kind_value.borrow().as_ref() {
                    return value.clone();
                }
                let value = Value::str(self.kind.as_str());
                *self.kind_value.borrow_mut() = Some(value.clone());
                value
            }
        }
    }

    pub fn message_value(&self) -> Value {
        match &self.message {
            ErrorText::Shared(text) => Value::Str(text.clone()),
            ErrorText::Owned(_) => {
                if let Some(value) = self.message_value.borrow().as_ref() {
                    return value.clone();
                }
                let value = Value::str(self.message.as_str());
                *self.message_value.borrow_mut() = Some(value.clone());
                value
            }
        }
    }

    pub(crate) fn into_parts(self) -> (String, String) {
        (self.kind.into_string(), self.message.into_string())
    }
}

impl Clone for ErrorVal {
    fn clone(&self) -> Self {
        Self::from_text(self.kind.clone(), self.message.clone())
    }
}

impl PartialEq for ErrorVal {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.message == other.message
    }
}
impl Eq for ErrorVal {}

impl fmt::Debug for ErrorVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ErrorVal")
            .field("kind", &self.kind)
            .field("message", &self.message)
            .finish()
    }
}

/// One declared variant of an enum type (name plus declared field names
/// in declaration order; empty fields means a zero-field variant).
/// Immutable after construction; `new` builds the field-name index.
/// Storage is private so the index cannot desync.
#[derive(Debug, Clone)]
pub struct EnumVariantVal {
    pub(super) name: String,
    pub(super) fields: Vec<String>,
    pub(super) field_positions: FastHashMap<String, usize>,
}

impl EnumVariantVal {
    pub fn new(name: impl Into<String>, fields: Vec<String>) -> Self {
        let field_positions = first_positions(&fields, |field| field.as_str());
        Self { name: name.into(), fields, field_positions }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn fields(&self) -> &[String] {
        &self.fields
    }

    /// Declaration-order index of name, if this variant declares it.
    pub fn field_position(&self, name: &str) -> Option<usize> {
        self.field_positions.get(name).copied()
    }
}

// Equality/hash cover name and declared fields only: the index is a
// derived function of fields, and EnumTypeKey hashing must not depend on
// map iteration or rebuild history.
impl PartialEq for EnumVariantVal {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.fields == other.fields
    }
}

impl Eq for EnumVariantVal {}

impl Hash for EnumVariantVal {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.fields.hash(state);
    }
}

/// An enum declaration. Identity is the Rc allocation itself: two
/// declarations are different enum types even with the same name and
/// variants (Rc::ptr_eq, spec section 4.11).
#[derive(Debug)]
pub struct EnumTypeVal {
    pub(super) name: String,
    pub(super) variants: Vec<EnumVariantVal>,
    pub(super) variant_positions: FastHashMap<String, usize>,
    /// Weak cache of nullary variant values: nullary variants are
    /// immutable pure values, so repeated access (`Color.Red`) can
    /// share one enum allocation while any live value exists. Weak
    /// slots add no `EnumTypeVal -> EnumVal -> EnumTypeVal` strong cycle:
    /// if all callers drop the value the slot expires and the next
    /// access rebuilds it.
    pub(super) nullary_values: RefCell<Vec<Option<EnumWeakVal>>>,
}

impl Clone for EnumTypeVal {
    fn clone(&self) -> Self {
        // A cloned declaration has fresh nominal identity, so it starts
        // with an empty weak cache; cached values belong to the source
        // declaration and would carry its identity.
        Self {
            name: self.name.clone(),
            variants: self.variants.clone(),
            variant_positions: self.variant_positions.clone(),
            nullary_values: RefCell::new(vec![None; self.variants.len()]),
        }
    }
}

impl EnumTypeVal {
    pub fn new(name: impl Into<String>, variants: Vec<EnumVariantVal>) -> Self {
        let variant_positions = first_positions(&variants, |variant| variant.name());
        let nullary_values = RefCell::new(vec![None; variants.len()]);
        Self {
            name: name.into(),
            variants,
            variant_positions,
            nullary_values,
        }
    }

    /// Nullary variant value, shared through the weak cache while a
    /// live value exists. `variant_index` must name a declared
    /// zero-field variant; callers validate that first.
    pub fn nullary_value(self: &Rc<Self>, variant_index: usize) -> Value {
        let cached = self
            .nullary_values
            .borrow()
            .get(variant_index)
            .and_then(|slot| slot.as_ref())
            .and_then(EnumVal::upgrade);
        if let Some(value) = cached {
            return Value::EnumValue(value);
        }
        let value = EnumVal::new_nullary_declared(self.clone(), variant_index);
        if let Some(slot) = self.nullary_values.borrow_mut().get_mut(variant_index) {
            *slot = Some(value.downgrade());
        }
        Value::EnumValue(value)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn variants(&self) -> &[EnumVariantVal] {
        &self.variants
    }

    pub fn variant(&self, name: &str) -> Option<&EnumVariantVal> {
        self.variant_positions
            .get(name)
            .and_then(|&index| self.variants.get(index))
    }

    /// Declaration-order index of variant name, if declared.
    pub fn variant_position(&self, name: &str) -> Option<usize> {
        self.variant_positions.get(name).copied()
    }
}

/// Custom (deviating host) enum metadata, boxed so the declared hot-path
/// allocation header stays compact (a single Rc + discriminant).
#[derive(Clone)]
pub(super) struct CustomEnumMeta {
    variant: Rc<str>,
    field_names: Vec<String>,
}

#[derive(Clone)]
pub(super) enum EnumMetaKind {
    Declared(usize),
    Custom(Box<CustomEnumMeta>),
}

/// Metadata stored in an enum allocation. Declared values keep the shared
/// declaration handle plus variant index; Custom values keep a boxed
/// description of the supplied variant/field names.
#[derive(Clone)]
pub(super) struct EnumMeta {
    enum_type: Rc<EnumTypeVal>,
    kind: EnumMetaKind,
}

impl EnumMeta {
    fn declared(enum_type: Rc<EnumTypeVal>, variant_index: usize) -> Self {
        Self { enum_type, kind: EnumMetaKind::Declared(variant_index) }
    }

    fn custom(enum_type: Rc<EnumTypeVal>, variant: Rc<str>, field_names: Vec<String>) -> Self {
        Self {
            enum_type,
            kind: EnumMetaKind::Custom(Box::new(CustomEnumMeta { variant, field_names })),
        }
    }
}

impl fmt::Debug for EnumMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            EnumMetaKind::Declared(variant_index) => f
                .debug_struct("Declared")
                .field("enum_type", &self.enum_type.name())
                .field("variant_index", variant_index)
                .finish(),
            EnumMetaKind::Custom(custom) => f
                .debug_struct("Custom")
                .field("enum_type", &self.enum_type.name())
                .field("variant", &custom.variant)
                .field("field_names", &custom.field_names)
                .finish(),
        }
    }
}

/// Weak handle type stored by the declaration's nullary-value cache.
type EnumWeakVal = WeakSharedArray<EnumMeta, Value>;

/// An enum value: its declaration metadata and field values stored in one
/// reference-counted allocation. Immutable pure data (spec section 4.11).
pub struct EnumVal {
    inner: SharedArray<EnumMeta, Value>,
}

impl Clone for EnumVal {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone() }
    }
}

impl fmt::Debug for EnumVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnumVal")
            .field("meta", self.inner.meta())
            .field("values", &self.values())
            .finish()
    }
}

impl EnumVal {
    pub(super) fn from_custom(enum_type: Rc<EnumTypeVal>, variant: Rc<str>, pairs: Vec<(String, Value)>) -> Self {
        let mut field_names = Vec::with_capacity(pairs.len());
        let mut values = Vec::with_capacity(pairs.len());
        for (name, value) in pairs {
            field_names.push(name);
            values.push(value);
        }
        let len = values.len();
        let mut iter = values.into_iter();
        let inner = SharedArray::from_fn(
            EnumMeta::custom(enum_type, variant, field_names),
            len,
            |_| iter.next().expect("custom field value"),
        );
        Self { inner }
    }

    /// Host/API constructor: accepts any (variant, (name, value)...)
    /// sequence. A sequence matching the declared variant (first declaration
    /// of that variant name, same length, same names in order) becomes
    /// `Declared`; any other sequence is preserved verbatim as `Custom`.
    pub fn new(
        enum_type: Rc<EnumTypeVal>,
        variant: impl Into<String>,
        fields: Vec<(String, Value)>,
    ) -> Self {
        let variant = variant.into();
        if let Some(variant_index) = enum_type.variant_position(&variant) {
            let declared = &enum_type.variants()[variant_index];
            if declared.fields().len() == fields.len()
                && declared
                    .fields()
                    .iter()
                    .zip(fields.iter())
                    .all(|(name, (stored, _))| name == stored)
            {
                let len = fields.len();
                let mut iter = fields.into_iter();
                let inner = SharedArray::from_fn(
                    EnumMeta::declared(enum_type, variant_index),
                    len,
                    |_| iter.next().expect("declared field value").1,
                );
                return Self { inner };
            }
        }
        Self::from_custom(enum_type, Rc::from(variant.as_str()), fields)
    }

    /// Hot-path constructor for already-validated VM construction: takes the
    /// declaration-order values directly. Precondition as before; a violating
    /// call falls back to `Custom` built from the declared names.
    pub fn new_declared(enum_type: Rc<EnumTypeVal>, variant_index: usize, values: Vec<Value>) -> Self {
        let declared_len = enum_type.variants().get(variant_index).map(|v| v.fields().len());
        if declared_len == Some(values.len()) {
            let len = values.len();
            let mut iter = values.into_iter();
            let inner = SharedArray::from_fn(
                EnumMeta::declared(enum_type, variant_index),
                len,
                |_| iter.next().expect("declared field value"),
            );
            return Self { inner };
        }
        let pairs = match enum_type.variants().get(variant_index) {
            Some(declared) => declared
                .fields()
                .iter()
                .cloned()
                .zip(values)
                .collect::<Vec<_>>(),
            None => values
                .into_iter()
                .map(|value| (String::new(), value))
                .collect(),
        };
        let variant: Rc<str> = match enum_type.variants().get(variant_index) {
            Some(declared) => Rc::from(declared.name()),
            None => Rc::from(""),
        };
        Self::from_custom(enum_type, variant, pairs)
    }

    /// Single-allocation hot constructor filling declared values via `f(i)`.
    pub fn try_from_fn_declared<E>(
        enum_type: Rc<EnumTypeVal>,
        variant_index: usize,
        len: usize,
        mut f: impl FnMut(usize) -> Result<Value, E>,
    ) -> Result<Self, E> {
        let declared_len = enum_type.variants().get(variant_index).map(|v| v.fields().len());
        if declared_len == Some(len) {
            let inner = SharedArray::try_from_fn(
                EnumMeta::declared(enum_type, variant_index),
                len,
                f,
            )?;
            return Ok(Self { inner });
        }
        let mut values = Vec::with_capacity(len);
        for i in 0..len {
            values.push(f(i)?);
        }
        Ok(Self::new_declared(enum_type, variant_index, values))
    }

    /// Nullary declared value in one allocation.
    pub(super) fn new_nullary_declared(enum_type: Rc<EnumTypeVal>, variant_index: usize) -> Self {
        let inner = SharedArray::from_fn(EnumMeta::declared(enum_type, variant_index), 0, |_| unreachable!());
        Self { inner }
    }

    fn meta(&self) -> &EnumMeta {
        self.inner.meta()
    }

    fn values(&self) -> &[Value] {
        self.inner.as_slice()
    }

    pub fn enum_type(&self) -> &Rc<EnumTypeVal> {
        &self.meta().enum_type
    }

    /// Variant name: resolved through the shared declaration for
    /// `Declared` values, the stored name for `Custom` values.
    pub fn variant(&self) -> &str {
        match &self.meta().kind {
            EnumMetaKind::Declared(variant_index) => self
                .meta()
                .enum_type
                .variants()
                .get(*variant_index)
                .map(|variant| variant.name())
                .unwrap_or(""),
            EnumMetaKind::Custom(custom) => &custom.variant,
        }
    }

    /// Declaration-order variant index for `Declared` values; None
    /// for `Custom` values (whose variant is a stored name).
    pub fn variant_index(&self) -> Option<usize> {
        match &self.meta().kind {
            EnumMetaKind::Declared(variant_index) => Some(*variant_index),
            EnumMetaKind::Custom(_) => None,
        }
    }

    /// True for `Declared` storage (variant index + values in
    /// declaration order); false for verbatim `Custom` sequences.
    pub fn is_declared(&self) -> bool {
        matches!(&self.meta().kind, EnumMetaKind::Declared(_))
    }

    /// Number of fields in the normalized (name, value) sequence.
    pub fn field_count(&self) -> usize {
        self.values().len()
    }

    /// Normalized field at `index`: declared name (for `Declared`)
    /// or stored name (for `Custom`), paired with its value.
    pub fn field_at(&self, index: usize) -> Option<(&str, &Value)> {
        match &self.meta().kind {
            EnumMetaKind::Declared(variant_index) => {
                let declared = self.meta().enum_type.variants().get(*variant_index)?;
                let name = declared.fields().get(index)?;
                let value = self.values().get(index)?;
                Some((name.as_str(), value))
            }
            EnumMetaKind::Custom(custom) => {
                let name = custom.field_names.get(index)?;
                let value = self.values().get(index)?;
                Some((name.as_str(), value))
            }
        }
    }

    /// Normalized (field name, value) iteration in stored order.
    pub fn iter_fields(&self) -> EnumFieldIter<'_> {
        EnumFieldIter::new(self)
    }

    pub fn field_value(&self, name: &str) -> Option<&Value> {
        match &self.meta().kind {
            EnumMetaKind::Declared(variant_index) => {
                let declared = self.meta().enum_type.variants().get(*variant_index)?;
                let position = declared.field_position(name)?;
                self.values().get(position)
            }
            EnumMetaKind::Custom(custom) => {
                let position = custom.field_names.iter().position(|n| n == name)?;
                self.values().get(position)
            }
        }
    }

    /// Declared-storage field value at a declaration-order index, with no
    /// name hash lookup. Returns `None` for `Custom` storage or an
    /// out-of-range index.
    pub fn declared_field_value(&self, index: usize) -> Option<&Value> {
        match &self.meta().kind {
            EnumMetaKind::Declared(_) => self.values().get(index),
            EnumMetaKind::Custom(_) => None,
        }
    }

    /// Display/repr form: Name.Variant for a zero-field variant, else
    /// Name.Variant { field: repr, ... } in declaration order.
    /// Written through write_enum_repr: one sink, no per-field Strings.
    pub fn render(&self) -> String {
        let mut out = String::new();
        // Writing to a String is infallible.
        let _ = write_enum_repr(self, &mut out);
        out
    }

    pub fn ptr_id(&self) -> usize {
        self.inner.ptr_id()
    }

    pub fn strong_count(&self) -> usize {
        self.inner.strong_count()
    }

    fn downgrade(&self) -> EnumWeakVal {
        self.inner.downgrade()
    }

    fn upgrade(weak: &EnumWeakVal) -> Option<Self> {
        weak.upgrade().map(|inner| Self { inner })
    }
}

/// Normalized field iterator for `EnumVal::iter_fields`:
/// zips declared names with values for `Declared` storage, walks
/// the stored names/values for `Custom`. Borrows only; allocates nothing.
pub struct EnumFieldIter<'a> {
    pub(super) inner: EnumFieldIterInner<'a>,
}

pub(super) enum EnumFieldIterInner<'a> {
    Declared { names: std::slice::Iter<'a, String>, values: std::slice::Iter<'a, Value> },
    Custom { names: std::slice::Iter<'a, String>, values: std::slice::Iter<'a, Value> },
}

impl<'a> EnumFieldIter<'a> {
    fn new(value: &'a EnumVal) -> Self {
        let values = value.values().iter();
        let inner = match &value.meta().kind {
            EnumMetaKind::Declared(variant_index) => {
                let empty: &'a [String] = &[];
                let names = value
                    .meta()
                    .enum_type
                    .variants()
                    .get(*variant_index)
                    .map_or(empty, |declared| declared.fields())
                    .iter();
                EnumFieldIterInner::Declared { names, values }
            }
            EnumMetaKind::Custom(custom) => {
                EnumFieldIterInner::Custom { names: custom.field_names.iter(), values }
            }
        };
        EnumFieldIter { inner }
    }
}

impl<'a> Iterator for EnumFieldIter<'a> {
    type Item = (&'a str, &'a Value);

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            EnumFieldIterInner::Declared { names, values }
            | EnumFieldIterInner::Custom { names, values } => {
                let name = names.next()?;
                let value = values.next()?;
                Some((name.as_str(), value))
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = match &self.inner {
            EnumFieldIterInner::Declared { names, values }
            | EnumFieldIterInner::Custom { names, values } => names.len().min(values.len()),
        };
        (len, Some(len))
    }
}

impl DoubleEndedIterator for EnumFieldIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            EnumFieldIterInner::Declared { names, values }
            | EnumFieldIterInner::Custom { names, values } => {
                let name = names.next_back()?;
                let value = values.next_back()?;
                Some((name.as_str(), value))
            }
        }
    }
}

impl ExactSizeIterator for EnumFieldIter<'_> {}
