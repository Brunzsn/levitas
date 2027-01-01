//! Scalar local promotion and scalar value-class refinement.
//!
//! Local variables are environment slots in HIR/SSA. This pass proves which
//! locals can only ever hold non-linear scalar values (numbers, booleans,
//! none, interned scalar descriptors), refines the ownership class of the
//! corresponding `LoadSlot` results and of scalar-only arithmetic results to
//! `Scalar`, removes the now-unnecessary `Drop`/`Clone` scaffolding, and
//! promotes those locals into block-parameter SSA values.
//!
//! Promotion is deliberately conservative:
//! - captured locals, self slots, iteration-state slots, range-state locals,
//!   pattern targets/roots, and locals mutated as places are never promoted;
//! - a load is only rewritten when the local is definitely initialized on
//!   every incoming path (preserving the runtime uninitialized-local error);
//! - values are only passed through ordinary terminator edges (landing pads
//!   and await-resume blocks have fixed single-parameter contracts);
//! - only scalar (non-linear) values are promoted, so ownership ordering and
//!   deterministic cleanup are untouched.

use super::super::{CFunction, InstKind, Terminator};
use super::super::super::*;
use super::util;
use levitas_core::ops::{BinaryOp, MethodId, UnaryOp};
use levitas_core::value::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Merge repeated scalar `LoadSlot` reads of an unmodified local within a
/// straight-line block. The second load cannot produce a new diagnostic
/// because the first load already succeeded, and the local is not captured
/// or written in between.
fn merge_repeated_scalar_local_loads(function: &mut CFunction) -> usize {
    let pattern_values = util::pattern_referenced_values(function);
    let captured = &function.captured_locals;
    let value_classes = &function.value_classes;
    let mut replacements: HashMap<ValueId, Operand> = HashMap::new();
    let mut last_load: HashMap<LocalId, ValueId> = HashMap::new();
    let mut removed_any = false;
    for block in &mut function.blocks {
        last_load.clear();
        let old = std::mem::take(&mut block.insts);
        block.insts.reserve(old.len());
        for inst in old {
            let mut keep = true;
            match &inst.kind {
                InstKind::LoadSlot(SlotRef::Local(local))
                    if inst.results.len() == 1
                        && value_classes.get(&inst.results[0]) == Some(&ValueClass::Scalar)
                        && !captured.contains(local)
                        && !pattern_values.contains(&inst.results[0]) =>
                {
                    let result = inst.results[0];
                    if let Some(&previous) = last_load.get(local) {
                        replacements.insert(result, Operand::Value(previous));
                        keep = false;
                        removed_any = true;
                    } else {
                        last_load.insert(*local, result);
                    }
                }
                InstKind::StoreSlot {
                    slot: SlotRef::Local(local),
                    ..
                }
                | InstKind::AssignPlace {
                    place: Place {
                        root: SlotRef::Local(local),
                        ..
                    },
                    ..
                } => {
                    last_load.remove(local);
                }
                InstKind::MethodCall {
                    receiver: MethodReceiver::Place(place),
                    ..
                } => {
                    if let SlotRef::Local(local) = place.root {
                        last_load.remove(&local);
                    }
                }
                InstKind::IterPrepare { slot, .. } | InstKind::IterNext { slot } => {
                    last_load.remove(slot);
                }
                InstKind::TestPattern { .. }
                | InstKind::BindPattern { .. }
                | InstKind::CleanupPoint(_)
                | InstKind::ClearRange { .. } => {
                    last_load.clear();
                }
                _ => {}
            }
            if keep {
                block.insts.push(inst);
            }
        }
    }
    if removed_any {
        let replacements = canonical_replacements(&replacements);
        util::substitute_operands(function, &replacements);
    }
    replacements.len()
}
/// Summary of one scalar analysis/promotion run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScalarStats {
    pub locals_promoted: usize,
    pub loads_eliminated: usize,
    pub stores_eliminated: usize,
    pub values_refined: usize,
    pub drops_eliminated: usize,
    pub clones_eliminated: usize,
    pub block_params_added: usize,
}

impl ScalarStats {
    pub fn changed(&self) -> bool {
        self.locals_promoted != 0
            || self.loads_eliminated != 0
            || self.stores_eliminated != 0
            || self.values_refined != 0
            || self.drops_eliminated != 0
            || self.clones_eliminated != 0
            || self.block_params_added != 0
    }

    pub fn add(&mut self, other: Self) {
        self.locals_promoted += other.locals_promoted;
        self.loads_eliminated += other.loads_eliminated;
        self.stores_eliminated += other.stores_eliminated;
        self.values_refined += other.values_refined;
        self.drops_eliminated += other.drops_eliminated;
        self.clones_eliminated += other.clones_eliminated;
        self.block_params_added += other.block_params_added;
    }
}

fn const_is_scalar(value: &Value) -> bool {
    matches!(
        value,
        Value::None
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Builtin(_)
            | Value::BuiltinRef(_)
            | Value::EnumType(_)
            | Value::RecordType(_)
    )
}

fn operand_is_scalar(
    operand: Operand,
    constants: &[Constant],
    scalar_values: &[bool],
) -> bool {
    match operand {
        Operand::Const(id) => constants.get(id.index()).is_some_and(const_is_scalar),
        Operand::Value(value) => scalar_values
            .get(value.index())
            .copied()
            .unwrap_or(false),
    }
}

fn const_value_class(value: &Value) -> ValueClass {
    match value {
        Value::Number(_)
        | Value::Bool(_)
        | Value::None
        | Value::Builtin(_)
        | Value::BuiltinRef(_)
        | Value::EnumType(_)
        | Value::RecordType(_) => ValueClass::Scalar,
        Value::Cell(_) | Value::Task(_) | Value::Channel(_) => ValueClass::SharedHandle,
        _ => ValueClass::Owned,
    }
}

fn method_id_returns_scalar(id: MethodId) -> bool {
    matches!(
        id,
        MethodId::Length
            | MethodId::Index
            | MethodId::Count
            | MethodId::Contains
            | MethodId::Has
            | MethodId::Find
            | MethodId::StartsWith
            | MethodId::EndsWith
            | MethodId::Append
            | MethodId::Push
            | MethodId::Extend
            | MethodId::Insert
            | MethodId::Clear
            | MethodId::Set
            | MethodId::Reverse
            | MethodId::Sort
            | MethodId::Close
    )
}

