//! SSA CFG data model with block parameters (IR.md).
//!
//! Joins use block parameters rather than phi instructions: a `Jump`/`Branch`
//! passes one operand per target block parameter. The verifier lives in
//! [`verify`].

use super::*;
use levitas_core::ops::{BinaryOp, MethodFlags, MethodId, UnaryOp};
use std::collections::HashMap;

pub mod build;
mod hir_lower;
mod hir_scan;
mod repair;
pub mod opt;
pub mod verify;
pub use build::{BuildError, build_function};
pub use build::build_function_owned;
pub use verify::{VerifyError, verify_function};

/// One SSA function.
#[derive(Debug, Clone)]
pub struct CFunction {
    pub name: String,
    pub is_function: bool,
    pub is_async: bool,
    /// Runtime type-test descriptor for an explicit result annotation,
    /// retained from HIR only for `task<T>` result-type verification.
    pub return_type_test: Option<TypeTestDesc>,
    pub blocks: Vec<Block>,
    pub entry: BlockId,
    /// Entry block parameters (mirrors `blocks[entry].params`).
    pub params: Vec<ValueId>,
    pub locals: Vec<LocalDecl>,
    /// Locals of this function that are captured by a nested closure
    /// (their frame slots must remain materialized for closure creation).
    pub captured_locals: Vec<LocalId>,
    pub captures: Vec<CaptureSource>,
    /// Capture names parallel to `captures`.
    pub capture_names: Vec<String>,
    /// Parameter declarations (HIR metadata mirrored for bound checks).
    pub param_decls: Vec<ParamDecl>,
    pub constants: Vec<Constant>,
    pub names: Vec<String>,
    pub patterns: Vec<Pattern>,
    pub cleanups: Vec<CleanupPoint>,
    /// Ownership class annotated for every defined value.
    pub value_classes: HashMap<ValueId, ValueClass>,
}

impl CFunction {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            is_function: false,
            is_async: false,
            return_type_test: None,
            blocks: Vec::new(),
            entry: BlockId(0),
            params: Vec::new(),
            locals: Vec::new(),
            captured_locals: Vec::new(),
            captures: Vec::new(),
            capture_names: Vec::new(),
            param_decls: Vec::new(),
            constants: Vec::new(),
            names: Vec::new(),
            patterns: Vec::new(),
            cleanups: Vec::new(),
            value_classes: HashMap::new(),
        }
    }

    pub fn value_class(&self, value: ValueId) -> Option<ValueClass> {
        self.value_classes.get(&value).copied()
    }

    pub fn annotate_value(&mut self, value: ValueId, class: ValueClass) {
        self.value_classes.insert(value, class);
    }
}

/// Basic block: block parameters, straight-line instructions, terminator.
#[derive(Debug, Clone)]
pub struct Block {
    /// Block parameters (defined at block entry; not phi instructions).
    pub params: Vec<ValueId>,
    pub insts: Vec<Inst>,
    pub term: Terminator,
}

impl Block {
    pub fn new(params: Vec<ValueId>, insts: Vec<Inst>, term: Terminator) -> Self {
        Self {
            params,
            insts,
            term,
        }
    }

    pub fn empty(term: Terminator) -> Self {
        Self {
            params: Vec::new(),
            insts: Vec::new(),
            term,
        }
    }
}

/// SSA instruction.
#[derive(Debug, Clone)]
pub struct Inst {
    pub kind: InstKind,
    pub results: Vec<ValueId>,
    pub line: Line,
    /// Exceptional edge to the active try region's landing block; present
    /// only for potentially throwing operations inside a try region.
    pub error_edge: Option<BlockId>,
}

impl Inst {
    pub fn new(kind: InstKind, results: Vec<ValueId>, line: Line) -> Self {
        Self {
            kind,
            results,
            line,
            error_edge: None,
        }
    }

    pub fn with_error_edge(mut self, edge: BlockId) -> Self {
        self.error_edge = Some(edge);
        self
    }

