//! Structured HIR data model (IR.md).
//!
//! HIR is line-, effect-, and ownership-aware while remaining structured:
//! mutable locals/globals/captures are environment operations until SSA
//! promotion, and control flow keeps its source shape.

use super::*;
use levitas_core::ops::{BinaryOp, MethodFlags, MethodId, UnaryOp};
use std::collections::HashMap;

pub mod from_ast;

/// One HIR function (or module/root snippet).
#[derive(Debug, Clone)]
pub struct HirFunction {
    pub name: String,
    pub is_function: bool,
    pub is_async: bool,
    /// Source-derived runtime type-test descriptor for the explicit result
    /// annotation of this function (used by `task<T>` refinement); inferred
    /// or generic results leave it empty.
    pub return_type_test: Option<TypeTestDesc>,
    pub flow_line_zero: bool,
    pub repl_result: bool,
    pub params: Vec<ParamDecl>,
    pub self_slot: Option<LocalId>,
    pub local_decls: Vec<LocalDecl>,
    pub capture_sources: Vec<CaptureSource>,
    /// Capture names in capture-index order (for diagnostics/legacy mirror).
    pub capture_names: Vec<String>,
    pub body: Region,
    pub children: Vec<HirFunction>,
    pub constants: Vec<Constant>,
    pub names: Vec<String>,
    pub patterns: Vec<Pattern>,
    pub cleanups: Vec<CleanupPoint>,
    /// Ownership class annotated for every defined value in this function.
    pub value_classes: HashMap<ValueId, ValueClass>,
}

impl HirFunction {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            is_function: false,
            is_async: false,
            return_type_test: None,
            flow_line_zero: false,
            repl_result: false,
            params: Vec::new(),
            self_slot: None,
            local_decls: Vec::new(),
            capture_sources: Vec::new(),
            capture_names: Vec::new(),
            body: Region::default(),
            children: Vec::new(),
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

/// Structured statement sequence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Region {
    pub stmts: Vec<HirStmt>,
}

impl Region {
    pub fn new(stmts: Vec<HirStmt>) -> Self {
        Self { stmts }
    }

    pub fn is_empty(&self) -> bool {
        self.stmts.is_empty()
    }
}

/// Local/global/import/pattern binding target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindTarget {
    Slot(ValueTarget),
    Pattern(PatternId),
}

/// Guard expression evaluation region for one match arm (evaluated after
/// the pattern matched/bound, before the arm body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirMatchGuard {
    pub region: Region,
    pub value: Operand,
    pub line: Line,
}

/// One `match` arm (pattern + optional guard region + body region).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirMatchArm {
    pub pattern: PatternId,
    pub guard: Option<HirMatchGuard>,
    pub body: Region,
    /// Expression-arm result, if this arm produces a value.
    pub result: Option<Operand>,
    /// Source line of the arm's result continuation (expression result or
    /// block fallthrough `none`).
    pub result_line: Line,
}

/// How `ForEnumerate` binds its per-iteration index/item pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnumerateBind {
    /// Bind the materialized `[index, item]` pair list to the whole pattern.
    Pair(BindTarget),
    /// Bind index and item separately (direct two-element destructuring).
    Direct {
        index: BindTarget,
        value: BindTarget,
    },
}

