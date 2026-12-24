//! Immutable compiled prototype objects and shared-program constants.

use levitas_core::Number;
use levitas_core::value::{EnumTypeVal, EnumVariantVal, MapVal, RecordTypeVal, Value};
use std::rc::Rc;

use super::*;

/// An immutable function (or module-top-level) code object.
#[derive(Debug, Clone)]
pub struct Proto {
    /// Interned once per proto at compile/program-share time so
    /// every closure created from this proto clones an Rc bump
    /// instead of a fresh String. The Send mirror
    /// SharedProto keeps a plain String.
    pub name: Option<Rc<str>>,
    pub is_function: bool,
    /// Async callable (SPEC 6.7): calling it returns an unstarted task
    /// instead of entering the frame. Root/module protos are false;
    /// top-level code still may `await` inside the root task.
    pub is_async: bool,
    pub flow_line_zero: bool,
    pub code: Vec<u32>,
    /// Direct word-to-line lookup table for the dispatch loop.
    pub lines: Vec<u32>,
    pub constants: Vec<Value>,
    pub names: Vec<String>,
    pub local_names: Vec<String>,
    pub capture_names: Vec<String>,
    pub capture_sources: Vec<CaptureSource>,
    pub params: Vec<ParamMeta>,
    pub self_slot: Option<u16>,
    /// Precomputed call metadata, derived from `params` at
    /// compile/share time so the call path never rescans `params`
    /// to decide bound-parameter bookkeeping. `required_until` is
    /// one past the last required parameter: with no keywords, a
    /// positional count at least this large proves nothing required
    /// is missing.
    pub required_until: u16,
    /// True only when the default prologue can consult
    /// `Frame::bound_params` (`OP_JUMP_IF_BOUND` / `OP_DEFAULT_CONST`
    /// are emitted only for parameters with defaults); otherwise
    /// call setup may skip bound-parameter storage entirely when
    /// no keywords need duplicate tracking.
    pub needs_bound_params: bool,
    /// True when compilation proved this proto's own body (or a
    /// nested closure capturing it) reads the self slot; the call
    /// path skips materializing the self value otherwise.
    pub reads_self: bool,
    pub local_count: u16,
    pub max_registers: u16,
    pub try_count: u16,
    pub exception_table: Vec<ExceptionHandler>,
    pub cmp_branches: Vec<CmpBranchMeta>,
    pub cmp_chains: Vec<CmpChainMeta>,
    pub value_branches: Vec<ValueBranchMeta>,
    pub pair_branches: Vec<PairBranchMeta>,
    pub index_paths: Vec<IndexPathMeta>,
    pub pattern_branches: Vec<PatternBranchMeta>,
    pub compound_globals: Vec<CompoundGlobalMeta>,
    pub bind_locals: Vec<BindLocalsMeta>,
    pub calls: Vec<CallMeta>,
    pub methods: Vec<MethodMeta>,
    pub assigns: Vec<AssignMeta>,
    pub list_srcs: Vec<ListSrcMeta>,
    pub map_srcs: Vec<MapSrcMeta>,
    pub constructs: Vec<ConstructMeta>,
    /// Prepared variant names interned at compile time: each
    /// execution borrows the name, never a String clone.
    pub prepares: Vec<Rc<str>>,
    /// Supplied field names for each prepare site, parallel to
    /// `prepares`, used to resolve the enum construction validation/
    /// index plan once per (site, enum type) at OP_CONSTRUCT_PREPARE.
    pub prepare_fields: Vec<Vec<String>>,
    pub slices: Vec<SliceMeta>,
    pub formats: Vec<FormatMeta>,
    pub attr_paths: Vec<AttrPathMeta>,
    pub attr_exports: Vec<AttrExportMeta>,
    pub index_computed: Vec<IndexComputedMeta>,
    pub binary_srcs: Vec<BinarySrcMeta>,
    pub raises: Vec<RaiseMeta>,
    pub patterns: Vec<PatternDesc>,
    pub variant_heads: Vec<VariantHeadMeta>,
    pub for_metas: Vec<ForMeta>,
    pub finally_metas: Vec<FinallyMeta>,
    pub children: Vec<usize>,
    /// Inlined-callee error cleanup ranges sorted by ascending start ip.
    pub inline_ranges: Vec<InlineRangeMeta>,
    /// Runtime global-callee identity guards for mutable module globals.
    pub inline_guards: Vec<InlineGuardMeta>,
}

impl Proto {
    /// Source line for the instruction word at `ip` from the direct
    /// word-to-line lookup table.
    #[inline]
    pub fn line_for(&self, ip: usize) -> usize {
        self.lines.get(ip).copied().unwrap_or(0) as usize
    }