fn receiver_known_owned(
    receiver: &MethodReceiver,
    function: &CFunction,
    owned_locals: &[bool],
) -> bool {
    match receiver {
        MethodReceiver::Value(Operand::Const(id)) => function
            .constants
            .get(id.index())
            .is_some_and(|value| const_value_class(value) == ValueClass::Owned),
        MethodReceiver::Value(Operand::Value(value)) => {
            function.value_class(*value) == Some(ValueClass::Owned)
        }
        MethodReceiver::Place(place) => {
            place.segments.is_empty()
                && matches!(place.root, SlotRef::Local(local)
                    if owned_locals.get(local.index()).copied().unwrap_or(false))
        }
    }
}

/// Locals whose every plain assignment is a value statically classified
/// `Owned` and that are not parameter/self slots or pattern targets. Such
/// slots hold built-in containers/records/closures (not host values), which
/// makes name-resolved method result classes safe to classify.
fn infer_owned_locals(function: &CFunction) -> Vec<bool> {
    let n = function.locals.len();
    let mut excluded = vec![false; n];
    for param in &function.param_decls {
        if let Some(flag) = excluded.get_mut(param.local.index()) {
            *flag = true;
        }
    }
    if let Some(self_slot) = infer_self_slot(function) {
        if let Some(flag) = excluded.get_mut(self_slot.index()) {
            *flag = true;
        }
    }
    let mut stored: Vec<Vec<Operand>> = vec![Vec::new(); n];
    let mut has_write = vec![false; n];
    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::StoreSlot {
                    slot: SlotRef::Local(local),
                    value,
                } => {
                    if local.index() < n {
                        stored[local.index()].push(*value);
                        has_write[local.index()] = true;
                    }
                }
                InstKind::StoreSlot { .. } => {}
                InstKind::AssignPlace { place, value, op } => {
                    if let SlotRef::Local(local) = place.root {
                        if local.index() < n {
                            if op.is_none() && place.segments.is_empty() {
                                stored[local.index()].push(*value);
                            } else if op.is_some() {
                                excluded[local.index()] = true;
                            }
                            has_write[local.index()] = true;
                        }
                    }
                }
                InstKind::IterPrepare { slot, .. } | InstKind::IterNext { slot } => {
                    if let Some(flag) = excluded.get_mut(slot.index()) {
                        *flag = true;
                    }
                }
                InstKind::TestPattern { pattern, .. } | InstKind::BindPattern { pattern, .. } => {
                    if let Some(pattern) = function.patterns.get(pattern.index()) {
                        exclude_pattern_locals(pattern, &mut excluded);
                    }
                }
                _ => {}
            }
        }
    }
    let mut owned = vec![false; n];
    for local in 0..n {
        if excluded[local] || !has_write[local] || stored[local].is_empty() {
            continue;
        }
        let all_owned = stored[local].iter().all(|operand| match operand {
            Operand::Const(id) => function
                .constants
                .get(id.index())
                .is_some_and(|value| const_value_class(value) == ValueClass::Owned),
            Operand::Value(value) => {
                function.value_class(*value) == Some(ValueClass::Owned)
            }
        });
        owned[local] = all_owned;
    }
    owned
}

fn builtin_call_returns_scalar(
    name: &str,
    args: &[Operand],
    constants: &[Constant],
    scalar_values: &[bool],
) -> bool {
    match name {
        "length" | "integer" | "float" | "boolean" | "abs" | "now" | "print" => true,
        "min" | "max" => {
            !args.is_empty()
                && args
                    .iter()
                    .all(|&arg| operand_is_scalar(arg, constants, scalar_values))
        }
        _ => false,
    }
}

fn is_simple_local_store(kind: &InstKind, local: LocalId) -> Option<Operand> {
    match kind {
        InstKind::StoreSlot {
            slot: SlotRef::Local(slot),
            value,
        } if *slot == local => Some(*value),
        InstKind::AssignPlace { place, value, op }
            if op.is_none()
                && place.segments.is_empty()
                && place.root == SlotRef::Local(local) =>
        {
            Some(*value)
        }
        _ => None,
    }
}

fn is_any_local_load(kind: &InstKind, local: LocalId) -> bool {
    matches!(kind, InstKind::LoadSlot(SlotRef::Local(slot)) if *slot == local)
}

fn infer_self_slot(function: &CFunction) -> Option<LocalId> {
    if !function.is_function
        || function.name.is_empty()
        || function.name == "<function>"
        || function.name == "<module>"
    {
        return None;
    }
    function
        .locals
        .first()
        .is_some_and(|local| local.name == function.name)
        .then_some(LocalId(0))
}

fn exclude_pattern_locals(pattern: &Pattern, excluded: &mut [bool]) {
    match pattern {
        Pattern::Wildcard | Pattern::Literal(_) | Pattern::TypeTest(_) => {}
        Pattern::Bind(target) => {
            if let ValueTarget::Local(local) = target {
                if let Some(flag) = excluded.get_mut(local.index()) {
                    *flag = true;
                }
            }
        }
        Pattern::TypedBind { target, .. } => {
            if let ValueTarget::Local(local) = target {
                if let Some(flag) = excluded.get_mut(local.index()) {
                    *flag = true;
                }
            }
        }
        Pattern::List(items) => {
            for item in items {
                exclude_pattern_locals(item, excluded);
            }
        }
        Pattern::Variant {
            root,
            fields,
            ..
        } => {
            if let PatternHeadRoot::Slot(SlotRef::Local(local)) = root {
                if let Some(flag) = excluded.get_mut(local.index()) {
                    *flag = true;
                }
            }
            for (_, field) in fields {
                exclude_pattern_locals(field, excluded);
            }
        }
    }
}

struct InitialScan {
    excluded: Vec<bool>,
    stores: Vec<Vec<Operand>>,
}

