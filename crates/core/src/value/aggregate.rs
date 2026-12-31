//! Record and enum type descriptors, instances, field-position indexes, and
//! field iteration.

use super::*;
use crate::fast_hash::{FastHashMap, FastHasher};
use std::cell::OnceCell;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ANON_TYPE_ID: AtomicU64 = AtomicU64::new(1);

fn fresh_decl_id(kind: &str) -> String {
    format!("anon:{}:{}", kind, NEXT_ANON_TYPE_ID.fetch_add(1, Ordering::Relaxed))
}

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
#[derive(Debug)]
pub struct RecordTypeVal {
    /// Stable declaration identity carried across bytecode shared constants,
    /// channel snapshots, and isolate transfers.
    pub(super) decl_id: String,
    pub(super) name: String,
    pub(super) fields: Vec<String>,
    // Empty for small records (linear scan in field_position);
    // populated with the fast-hash index only above the linear limit.
    pub(super) field_positions: FastHashMap<String, usize>,
    /// Lazily cached `type()` string value; dynamic type names are immutable
    /// per declaration, so repeated type() calls clone this shared value
    /// instead of allocating a fresh string each time.
    type_name_value: OnceCell<Value>,
}

impl Clone for RecordTypeVal {
    fn clone(&self) -> Self {
        // A cloned descriptor is a fresh allocation with fresh nominal
        // identity; declaration identity is only preserved explicitly through
        // with_decl_id and transfer keys.
        Self::with_decl_id(fresh_decl_id("record"), self.name.clone(), self.fields.clone())
    }
}

impl RecordTypeVal {
    pub fn new(name: impl Into<String>, fields: Vec<String>) -> Self {
        Self::with_decl_id(fresh_decl_id("record"), name, fields)
    }

    pub fn with_decl_id(
        decl_id: impl Into<String>,
        name: impl Into<String>,
        fields: Vec<String>,
    ) -> Self {
        let field_positions = if fields.len() <= RECORD_LINEAR_FIELD_LIMIT {
            FastHashMap::default()
        } else {
            first_positions(&fields, |field| field.as_str())
        };
        Self {
            decl_id: decl_id.into(),
            name: name.into(),
            fields,
            field_positions,
            type_name_value: OnceCell::new(),
        }
    }

