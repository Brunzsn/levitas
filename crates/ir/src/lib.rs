//! Layered VM IR: shared model, HIR, and block-parameter SSA (IR.md).
//!
//! Arena-indexed identifiers, operation effect classification, value
//! ownership classes, source line metadata, and the shared semantic
//! descriptors used by HIR and the SSA CFG. The compiler path lowers
//! AST -> HIR -> normalized HIR -> block-parameter SSA CFG, then hands off to
//! `levitas-lir` and `levitas-bytecode`.
#![allow(dead_code)]

use std::ops::{BitOr, BitOrAssign};

pub mod context;
pub mod dump;
pub mod hir;
pub mod passes;
pub mod ssa;

pub use context::{
    module_slot_from_index, ModuleContext, RootOptions, IMPORT_SLOT_NONE, MAX_MODULE_SLOTS,
};

#[cfg(test)]
mod pipeline_tests;

/// Runtime value materialized in an IR constant table.
pub type Constant = levitas_core::value::Value;

/// Source line attached to an IR operation.
///
/// Every real operation carries the source line of the operation that would
/// produce the runtime diagnostic or effect. Synthetic operations lowered
/// from another operation inherit that operation's line; operations with no
/// source origin use [`Line::INTERNAL`] (never a fabricated user line).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Line(pub u32);

impl Line {
    /// Marker for an internal/synthetic operation without a source line.
    pub const INTERNAL: Self = Self(0);

    pub const fn new(line: u32) -> Self {
        Self(line)
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    pub const fn is_internal(self) -> bool {
        self.0 == 0
    }

    /// Use `origin` when `self` is an internal marker, otherwise keep `self`.
    pub const fn inherit(self, origin: Self) -> Self {
        if self.is_internal() { origin } else { self }
    }
}

impl From<u32> for Line {
    fn from(line: u32) -> Self {
        Self(line)
    }
}

macro_rules! ir_id_u32 {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub u32);

        impl $name {
            pub const fn index(self) -> usize {
                self.0 as usize
            }
        }
    };
}

macro_rules! ir_id_u16 {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub u16);

        impl $name {
            pub const fn index(self) -> usize {
                self.0 as usize
            }
        }
    };
}

ir_id_u32! {
    /// A value defined once in SSA CFG (HIR also uses unique value ids).
    ValueId
}
ir_id_u32! {
    /// Basic block index within a function.
    BlockId
}
ir_id_u32! {
    /// Instruction index within a block, for local editing.
    InstId
}
ir_id_u32! {
    /// Child function id for `MakeClosure` / inlined-region bookkeeping.
    FunctionId
}
ir_id_u32! {
    /// Constant table index.
    ConstId
}
ir_id_u32! {
    /// Name table index.
    NameId
}
ir_id_u32! {
    /// Cleanup-point table index.
    CleanupId
}
ir_id_u32! {
    /// Pattern table index.
    PatternId
}
ir_id_u16! {
    /// Function-local slot index.
    LocalId
}
ir_id_u16! {
    /// Closure capture index.
    CaptureIdx
}
ir_id_u32! {
    /// Module-global slot index.
    GlobalSlot
}
ir_id_u32! {
    /// Dense import slot index in the module environment.
    ImportSlot
}
ir_id_u32! {
    /// Dense frozen module-export slot index.
    ExportSlot
}

/// Fixed effect set declared by every HIR and SSA operation variant.
///
/// `Pure` is the empty set: no observable effect, cannot error, does not
/// allocate or touch environment state. Ownership-sensitive operations
/// (`Clone`, `Drop`, cleanup markers) are pure at the effect level but are
/// still constrained by the ownership/cleanup rules of the verifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Effects(u32);

impl Effects {
    /// No observable effect; may be folded/reordered when ownership allows.
    pub const PURE: Self = Self(0);
    /// May raise a catchable Levitas error at its instruction line.
    pub const CAN_ERROR: Self = Self(1 << 0);
    /// Reads module globals, imports, captures, or mutable places.
    pub const READS_ENV: Self = Self(1 << 1);
    /// Writes module globals, places, or mutable shared handles.
    pub const WRITES_ENV: Self = Self(1 << 2);
    /// Invokes user/host code; may re-enter, mutate, throw, or safepoint.
    pub const CALLS: Self = Self(1 << 3);
    /// May allocate a heap value visible to allocation-sensitive behavior.
    pub const ALLOCATES: Self = Self(1 << 4);
    /// Cancellation check and/or scoped shared-handle collector point.
    pub const SAFEPOINT: Self = Self(1 << 5);
    /// Suspension boundary (`await`); terminates a block in SSA.
    pub const SUSPENDS: Self = Self(1 << 6);