fn scan_locals(function: &CFunction) -> InitialScan {
    let n_locals = function.locals.len();
    let mut excluded = vec![false; n_locals];

    for local in &function.captured_locals {
        if let Some(flag) = excluded.get_mut(local.index()) {
            *flag = true;
        }
    }
    if let Some(self_slot) = infer_self_slot(function) {
        if let Some(flag) = excluded.get_mut(self_slot.index()) {
            *flag = true;
        }
    }

    // Collect referenced patterns and load-result definitions first.
    let pattern_values = util::pattern_referenced_values(function);
    let mut load_locals: HashMap<ValueId, LocalId> = HashMap::new();
    for block in &function.blocks {
        for inst in &block.insts {
            if let InstKind::LoadSlot(SlotRef::Local(local)) = &inst.kind {
                if let Some(&result) = inst.results.first() {
                    load_locals.insert(result, *local);
                }
            }
        }
    }
    for value in &pattern_values {
        if let Some(local) = load_locals.get(value) {
            if let Some(flag) = excluded.get_mut(local.index()) {
                *flag = true;
            }
        }
    }

    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::IterPrepare { slot, .. } | InstKind::IterNext { slot } => {
                    if let Some(flag) = excluded.get_mut(slot.index()) {
                        *flag = true;
                    }
                }
                InstKind::RangeNext {
                    state: Operand::Value(value),
                } => {
                    if let Some(local) = load_locals.get(value) {
                        if let Some(flag) = excluded.get_mut(local.index()) {
                            *flag = true;
                        }
                    }
                }
                InstKind::AssignPlace { place, op, .. } => {
                    if let SlotRef::Local(local) = place.root {
                        if !place.segments.is_empty() || op.is_some() {
                            if let Some(flag) = excluded.get_mut(local.index()) {
                                *flag = true;
                            }
                        }
                    }
                }
                InstKind::MethodCall {
                    receiver: MethodReceiver::Place(place),
                    ..
                } => {
                    if let SlotRef::Local(local) = place.root {
                        if let Some(flag) = excluded.get_mut(local.index()) {
                            *flag = true;
                        }
                    }
                }
                InstKind::TestPattern { pattern, .. } | InstKind::BindPattern { pattern, .. } => {
                    if let Some(pattern) = function.patterns.get(pattern.index()) {
                        exclude_pattern_locals(pattern, &mut excluded);
                    }
                }
                _ => {}
            }
        }
    }

    let mut stores: Vec<Vec<Operand>> = vec![Vec::new(); n_locals];
    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::StoreSlot {
                    slot: SlotRef::Local(local),
                    value,
                } => {
                    if let Some(list) = stores.get_mut(local.index()) {
                        list.push(*value);
                    }
                }
                InstKind::AssignPlace { place, value, op }
                    if op.is_none()
                        && place.segments.is_empty()
                        && matches!(place.root, SlotRef::Local(_)) =>
                {
                    if let SlotRef::Local(local) = place.root {
                        if let Some(list) = stores.get_mut(local.index()) {
                            list.push(*value);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    InitialScan { excluded, stores }
}

fn max_value_id(function: &CFunction) -> u32 {
    let mut max = 0u32;
    for (value, _) in &function.value_classes {
        max = max.max(value.0);
    }
    for block in &function.blocks {
        for &value in &block.params {
            max = max.max(value.0);
        }
        for inst in &block.insts {
            for &value in &inst.results {
                max = max.max(value.0);
            }
        }
    }
    max
}

/// Recompute scalar ownership classes, remove scalar Drop/Clone scaffolding,
/// and promote provably-scalar locals to SSA values.
pub fn optimize_scalars(function: &mut CFunction) -> ScalarStats {
    let mut stats = ScalarStats::default();
    if function.blocks.is_empty() {
        return stats;
    }

    let InitialScan { excluded, stores } = scan_locals(function);
    let n_locals = function.locals.len();
    let mut active: Vec<bool> = (0..n_locals)
        .map(|l| !excluded[l] && !stores[l].is_empty())
        .collect();
    if !active.iter().any(|&flag| flag) {
        return stats;
    }

    let max_value = max_value_id(function) as usize;
    let owned_locals = infer_owned_locals(function);
    let mut scalar_values = vec![false; max_value + 1];

    let (active, scalar_values) = loop {
        scalar_values.fill(false);
        for (value, class) in &function.value_classes {
            if *class == ValueClass::Scalar && value.index() < scalar_values.len() {
                scalar_values[value.index()] = true;
            }
        }
        loop {
            let mut changed = false;
            for block in &function.blocks {
                for inst in &block.insts {
                    if inst.results.len() != 1 || inst.kind.result_count() != 1 {
                        continue;
                    }
                    let result = inst.results[0];
                    if result.index() >= scalar_values.len() || scalar_values[result.index()] {
                        continue;
                    }
                    let is_scalar = match &inst.kind {
                        InstKind::Const(id) => function
                            .constants
                            .get(id.index())
                            .is_some_and(const_is_scalar),
                        InstKind::LoadSlot(SlotRef::Local(local)) => {
                            active.get(local.index()).copied().unwrap_or(false)
                        }
                        InstKind::Unary { op, .. } => *op != UnaryOp::Await,
                        InstKind::Binary { op, lhs, rhs } => match op {
                            // Successful Add with one scalar operand must be
                            // Number + Number (owned String/List/Bytes
                            // concatenation requires both operands owned).
                            BinaryOp::Add => {
                                operand_is_scalar(*lhs, &function.constants, &scalar_values)
                                    || operand_is_scalar(
                                        *rhs,
                                        &function.constants,
                                        &scalar_values,
                                    )
                            }
                            // Mul can repeat an owned operand by a scalar
                            // count, so both operands must be scalar for a
                            // scalar result.
                            BinaryOp::Mul => {
                                operand_is_scalar(*lhs, &function.constants, &scalar_values)
                                    && operand_is_scalar(
                                        *rhs,
                                        &function.constants,
                                        &scalar_values,
                                    )
                            }
                            _ => true,
                        },
                        InstKind::Truthy(_)
                        | InstKind::TestPattern { .. }
                        | InstKind::ParamBound(_) => true,
                        InstKind::Clone(operand) => {
                            operand_is_scalar(*operand, &function.constants, &scalar_values)
                        }
                        InstKind::MethodCall {
                            receiver,
                            method_id,
                            ..
                        } => {
                            method_id_returns_scalar(*method_id)
                                && receiver_known_owned(
                                    receiver,
                                    function,
                                    &owned_locals,
                                )
                        }
                        InstKind::Call {
                            callee: Operand::Const(id),
                            args,
                            ..
                        } => function.constants.get(id.index()).is_some_and(|value| {
                            let name = match value {
                                Value::BuiltinRef(name) => Some(*name),
                                Value::Builtin(name) => Some(name.as_str()),
                                _ => None,
                            };
                            name.is_some_and(|name| {
                                builtin_call_returns_scalar(
                                    name,
                                    args,
                                    &function.constants,
                                    &scalar_values,
                                )
                            })
                        }),
                        _ => false,
                    };
                    if is_scalar {
                        scalar_values[result.index()] = true;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        let mut removed = false;
        for local in 0..n_locals {
            if !active[local] {
                continue;
            }
            if stores[local].iter().any(|&value| {
                !operand_is_scalar(value, &function.constants, &scalar_values)
            }) {
                active[local] = false;
                removed = true;
            }
        }
        if !removed {
            break (active, scalar_values);
        }
    };

    // Refine ownership classes of values proven scalar.
    let mut refine = Vec::new();
    for block in &function.blocks {
        for inst in &block.insts {
            for &value in &inst.results {
                if value.index() < scalar_values.len()
                    && scalar_values[value.index()]
                    && function.value_class(value) == Some(ValueClass::Unknown)
                {
                    refine.push(value);
                }
            }
        }
    }
    for value in refine {
        function.annotate_value(value, ValueClass::Scalar);
        stats.values_refined += 1;
    }

    // Remove Drop instructions whose operand is now known scalar.
    let classes = function.value_classes.clone();
    for block in &mut function.blocks {
        let before = block.insts.len();
        block.insts.retain(|inst| {
            !matches!(
                &inst.kind,
                InstKind::Drop(Operand::Value(value))
                    if classes.get(value).copied() == Some(ValueClass::Scalar)
            )
        });
        stats.drops_eliminated += before - block.insts.len();
    }

    // Replace scalar Clone results with their source operand and remove the
    // clones.
    let pattern_values = util::pattern_referenced_values(function);
    let mut clone_results: HashSet<ValueId> = HashSet::new();
    let mut replacements: HashMap<ValueId, Operand> = HashMap::new();
    for block in &function.blocks {
        for inst in &block.insts {
            if let InstKind::Clone(operand) = &inst.kind {
                if inst.results.len() == 1 {
                    let result = inst.results[0];
                    if !pattern_values.contains(&result)
                        && operand_is_scalar(*operand, &function.constants, &scalar_values)
                        && function.value_class(result) == Some(ValueClass::Scalar)
                    {
                        replacements.insert(result, *operand);
                        clone_results.insert(result);
                    }
                }
            }
        }
    }
    if !replacements.is_empty() {
        let replacements = canonical_replacements(&replacements);
        util::substitute_operands(function, &replacements);
        for block in &mut function.blocks {
            let before = block.insts.len();
            block.insts.retain(|inst| {
                !(matches!(&inst.kind, InstKind::Clone(_))
                    && inst.results.iter().any(|value| clone_results.contains(value)))
            });
            stats.clones_eliminated += before - block.insts.len();
        }
    }

    // Promote active locals one at a time (later locals may reference values
    // produced by earlier promotions in stores, still scalar).
    for local in 0..n_locals {
        if !active[local] {
            continue;
        }
        if let Some(promoted) = promote_local(function, LocalId(local as u16)) {
            stats.locals_promoted += 1;
            stats.loads_eliminated += promoted.loads;
            stats.stores_eliminated += promoted.stores;
            stats.block_params_added += promoted.params;
        }
    }

    // Forward still-materialized scalar locals through available stored
    // values, merge same-block duplicate loads, and delete stores to locals
    // whose loads have all been replaced.
    let forwarded = forward_scalar_local_loads(function, &active);
    stats.loads_eliminated += forwarded.loads;
    stats.stores_eliminated += forwarded.stores;

    stats.loads_eliminated += merge_repeated_scalar_local_loads(function);

    // Removing a repeated, forwarded, or promoted LoadSlot instruction can
    // orphan a dedicated error-edge cleanup bridge. Prune unreachable targets
    // so the driver verifies a closed CFG after this pass.
    super::cfg::prune_unreachable(function);

    stats
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Avail {
    Top,
    Known(Operand),
    None,
}

fn avail_meet(current: Avail, incoming: Avail) -> Avail {
    match (current, incoming) {
        (Avail::Top, other) | (other, Avail::Top) => other,
        (Avail::None, _) | (_, Avail::None) => Avail::None,
        (Avail::Known(a), Avail::Known(b)) => {
            if a == b {
                Avail::Known(a)
            } else {
                Avail::None
            }
        }
    }
}

/// Follow a replacement chain to its final operand. Replacement edges are
/// acyclic by construction (each points at a value defined before the
/// replaced definition), but bound the walk by the map size so a malformed
/// cycle cannot loop forever.
fn resolve_operand(operand: Operand, replacements: &HashMap<ValueId, Operand>) -> Operand {
    let mut current = operand;
    for _ in 0..=replacements.len() {
        match current {
            Operand::Value(value) => match replacements.get(&value) {
                Some(&next) => current = next,
                None => break,
            },
            Operand::Const(_) => break,
        }
    }
    current
}

/// Flatten replacement chains so callers can substitute in a single pass
/// without leaving uses pointing at replaced (possibly removed) definitions.
/// Later insertions can extend a chain after an earlier mapping was recorded,
/// so every mapping is resolved against the complete map. Intermediate nodes
/// are memoized so long chains still collapse in linear work.
fn canonical_replacements(
    replacements: &HashMap<ValueId, Operand>,
) -> HashMap<ValueId, Operand> {
    let mut canonical: HashMap<ValueId, Operand> = HashMap::with_capacity(replacements.len());
    for (&value, &replacement) in replacements {
        if canonical.contains_key(&value) {
            continue;
        }
        let mut current = replacement;
        let mut path = Vec::new();
        let mut steps = 0usize;
        while let Operand::Value(next) = current {
            if let Some(&resolved) = canonical.get(&next) {
                current = resolved;
                break;
            }
            let Some(&following) = replacements.get(&next) else {
                break;
            };
            if steps >= replacements.len() {
                break;
            }
            steps += 1;
            path.push(next);
            current = following;
        }
        for visited in path {
            canonical.insert(visited, current);
        }
        canonical.insert(value, current);
    }
    canonical
}

fn transfer_local_state(
    function: &CFunction,
    kind: &InstKind,
    state: &mut [Avail],
    tracked: &[Option<usize>],
) {
    let tracked_len = tracked.len();
    match kind {
        InstKind::StoreSlot {
            slot: SlotRef::Local(local),
            value,
        } => {
            if local.index() < tracked_len {
                if let Some(index) = tracked[local.index()] {
                    state[index] = if util::operand_is_non_linear(function, *value) {
                        Avail::Known(*value)
                    } else {
                        Avail::None
                    };
                }
            }
        }
        InstKind::AssignPlace { place, value, op } => {
            if let SlotRef::Local(local) = place.root {
                if local.index() < tracked_len {
                    if let Some(index) = tracked[local.index()] {
                        state[index] = if op.is_none()
                            && place.segments.is_empty()
                            && util::operand_is_non_linear(function, *value)
                        {
                            Avail::Known(*value)
                        } else {
                            Avail::None
                        };
                    }
                }
            }
        }
        InstKind::MethodCall {
            receiver: MethodReceiver::Place(place),
            ..
        } => {
            if let SlotRef::Local(local) = place.root {
                if local.index() < tracked_len {
                    if let Some(index) = tracked[local.index()] {
                        state[index] = Avail::None;
                    }
                }
            }
        }
        InstKind::BindPattern { pattern, .. } => {
            if let Some(pattern) = function.patterns.get(pattern.index()) {
                // Pattern binding may write any local target; a conservative
                // all-locals kill keeps the transfer function simple.
                let mut bound = false;
                pattern_mentions_local(pattern, &mut bound);
                if bound {
                    for value in state {
                        *value = Avail::None;
                    }
                }
            }
        }
        _ => {}
    }
}

fn pattern_mentions_local(pattern: &Pattern, found: &mut bool) {
    match pattern {
        Pattern::Bind(ValueTarget::Local(_)) => *found = true,
        Pattern::List(items) => {
            for item in items {
                pattern_mentions_local(item, found);
            }
        }
        Pattern::Variant { fields, .. } => {
            for (_, field) in fields {
                pattern_mentions_local(field, found);
            }
        }
        _ => {}
    }
}

fn explicit_successors(term: &Terminator) -> Vec<BlockId> {
    let mut out = Vec::new();
    match term {
        Terminator::Jump(target, _) => out.push(*target),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            out.push(then_target.0);
            out.push(else_target.0);
        }
        Terminator::Switch { cases, default, .. } => {
            for case in cases {
                out.push(case.target);
            }
            out.push(default.0);
        }
        _ => {}
    }
    out
}

struct Forwarded {
    loads: usize,
    stores: usize,
}

fn forward_scalar_local_loads(function: &mut CFunction, active: &[bool]) -> Forwarded {
    let n = function.blocks.len();
    if n == 0 {
        return Forwarded { loads: 0, stores: 0 };
    }
    let n_locals = function.locals.len();
    let mut tracked: Vec<usize> = Vec::new();
    let mut tracked_index: Vec<Option<usize>> = vec![None; n_locals];
    for local in 0..n_locals {
        if active.get(local).copied().unwrap_or(false) {
            tracked_index[local] = Some(tracked.len());
            tracked.push(local);
        }
    }
    if tracked.is_empty() {
        return Forwarded { loads: 0, stores: 0 };
    }
    let tracked_len = tracked.len();
    let implicit = implicit_edge_targets(function);
    let entry = function.entry.index();

    let mut in_states: Vec<Vec<Avail>> =
        vec![vec![Avail::Top; tracked_len]; n];
    for bi in 0..n {
        if bi == entry || implicit[bi] {
            for state in &mut in_states[bi] {
                *state = Avail::None;
            }
        }
    }

    loop {
        let mut changed = false;
        for bi in 0..n {
            let mut out = in_states[bi].clone();
            for inst in &function.blocks[bi].insts {
                transfer_local_state(function, &inst.kind, &mut out, &tracked_index);
            }
            let successors = explicit_successors(&function.blocks[bi].term);
            for target in successors {
                let ti = target.index();
                if ti >= n || ti == entry || implicit[ti] {
                    continue;
                }
                for (index, &value) in out.iter().enumerate() {
                    let merged = avail_meet(in_states[ti][index], value);
                    if merged != in_states[ti][index] {
                        in_states[ti][index] = merged;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    let pattern_values = util::pattern_referenced_values(function);
    let mut replacements: HashMap<ValueId, Operand> = HashMap::new();
    let mut removed_loads: HashSet<ValueId> = HashSet::new();
    for bi in 0..n {
        let mut state = in_states[bi].clone();
        for inst in &function.blocks[bi].insts {
            match &inst.kind {
                InstKind::LoadSlot(SlotRef::Local(local)) => {
                    if inst.results.len() != 1 {
                        continue;
                    }
                    let result = inst.results[0];
                    let Some(index) = tracked_index.get(local.index()).copied().flatten() else {
                        continue;
                    };
                    if function.value_class(result) != Some(ValueClass::Scalar) {
                        continue;
                    }
                    let known = match state[index] {
                        Avail::Known(value) => Some(resolve_operand(value, &replacements)),
                        Avail::Top | Avail::None => None,
                    };
                    if let Some(value) = known {
                        if !pattern_values.contains(&result) && value != Operand::Value(result) {
                            replacements.insert(result, value);
                            removed_loads.insert(result);
                        }
                    }
                }
                other => {
                    // Mirror the dataflow transfer while resolving values
                    // produced earlier in this block.
                    match other {
                        InstKind::StoreSlot {
                            slot: SlotRef::Local(local),
                            value,
                        } => {
                            if let Some(index) = tracked_index.get(local.index()).copied().flatten() {
                                let resolved = resolve_operand(*value, &replacements);
                                state[index] = if util::operand_is_non_linear(function, resolved) {
                                    Avail::Known(resolved)
                                } else {
                                    Avail::None
                                };
                            }
                        }
                        InstKind::AssignPlace { place, value, op } => {
                            if let SlotRef::Local(local) = place.root {
                                if let Some(index) =
                                    tracked_index.get(local.index()).copied().flatten()
                                {
                                    let resolved = resolve_operand(*value, &replacements);
                                    state[index] = if op.is_none()
                                        && place.segments.is_empty()
                                        && util::operand_is_non_linear(function, resolved)
                                    {
                                        Avail::Known(resolved)
                                    } else {
                                        Avail::None
                                    };
                                }
                            }
                        }
                        _ => {
                            transfer_local_state(
                                function,
                                other,
                                &mut state,
                                &tracked_index,
                            );
                        }
                    }
                }
            }
        }
    }

    let loads = removed_loads.len();
    if !replacements.is_empty() {
        let replacements = canonical_replacements(&replacements);
        util::substitute_operands(function, &replacements);
        for block in &mut function.blocks {
            block.insts.retain(|inst| {
                !(matches!(inst.kind, InstKind::LoadSlot(SlotRef::Local(_)))
                    && inst.results.iter().any(|value| removed_loads.contains(value)))
            });
        }
    }

    // Delete dead simple stores to tracked scalar locals with no remaining
    // loads (they are non-captured and never used through patterns/places).
    let mut has_load = vec![false; n_locals];
    for block in &function.blocks {
        for inst in &block.insts {
            if let InstKind::LoadSlot(SlotRef::Local(local)) = &inst.kind {
                if let Some(slot) = has_load.get_mut(local.index()) {
                    *slot = true;
                }
            }
        }
    }
    let mut stores = 0usize;
    for local in 0..n_locals {
        if !active.get(local).copied().unwrap_or(false) || has_load[local] {
            continue;
        }
        let local_id = LocalId(local as u16);
        for block in &mut function.blocks {
            let before = block.insts.len();
            block.insts.retain(|inst| {
                is_simple_local_store(&inst.kind, local_id).is_none()
            });
            stores += before - block.insts.len();
        }
    }

    Forwarded { loads, stores }
}

struct Promotion {
    loads: usize,
    stores: usize,
    params: usize,
}

fn term_targets(term: &Terminator, mut visit: impl FnMut(BlockId)) {
    match term {
        Terminator::Jump(target, _) => visit(*target),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            visit(then_target.0);
            visit(else_target.0);
        }
        Terminator::Switch { cases, default, .. } => {
            for case in cases {
                visit(case.target);
            }
            visit(default.0);
        }
        Terminator::Await {
            resume, error_edge, ..
        } => {
            visit(resume.0);
            if let Some(target) = error_edge {
                visit(*target);
            }
        }
        Terminator::Return(_)
        | Terminator::Flow { .. }
        | Terminator::Throw { .. }
        | Terminator::Unreachable => {}
    }
}

fn implicit_edge_targets(function: &CFunction) -> Vec<bool> {
    let n = function.blocks.len();
    let mut implicit = vec![false; n];
    for block in &function.blocks {
        for inst in &block.insts {
            if let Some(target) = inst.error_edge {
                if let Some(slot) = implicit.get_mut(target.index()) {
                    *slot = true;
                }
            }
        }
        if let Terminator::Await {
            resume, error_edge, ..
        } = &block.term
        {
            if let Some(slot) = implicit.get_mut(resume.0.index()) {
                *slot = true;
            }
            if let Some(target) = error_edge {
                if let Some(slot) = implicit.get_mut(target.index()) {
                    *slot = true;
                }
            }
        }
    }
    implicit
}

fn block_has_implicit_incoming(function: &CFunction, target: usize) -> bool {
    implicit_edge_targets(function)
        .get(target)
        .copied()
        .unwrap_or(false)
}

struct EdgeSite {
    from: usize,
    kind: EdgeKind,
}

#[derive(Clone, Copy)]
enum EdgeKind {
    Jump,
    BranchThen,
    BranchElse,
    SwitchCase(usize),
    SwitchDefault,
}

fn explicit_predecessor_edges(function: &CFunction, target: BlockId) -> Vec<EdgeSite> {
    let mut sites = Vec::new();
    for (from, block) in function.blocks.iter().enumerate() {
        match &block.term {
            Terminator::Jump(next, _) if *next == target => {
                sites.push(EdgeSite {
                    from,
                    kind: EdgeKind::Jump,
                });
            }
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                if then_target.0 == target {
                    sites.push(EdgeSite {
                        from,
                        kind: EdgeKind::BranchThen,
                    });
                }
                if else_target.0 == target {
                    sites.push(EdgeSite {
                        from,
                        kind: EdgeKind::BranchElse,
                    });
                }
            }
            Terminator::Switch { cases, default, .. } => {
                for (index, case) in cases.iter().enumerate() {
                    if case.target == target {
                        sites.push(EdgeSite {
                            from,
                            kind: EdgeKind::SwitchCase(index),
                        });
                    }
                }
                if default.0 == target {
                    sites.push(EdgeSite {
                        from,
                        kind: EdgeKind::SwitchDefault,
                    });
                }
            }
            _ => {}
        }
    }
    sites
}

fn push_edge_arg(term: &mut Terminator, kind: EdgeKind, arg: Operand) -> bool {
    match (term, kind) {
        (Terminator::Jump(_, args), EdgeKind::Jump) => {
            args.push(arg);
            true
        }
        (Terminator::Branch { then_target, .. }, EdgeKind::BranchThen) => {
            then_target.1.push(arg);
            true
        }
        (Terminator::Branch { else_target, .. }, EdgeKind::BranchElse) => {
            else_target.1.push(arg);
            true
        }
        (Terminator::Switch { cases, .. }, EdgeKind::SwitchCase(index)) => {
            if let Some(case) = cases.get_mut(index) {
                case.args.push(arg);
                true
            } else {
                false
            }
        }
        (Terminator::Switch { default, .. }, EdgeKind::SwitchDefault) => {
            default.1.push(arg);
            true
        }
        _ => false,
    }
}

fn promote_local(function: &mut CFunction, local: LocalId) -> Option<Promotion> {
    let n = function.blocks.len();
    if n == 0 {
        return None;
    }

    let mut stores: Vec<Vec<(usize, Operand)>> = vec![Vec::new(); n];
    let mut loads: Vec<Vec<(usize, ValueId)>> = vec![Vec::new(); n];
    for (bi, block) in function.blocks.iter().enumerate() {
        for (ii, inst) in block.insts.iter().enumerate() {
            if let Some(value) = is_simple_local_store(&inst.kind, local) {
                stores[bi].push((ii, value));
            } else if is_any_local_load(&inst.kind, local) {
                if inst.results.len() != 1 {
                    return None;
                }
                loads[bi].push((ii, inst.results[0]));
            } else if instruction_mentions_local(&inst.kind, local) {
                return None;
            }
        }
    }
    let total_stores: usize = stores.iter().map(Vec::len).sum();
    if total_stores == 0 {
        return None;
    }
    let single_store = total_stores == 1;

    let has_loads = loads.iter().any(|list| !list.is_empty());
    let entry = function.entry.index();
    if entry >= n {
        return None;
    }

    // Must-defined analysis with per-instruction exceptional edges.
    let mut in_def = vec![true; n];
    in_def[entry] = false;
    loop {
        let mut out_def = vec![false; n];
        for b in 0..n {
            out_def[b] = in_def[b] || !stores[b].is_empty();
        }
        let mut new_in = vec![true; n];
        new_in[entry] = false;
        for (bi, block) in function.blocks.iter().enumerate() {
            term_targets(&block.term, |target| {
                let ti = target.index();
                if ti < n {
                    new_in[ti] &= out_def[bi];
                }
            });
            for (ii, inst) in block.insts.iter().enumerate() {
                if let Some(target) = inst.error_edge {
                    let ti = target.index();
                    if ti < n {
                        let state_before = in_def[bi]
                            || stores[bi].first().is_some_and(|&(idx, _)| idx < ii);
                        new_in[ti] &= state_before;
                    }
                }
            }
        }
        if new_in == in_def {
            break;
        }
        in_def = new_in;
    }

    for (bi, block_loads) in loads.iter().enumerate() {
        for &(ii, _) in block_loads {
            let defined = in_def[bi] || stores[bi].first().is_some_and(|&(idx, _)| idx < ii);
            if !defined {
                return None;
            }
        }
    }

    // A single defining store has one SSA value everywhere its loads are
    // definitely initialized: substitute it directly without introducing
    // block parameters (this keeps immutable/loop-invariant locals free).
    if single_store {
        let value = stores
            .iter()
            .flat_map(|list| list.iter())
            .next()
            .map(|(_, value)| *value)?;
        if loads
            .iter()
            .flatten()
            .any(|&(_, result)| value == Operand::Value(result))
        {
            return None;
        }
        let mut replacements = HashMap::new();
        let mut load_count = 0usize;
        for block_loads in &loads {
            for &(_, result) in block_loads {
                replacements.insert(result, value);
                load_count += 1;
            }
        }
        if !replacements.is_empty() {
            let replacements = canonical_replacements(&replacements);
            util::substitute_operands(function, &replacements);
        }
        for bi in 0..n {
            function.blocks[bi].insts.retain(|inst| {
                is_simple_local_store(&inst.kind, local).is_none()
                    && !is_any_local_load(&inst.kind, local)
            });
        }
        return Some(Promotion {
            loads: load_count,
            stores: 1,
            params: 0,
        });
    }

    // Liveness over blocks including exceptional/await edges and mid-block
    // error exits.
    let mut live_in = vec![false; n];
    loop {
        let mut changed = false;
        for bi in (0..n).rev() {
            let block = &function.blocks[bi];
            let mut live = false;
            term_targets(&block.term, |target| {
                if let Some(&target_live) = live_in.get(target.index()) {
                    live |= target_live;
                }
            });
            let block_stores = &stores[bi];
            let block_loads = &loads[bi];
            let mut store_cursor = block_stores.len();
            let mut load_cursor = block_loads.len();
            for ii in (0..block.insts.len()).rev() {
                let inst = &block.insts[ii];
                let error_live = inst
                    .error_edge
                    .and_then(|target| live_in.get(target.index()).copied())
                    .unwrap_or(false);
                let is_store =
                    store_cursor > 0 && block_stores[store_cursor - 1].0 == ii;
                if is_store {
                    store_cursor -= 1;
                }
                let is_load = load_cursor > 0 && block_loads[load_cursor - 1].0 == ii;
                if is_load {
                    load_cursor -= 1;
                }
                if is_store {
                    live = error_live;
                } else if is_load {
                    live = true;
                } else {
                    live |= error_live;
                }
            }
            if live != live_in[bi] {
                live_in[bi] = live;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Entry entry-block liveness cannot be represented by a new parameter.
    if live_in[entry] {
        return None;
    }
    // Implicit landing pads / await resume blocks have a fixed single-param
    // contract; if the local is live into one, skip promotion of this local.
    let implicit = implicit_edge_targets(function);
    for bi in 0..n {
        if live_in[bi] && implicit[bi] {
            return None;
        }
    }

    let mut param_blocks: Vec<Option<ValueId>> = vec![None; n];
    let mut next_value = max_value_id(function) + 1;
    let mut planned_params = 0usize;
    for bi in 0..n {
        if bi == entry || !live_in[bi] {
            continue;
        }
        let target = BlockId(bi as u32);
        let sites = explicit_predecessor_edges(function, target);
        if sites.is_empty() {
            return None;
        }
        let mut preds: BTreeSet<usize> = BTreeSet::new();
        for site in &sites {
            preds.insert(site.from);
        }
        if preds.len() > 1 {
            // Promoting a loop-carried local into an SSA block parameter on a
            // loop header adds phi copies on the back-edge; the LIR peephole
            // already keeps such mutable locals in a single frame register.
            // Diamond joins inside a loop (no back-edge predecessor) are fine.
            if sites
                .iter()
                .any(|site| block_dominates(function, bi, site.from))
            {
                return None;
            }
            let value = ValueId(next_value);
            if next_value == u32::MAX {
                return None;
            }
            next_value += 1;
            param_blocks[bi] = Some(value);
            planned_params += 1;
        }
    }
    // Source-level mutable scalar locals crossing a control-flow join stay
    // in their direct local frame register. LIR folds single-use loads and
    // stores into that register, whereas block-parameter promotion adds
    // edge-copy trampolines on branches feeding the join. Compiler hidden
    // temporaries still promote so expression-result joins stay value-SSA.
    if planned_params > 0
        && function
            .locals
            .get(local.index())
            .is_some_and(|decl| !decl.name.starts_with('<'))
    {
        return None;
    }

    // Track the current SSA value of the local in each block.
    // None means "no known value" (initial/uninitialized); Some(operand) is
    // the value held after the most recent store.
    let mut entry_value: Vec<Option<Operand>> = vec![None; n];
    for bi in 0..n {
        if let Some(param) = param_blocks[bi] {
            entry_value[bi] = Some(Operand::Value(param));
        }
    }
    let mut end_value: Vec<Option<Operand>> = vec![None; n];
    let mut block_ready = vec![false; n];
    let mut replacements: HashMap<ValueId, Operand> = HashMap::new();
    let mut load_count = 0usize;
    let mut store_count = 0usize;
    let mut progress = true;
    let explicit_single_pred = |bi: usize| -> Option<usize> {
        if bi == entry {
            return None;
        }
        let sites = explicit_predecessor_edges(function, BlockId(bi as u32));
        let mut preds: BTreeSet<usize> = BTreeSet::new();
        for site in &sites {
            preds.insert(site.from);
        }
        if preds.len() == 1 {
            preds.into_iter().next()
        } else {
            None
        }
    };
    while progress {
        progress = false;
        for bi in 0..n {
            if block_ready[bi] {
                continue;
            }
            let can_process = if bi == entry {
                true
            } else if param_blocks[bi].is_some() {
                true
            } else if !live_in[bi] {
                // The old value is dead on entry; any load before a store
                // would have made the block live-in, so starting from None is
                // exact for the observed uses.
                true
            } else {
                explicit_single_pred(bi)
                    .map(|pred| block_ready[pred])
                    .unwrap_or(false)
            };
            if !can_process {
                continue;
            }
            if bi != entry
                && param_blocks[bi].is_none()
                && live_in[bi]
            {
                if let Some(pred) = explicit_single_pred(bi) {
                    entry_value[bi] =
                        end_value[pred].map(|value| resolve_operand(value, &replacements));
                } else {
                    return None;
                }
            }
            let block = &function.blocks[bi];
            let mut current = entry_value[bi];
            for ii in 0..block.insts.len() {
                let inst = &block.insts[ii];
                if let Some(value) = is_simple_local_store(&inst.kind, local) {
                    current = Some(resolve_operand(value, &replacements));
                    store_count += 1;
                } else if is_any_local_load(&inst.kind, local) {
                    let replacement = resolve_operand(current?, &replacements);
                    let result = inst.results[0];
                    replacements.insert(result, replacement);
                    load_count += 1;
                }
            }
            end_value[bi] = current;
            block_ready[bi] = true;
            progress = true;
        }
    }
    if !block_ready.iter().all(|&ready| ready) {
        return None;
    }
    if has_loads && replacements.is_empty() && load_count == 0 {
        return None;
    }

    let replacements = canonical_replacements(&replacements);

    // Resolve arguments for every incoming edge of every planned parameter.
    let mut edge_args: Vec<(usize, EdgeKind, Operand)> = Vec::new();
    for bi in 0..n {
        if param_blocks[bi].is_none() {
            continue;
        }
        let target = BlockId(bi as u32);
        for site in explicit_predecessor_edges(function, target) {
            let arg = resolve_operand(end_value[site.from]?, &replacements);
            edge_args.push((site.from, site.kind, arg));
        }
    }

    // --- commit mutation -------------------------------------------------
    if !replacements.is_empty() {
        util::substitute_operands(function, &replacements);
    }
    for bi in 0..n {
        if let Some(param) = param_blocks[bi] {
            function.blocks[bi].params.push(param);
            function.annotate_value(param, ValueClass::Scalar);
        }
    }
    for (from, kind, arg) in edge_args {
        if !push_edge_arg(&mut function.blocks[from].term, kind, arg) {
            return None;
        }
    }
    for bi in 0..n {
        function.blocks[bi].insts.retain(|inst| {
            is_simple_local_store(&inst.kind, local).is_none()
                && !is_any_local_load(&inst.kind, local)
        });
    }

    Some(Promotion {
        loads: load_count,
        stores: store_count,
        params: planned_params,
    })
}

fn block_dominates(function: &CFunction, dominator: usize, target: usize) -> bool {
    if dominator == target {
        return true;
    }
    let n = function.blocks.len();
    let entry = function.entry.index();
    if dominator == entry {
        return true;
    }
    let mut seen = vec![false; n];
    let mut stack = vec![entry];
    while let Some(bi) = stack.pop() {
        if bi == target {
            return false;
        }
        if bi >= n || bi == dominator || seen[bi] {
            continue;
        }
        seen[bi] = true;
        let block = &function.blocks[bi];
        let mut visit = |target: BlockId| {
            if target.index() < n && !seen[target.index()] {
                stack.push(target.index());
            }
        };
        term_targets(&block.term, &mut visit);
        for inst in &block.insts {
            if let Some(t) = inst.error_edge {
                visit(t);
            }
        }
    }
    true
}

fn instruction_mentions_local(kind: &InstKind, local: LocalId) -> bool {
    let mut found = false;
    match kind {
        InstKind::LoadSlot(SlotRef::Local(l)) if *l == local => found = true,
        InstKind::StoreSlot {
            slot: SlotRef::Local(l),
            ..
        } if *l == local => found = true,
        InstKind::AssignPlace { place, .. } if place.root == SlotRef::Local(local) => {
            found = true
        }
        InstKind::MethodCall {
            receiver: MethodReceiver::Place(place),
            ..
        } if place.root == SlotRef::Local(local) => {
            found = true
        }
        InstKind::IterPrepare { slot, .. } | InstKind::IterNext { slot } if *slot == local => {
            found = true
        }
        _ => {}
    }
    found
}

#[cfg(test)]
mod tests;