    pub fn decl_id(&self) -> &str {
        &self.decl_id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn fields(&self) -> &[String] {
        &self.fields
    }

    pub(super) fn cached_type_name_value(&self) -> Value {
        self.type_name_value
            .get_or_init(|| Value::str(&self.name))
            .clone()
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

/// A record value: `fields` are stored in declaration order.
#[derive(Debug, Clone)]
pub struct RecordVal {
    pub typ: Rc<RecordTypeVal>,
    pub fields: Vec<Value>,
}

const ERROR_TEXT_INLINE_CAP: usize = 48;

/// Text storage for an error kind or message: short owned text is stored
/// inline (no heap allocation), longer text is an owned `String`, and shared
/// text is an `Rc<StrVal>` when it already exists as a string value or an
/// interned kind, so throwing a string reuses its payload.
#[derive(Clone)]
pub enum ErrorText {
    Owned(String),
    Shared(Rc<StrVal>),
    Inline { len: u8, bytes: [u8; ERROR_TEXT_INLINE_CAP] },
    Static(&'static str),
}

impl ErrorText {
    pub fn from_str(text: &str) -> Self {
        if text.len() <= ERROR_TEXT_INLINE_CAP {
            let mut bytes = [0u8; ERROR_TEXT_INLINE_CAP];
            bytes[..text.len()].copy_from_slice(text.as_bytes());
            ErrorText::Inline { len: text.len() as u8, bytes }
        } else {
            ErrorText::Owned(text.to_owned())
        }
    }
    pub fn from_string(text: String) -> Self {
        if text.len() <= ERROR_TEXT_INLINE_CAP {
            Self::from_str(&text)
        } else {
            ErrorText::Owned(text)
        }
    }
    pub fn as_str(&self) -> &str {
        match self {
            ErrorText::Owned(text) => text.as_str(),
            ErrorText::Shared(text) => text.as_str(),
            ErrorText::Static(text) => text,
            ErrorText::Inline { len, bytes } => {
                std::str::from_utf8(&bytes[..*len as usize]).expect("inline error text is UTF-8")
            }
        }
    }
    pub fn into_string(self) -> String {
        match self {
            ErrorText::Owned(text) => text,
            ErrorText::Shared(text) => text.as_str().to_owned(),
            ErrorText::Static(text) => text.to_owned(),
            ErrorText::Inline { len, bytes } => String::from_utf8(bytes[..len as usize].to_vec())
                .expect("inline error text is UTF-8"),
        }
    }
}

struct ErrorTextBuilder {
    bytes: [u8; ERROR_TEXT_INLINE_CAP],
    len: usize,
    overflow: Option<String>,
}

impl fmt::Write for ErrorTextBuilder {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if let Some(overflow) = &mut self.overflow {
            overflow.push_str(text);
            return Ok(());
        }
        if self.len + text.len() <= ERROR_TEXT_INLINE_CAP {
            self.bytes[self.len..self.len + text.len()].copy_from_slice(text.as_bytes());
            self.len += text.len();
        } else {
            let mut overflow = String::with_capacity(self.len + text.len());
            overflow.push_str(
                std::str::from_utf8(&self.bytes[..self.len]).expect("inline error text is UTF-8"),
            );
            overflow.push_str(text);
            self.overflow = Some(overflow);
        }
        Ok(())
    }
}

/// Format an error message directly into inline storage, allocating a
/// `String` only when the message exceeds the inline capacity.
pub fn error_text_from_fmt(args: fmt::Arguments<'_>) -> ErrorText {
    let mut builder = ErrorTextBuilder {
        bytes: [0u8; ERROR_TEXT_INLINE_CAP],
        len: 0,
        overflow: None,
    };
    let _ = fmt::Write::write_fmt(&mut builder, args);
    match builder.overflow {
        Some(text) => ErrorText::Owned(text),
        None => ErrorText::Inline { len: builder.len as u8, bytes: builder.bytes },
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
    /// Source line attached when this payload is carried by a RuntimeError.
    /// Language-visible error values have line 0; equality ignores the line.
    pub(crate) line: usize,
}

impl ErrorVal {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        let kind = kind.into();
        let kind_text = error_kind_text(&kind);
        Self::from_text(kind_text, ErrorText::from_string(message.into()))
    }

    pub fn from_text(kind: ErrorText, message: ErrorText) -> Self {
        Self::from_text_at_line(kind, message, 0)
    }

    pub fn from_text_at_line(kind: ErrorText, message: ErrorText, line: usize) -> Self {
        Self {
            kind,
            message,
            kind_value: RefCell::new(None),
            message_value: RefCell::new(None),
            line,
        }
    }

    pub(crate) fn line(&self) -> usize {
        self.line
    }

    pub fn kind_value(&self) -> Value {
        match &self.kind {
            ErrorText::Shared(text) => Value::Str(text.clone()),
            ErrorText::Owned(_) | ErrorText::Inline { .. } | ErrorText::Static(_) => {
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
            ErrorText::Owned(_) | ErrorText::Inline { .. } | ErrorText::Static(_) => {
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
        Self::from_text_at_line(self.kind.clone(), self.message.clone(), self.line)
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
    /// Stable declaration identity carried across bytecode shared constants,
    /// channel snapshots, and isolate transfers.
    pub(super) decl_id: String,
    pub(super) name: String,
    pub(super) variants: Vec<EnumVariantVal>,
    pub(super) variant_positions: FastHashMap<String, usize>,
    /// Weak cache of nullary variant values: nullary variants are
    /// immutable pure values, so repeated access (`Color.Red`) can
    /// share one `Rc<EnumVal>` while any live value exists. Weak
    /// slots add no `EnumTypeVal -> EnumVal -> EnumTypeVal` Rc cycle:
    /// if all callers drop the value the slot expires and the next
    /// access rebuilds it.
    pub(super) nullary_values: RefCell<Vec<Option<Weak<EnumVal>>>>,
    /// Lazily cached `type()` string value for this declaration.
    type_name_value: OnceCell<Value>,
}

impl Clone for EnumTypeVal {
    fn clone(&self) -> Self {
        // A cloned declaration has fresh nominal identity, so it starts
        // with an empty weak cache; cached values belong to the source
        // declaration and would carry its identity.
        Self::with_decl_id(
            fresh_decl_id("enum"),
            self.name.clone(),
            self.variants.clone(),
        )
    }
}

impl EnumTypeVal {
    pub fn new(name: impl Into<String>, variants: Vec<EnumVariantVal>) -> Self {
        Self::with_decl_id(fresh_decl_id("enum"), name, variants)
    }

    pub fn with_decl_id(
        decl_id: impl Into<String>,
        name: impl Into<String>,
        variants: Vec<EnumVariantVal>,
    ) -> Self {
        let variant_positions = first_positions(&variants, |variant| variant.name());
        let nullary_values = RefCell::new(vec![None; variants.len()]);
        Self {
            decl_id: decl_id.into(),
            name: name.into(),
            variants,
            variant_positions,
            nullary_values,
            type_name_value: OnceCell::new(),
        }
    }

    pub fn decl_id(&self) -> &str {
        &self.decl_id
    }

    pub(super) fn cached_type_name_value(&self) -> Value {
        self.type_name_value
            .get_or_init(|| Value::str(&self.name))
            .clone()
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
            .and_then(Weak::upgrade);
        if let Some(value) = cached {
            return Value::EnumValue(value);
        }
        let value = Rc::new(EnumVal::new_declared(self.clone(), variant_index, Vec::new()));
        if let Some(slot) = self.nullary_values.borrow_mut().get_mut(variant_index) {
            *slot = Some(Rc::downgrade(&value));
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

/// Storage for an enum value.
///
/// `Declared` is the well-formed representation: the variant is an
/// index into the shared declaration and field values are stored in
/// declaration order with no name Strings (the `RecordVal` shape).
/// `Custom` preserves every deviating host-constructed sequence
/// exactly as supplied (variant name plus (name, value) pairs,
/// out-of-order, duplicated, short/long, or undeclared names), with
/// the supplied names moved in — never cloned from the declaration.
/// Equality, hashing, repr and transfer all operate on the normalized
/// (variant name, (field name, value) sequence) view, so a Declared
/// and a Custom value with identical normalized sequences compare
/// and hash equal regardless of representation.
///
/// EnumTypeVal/EnumVariantVal keep their String names (shared once per
/// declaration; values store an index and never copy descriptor names,
/// and the String-based transfer-key and bytecode shared-constant
/// boundaries stay unchanged).
#[derive(Debug, Clone)]
pub(super) enum EnumStorage {
    Declared { variant_index: usize, values: Vec<Value> },
    Custom { variant: Rc<str>, fields: Vec<(String, Value)> },
}

/// An enum value: its declaration plus storage. Immutable pure data
/// (spec section 4.11). Storage is private; `new` classifies the
/// supplied sequence once at construction (declared-matching becomes
/// `Declared`, anything else stays `Custom`), which is what makes
/// the declared-index fast path in `field_value` exact.
#[derive(Debug, Clone)]
pub struct EnumVal {
    pub(super) enum_type: Rc<EnumTypeVal>,
    pub(super) storage: EnumStorage,
}

impl EnumVal {
    /// Host/API constructor: accepts any (variant, (name, value)...)
    /// sequence. A sequence
    /// exactly matching the declared variant (first declaration of
    /// that variant name, same length, same names in order) becomes
    /// `Declared` and drops the supplied name Strings; any other
    /// sequence is preserved verbatim as `Custom`.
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
                let values = fields.into_iter().map(|(_, value)| value).collect();
                return Self { enum_type, storage: EnumStorage::Declared { variant_index, values } };
            }
        }
        Self {
            enum_type,
            storage: EnumStorage::Custom { variant: Rc::from(variant.as_str()), fields },
        }
    }

    /// Hot-path constructor for already-validated VM construction:
    /// takes the declaration-order values directly, stores no name
    /// Strings, and allocates nothing beyond the caller's values
    /// buffer. Precondition: `variant_index` names a declared variant
    /// and `values` holds exactly its declared fields in order (the
    /// VM and nullary paths guarantee both). A violating call falls
    /// back to `Custom` built from the declared names (zipped, hence
    /// truncated like the record repr) instead of panicking; that
    /// fallback never runs on a validated path.
    pub fn new_declared(enum_type: Rc<EnumTypeVal>, variant_index: usize, values: Vec<Value>) -> Self {
        let declared_len = enum_type.variants().get(variant_index).map(|v| v.fields().len());
        if declared_len == Some(values.len()) {
            return Self { enum_type, storage: EnumStorage::Declared { variant_index, values } };
        }
        let (variant, fields) = match enum_type.variants().get(variant_index) {
            Some(declared) => (
                Rc::from(declared.name()),
                declared.fields().iter().cloned().zip(values).collect(),
            ),
            None => (
                Rc::from(""),
                values.into_iter().map(|value| (String::new(), value)).collect(),
            ),
        };
        Self { enum_type, storage: EnumStorage::Custom { variant, fields } }
    }

    pub fn enum_type(&self) -> &Rc<EnumTypeVal> {
        &self.enum_type
    }

    /// Variant name: resolved through the shared declaration for
    /// `Declared` values, the stored name for `Custom` values.
    pub fn variant(&self) -> &str {
        match &self.storage {
            EnumStorage::Declared { variant_index, .. } => self
                .enum_type
                .variants()
                .get(*variant_index)
                .map(|variant| variant.name())
                .unwrap_or(""),
            EnumStorage::Custom { variant, .. } => variant,
        }
    }

    /// Declaration-order variant index for `Declared` values; None
    /// for `Custom` values (whose variant is a stored name).
    pub fn variant_index(&self) -> Option<usize> {
        match &self.storage {
            EnumStorage::Declared { variant_index, .. } => Some(*variant_index),
            EnumStorage::Custom { .. } => None,
        }
    }

    /// True for `Declared` storage (variant index + values in
    /// declaration order); false for verbatim `Custom` sequences.
    pub fn is_declared(&self) -> bool {
        matches!(self.storage, EnumStorage::Declared { .. })
    }

    /// Number of fields in the normalized (name, value) sequence.
    /// For `Declared` values this is the zipped length of declared
    /// names and stored values (equal by construction invariant).
    pub fn field_count(&self) -> usize {
        match &self.storage {
            EnumStorage::Declared { variant_index, values } => self
                .enum_type
                .variants()
                .get(*variant_index)
                .map_or(0, |declared| declared.fields().len().min(values.len())),
            EnumStorage::Custom { fields, .. } => fields.len(),
        }
    }

    /// Normalized field at `index`: declared name (for `Declared`)
    /// or stored name (for `Custom`), paired with its value.
    pub fn field_at(&self, index: usize) -> Option<(&str, &Value)> {
        match &self.storage {
            EnumStorage::Declared { variant_index, values } => {
                let declared = self.enum_type.variants().get(*variant_index)?;
                let name = declared.fields().get(index)?;
                let value = values.get(index)?;
                Some((name.as_str(), value))
            }
            EnumStorage::Custom { fields, .. } => {
                fields.get(index).map(|(name, value)| (name.as_str(), value))
            }
        }
    }

    /// Normalized (field name, value) iteration in stored order:
    /// declaration order for `Declared`, supplied order for
    /// `Custom`. This is the single normalized view equality,
    /// hashing, repr and transfer snapshot building share.
    pub fn iter_fields(&self) -> EnumFieldIter<'_> {
        EnumFieldIter::new(self)
    }

    pub fn field_value(&self, name: &str) -> Option<&Value> {
        // Declared values store values exactly in declared order
        // (checked once at construction), so the declared field position
        // indexes the value directly. Custom (deviating host) values use
        // the first-match scan, preserving every constructible sequence.
        match &self.storage {
            EnumStorage::Declared { variant_index, values } => {
                let declared = self.enum_type.variants().get(*variant_index)?;
                let position = declared.field_position(name)?;
                values.get(position)
            }
            EnumStorage::Custom { fields, .. } => {
                fields.iter().find(|(n, _)| n == name).map(|(_, v)| v)
            }
        }
    }

    /// Declared-storage field value at a declaration-order index, with no
    /// name hash lookup. Returns `None` for `Custom` storage (host-built
    /// values whose fields are stored verbatim) or an out-of-range index;
    /// callers must use the by-name `field_value` fallback for those.
    pub fn declared_field_value(&self, index: usize) -> Option<&Value> {
        match &self.storage {
            EnumStorage::Declared { values, .. } => values.get(index),
            EnumStorage::Custom { .. } => None,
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
}

/// Normalized field iterator for `EnumVal::iter_fields`:
/// zips declared names with values for `Declared` storage, walks
/// the stored pairs for `Custom`. Borrows only; allocates nothing.
pub struct EnumFieldIter<'a> {
    pub(super) inner: EnumFieldIterInner<'a>,
}

pub(super) enum EnumFieldIterInner<'a> {
    Declared { names: std::slice::Iter<'a, String>, values: std::slice::Iter<'a, Value> },
    Custom { fields: std::slice::Iter<'a, (String, Value)> },
}

impl<'a> EnumFieldIter<'a> {
    fn new(value: &'a EnumVal) -> Self {
        let inner = match &value.storage {
            EnumStorage::Declared { variant_index, values } => {
                let empty: &'a [String] = &[];
                let names = value
                    .enum_type
                    .variants()
                    .get(*variant_index)
                    .map_or(empty, |declared| declared.fields())
                    .iter();
                EnumFieldIterInner::Declared { names, values: values.iter() }
            }
            EnumStorage::Custom { fields, .. } => {
                EnumFieldIterInner::Custom { fields: fields.iter() }
            }
        };
        EnumFieldIter { inner }
    }
}

impl<'a> Iterator for EnumFieldIter<'a> {
    type Item = (&'a str, &'a Value);

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            EnumFieldIterInner::Declared { names, values } => {
                let name = names.next()?;
                let value = values.next()?;
                Some((name.as_str(), value))
            }
            EnumFieldIterInner::Custom { fields } => {
                fields.next().map(|(name, value)| (name.as_str(), value))
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = match &self.inner {
            EnumFieldIterInner::Declared { names, values } => names.len().min(values.len()),
            EnumFieldIterInner::Custom { fields } => fields.len(),
        };
        (len, Some(len))
    }
}

impl DoubleEndedIterator for EnumFieldIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            EnumFieldIterInner::Declared { names, values } => {
                let name = names.next_back()?;
                let value = values.next_back()?;
                Some((name.as_str(), value))
            }
            EnumFieldIterInner::Custom { fields } => {
                fields.next_back().map(|(name, value)| (name.as_str(), value))
            }
        }
    }
}

impl ExactSizeIterator for EnumFieldIter<'_> {}




fn prelude_record_schema(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match name {
        "Pair" => ("prelude:Pair", &["first", "second"]),
        "IteratorStep" => ("prelude:IteratorStep", &["done", "value"]),
        "RecvResult" => ("prelude:RecvResult", &["done", "value"]),
        _ => return None,
    })
}

fn catalog_record_schema(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match name {
        "ProcessResult" => (
            "std.process:ProcessResult",
            &["exit_code", "signal", "success", "timed_out", "stdout", "stderr"],
        ),
        "ProcessStatus" => (
            "std.process:ProcessStatus",
            &["exit_code", "signal", "success", "timed_out"],
        ),
        _ => return None,
    })
}

thread_local! {
    /// Canonical compiler-known record/enum declarations shared by every
    /// proto and transfer materialization on this thread. Cache entries are
    /// keyed by (declaration id, schema), so a stale/reused id with a
    /// different schema can never return the first declaration's Rc.
    static CANONICAL_RECORD_TYPES: RefCell<
        FastHashMap<(String, String, Vec<String>), Rc<RecordTypeVal>>,
    > = RefCell::new(FastHashMap::default());
    static CANONICAL_ENUM_TYPES: RefCell<
        FastHashMap<(String, String, Vec<(String, Vec<String>)>), Rc<EnumTypeVal>>,
    > = RefCell::new(FastHashMap::default());
}

/// Return the canonical record declaration for an explicit stable identity.
pub fn canonical_record_type_with_id(
    id: &str,
    name: &str,
    fields: &[String],
) -> Rc<RecordTypeVal> {
    let cache_key = (id.to_string(), name.to_string(), fields.to_vec());
    CANONICAL_RECORD_TYPES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(existing) = cache.get(&cache_key) {
            return existing.clone();
        }
        let ty = Rc::new(RecordTypeVal::with_decl_id(id.to_string(), name, fields.to_vec()));
        cache.insert(cache_key, ty.clone());
        ty
    })
}