    pub fn effects(&self) -> Effects {
        self.kind.effects()
    }

    pub fn result_count(&self) -> usize {
        self.kind.result_count()
    }
}

/// One case of a `Switch` terminator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchCase {
    pub value: Operand,
    pub target: BlockId,
    pub args: Vec<Operand>,
}

/// Non-local frame flow operation emitted by an invalid flow transfer
/// (top-level return, or break/continue outside a loop). Like legacy
/// `FLOW_RETURN`/`FLOW_BREAK`/`FLOW_CONTINUE`, it exits the frame without
/// passing through the frame's own try/catch handlers; enclosing finally
/// bodies are expanded before it in the CFG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowKind {
    Break,
    Continue,
    Return,
}

/// Block terminator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Terminator {
    Jump(BlockId, Vec<Operand>),
    Branch {
        cond: Operand,
        then_target: (BlockId, Vec<Operand>),
        else_target: (BlockId, Vec<Operand>),
    },
    Switch {
        scrutinee: Operand,
        cases: Vec<SwitchCase>,
        default: (BlockId, Vec<Operand>),
    },
    Return(Option<Operand>),
    Flow {
        kind: FlowKind,
        line: Line,
    },
    Throw {
        value: Operand,
        line: Line,
    },
    Await {
        task: Operand,
        /// Resume block and the block parameter receiving the result.
        resume: (BlockId, ValueId),
        /// Exceptional edge for a rejected/cancelled awaited task.
        error_edge: Option<BlockId>,
        line: Line,
    },
    Unreachable,
}

/// Core SSA operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstKind {
    // Values / entry checks
    Const(ConstId),
    Clone(Operand),
    Drop(Operand),
    ParamBound(u16),

    // Environment
    LoadSlot(SlotRef),
    StoreSlot {
        slot: SlotRef,
        value: Operand,
    },

    // Expressions
    Unary {
        op: UnaryOp,
        value: Operand,
    },
    Binary {
        op: BinaryOp,
        lhs: Operand,
        rhs: Operand,
    },
    Truthy(Operand),
    Index {
        base: Operand,
        key: Operand,
    },
    GetAttr {
        base: Operand,
        attr: NameId,
        export: Option<ExportSlot>,
    },
    Slice {
        base: Operand,
        bounds: SliceBounds,
    },
    Format(Vec<FormatPart>),
    MakeList(Vec<Operand>),
    MakeMap(Vec<(Operand, Operand)>),
    CheckConstructHead(Operand),
    PrepareConstructHead {
        head: Operand,
        name: NameId,
    },
    Construct {
        head: ConstructHead,
        fields: Vec<(NameId, Operand)>,
    },
    MakeClosure(FunctionId),

    // Calls
    Call {
        callee: Operand,
        args: Vec<Operand>,
        kwargs: Vec<(NameId, Operand)>,
    },
    MethodCall {
        receiver: MethodReceiver,
        method: NameId,
        method_id: MethodId,
        method_flags: MethodFlags,
        args: Vec<Operand>,
        kwargs: Vec<(NameId, Operand)>,
        export: Option<ExportSlot>,
    },

    // Assignment / places
    AssignPlace {
        place: Place,
        value: Operand,
        op: Option<BinaryOp>,
    },

    // Patterns
    TestPattern {
        pattern: PatternId,
        value: Operand,
    },
    BindPattern {
        pattern: PatternId,
        value: Operand,
    },
    ResolveVariantHead {
        head: Operand,
        variant: NameId,
        fields: Vec<NameId>,
    },
    NoMatch(Operand),

    // Iteration / validation
    ValidateMapKey(Operand),
    ValidateEnumerate(Operand),
    RangePrepare {
        start: Operand,
        stop: Operand,
        step: Option<Operand>,
    },
    RangeNext {
        state: Operand,
    },
    IterPrepare {
        iter: Operand,
        slot: LocalId,
    },
    IterNext {
        slot: LocalId,
    },

    // Errors / flow instructions
    Raise {
        kind: NameId,
        message: NameId,
    },
    LoadUndefined(NameId),
    /// Convert and throw a value inside an active error region; the runtime
    /// error value flows through the attached error edge.
    Throw(Operand),

    // Guards and cleanup/safepoint markers
    Guard(Operand),
    Safepoint,
    /// Loop-backedge marker for a `continue` lexically inside a finally
    /// body that deliberately overrides a pending cancellation (SPEC 6.7).
    SafepointWaived,
    CleanupPoint(CleanupId),
    ClearRange {
        base: u32,
        end: u32,
    },
}