/// Structured HIR statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirStmt {
    /// A single semantic operation that may define values and/or have effects.
    Inst(HirInst),
    /// Local/global/import/pattern binding from zero or more value insts.
    Bind {
        line: Line,
        target: BindTarget,
        value_insts: Vec<HirInst>,
    },
    If {
        line: Line,
        cond: Operand,
        then_region: Region,
        else_region: Region,
    },
    While {
        line: Line,
        cond: Operand,
        body: Region,
    },
    /// Primitive iteration form (iterable evaluated once, body per item).
    For {
        line: Line,
        pattern: PatternId,
        iter: Operand,
        body: Region,
    },
    /// High-level counted loop, normalized away before SSA construction.
    ForRange {
        line: Line,
        /// Source line of the `range(...)` call (validation diagnostics).
        iter_line: Line,
        target: BindTarget,
        start: Operand,
        stop: Operand,
        step: Option<Operand>,
        body: Region,
    },
    /// High-level enumerate loop, normalized away before SSA construction.
    ForEnumerate {
        line: Line,
        /// Source line of the `enumerate(...)` call (validation diagnostics).
        iter_line: Line,
        bind: EnumerateBind,
        iter: Operand,
        body: Region,
    },
    /// High-level match, normalized into decision flow / binds.
    Match {
        line: Line,
        scrutinee: Operand,
        arms: Vec<HirMatchArm>,
        /// Destination for expression match results; `None` for a statement.
        result: Option<BindTarget>,
    },
    Try {
        line: Line,
        try_region: Region,
        catch_binding: Option<BindTarget>,
        catch_region: Option<Region>,
        finally_region: Option<Region>,
    },
    Return {
        value: Option<Operand>,
        line: Line,
    },
    /// Root REPL trailing-expression result returned from the root frame.
    ReplResult {
        value: Operand,
        line: Line,
    },
    Break {
        line: Line,
    },
    Continue {
        line: Line,
    },
    Throw {
        value: Operand,
        line: Line,
    },
    /// Source-derived cleanup/drop boundary marker.
    Cleanup(CleanupId),
    /// Inlined body bookkeeping with its cleanup range id.
    InlineRegion {
        callee: NameId,
        body: Region,
        cleanup: CleanupId,
    },
}

/// A HIR operation with its results and source line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirInst {
    pub kind: HirInstKind,
    pub results: Vec<ValueId>,
    pub line: Line,
}

impl HirInst {
    pub fn new(kind: HirInstKind, results: Vec<ValueId>, line: Line) -> Self {
        Self {
            kind,
            results,
            line,
        }
    }

    pub fn effects(&self) -> Effects {
        self.kind.effects()
    }

    pub fn result_count(&self) -> usize {
        self.kind.result_count()
    }
}

/// Orthogonal HIR semantic operation set (no bytecode encoding dependencies).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirInstKind {
    // Values
    Const(ConstId),
    List(Vec<Operand>),
    Map(Vec<(Operand, Operand)>),
    MakeClosure(FunctionId),

    // Environment
    LoadLocal(LocalId),
    StoreLocal {
        local: LocalId,
        value: Operand,
    },
    LoadCapture(CaptureIdx),
    LoadGlobal(GlobalSlot),
    StoreGlobal {
        global: GlobalSlot,
        value: Operand,
    },
    LoadImport {
        slot: ImportSlot,
        name: NameId,
    },
    LoadName(NameId),
    LoadUndefined(NameId),
    ParamBound(u16),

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
        /// Optional statically resolved frozen module-export slot.
        export: Option<ExportSlot>,
    },
    Slice {
        base: Operand,
        bounds: SliceBounds,
    },
    Format(Vec<FormatPart>),
    CheckConstructHead(Operand),
    PrepareConstructHead {
        head: Operand,
        name: NameId,
    },
    Construct {
        head: ConstructHead,
        fields: Vec<(NameId, Operand)>,
    },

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
    Await(Operand),

    // Assignment / places
    AssignPlace {
        place: Place,
        value: Operand,
        op: Option<BinaryOp>,
    },
    ReadPlace(Place),

    // Patterns (structural)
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

    // Errors / flow
    Raise {
        kind: NameId,
        message: NameId,
    },
    Throw(Operand),
}