/// Return the canonical enum declaration for an explicit stable identity.
pub fn canonical_enum_type_with_id(
    id: &str,
    name: &str,
    variants: &[EnumVariantVal],
) -> Rc<EnumTypeVal> {
    let schema: Vec<(String, Vec<String>)> = variants
        .iter()
        .map(|v| (v.name().to_string(), v.fields().to_vec()))
        .collect();
    let cache_key = (id.to_string(), name.to_string(), schema);
    CANONICAL_ENUM_TYPES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(existing) = cache.get(&cache_key) {
            return existing.clone();
        }
        let ty = Rc::new(EnumTypeVal::with_decl_id(id.to_string(), name, variants.to_vec()));
        cache.insert(cache_key, ty.clone());
        ty
    })
}

thread_local! {
    /// Per-thread direct cache for the three compiler-known prelude record
    /// declarations so repeated `enumerate`/`items()`/`Pair` construction
    /// does not rebuild schema strings or cache keys on every value.
    static PAIR_RECORD_TYPE: OnceCell<Rc<RecordTypeVal>> = const { OnceCell::new() };
    static ITERATOR_STEP_RECORD_TYPE: OnceCell<Rc<RecordTypeVal>> = const { OnceCell::new() };
    static RECV_RESULT_RECORD_TYPE: OnceCell<Rc<RecordTypeVal>> = const { OnceCell::new() };
}