    /// `(needs_bound_params, required_until)` for a parameter list,
    /// computed once when a proto is built (compiler finish /
    /// share rebuild) and read on every call.
    pub fn call_metadata(params: &[ParamMeta]) -> (bool, u16) {
        let has_defaults = params.iter().any(|p| p.has_default);
        let required_until = params.iter().rposition(|p| !p.has_default).map(|i| i + 1).unwrap_or(0);
        (has_defaults, required_until.min(u16::MAX as usize) as u16)
    }
}

/// Send representation of a proto constant (SPEC 10.7 program sharing):
/// compiled constants are simple literals, recursively all-literal
/// list/map containers, builtin references, and record/enum type
/// declarations, so a child isolate can rebuild its own local Rc-based
/// Value constants from this plain data on its thread, preserving proto
/// ids and per-constant type identity. Lists keep element order and maps
/// keep pair order (insertion order and first-key subtype are observable).
#[derive(Debug, Clone)]
pub enum SharedConstant {
    None,
    Bool(bool),
    Number(Number),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<SharedConstant>),
    Map(Vec<(SharedConstant, SharedConstant)>),
    BuiltinRef(&'static str),
    Builtin(String),
    RecordType { name: String, fields: Vec<String> },
    EnumType { name: String, variants: Vec<EnumVariantVal> },
}

impl SharedConstant {
    pub fn from_value(value: &Value) -> Self {
        match value {
            Value::None => SharedConstant::None,
            Value::Bool(b) => SharedConstant::Bool(*b),
            Value::Number(n) => SharedConstant::Number(*n),
            Value::Str(s) => SharedConstant::Str((**s).to_owned()),
            Value::Bytes(b) => SharedConstant::Bytes(b.as_slice().to_vec()),
            Value::List(items) => {
                SharedConstant::List(items.iter().map(Self::from_value).collect())
            }
            Value::Map(map) => SharedConstant::Map(
                map.pairs()
                    .iter()
                    .map(|(k, v)| (Self::from_value(k), Self::from_value(v)))
                    .collect(),
            ),
            Value::BuiltinRef(s) => SharedConstant::BuiltinRef(s),
            Value::Builtin(s) => SharedConstant::Builtin(s.clone()),
            Value::RecordType(t) => SharedConstant::RecordType { name: t.name().to_string(), fields: t.fields().to_vec() },
            Value::EnumType(t) => SharedConstant::EnumType {
                name: t.name().to_string(),
                variants: t.variants().iter().map(|v| EnumVariantVal::new(v.name(), v.fields().to_vec())).collect(),
            },
            other => panic!("unsupported constant in compiled prototype: {}", other.repr()),
        }
    }
    pub fn to_value(&self) -> Value {
        match self {
            SharedConstant::None => Value::None,
            SharedConstant::Bool(b) => Value::Bool(*b),
            SharedConstant::Number(n) => Value::Number(*n),
            SharedConstant::Str(s) => Value::str(s),
            SharedConstant::Bytes(b) => Value::bytes_from_slice(b),
            SharedConstant::List(items) => Value::list(items.iter().map(Self::to_value).collect()),
            SharedConstant::Map(pairs) => Value::Map(Rc::new(MapVal::new(
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_value(), v.to_value()))
                    .collect(),
            ))),
            SharedConstant::BuiltinRef(s) => Value::BuiltinRef(s),
            SharedConstant::Builtin(s) => Value::Builtin(s.clone()),
            SharedConstant::RecordType { name, fields } => {
                Value::RecordType(Rc::new(RecordTypeVal::new(name.clone(), fields.clone())))
            }
            SharedConstant::EnumType { name, variants } => {
                Value::EnumType(Rc::new(EnumTypeVal::new(
                    name.clone(),
                    variants.iter().map(|v| EnumVariantVal::new(v.name(), v.fields().to_vec())).collect(),
                )))
            }
        }
    }
}

/// Send mirror of PatternDesc for cross-thread program sharing.
#[derive(Debug, Clone)]
pub enum SharedPatternDesc {
    Wildcard,
    Binding { target: BindingTarget },
    Literal(SharedConstant),
    Invalid,
    List(Vec<SharedPatternDesc>),
    Variant {
        head_reg: u16,
        variant: String,
        fields: Vec<(String, SharedPatternDesc)>,
        meta_idx: u32,
        check_idx: u32,
    },
}