impl HirInstKind {
    /// Fixed effect set of this HIR operation variant.
    pub const fn effects(&self) -> Effects {
        match self {
            Self::Const(_) | Self::ParamBound(_) => Effects::PURE,
            Self::List(_) | Self::MakeClosure(_) => Effects::ALLOCATES,
            // Dynamic map keys are validated separately before their value;
            // construction itself can still reject a NaN-containing key.
            Self::Map(_) => Effects::ALLOCATES.union(Effects::CAN_ERROR),

            Self::LoadLocal(_) | Self::LoadCapture(_) | Self::LoadGlobal(_) => Effects::ENV_READ,
            Self::StoreLocal { .. } | Self::StoreGlobal { .. } => Effects::WRITES_ENV,
            Self::LoadImport { .. } => Effects::READS_ENV,
            Self::LoadName(_) => Effects::ENV_READ,
            Self::LoadUndefined(_) => Effects::CAN_ERROR,

            Self::Unary { .. } | Self::Binary { .. } => Effects::CAN_ERROR,
            Self::Truthy(_) => Effects::PURE,
            Self::Index { .. } | Self::GetAttr { .. } => Effects::CAN_ERROR,
            Self::Slice { .. } => Effects::CAN_ERROR.union(Effects::ALLOCATES),
            Self::Format(_) => Effects::ALLOCATES,
            Self::CheckConstructHead(_) => Effects::CAN_ERROR,
            Self::PrepareConstructHead { .. } => {
                Effects::CAN_ERROR.union(Effects::ALLOCATES).union(Effects::READS_ENV)
            }
            Self::Construct { .. } => Effects::CAN_ERROR.union(Effects::ALLOCATES),

            Self::Call { .. } | Self::MethodCall { .. } => Effects::CALL,
            Self::Await(_) => Effects::AWAIT,

            Self::AssignPlace { .. } => Effects::PLACE_WRITE,
            Self::ReadPlace(_) => Effects::ENV_READ,

            Self::TestPattern { .. } => Effects::PURE,
            Self::BindPattern { .. } => Effects::WRITES_ENV.union(Effects::CAN_ERROR),
            Self::ResolveVariantHead { .. } | Self::NoMatch(_) => Effects::CAN_ERROR,

            Self::ValidateMapKey(_) | Self::ValidateEnumerate(_) => Effects::CAN_ERROR,
            Self::RangePrepare { .. } => Effects::CAN_ERROR,
            Self::RangeNext { .. } => Effects::PURE,

            Self::Raise { .. } | Self::Throw(_) => Effects::CAN_ERROR,
        }
    }