fn build_prelude_record_type(
    id: &str,
    name: &str,
    fields: &[&str],
) -> Rc<RecordTypeVal> {
    let fields: Vec<String> = fields.iter().map(|f| (*f).to_string()).collect();
    canonical_record_type_with_id(id, name, &fields)
}

/// Return the canonical shared declaration for a compiler-known prelude
/// record, creating it once per thread on first use.
pub fn prelude_record_type(name: &str) -> Option<Rc<RecordTypeVal>> {
    let (id, fields) = prelude_record_schema(name)?;
    match name {
        "Pair" => Some(PAIR_RECORD_TYPE.with(|cell| {
            cell.get_or_init(|| build_prelude_record_type(id, "Pair", fields))
                .clone()
        })),
        "IteratorStep" => Some(ITERATOR_STEP_RECORD_TYPE.with(|cell| {
            cell.get_or_init(|| build_prelude_record_type(id, "IteratorStep", fields))
                .clone()
        })),
        "RecvResult" => Some(RECV_RESULT_RECORD_TYPE.with(|cell| {
            cell.get_or_init(|| build_prelude_record_type(id, "RecvResult", fields))
                .clone()
        })),
        _ => None,
    }
}

/// Construct a value of a compiler-known prelude record with fields in
/// declaration order (SPEC 4.1): `Pair`, `IteratorStep`, or `RecvResult`.
pub fn prelude_record_value(name: &str, fields: Vec<Value>) -> Value {
    let typ = prelude_record_type(name).expect("known prelude record name");
    Value::Record(Rc::new(RecordVal { typ, fields }))
}

/// Canonical `Pair<A, B> { first, second }` record (SPEC 4.1, 7.4, 8).
pub fn pair_record(first: Value, second: Value) -> Value {
    prelude_record_value("Pair", vec![first, second])
}

/// Canonical `IteratorStep<T> { done, value }` record (SPEC 4.1, 10.3).
pub fn iterator_step_record(done: bool, value: Value) -> Value {
    prelude_record_value("IteratorStep", vec![Value::Bool(done), value])
}

/// Canonical `RecvResult<T> { done, value }` record (SPEC 4.1, 10.5, 10.7).
pub fn recv_result_record(done: bool, value: Value) -> Value {
    prelude_record_value("RecvResult", vec![Value::Bool(done), value])
}

/// Return the canonical declaration for a bundled catalog record type.
pub fn catalog_record_type(name: &str) -> Option<Rc<RecordTypeVal>> {
    let (id, fields) = catalog_record_schema(name)?;
    let fields: Vec<String> = fields.iter().map(|f| (*f).to_string()).collect();
    Some(canonical_record_type_with_id(id, name, &fields))
}