impl SharedPatternDesc {
    fn from_pattern(pattern: &PatternDesc) -> Self {
        match pattern {
            PatternDesc::Wildcard => SharedPatternDesc::Wildcard,
            PatternDesc::Binding { target } => SharedPatternDesc::Binding { target: target.clone() },
            PatternDesc::Literal(v) => SharedPatternDesc::Literal(SharedConstant::from_value(v)),
            PatternDesc::Invalid => SharedPatternDesc::Invalid,
            PatternDesc::List(items) => SharedPatternDesc::List(items.iter().map(Self::from_pattern).collect()),
            PatternDesc::Variant { head_reg, variant, fields, meta_idx, check_idx } => SharedPatternDesc::Variant {
                head_reg: *head_reg,
                variant: variant.clone(),
                fields: fields.iter().map(|(n, p)| (n.clone(), Self::from_pattern(p))).collect(),
                meta_idx: *meta_idx,
                check_idx: *check_idx,
            },
        }
    }
    fn to_pattern(self) -> PatternDesc {
        match self {
            SharedPatternDesc::Wildcard => PatternDesc::Wildcard,
            SharedPatternDesc::Binding { target } => PatternDesc::Binding { target },
            SharedPatternDesc::Literal(c) => PatternDesc::Literal(c.to_value()),
            SharedPatternDesc::Invalid => PatternDesc::Invalid,
            SharedPatternDesc::List(items) => PatternDesc::List(items.into_iter().map(Self::to_pattern).collect()),
            SharedPatternDesc::Variant { head_reg, variant, fields, meta_idx, check_idx } => PatternDesc::Variant {
                head_reg,
                variant,
                fields: fields.into_iter().map(|(n, p)| (n, p.to_pattern())).collect(),
                meta_idx,
                check_idx,
            },
        }
    }
}

/// A Proto in thread-shareable plain-data form (SPEC 10.7): every
/// field cloned, with Rc-based constants/patterns converted through
/// SharedConstant/SharedPatternDesc. Sending a program snapshot to
/// a child isolate thread and rebuilding local protos there preserves
/// proto ids/code identity while sharing no Rc heap state.
#[derive(Debug, Clone)]
pub struct SharedProto {
    pub name: Option<String>,
    pub is_function: bool,
    pub is_async: bool,
    pub flow_line_zero: bool,
    pub code: Vec<u32>,
    pub lines: Vec<u32>,
    pub constants: Vec<SharedConstant>,
    pub names: Vec<String>,
    pub local_names: Vec<String>,
    pub capture_names: Vec<String>,
    pub capture_sources: Vec<CaptureSource>,
    pub params: Vec<ParamMeta>,
    pub self_slot: Option<u16>,
    /// Call-path metadata input: the remaining precomputed
    /// call metadata is rederived from `params` in `into_proto`.
    pub reads_self: bool,
    pub local_count: u16,
    pub max_registers: u16,
    pub try_count: u16,
    pub exception_table: Vec<ExceptionHandler>,
    pub cmp_branches: Vec<CmpBranchMeta>,
    pub cmp_chains: Vec<CmpChainMeta>,
    pub value_branches: Vec<ValueBranchMeta>,
    pub pair_branches: Vec<PairBranchMeta>,
    pub index_paths: Vec<IndexPathMeta>,
    pub pattern_branches: Vec<PatternBranchMeta>,
    pub compound_globals: Vec<CompoundGlobalMeta>,
    pub bind_locals: Vec<BindLocalsMeta>,
    pub calls: Vec<CallMeta>,
    pub methods: Vec<MethodMeta>,
    pub assigns: Vec<AssignMeta>,
    pub list_srcs: Vec<ListSrcMeta>,
    pub map_srcs: Vec<MapSrcMeta>,
    pub constructs: Vec<ConstructMeta>,
    pub prepares: Vec<String>,
    pub prepare_fields: Vec<Vec<String>>,
    pub slices: Vec<SliceMeta>,
    pub formats: Vec<FormatMeta>,
    pub attr_paths: Vec<AttrPathMeta>,
    pub attr_exports: Vec<AttrExportMeta>,
    pub index_computed: Vec<IndexComputedMeta>,
    pub binary_srcs: Vec<BinarySrcMeta>,
    pub raises: Vec<RaiseMeta>,
    pub patterns: Vec<SharedPatternDesc>,
    pub variant_heads: Vec<VariantHeadMeta>,
    pub for_metas: Vec<ForMeta>,
    pub finally_metas: Vec<FinallyMeta>,
    pub children: Vec<usize>,
    /// Inlined-callee error cleanup ranges sorted by ascending start ip.
    pub inline_ranges: Vec<InlineRangeMeta>,
    /// Runtime global-callee identity guards for mutable module globals.
    pub inline_guards: Vec<InlineGuardMeta>,
}