    /// Complete conservative effect set of a user/host call.
    pub const CALL: Self = Self(
        Self::CAN_ERROR.0
            | Self::READS_ENV.0
            | Self::WRITES_ENV.0
            | Self::CALLS.0
            | Self::ALLOCATES.0
            | Self::SAFEPOINT.0,
    );
    /// Effects of an `await` boundary.
    pub const AWAIT: Self = Self(Self::CAN_ERROR.0 | Self::SUSPENDS.0);
    /// Reading environment state that may also raise (uninitialized etc.).
    pub const ENV_READ: Self = Self(Self::READS_ENV.0 | Self::CAN_ERROR.0);
    /// Writing a mutable place (may validate/error and COW-allocate).
    pub const PLACE_WRITE: Self =
        Self(Self::READS_ENV.0 | Self::WRITES_ENV.0 | Self::CAN_ERROR.0 | Self::ALLOCATES.0);

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_pure(self) -> bool {
        self.0 == 0
    }

    pub const fn can_error(self) -> bool {
        self.contains(Self::CAN_ERROR)
    }

    pub const fn may_suspend(self) -> bool {
        self.contains(Self::SUSPENDS)
    }

    /// Whether an operation is an ordering barrier for effectful rewrites.
    pub const fn is_barrier(self) -> bool {
        self.intersects(Self::CALLS.union(Self::WRITES_ENV).union(Self::SAFEPOINT))
    }
}

impl BitOr for Effects {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOrAssign for Effects {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Ownership class of an IR value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueClass {
    /// Number, boolean, none, builtin references/interned scalar descriptors.
    Scalar,
    /// Strings, bytes, containers, closures, errors with owned payloads.
    Owned,
    /// Statically unknown value shape (for example a dynamic load or call
    /// result). Conservatively follows the same linear single-owner/drop
    /// discipline as `Owned`, without claiming a more precise class.
    Unknown,
    /// Cells, tasks, channels, and host shared handles.
    SharedHandle,
}

impl ValueClass {
    /// Owned, Unknown, and SharedHandle values follow linear single-owner
    /// discipline.
    pub const fn is_linear(self) -> bool {
        !matches!(self, Self::Scalar)
    }
}

/// Value operand: either an SSA value or a constant-table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operand {
    Value(ValueId),
    Const(ConstId),
}

impl Operand {
    pub const fn value(value: ValueId) -> Self {
        Self::Value(value)
    }

    pub const fn constant(const_id: ConstId) -> Self {
        Self::Const(const_id)
    }

    pub const fn as_value(self) -> Option<ValueId> {
        match self {
            Self::Value(value) => Some(value),
            Self::Const(_) => None,
        }
    }

    pub const fn as_const(self) -> Option<ConstId> {
        match self {
            Self::Const(id) => Some(id),
            Self::Value(_) => None,
        }
    }
}

impl From<ValueId> for Operand {
    fn from(value: ValueId) -> Self {
        Self::Value(value)
    }
}

impl From<ConstId> for Operand {
    fn from(id: ConstId) -> Self {
        Self::Const(id)
    }
}

/// Reference to an environment slot (IR.md SSA `SlotRef`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlotRef {
    Local(LocalId),
    Capture(CaptureIdx),
    Global(GlobalSlot),
    Import { slot: ImportSlot, name: NameId },
    Name(NameId),
}

impl SlotRef {
    /// Only locals and module globals are writable slots; captures, imports,
    /// and dynamic names are read-only bindings.
    pub const fn is_writable(self) -> bool {
        matches!(self, Self::Local(_) | Self::Global(_))
    }
}

/// Structural binding target (local slot, global slot, or import binding).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueTarget {
    Local(LocalId),
    Global(GlobalSlot),
    Import { slot: ImportSlot, name: NameId },
}

/// Where a closure capture comes from in the parent frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureSource {
    ParentLocal(LocalId),
    ParentCapture(CaptureIdx),
}

/// Declaration metadata for a function local.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalDecl {
    pub name: String,
}

/// Source-derived cleanup/drop boundary metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanupPoint {
    pub line: Line,
    /// Inclusive base temp watermark (0 for frame start/slot base).
    pub base: u32,
    /// Exclusive end watermark; 0 means frame end (`CLEAR_TEMPS` convention).
    pub end: u32,
}

/// Root resolution for a variant pattern head (scope-resolved once at
/// AST->HIR lowering, in the same order as ordinary name lookup).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PatternHeadRoot {
    /// Local/capture/import/global/dynamic-name slot.
    Slot(SlotRef),
    /// Static builtin descriptor constant.
    Const(ConstId),
    /// Definitely-undefined name in a non-dynamic module.
    Undefined(NameId),
}