impl InstKind {
    /// Fixed effect set of this SSA operation variant.
    pub const fn effects(&self) -> Effects {
        match self {
            Self::Const(_)
            | Self::Clone(_)
            | Self::Drop(_)
            | Self::ParamBound(_)
            | Self::Truthy(_)
            | Self::RangeNext { .. } => Effects::PURE,

            Self::LoadSlot(_) => Effects::ENV_READ,
            Self::StoreSlot { .. } => Effects::WRITES_ENV,

            Self::Unary { .. } | Self::Binary { .. } => Effects::CAN_ERROR,
            Self::Index { .. } | Self::GetAttr { .. } => Effects::CAN_ERROR,
            Self::Slice { .. } => Effects::CAN_ERROR.union(Effects::ALLOCATES),
            Self::Format(_) => Effects::ALLOCATES,
            Self::MakeList(_) | Self::MakeClosure(_) => Effects::ALLOCATES,
            Self::MakeMap(_) => Effects::ALLOCATES.union(Effects::CAN_ERROR),
            Self::CheckConstructHead(_) => Effects::CAN_ERROR,
            Self::PrepareConstructHead { .. } => {
                Effects::CAN_ERROR.union(Effects::ALLOCATES).union(Effects::READS_ENV)
            }
            Self::Construct { .. } => Effects::CAN_ERROR.union(Effects::ALLOCATES),

            Self::Call { .. } | Self::MethodCall { .. } => Effects::CALL,

            Self::AssignPlace { .. } => Effects::PLACE_WRITE,

            Self::TestPattern { .. } => Effects::CAN_ERROR,
            Self::BindPattern { .. } => Effects::WRITES_ENV.union(Effects::CAN_ERROR),
            Self::ResolveVariantHead { .. } | Self::NoMatch(_) => Effects::CAN_ERROR,

            Self::ValidateMapKey(_) | Self::ValidateEnumerate(_) => Effects::CAN_ERROR,
            Self::RangePrepare { .. } => Effects::CAN_ERROR,
            Self::IterPrepare { .. } => Effects::CAN_ERROR.union(Effects::ALLOCATES),
            Self::IterNext { .. } => Effects::CALL,
            Self::Raise { .. } | Self::LoadUndefined(_) | Self::Throw(_) => Effects::CAN_ERROR,

            Self::Guard(_) => Effects::PURE,
            Self::Safepoint => Effects::SAFEPOINT.union(Effects::CAN_ERROR),
            Self::SafepointWaived => Effects::SAFEPOINT,
            Self::CleanupPoint(_) | Self::ClearRange { .. } => Effects::PURE,
        }
    }