impl Proto {
    pub fn to_shared(&self) -> SharedProto {
        SharedProto {
            name: self.name.as_ref().map(|name| (**name).to_string()),
            is_function: self.is_function,
            is_async: self.is_async,
            flow_line_zero: self.flow_line_zero,
            code: self.code.clone(),
            lines: self.lines.clone(),
            constants: self.constants.iter().map(SharedConstant::from_value).collect(),
            names: self.names.clone(),
            local_names: self.local_names.clone(),
            capture_names: self.capture_names.clone(),
            capture_sources: self.capture_sources.clone(),
            params: self.params.clone(),
            self_slot: self.self_slot,
            reads_self: self.reads_self,
            local_count: self.local_count,
            max_registers: self.max_registers,
            try_count: self.try_count,
            exception_table: self.exception_table.clone(),
            cmp_branches: self.cmp_branches.clone(),
            cmp_chains: self.cmp_chains.clone(),
            value_branches: self.value_branches.clone(),
            pair_branches: self.pair_branches.clone(),
            index_paths: self.index_paths.clone(),
            pattern_branches: self.pattern_branches.clone(),
            compound_globals: self.compound_globals.clone(),
            bind_locals: self.bind_locals.clone(),
            calls: self.calls.clone(),
            methods: self.methods.clone(),
            assigns: self.assigns.clone(),
            list_srcs: self.list_srcs.clone(),
            map_srcs: self.map_srcs.clone(),
            constructs: self.constructs.clone(),
            prepares: self.prepares.iter().map(|p| (**p).to_string()).collect(),
            prepare_fields: self.prepare_fields.clone(),
            slices: self.slices.clone(),
            formats: self.formats.clone(),
            attr_paths: self.attr_paths.clone(),
            attr_exports: self.attr_exports.clone(),
            index_computed: self.index_computed.clone(),
            binary_srcs: self.binary_srcs.clone(),
            raises: self.raises.clone(),
            patterns: self.patterns.iter().map(SharedPatternDesc::from_pattern).collect(),
            variant_heads: self.variant_heads.clone(),
            for_metas: self.for_metas.clone(),
            finally_metas: self.finally_metas.clone(),
            children: self.children.clone(),
            inline_ranges: self.inline_ranges.clone(),
            inline_guards: self.inline_guards.clone(),
        }
    }
}

impl SharedProto {
    pub fn into_proto(self) -> Proto {
        let (needs_bound_params, required_until) = Proto::call_metadata(&self.params);
        Proto {
            name: self.name.map(|name| Rc::from(name.as_str())),
            is_function: self.is_function,
            is_async: self.is_async,
            flow_line_zero: self.flow_line_zero,
            code: self.code,
            lines: self.lines,
            constants: self.constants.iter().map(|c| c.to_value()).collect(),
            names: self.names,
            local_names: self.local_names,
            capture_names: self.capture_names,
            capture_sources: self.capture_sources,
            params: self.params,
            self_slot: self.self_slot,
            required_until,
            needs_bound_params,
            reads_self: self.reads_self,
            local_count: self.local_count,
            max_registers: self.max_registers,
            try_count: self.try_count,
            exception_table: self.exception_table,
            cmp_branches: self.cmp_branches,
            cmp_chains: self.cmp_chains,
            value_branches: self.value_branches,
            pair_branches: self.pair_branches,
            index_paths: self.index_paths,
            pattern_branches: self.pattern_branches,
            compound_globals: self.compound_globals,
            bind_locals: self.bind_locals,
            calls: self.calls,
            methods: self.methods,
            assigns: self.assigns,
            list_srcs: self.list_srcs,
            map_srcs: self.map_srcs,
            constructs: self.constructs,
            prepares: self.prepares.iter().map(|p| Rc::from(p.as_str())).collect(),
            prepare_fields: self.prepare_fields,
            slices: self.slices,
            formats: self.formats,
            attr_paths: self.attr_paths,
            attr_exports: self.attr_exports,
            index_computed: self.index_computed,
            binary_srcs: self.binary_srcs,
            raises: self.raises,
            patterns: self.patterns.into_iter().map(SharedPatternDesc::to_pattern).collect(),
            variant_heads: self.variant_heads,
            for_metas: self.for_metas,
            finally_metas: self.finally_metas,
            children: self.children,
            inline_ranges: self.inline_ranges,
            inline_guards: self.inline_guards,
        }
    }
}