    /// Number of results defined by this operation variant.
    pub const fn result_count(&self) -> usize {
        match self {
            Self::StoreLocal { .. }
            | Self::StoreGlobal { .. }
            | Self::AssignPlace { .. }
            | Self::BindPattern { .. }
            | Self::ResolveVariantHead { .. }
            | Self::NoMatch(_)
            | Self::ValidateMapKey(_)
            | Self::ValidateEnumerate(_)
            | Self::CheckConstructHead(_)
            | Self::Raise { .. }
            | Self::Throw(_) => 0,
            Self::PrepareConstructHead { .. } => 2,
            Self::RangeNext { .. } => 3,
            _ => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use levitas_core::value::Value;

    #[test]
    fn hir_function_models_structured_control_and_effects() {
        let mut func = HirFunction::new("demo");
        func.is_function = true;
        func.is_async = true;
        func.local_decls = vec![LocalDecl { name: "x".into() }];
        func.params = vec![ParamDecl { default: None,
            name: "x".into(),
            local: LocalId(0),
            has_default: false,
        }];
        func.names = vec!["x".into(), "Point".into(), "boom".into()];
        func.constants = vec![Value::Bool(true)];
        func.patterns = vec![Pattern::Wildcard];
        func.cleanups = vec![CleanupPoint {
            line: Line::new(4),
            base: 0,
            end: 4,
        }];
        for (value, class) in [
            (ValueId(0), ValueClass::Scalar),
            (ValueId(1), ValueClass::Owned),
            (ValueId(2), ValueClass::Scalar),
            (ValueId(3), ValueClass::SharedHandle),
        ] {
            func.annotate_value(value, class);
        }

        let load = HirInst::new(
            HirInstKind::LoadLocal(LocalId(0)),
            vec![ValueId(0)],
            Line::new(1),
        );
        let truthy = HirInst::new(
            HirInstKind::Truthy(Operand::Value(ValueId(0))),
            vec![ValueId(2)],
            Line::new(1),
        );
        let call = HirInst::new(
            HirInstKind::Call {
                callee: Operand::Value(ValueId(0)),
                args: vec![Operand::Const(ConstId(0))],
                kwargs: vec![(NameId(0), Operand::Value(ValueId(1)))],
            },
            vec![ValueId(3)],
            Line::new(2),
        );
        let await_inst = HirInst::new(
            HirInstKind::Await(Operand::Value(ValueId(3))),
            vec![ValueId(1)],
            Line::new(3),
        );
        let binary = HirInst::new(
            HirInstKind::Binary {
                op: BinaryOp::Add,
                lhs: Operand::Const(ConstId(0)),
                rhs: Operand::Value(ValueId(0)),
            },
            vec![ValueId(1)],
            Line::new(3),
        );
        let cleanup = HirStmt::Cleanup(CleanupId(0));

        let then_region = Region::new(vec![
            HirStmt::Inst(binary.clone()),
            HirStmt::Return { value: Some(Operand::Value(ValueId(1))), line: Line::INTERNAL },
        ]);
        let body = Region::new(vec![
            HirStmt::Inst(load.clone()),
            HirStmt::If { line: Line::INTERNAL,
                cond: Operand::Value(ValueId(0)),
                then_region,
                else_region: Region::default(),
            },
            HirStmt::While { line: Line::INTERNAL,
                cond: Operand::Value(ValueId(0)),
                body: Region::new(vec![HirStmt::Inst(call.clone()), cleanup]),
            },
            HirStmt::Try { line: Line::INTERNAL,
                try_region: Region::new(vec![HirStmt::Inst(await_inst.clone())]),
                catch_binding: Some(BindTarget::Slot(ValueTarget::Local(LocalId(0)))),
                catch_region: Some(Region::default()),
                finally_region: Some(Region::default()),
            },
            HirStmt::InlineRegion {
                callee: NameId(0),
                body: Region::new(vec![HirStmt::Inst(truthy.clone())]),
                cleanup: CleanupId(0),
            },
        ]);
        func.body = body;

        assert!(func.value_class(ValueId(3)) == Some(ValueClass::SharedHandle));
        assert_eq!(load.effects(), Effects::ENV_READ);
        assert_eq!(truthy.effects(), Effects::PURE);
        assert!(call.effects().contains(Effects::CALLS));
        assert!(call.effects().contains(Effects::SAFEPOINT));
        assert!(call.effects().can_error());
        assert_eq!(await_inst.effects(), Effects::AWAIT);
        assert!(binary.effects().can_error());
        assert_eq!(binary.line.get(), 3);
        assert_eq!(binary.result_count(), 1);
        assert_eq!(
            HirInstKind::Map(vec![(
                Operand::Const(ConstId(0)),
                Operand::Const(ConstId(0))
            )])
            .effects(),
            Effects::CAN_ERROR | Effects::ALLOCATES
        );
        assert_eq!(
            HirInstKind::Throw(Operand::Const(ConstId(0))).result_count(),
            0
        );

        match &func.body.stmts[1] {
            HirStmt::If { then_region, .. } => {
                assert!(matches!(then_region.stmts[0], HirStmt::Inst(_)));
            }
            other => panic!("expected If, got {other:?}"),
        }
        assert!(matches!(func.body.stmts[2], HirStmt::While { .. }));
        assert!(matches!(func.body.stmts[3], HirStmt::Try { .. }));
        assert!(matches!(func.body.stmts[4], HirStmt::InlineRegion { .. }));
    }
}