    /// Number of results defined by this operation variant.
    pub const fn result_count(&self) -> usize {
        match self {
            Self::StoreSlot { .. }
            | Self::Drop(_)
            | Self::AssignPlace { .. }
            | Self::BindPattern { .. }
            | Self::ResolveVariantHead { .. }
            | Self::NoMatch(_)
            | Self::ValidateMapKey(_)
            | Self::ValidateEnumerate(_)
            | Self::CheckConstructHead(_)
            | Self::IterPrepare { .. }
            | Self::Raise { .. }
            | Self::Throw(_)
            | Self::Guard(_)
            | Self::Safepoint
            | Self::SafepointWaived
            | Self::CleanupPoint(_)
            | Self::ClearRange { .. } => 0,
            Self::PrepareConstructHead { .. } | Self::IterNext { .. } => 2,
            Self::RangeNext { .. } => 3,
            _ => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssa_operation_categories_have_expected_effects_and_counts() {
        let call = InstKind::Call {
            callee: Operand::Const(ConstId(0)),
            args: vec![Operand::Const(ConstId(1))],
            kwargs: Vec::new(),
        };
        assert!(call.effects().contains(Effects::CALLS));
        assert!(call.effects().contains(Effects::SAFEPOINT));
        assert!(call.effects().can_error());
        assert_eq!(call.result_count(), 1);

        assert_eq!(
            InstKind::Truthy(Operand::Value(ValueId(0))).effects(),
            Effects::PURE
        );
        assert_eq!(
            InstKind::Binary {
                op: BinaryOp::Add,
                lhs: Operand::Value(ValueId(0)),
                rhs: Operand::Const(ConstId(0)),
            }
            .effects(),
            Effects::CAN_ERROR
        );
        assert_eq!(
            InstKind::Safepoint.effects(),
            Effects::SAFEPOINT | Effects::CAN_ERROR
        );
        assert_eq!(InstKind::SafepointWaived.effects(), Effects::SAFEPOINT);
        assert_eq!(InstKind::CleanupPoint(CleanupId(0)).result_count(), 0);
        assert_eq!(
            InstKind::ClearRange { base: 2, end: 6 }.effects(),
            Effects::PURE
        );
        assert_eq!(
            InstKind::MakeMap(vec![(
                Operand::Const(ConstId(0)),
                Operand::Const(ConstId(1))
            )])
            .effects(),
            Effects::CAN_ERROR | Effects::ALLOCATES
        );
        assert_eq!(
            InstKind::StoreSlot {
                slot: SlotRef::Local(LocalId(0)),
                value: Operand::Const(ConstId(0)),
            }
            .result_count(),
            0
        );
        assert_eq!(
            InstKind::Clone(Operand::Value(ValueId(0))).result_count(),
            1
        );
        assert_eq!(InstKind::Drop(Operand::Value(ValueId(0))).result_count(), 0);

        let inst = Inst::new(InstKind::Const(ConstId(0)), vec![ValueId(0)], Line::new(7))
            .with_error_edge(BlockId(1));
        assert_eq!(inst.error_edge, Some(BlockId(1)));
        assert_eq!(inst.line.get(), 7);
        assert_eq!(inst.result_count(), 1);

        assert_eq!(InstKind::ParamBound(0).result_count(), 1);
        assert_eq!(InstKind::ParamBound(0).effects(), Effects::PURE);
        assert_eq!(
            InstKind::ValidateMapKey(Operand::Const(ConstId(0))).result_count(),
            0
        );
        assert_eq!(
            InstKind::PrepareConstructHead {
                head: Operand::Const(ConstId(0)),
                name: NameId(0),
            }
            .result_count(),
            2
        );
        assert_eq!(
            InstKind::RangeNext {
                state: Operand::Const(ConstId(0)),
            }
            .result_count(),
            3
        );
        assert_eq!(
            InstKind::IterNext { slot: LocalId(0) }.result_count(),
            2
        );
        assert_eq!(
            InstKind::Raise {
                kind: NameId(0),
                message: NameId(1),
            }
            .result_count(),
            0
        );
        assert_eq!(
            InstKind::LoadUndefined(NameId(0)).result_count(),
            1
        );
        assert_eq!(
            InstKind::MethodCall {
                receiver: MethodReceiver::Place(Place {
                    root: SlotRef::Local(LocalId(0)),
                    segments: Vec::new(),
                }),
                method: NameId(0),
                method_id: levitas_core::ops::MethodId::Append,
                method_flags: levitas_core::ops::MethodFlags::MUTATING_NAME,
                args: vec![Operand::Const(ConstId(0))],
                kwargs: Vec::new(),
                export: None,
            }
            .effects(),
            Effects::CALL
        );
        assert!(ValueClass::Unknown.is_linear());
    }
}