/// Static type-test descriptor embedded in pattern side tables (SPEC
/// §4.13.4/§6.6): recursive tests for primitives, containers, optionals,
/// nominal record/enum type paths, and host types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeTestDesc {
    Any,
    Never,
    None,
    Bool,
    Int,
    Float,
    String,
    Bytes,
    Error,
    Function { is_async: bool },
    List(Box<TypeTestDesc>),
    Map(Box<TypeTestDesc>, Box<TypeTestDesc>),
    Task(Box<TypeTestDesc>),
    Channel(Box<TypeTestDesc>),
    Cell(Box<TypeTestDesc>),
    Iterator(Box<TypeTestDesc>),
    Optional(Box<TypeTestDesc>),
    Host(NameId),
    Nominal {
        root: PatternHeadRoot,
        head: Vec<NameId>,
    },
}

/// Structural pattern descriptor, shared by HIR and SSA tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pattern {
    Wildcard,
    Bind(ValueTarget),
    TypedBind {
        target: ValueTarget,
        ty: TypeTestDesc,
    },
    TypeTest(TypeTestDesc),
    Literal(ConstId),
    List(Vec<Pattern>),
    Variant {
        /// Scope-resolved root of the enum type path.
        root: PatternHeadRoot,
        /// Resolved enum type path names (first segment is the root name).
        head: Vec<NameId>,
        variant: NameId,
        fields: Vec<(NameId, Pattern)>,
        /// Head-path value resolved by HIR normalization before arm tests.
        /// The pattern tester and binder compare against this resolved head
        /// value, matching the legacy per-match head register.
        resolved_head: Option<Operand>,
    },
}

/// Mutable place root plus attribute/index segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub root: SlotRef,
    pub segments: Vec<PlaceSegment>,
}

/// Receiver of a method call: either an already-evaluated temporary value
/// or a mutable place that mutating COW methods may update in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MethodReceiver {
    Value(Operand),
    Place(Place),
}

/// Construction head descriptor. `Value` is an ordinary evaluated head
/// checked before field evaluation; `Dotted` refers to the results of
/// `PrepareConstructHead` (the prefix/attribute value and whether the final
/// segment selected an enum variant on an `EnumType` prefix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstructHead {
    Value(Operand),
    Dotted {
        head: Operand,
        variant_selected: Operand,
        variant: NameId,
    },
}

/// One segment of a place expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceSegment {
    Index(Operand),
    Attr(NameId),
}

/// Optional slice bounds (start:stop:step), each already evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SliceBounds {
    pub start: Option<Operand>,
    pub stop: Option<Operand>,
    pub step: Option<Operand>,
}

/// One part of a formatted string sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatPart {
    Text(String),
    Value(Operand),
}

/// Default-value evaluation region for one parameter. `region` evaluates
/// in the callee's own scope (defaults may read earlier params/captures) and
/// produces `value`; HIR normalization wraps it in an explicit
/// `ParamBound` prologue branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamDefault {
    pub region: crate::hir::Region,
    pub value: Operand,
    pub line: Line,
}

/// Parameter metadata in HIR/SSA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamDecl {
    pub name: String,
    pub local: LocalId,
    pub has_default: bool,
    /// Evaluated default expression metadata, lowered by HIR normalization
    /// into the bound-parameter prologue (cleared once lowered).
    pub default: Option<ParamDefault>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_classify_and_compose() {
        assert!(Effects::PURE.is_pure());
        assert!(!Effects::PURE.can_error());
        let effects = Effects::CAN_ERROR | Effects::ALLOCATES;
        assert!(effects.can_error());
        assert!(effects.contains(Effects::ALLOCATES));
        assert!(!effects.contains(Effects::CALLS));
        assert!(Effects::CALL.is_barrier());
        assert!(Effects::AWAIT.may_suspend());
        assert!(Effects::SAFEPOINT.is_barrier());
        assert!(!Effects::ENV_READ.is_pure());
    }

    #[test]
    fn line_inheritance_and_ids_are_arena_indices() {
        let source = Line::new(12);
        assert!(!source.is_internal());
        assert_eq!(Line::INTERNAL.inherit(source), source);
        assert_eq!(source.inherit(Line::new(99)), source);
        assert_eq!(ValueId(4).index(), 4);
        assert_eq!(LocalId(2).index(), 2);
        assert_eq!(Operand::from(ValueId(1)).as_value(), Some(ValueId(1)));
        assert_eq!(Operand::from(ConstId(3)).as_const(), Some(ConstId(3)));
        assert!(ValueClass::Owned.is_linear());
        assert!(ValueClass::Unknown.is_linear());
        assert!(ValueClass::SharedHandle.is_linear());
        assert!(!ValueClass::Scalar.is_linear());
        assert!(SlotRef::Local(LocalId(0)).is_writable());
        assert!(!SlotRef::Capture(CaptureIdx(0)).is_writable());
        assert!(!SlotRef::Name(NameId(0)).is_writable());
    }
}
