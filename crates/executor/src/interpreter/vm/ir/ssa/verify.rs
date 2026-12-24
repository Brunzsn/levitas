//! Structural verifier for the SSA CFG foundation.
//!
//! Checks feasible-at-this-stage invariants from IR.md:
//! - table/descriptor bounds and result counts;
//! - unique definitions and dominance of every use;
//! - terminator target validity and block-parameter arity;
//! - `Await` resume/error-edge shape and throwing-op error-edge targets;
//! - linear (`Owned`/`SharedHandle`) ownership consumption and no use past
//!   consumption on any path;
//! - cleanup ranges and loop-backedge `Safepoint` markers.
//!
//! Bytecode-level encoding, line-table, and WIDE checks belong to the
//! bytecode proto verifier.

use super::*;
use std::collections::{BTreeSet, HashMap};

/// One structural verifier failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    EntryBlockOutOfRange(BlockId),
    EntryParamsMismatch {
        function_params: usize,
        entry_params: usize,
    },
    UnreachableBlock(BlockId),
    DuplicateDefinition(ValueId),
    MissingValueClass(ValueId),
    UnknownValue {
        value: ValueId,
        block: BlockId,
    },
    UseBeforeDefinition {
        value: ValueId,
        block: BlockId,
    },
    UseNotDominated {
        value: ValueId,
        def_block: BlockId,
        use_block: BlockId,
    },
    WrongResultCount {
        block: BlockId,
        inst: usize,
        expected: usize,
        found: usize,
    },
    InvalidTerminatorTarget {
        block: BlockId,
        target: BlockId,
    },
    BlockParamArityMismatch {
        from: BlockId,
        target: BlockId,
        expected: usize,
        found: usize,
    },
    InvalidAwaitResume {
        block: BlockId,
        params: usize,
    },
    AwaitResumeParamMismatch {
        block: BlockId,
        expected: ValueId,
        found: ValueId,
    },
    InvalidErrorEdgeTarget {
        block: BlockId,
        target: BlockId,
    },
    ErrorEdgeTargetArity {
        block: BlockId,
        target: BlockId,
        expected: usize,
        found: usize,
    },
    ErrorEdgeOnNonThrowingOp {
        block: BlockId,
        inst: usize,
    },
    InvalidStoreTarget {
        block: BlockId,
        inst: usize,
        slot: SlotRef,
    },
    ConstantOutOfRange(ConstId),
    NameOutOfRange(NameId),
    LocalOutOfRange(LocalId),
    CaptureOutOfRange(CaptureIdx),
    PatternOutOfRange(PatternId),
    CleanupOutOfRange(CleanupId),
    InvalidClearRange {
        block: BlockId,
        inst: usize,
        base: u32,
        end: u32,
    },
    InvalidCleanupRange {
        id: CleanupId,
        base: u32,
        end: u32,
    },
    DropOfConstant {
        block: BlockId,
        inst: usize,
        value: ConstId,
    },
    DropOfNonLinearValue {
        block: BlockId,
        inst: usize,
        value: ValueId,
        class: ValueClass,
    },
    LinearUseBeforeDefinition {
        value: ValueId,
        block: BlockId,
    },
    LinearUseAfterConsume {
        value: ValueId,
        block: BlockId,
    },
    LinearValueUnconsumed {
        value: ValueId,
        block: BlockId,
    },
    MissingLoopSafepoint {
        block: BlockId,
    },
    ParamIndexOutOfRange {
        block: BlockId,
        inst: usize,
        index: u16,
        params: usize,
    },
}

/// Verify a single SSA function. Returns every detected structural error in
/// deterministic traversal order.
pub fn verify_function(function: &CFunction) -> Result<(), Vec<VerifyError>> {
    if function.entry.index() >= function.blocks.len() {
        return Err(vec![VerifyError::EntryBlockOutOfRange(function.entry)]);
    }

    let mut errors = Vec::new();
    let entry_idx = function.entry.index();
    let entry_block = &function.blocks[entry_idx];
    if entry_block.params.as_slice() != function.params.as_slice() {
        push_error(
            &mut errors,
            VerifyError::EntryParamsMismatch {
                function_params: function.params.len(),
                entry_params: entry_block.params.len(),
            },
        );
    }

    validate_tables(function, &mut errors);

    for (bi, block) in function.blocks.iter().enumerate() {
        let block_id = BlockId(bi as u32);
        for (ii, inst) in block.insts.iter().enumerate() {
            validate_inst_refs(function, block_id, ii, &inst.kind, &mut errors);
            validate_inst_error_edge(function, block_id, ii, inst, &mut errors);
        }
        validate_terminator_targets(function, block_id, &block.term, &mut errors);
    }

    let reachable = compute_reachability(function);
    for bi in 0..function.blocks.len() {
        if !reachable[bi] {
            push_error(
                &mut errors,
                VerifyError::UnreachableBlock(BlockId(bi as u32)),
            );
        }
    }

    let defs = collect_defs(function, &mut errors);
    let preds = compute_predecessors(function);
    let dom = compute_dominators(function.blocks.len(), entry_idx, &reachable, &preds);

    check_dominance(function, &defs, &reachable, &dom, &mut errors);
    check_linear_ownership(function, &defs, &reachable, &preds, &mut errors);
    check_loop_safepoints(function, &reachable, &dom, &mut errors);

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn push_error(errors: &mut Vec<VerifyError>, error: VerifyError) {
    if !errors.contains(&error) {
        errors.push(error);
    }
}

// ---- descriptors / validation ------------------------------------------------

fn validate_tables(function: &CFunction, errors: &mut Vec<VerifyError>) {
    for (i, cleanup) in function.cleanups.iter().enumerate() {
        if cleanup.end != 0 && cleanup.end < cleanup.base {
            push_error(
                errors,
                VerifyError::InvalidCleanupRange {
                    id: CleanupId(i as u32),
                    base: cleanup.base,
                    end: cleanup.end,
                },
            );
        }
    }
    for pattern in &function.patterns {
        validate_pattern(pattern, function, errors);
    }
}

fn validate_pattern(pattern: &Pattern, function: &CFunction, errors: &mut Vec<VerifyError>) {
    match pattern {
        Pattern::Wildcard => {}
        Pattern::Bind(target) => validate_value_target(*target, function, errors),
        Pattern::Literal(id) => validate_const(*id, function, errors),
        Pattern::List(items) => {
            for item in items {
                validate_pattern(item, function, errors);
            }
        }
        Pattern::Variant {
            root,
            head,
            variant,
            fields,
            resolved_head,
        } => {
            match root {
                PatternHeadRoot::Slot(slot) => validate_slot_ref(*slot, function, errors),
                PatternHeadRoot::Const(id) => validate_const(*id, function, errors),
                PatternHeadRoot::Undefined(name) => validate_name(*name, function, errors),
            }
            for &name in head {
                validate_name(name, function, errors);
            }
            validate_name(*variant, function, errors);
            if let Some(operand) = resolved_head {
                validate_operand_const(*operand, function, errors);
            }
            for &(name, ref field_pattern) in fields {
                validate_name(name, function, errors);
                validate_pattern(field_pattern, function, errors);
            }
        }
    }
}

fn validate_value_target(target: ValueTarget, function: &CFunction, errors: &mut Vec<VerifyError>) {
    match target {
        ValueTarget::Local(id) => validate_local(id, function, errors),
        ValueTarget::Global(_) => {}
        ValueTarget::Import { name, .. } => validate_name(name, function, errors),
    }
}

fn validate_const(id: ConstId, function: &CFunction, errors: &mut Vec<VerifyError>) {
    if id.index() >= function.constants.len() {
        push_error(errors, VerifyError::ConstantOutOfRange(id));
    }
}

fn validate_name(id: NameId, function: &CFunction, errors: &mut Vec<VerifyError>) {
    if id.index() >= function.names.len() {
        push_error(errors, VerifyError::NameOutOfRange(id));
    }
}

fn validate_local(id: LocalId, function: &CFunction, errors: &mut Vec<VerifyError>) {
    if id.index() >= function.locals.len() {
        push_error(errors, VerifyError::LocalOutOfRange(id));
    }
}

fn validate_capture(idx: CaptureIdx, function: &CFunction, errors: &mut Vec<VerifyError>) {
    if idx.index() >= function.captures.len() {
        push_error(errors, VerifyError::CaptureOutOfRange(idx));
    }
}

fn validate_slot_ref(slot: SlotRef, function: &CFunction, errors: &mut Vec<VerifyError>) {
    match slot {
        SlotRef::Local(id) => validate_local(id, function, errors),
        SlotRef::Capture(idx) => validate_capture(idx, function, errors),
        SlotRef::Global(_) => {}
        SlotRef::Import { name, .. } | SlotRef::Name(name) => validate_name(name, function, errors),
    }
}

fn validate_place(place: &Place, function: &CFunction, errors: &mut Vec<VerifyError>) {
    validate_slot_ref(place.root, function, errors);
    for segment in &place.segments {
        if let PlaceSegment::Attr(name) = segment {
            validate_name(*name, function, errors);
        }
    }
}

fn validate_operand_const(operand: Operand, function: &CFunction, errors: &mut Vec<VerifyError>) {
    if let Operand::Const(id) = operand {
        validate_const(id, function, errors);
    }
}

fn validate_inst_refs(
    function: &CFunction,
    block: BlockId,
    inst_index: usize,
    kind: &InstKind,
    errors: &mut Vec<VerifyError>,
) {
    visit_inst_operands(kind, |operand, _| {
        validate_operand_const(operand, function, errors);
    });

    match kind {
        InstKind::Const(id) => validate_const(*id, function, errors),
        InstKind::ParamBound(index) => {
            if *index as usize >= function.param_decls.len() {
                push_error(
                    errors,
                    VerifyError::ParamIndexOutOfRange {
                        block,
                        inst: inst_index,
                        index: *index,
                        params: function.param_decls.len(),
                    },
                );
            }
        }
        InstKind::LoadSlot(slot) => validate_slot_ref(*slot, function, errors),
        InstKind::StoreSlot { slot, .. } => {
            validate_slot_ref(*slot, function, errors);
            if !slot.is_writable() {
                push_error(
                    errors,
                    VerifyError::InvalidStoreTarget {
                        block,
                        inst: inst_index,
                        slot: *slot,
                    },
                );
            }
        }
        InstKind::GetAttr { attr, .. } => validate_name(*attr, function, errors),
        InstKind::CheckConstructHead(_) => {}
        InstKind::PrepareConstructHead { name, .. } => validate_name(*name, function, errors),
        InstKind::Construct { head, fields } => {
            if let ConstructHead::Dotted { variant, .. } = head {
                validate_name(*variant, function, errors);
            }
            for &(name, _) in fields {
                validate_name(name, function, errors);
            }
        }
        InstKind::Call { kwargs, .. } => {
            for &(name, _) in kwargs {
                validate_name(name, function, errors);
            }
        }
        InstKind::MethodCall {
            receiver,
            method,
            kwargs,
            ..
        } => {
            validate_name(*method, function, errors);
            if let MethodReceiver::Place(place) = receiver {
                validate_place(place, function, errors);
            }
            for &(name, _) in kwargs {
                validate_name(name, function, errors);
            }
        }
        InstKind::AssignPlace { place, .. } => validate_place(place, function, errors),
        InstKind::TestPattern { pattern, .. } | InstKind::BindPattern { pattern, .. } => {
            if pattern.index() >= function.patterns.len() {
                push_error(errors, VerifyError::PatternOutOfRange(*pattern));
            }
        }
        InstKind::ResolveVariantHead { variant, fields, .. } => {
            validate_name(*variant, function, errors);
            for &name in fields {
                validate_name(name, function, errors);
            }
        }
        InstKind::IterPrepare { slot, .. } | InstKind::IterNext { slot } => {
            validate_local(*slot, function, errors)
        }
        InstKind::Raise { kind, message } => {
            validate_name(*kind, function, errors);
            validate_name(*message, function, errors);
        }
        InstKind::LoadUndefined(name) => validate_name(*name, function, errors),
        InstKind::CleanupPoint(id) => {
            if id.index() >= function.cleanups.len() {
                push_error(errors, VerifyError::CleanupOutOfRange(*id));
            }
        }
        InstKind::ClearRange { base, end } => {
            if *end != 0 && *end < *base {
                push_error(
                    errors,
                    VerifyError::InvalidClearRange {
                        block,
                        inst: inst_index,
                        base: *base,
                        end: *end,
                    },
                );
            }
        }
        _ => {}
    }
}

fn validate_inst_error_edge(
    function: &CFunction,
    block: BlockId,
    inst_index: usize,
    inst: &Inst,
    errors: &mut Vec<VerifyError>,
) {
    let Some(target) = inst.error_edge else {
        return;
    };
    if !inst.kind.effects().can_error() {
        push_error(
            errors,
            VerifyError::ErrorEdgeOnNonThrowingOp {
                block,
                inst: inst_index,
            },
        );
    }
    validate_error_edge_target(function, block, target, errors);
}

fn validate_error_edge_target(
    function: &CFunction,
    block: BlockId,
    target: BlockId,
    errors: &mut Vec<VerifyError>,
) {
    if target.index() >= function.blocks.len() {
        push_error(
            errors,
            VerifyError::InvalidErrorEdgeTarget { block, target },
        );
        return;
    }
    let found = function.blocks[target.index()].params.len();
    if found != 1 {
        push_error(
            errors,
            VerifyError::ErrorEdgeTargetArity {
                block,
                target,
                expected: 1,
                found,
            },
        );
    }
}

fn validate_terminator_targets(
    function: &CFunction,
    block: BlockId,
    term: &Terminator,
    errors: &mut Vec<VerifyError>,
) {
    visit_terminator_operands(term, |operand, _| {
        validate_operand_const(operand, function, errors);
    });
    visit_arg_targets(term, |target, args| {
        if target.index() >= function.blocks.len() {
            push_error(
                errors,
                VerifyError::InvalidTerminatorTarget { block, target },
            );
            return;
        }
        let expected = function.blocks[target.index()].params.len();
        if args.len() != expected {
            push_error(
                errors,
                VerifyError::BlockParamArityMismatch {
                    from: block,
                    target,
                    expected,
                    found: args.len(),
                },
            );
        }
    });
    if let Terminator::Await {
        resume, error_edge, ..
    } = term
    {
        let (resume_block, resume_param) = *resume;
        if resume_block.index() >= function.blocks.len() {
            push_error(
                errors,
                VerifyError::InvalidTerminatorTarget {
                    block,
                    target: resume_block,
                },
            );
        } else {
            let params = &function.blocks[resume_block.index()].params;
            if params.len() != 1 {
                push_error(
                    errors,
                    VerifyError::InvalidAwaitResume {
                        block,
                        params: params.len(),
                    },
                );
            } else if params[0] != resume_param {
                push_error(
                    errors,
                    VerifyError::AwaitResumeParamMismatch {
                        block,
                        expected: params[0],
                        found: resume_param,
                    },
                );
            }
        }
        if let Some(target) = *error_edge {
            validate_error_edge_target(function, block, target, errors);
        }
    }
}

// ---- definitions, reachability, dominance ------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DefSite {
    Param { block: BlockId },
    Inst { block: BlockId, index: usize },
}

impl DefSite {
    fn block(self) -> BlockId {
        match self {
            Self::Param { block } | Self::Inst { block, .. } => block,
        }
    }

    /// Ordering position in a block: block params are 0, inst i is i + 1,
    /// and terminator uses are at `insts.len() + 1`.
    fn position(self) -> usize {
        match self {
            Self::Param { .. } => 0,
            Self::Inst { index, .. } => index + 1,
        }
    }
}

fn collect_defs(function: &CFunction, errors: &mut Vec<VerifyError>) -> Vec<Option<DefSite>> {
    let max_value = function
        .blocks
        .iter()
        .flat_map(|block| {
            block
                .params
                .iter()
                .chain(block.insts.iter().flat_map(|inst| inst.results.iter()))
        })
        .map(|value| value.index())
        .max();
    let len = max_value.map_or(0, |max| max + 1).max(function.value_classes.len());
    let mut defs = vec![None; len];
    let mut insert = |value: ValueId, site: DefSite, errors: &mut Vec<VerifyError>| {
        let index = value.index();
        if index >= defs.len() {
            defs.resize(index + 1, None);
        }
        if defs[index].replace(site).is_some() {
            push_error(errors, VerifyError::DuplicateDefinition(value));
        }
    };
    for (bi, block) in function.blocks.iter().enumerate() {
        let block_id = BlockId(bi as u32);
        for &param in &block.params {
            insert(param, DefSite::Param { block: block_id }, errors);
        }
        for (ii, inst) in block.insts.iter().enumerate() {
            let expected = inst.kind.result_count();
            if inst.results.len() != expected {
                push_error(
                    errors,
                    VerifyError::WrongResultCount {
                        block: block_id,
                        inst: ii,
                        expected,
                        found: inst.results.len(),
                    },
                );
            }
            for &result in &inst.results {
                insert(
                    result,
                    DefSite::Inst {
                        block: block_id,
                        index: ii,
                    },
                    errors,
                );
            }
        }
    }
    for (index, site) in defs.iter().enumerate() {
        if site.is_some() {
            let value = ValueId(index as u32);
            if !function.value_classes.contains_key(&value) {
                push_error(errors, VerifyError::MissingValueClass(value));
            }
        }
    }
    defs
}

fn for_each_edge(block: &Block, mut visit: impl FnMut(BlockId)) {
    match &block.term {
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
            if let Some(target) = *error_edge {
                visit(target);
            }
        }
        Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
    }
    for inst in &block.insts {
        if let Some(target) = inst.error_edge {
            visit(target);
        }
    }
}

fn compute_reachability(function: &CFunction) -> Vec<bool> {
    let n = function.blocks.len();
    let mut reachable = vec![false; n];
    let mut stack = vec![function.entry.index()];
    while let Some(bi) = stack.pop() {
        if bi >= n || reachable[bi] {
            continue;
        }
        reachable[bi] = true;
        for_each_edge(&function.blocks[bi], |target| {
            let ti = target.index();
            if ti < n && !reachable[ti] {
                stack.push(ti);
            }
        });
    }
    reachable
}

struct Predecessors {
    offsets: Vec<u32>,
    data: Vec<u32>,
}

fn compute_predecessors(function: &CFunction) -> Predecessors {
    let n = function.blocks.len();
    let mut offsets = vec![0u32; n + 1];
    for (_, block) in function.blocks.iter().enumerate() {
        for_each_edge(block, |target| {
            let ti = target.index();
            if ti < n {
                offsets[ti + 1] += 1;
            }
        });
    }
    for i in 0..n {
        offsets[i + 1] += offsets[i];
    }
    let mut data = vec![0u32; offsets[n] as usize];
    let mut cursor = offsets.clone();
    for (bi, block) in function.blocks.iter().enumerate() {
        for_each_edge(block, |target| {
            let ti = target.index();
            if ti < n {
                let pos = cursor[ti] as usize;
                data[pos] = bi as u32;
                cursor[ti] += 1;
            }
        });
    }
    Predecessors { offsets, data }
}

fn pred_slice(preds: &Predecessors, block: usize) -> &[u32] {
    let start = preds.offsets[block] as usize;
    let end = preds.offsets[block + 1] as usize;
    &preds.data[start..end]
}

fn compute_dominators(
    n: usize,
    entry: usize,
    reachable: &[bool],
    preds: &Predecessors,
) -> Vec<bool> {
    let mut dom = vec![false; n * n];
    for b in 0..n {
        if reachable[b] {
            for d in 0..n {
                if reachable[d] {
                    dom[b * n + d] = true;
                }
            }
            dom[b * n + b] = true;
        }
    }
    for d in 0..n {
        dom[entry * n + d] = d == entry;
    }
    loop {
        let mut changed = false;
        for b in 0..n {
            if b == entry || !reachable[b] {
                continue;
            }
            let plist = pred_slice(preds, b);
            if !plist.iter().any(|&p| reachable[p as usize]) {
                continue;
            }
            for d in 0..n {
                let mut all = d == b || reachable[d];
                if d != b && all {
                    for &p in plist {
                        let p = p as usize;
                        if reachable[p] && !dom[p * n + d] {
                            all = false;
                            break;
                        }
                    }
                }
                let slot = &mut dom[b * n + d];
                if *slot != all {
                    *slot = all;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    dom
}

fn is_dominated(dom: &[bool], n: usize, use_idx: usize, def_idx: usize) -> bool {
    dom.get(use_idx * n + def_idx).copied().unwrap_or(false)
}

fn check_dominance(
    function: &CFunction,
    defs: &[Option<DefSite>],
    reachable: &[bool],
    dom: &[bool],
    errors: &mut Vec<VerifyError>,
) {
    let n = function.blocks.len();
    for (bi, block) in function.blocks.iter().enumerate() {
        if !reachable[bi] {
            continue;
        }
        let block_id = BlockId(bi as u32);
        for (ii, inst) in block.insts.iter().enumerate() {
            let use_pos = ii + 1;
            visit_inst_operands(&inst.kind, |operand, _| {
                if let Operand::Value(value) = operand {
                    check_use(value, block_id, use_pos, defs, reachable, dom, n, errors);
                }
            });
            visit_inst_pattern_uses(&inst.kind, &function.patterns, &mut |operand, _| {
                if let Operand::Value(value) = operand {
                    check_use(value, block_id, use_pos, defs, reachable, dom, n, errors);
                }
            });
        }
        let term_pos = block.insts.len() + 1;
        visit_terminator_operands(&block.term, |operand, _| {
            if let Operand::Value(value) = operand {
                check_use(value, block_id, term_pos, defs, reachable, dom, n, errors);
            }
        });
    }
}

fn check_use(
    value: ValueId,
    use_block: BlockId,
    use_pos: usize,
    defs: &[Option<DefSite>],
    reachable: &[bool],
    dom: &[bool],
    n: usize,
    errors: &mut Vec<VerifyError>,
) {
    let Some(site) = defs.get(value.index()).copied().flatten() else {
        push_error(
            errors,
            VerifyError::UnknownValue {
                value,
                block: use_block,
            },
        );
        return;
    };
    let def_block = site.block();
    if def_block == use_block {
        if site.position() >= use_pos {
            push_error(
                errors,
                VerifyError::UseBeforeDefinition {
                    value,
                    block: use_block,
                },
            );
        }
        return;
    }
    let def_idx = def_block.index();
    let use_idx = use_block.index();
    if def_idx >= reachable.len() || !reachable[def_idx] || !is_dominated(dom, n, use_idx, def_idx) {
        push_error(
            errors,
            VerifyError::UseNotDominated {
                value,
                def_block,
                use_block,
            },
        );
    }
}

// ---- operand traversal -------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UseMode {
    Borrow,
    Consume,
}

fn visit_place_operands(place: &Place, mut visit: impl FnMut(Operand, UseMode)) {
    for segment in &place.segments {
        if let PlaceSegment::Index(operand) = segment {
            visit(*operand, UseMode::Borrow);
        }
    }
}

fn visit_slice_operands(bounds: &SliceBounds, mut visit: impl FnMut(Operand, UseMode)) {
    for operand in [bounds.start, bounds.stop, bounds.step]
        .into_iter()
        .flatten()
    {
        visit(operand, UseMode::Borrow);
    }
}

fn visit_format_operands(parts: &[FormatPart], mut visit: impl FnMut(Operand, UseMode)) {
    for part in parts {
        if let FormatPart::Value(operand) = part {
            visit(*operand, UseMode::Borrow);
        }
    }
}

fn visit_pattern_uses(pattern: &Pattern, visit: &mut impl FnMut(Operand, UseMode)) {
    match pattern {
        Pattern::List(items) => {
            for item in items {
                visit_pattern_uses(item, visit);
            }
        }
        Pattern::Variant {
            fields,
            resolved_head,
            ..
        } => {
            if let Some(operand) = resolved_head {
                visit(*operand, UseMode::Borrow);
            }
            for (_, field) in fields {
                visit_pattern_uses(field, visit);
            }
        }
        _ => {}
    }
}

pub(super) fn visit_inst_pattern_uses(
    kind: &InstKind,
    patterns: &[Pattern],
    visit: &mut impl FnMut(Operand, UseMode),
) {
    let pattern_id = match kind {
        InstKind::TestPattern { pattern, .. } | InstKind::BindPattern { pattern, .. } => *pattern,
        _ => return,
    };
    if let Some(pattern) = patterns.get(pattern_id.index()) {
        visit_pattern_uses(pattern, visit);
    }
}

pub(super) fn visit_inst_operands(kind: &InstKind, mut visit: impl FnMut(Operand, UseMode)) {
    match kind {
        InstKind::Const(_)
        | InstKind::ParamBound(_)
        | InstKind::LoadSlot(_)
        | InstKind::MakeClosure(_)
        | InstKind::Safepoint
        | InstKind::SafepointWaived
        | InstKind::CleanupPoint(_)
        | InstKind::ClearRange { .. }
        | InstKind::IterNext { .. }
        | InstKind::Raise { .. }
        | InstKind::LoadUndefined(_) => {}

        InstKind::Clone(value)
        | InstKind::Truthy(value)
        | InstKind::Guard(value)
        | InstKind::CheckConstructHead(value)
        | InstKind::ValidateMapKey(value)
        | InstKind::ValidateEnumerate(value) => {
            visit(*value, UseMode::Borrow);
        }
        InstKind::Drop(value) => visit(*value, UseMode::Consume),
        InstKind::StoreSlot { value, .. } => visit(*value, UseMode::Consume),
        InstKind::Unary { value, .. } => visit(*value, UseMode::Borrow),
        InstKind::Binary { lhs, rhs, .. } => {
            visit(*lhs, UseMode::Borrow);
            visit(*rhs, UseMode::Borrow);
        }
        InstKind::Index { base, key } => {
            visit(*base, UseMode::Borrow);
            visit(*key, UseMode::Borrow);
        }
        InstKind::GetAttr { base, .. } => visit(*base, UseMode::Borrow),
        InstKind::Slice { base, bounds } => {
            visit(*base, UseMode::Borrow);
            visit_slice_operands(bounds, &mut visit);
        }
        InstKind::Format(parts) => visit_format_operands(parts, &mut visit),
        InstKind::MakeList(elems) => {
            for elem in elems {
                visit(*elem, UseMode::Consume);
            }
        }
        InstKind::MakeMap(pairs) => {
            for &(key, value) in pairs {
                visit(key, UseMode::Consume);
                visit(value, UseMode::Consume);
            }
        }
        InstKind::PrepareConstructHead { head, .. } => visit(*head, UseMode::Consume),
        InstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(operand) => visit(*operand, UseMode::Consume),
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    visit(*head, UseMode::Consume);
                    visit(*variant_selected, UseMode::Consume);
                }
            }
            for &(_, value) in fields {
                visit(value, UseMode::Consume);
            }
        }
        InstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            visit(*callee, UseMode::Consume);
            for arg in args {
                visit(*arg, UseMode::Consume);
            }
            for &(_, value) in kwargs {
                visit(value, UseMode::Consume);
            }
        }
        InstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(operand) => visit(*operand, UseMode::Consume),
                MethodReceiver::Place(place) => visit_place_operands(place, &mut visit),
            }
            for arg in args {
                visit(*arg, UseMode::Consume);
            }
            for &(_, value) in kwargs {
                visit(value, UseMode::Consume);
            }
        }
        InstKind::AssignPlace { place, value, .. } => {
            visit_place_operands(place, &mut visit);
            visit(*value, UseMode::Consume);
        }
        InstKind::TestPattern { value, .. } => visit(*value, UseMode::Borrow),
        InstKind::BindPattern { value, .. } => visit(*value, UseMode::Consume),
        InstKind::ResolveVariantHead { head, .. } => visit(*head, UseMode::Borrow),
        InstKind::NoMatch(value) => visit(*value, UseMode::Borrow),
        InstKind::RangePrepare { start, stop, step } => {
            visit(*start, UseMode::Consume);
            visit(*stop, UseMode::Consume);
            if let Some(operand) = step {
                visit(*operand, UseMode::Consume);
            }
        }
        InstKind::RangeNext { state } => visit(*state, UseMode::Consume),
        InstKind::IterPrepare { iter, .. } => visit(*iter, UseMode::Consume),
        InstKind::Throw(value) => visit(*value, UseMode::Consume),
    }
}

pub(super) fn visit_terminator_operands(term: &Terminator, mut visit: impl FnMut(Operand, UseMode)) {
    match term {
        Terminator::Jump(_, args) => {
            for arg in args {
                visit(*arg, UseMode::Consume);
            }
        }
        Terminator::Branch {
            cond,
            then_target,
            else_target,
        } => {
            visit(*cond, UseMode::Borrow);
            for arg in &then_target.1 {
                visit(*arg, UseMode::Consume);
            }
            for arg in &else_target.1 {
                visit(*arg, UseMode::Consume);
            }
        }
        Terminator::Switch {
            scrutinee,
            cases,
            default,
        } => {
            visit(*scrutinee, UseMode::Borrow);
            for case in cases {
                visit(case.value, UseMode::Borrow);
                for &arg in &case.args {
                    visit(arg, UseMode::Consume);
                }
            }
            for &arg in &default.1 {
                visit(arg, UseMode::Consume);
            }
        }
        Terminator::Return(Some(value)) => visit(*value, UseMode::Consume),
        Terminator::Return(None) | Terminator::Flow { .. } | Terminator::Unreachable => {}
        Terminator::Throw { value, .. } => visit(*value, UseMode::Consume),
        Terminator::Await { task, .. } => visit(*task, UseMode::Borrow),
    }
}

fn visit_arg_targets<'a>(term: &'a Terminator, mut visit: impl FnMut(BlockId, &'a [Operand])) {
    match term {
        Terminator::Jump(target, args) => visit(*target, args),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            visit(then_target.0, &then_target.1);
            visit(else_target.0, &else_target.1);
        }
        Terminator::Switch { cases, default, .. } => {
            for case in cases {
                visit(case.target, &case.args);
            }
            visit(default.0, &default.1);
        }
        Terminator::Return(_)
        | Terminator::Flow { .. }
        | Terminator::Throw { .. }
        | Terminator::Await { .. }
        | Terminator::Unreachable => {}
    }
}

fn visit_terminator_targets(term: &Terminator, mut visit: impl FnMut(BlockId)) {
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
            if let Some(target) = *error_edge {
                visit(target);
            }
        }
        Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
    }
}

// ---- ownership / cleanup / safepoints ----------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LinearState {
    live: bool,
    dead: bool,
}

impl LinearState {
    fn union(self, other: Self) -> Self {
        Self {
            live: self.live || other.live,
            dead: self.dead || other.dead,
        }
    }
}

fn apply_linear_use(
    value: ValueId,
    block: BlockId,
    state: &mut LinearState,
    mode: UseMode,
    check: bool,
    errors: &mut Vec<VerifyError>,
) {
    match mode {
        UseMode::Borrow => {
            if check {
                if state.dead {
                    push_error(errors, VerifyError::LinearUseAfterConsume { value, block });
                } else if !state.live {
                    push_error(
                        errors,
                        VerifyError::LinearUseBeforeDefinition { value, block },
                    );
                }
            }
        }
        UseMode::Consume => {
            if check {
                if state.dead {
                    push_error(errors, VerifyError::LinearUseAfterConsume { value, block });
                } else if !state.live {
                    push_error(
                        errors,
                        VerifyError::LinearUseBeforeDefinition { value, block },
                    );
                }
            }
            state.live = false;
            state.dead = true;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinearEvent {
    Use(UseMode),
    Define,
}

fn step_linear_block(
    block: &Block,
    function: &CFunction,
    block_id: BlockId,
    value: ValueId,
    mut state: LinearState,
    check: bool,
    errors: &mut Vec<VerifyError>,
) -> LinearState {
    if block.params.contains(&value) {
        state = LinearState {
            live: true,
            dead: false,
        };
    }
    for inst in &block.insts {
        visit_inst_operands(&inst.kind, |operand, mode| {
            if operand == Operand::Value(value) {
                apply_linear_use(value, block_id, &mut state, mode, check, errors);
            }
        });
        visit_inst_pattern_uses(&inst.kind, &function.patterns, &mut |operand, mode| {
            if operand == Operand::Value(value) {
                apply_linear_use(value, block_id, &mut state, mode, check, errors);
            }
        });
        if inst.results.contains(&value) {
            state = LinearState {
                live: true,
                dead: false,
            };
        }
    }
    visit_terminator_operands(&block.term, |operand, mode| {
        if operand == Operand::Value(value) {
            apply_linear_use(value, block_id, &mut state, mode, check, errors);
        }
    });
    state
}

fn step_linear_events(
    events: Option<&[LinearEvent]>,
    block_id: BlockId,
    value: ValueId,
    mut state: LinearState,
    check: bool,
    errors: &mut Vec<VerifyError>,
) -> LinearState {
    let Some(events) = events else {
        return state;
    };
    for &event in events {
        match event {
            LinearEvent::Use(mode) => {
                apply_linear_use(value, block_id, &mut state, mode, check, errors);
            }
            LinearEvent::Define => {
                state = LinearState {
                    live: true,
                    dead: false,
                };
            }
        }
    }
    state
}

fn check_linear_ownership(
    function: &CFunction,
    defs: &[Option<DefSite>],
    reachable: &[bool],
    preds: &Predecessors,
    errors: &mut Vec<VerifyError>,
) {
    let n = function.blocks.len();
    let entry_idx = function.entry.index();

    for (bi, block) in function.blocks.iter().enumerate() {
        let block_id = BlockId(bi as u32);
        for (ii, inst) in block.insts.iter().enumerate() {
            if let InstKind::Drop(operand) = &inst.kind {
                match operand {
                    Operand::Const(id) => push_error(
                        errors,
                        VerifyError::DropOfConstant {
                            block: block_id,
                            inst: ii,
                            value: *id,
                        },
                    ),
                    Operand::Value(value) => {
                        if let Some(class) = function.value_classes.get(value).copied() {
                            if !class.is_linear() {
                                push_error(
                                    errors,
                                    VerifyError::DropOfNonLinearValue {
                                        block: block_id,
                                        inst: ii,
                                        value: *value,
                                        class,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    if !defs.iter().enumerate().any(|(index, site)| {
        site.is_some()
            && function
                .value_classes
                .get(&ValueId(index as u32))
                .is_some_and(|class| class.is_linear())
    }) {
        return;
    }

    // Pre-index linear-value events per block only for large functions where
    // per-value full-block scanning would be quadratic; small functions use
    // the allocation-free direct scan. Dataflow state vectors are reused
    // across values.
    let total_insts: usize = function.blocks.iter().map(|b| b.insts.len()).sum();
    let use_index = total_insts > 1024;
    let mut block_events: Vec<HashMap<ValueId, Vec<LinearEvent>>> = Vec::new();
    if use_index {
        block_events = (0..n).map(|_| HashMap::new()).collect();
        let is_linear = |value: ValueId| {
            function
                .value_classes
                .get(&value)
                .is_some_and(|class| class.is_linear())
        };
        for (bi, block) in function.blocks.iter().enumerate() {
            let map = &mut block_events[bi];
            for &param in &block.params {
                if is_linear(param) {
                    map.entry(param).or_default().push(LinearEvent::Define);
                }
            }
            for inst in &block.insts {
                visit_inst_operands(&inst.kind, |operand, mode| {
                    if let Operand::Value(value) = operand {
                        if is_linear(value) {
                            map.entry(value)
                                .or_default()
                                .push(LinearEvent::Use(mode));
                        }
                    }
                });
                visit_inst_pattern_uses(&inst.kind, &function.patterns, &mut |operand, mode| {
                    if let Operand::Value(value) = operand {
                        if is_linear(value) {
                            map.entry(value)
                                .or_default()
                                .push(LinearEvent::Use(mode));
                        }
                    }
                });
                for &result in &inst.results {
                    if is_linear(result) {
                        map.entry(result).or_default().push(LinearEvent::Define);
                    }
                }
            }
            visit_terminator_operands(&block.term, |operand, mode| {
                if let Operand::Value(value) = operand {
                    if is_linear(value) {
                        map.entry(value)
                            .or_default()
                            .push(LinearEvent::Use(mode));
                    }
                }
            });
        }
    }

    let mut sink = Vec::new();
    let mut in_states = vec![LinearState::default(); n];
    let mut out_states = vec![LinearState::default(); n];
    for (index, site) in defs.iter().enumerate() {
        if site.is_none() {
            continue;
        }
        let value = ValueId(index as u32);
        if !function
            .value_classes
            .get(&value)
            .is_some_and(|class| class.is_linear())
        {
            continue;
        }
        in_states.fill(LinearState::default());
        out_states.fill(LinearState::default());

        loop {
            let mut changed = false;
            for b in 0..n {
                if !reachable[b] {
                    continue;
                }
                let mut incoming = LinearState::default();
                for &p in pred_slice(preds, b) {
                    let p = p as usize;
                    if reachable[p] {
                        incoming = incoming.union(out_states[p]);
                    }
                }
                if b == entry_idx {
                    incoming = incoming.union(LinearState::default());
                }
                if incoming != in_states[b] {
                    in_states[b] = incoming;
                    changed = true;
                }
                let out = if use_index {
                    let events = block_events[b].get(&value).map(Vec::as_slice);
                    step_linear_events(
                        events,
                        BlockId(b as u32),
                        value,
                        in_states[b],
                        false,
                        &mut sink,
                    )
                } else {
                    step_linear_block(
                        &function.blocks[b],
                        function,
                        BlockId(b as u32),
                        value,
                        in_states[b],
                        false,
                        &mut sink,
                    )
                };
                if out != out_states[b] {
                    out_states[b] = out;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        for b in 0..n {
            if !reachable[b] {
                continue;
            }
            let block_id = BlockId(b as u32);
            let out = if use_index {
                let events = block_events[b].get(&value).map(Vec::as_slice);
                step_linear_events(events, block_id, value, in_states[b], true, errors)
            } else {
                step_linear_block(
                    &function.blocks[b],
                    function,
                    block_id,
                    value,
                    in_states[b],
                    true,
                    errors,
                )
            };
            let block = &function.blocks[b];
            let mut has_successor = false;
            visit_terminator_targets(&block.term, |_| has_successor = true);
            for inst in &block.insts {
                if inst.error_edge.is_some() {
                    has_successor = true;
                    break;
                }
            }
            if !has_successor && out.live {
                push_error(
                    errors,
                    VerifyError::LinearValueUnconsumed {
                        value,
                        block: block_id,
                    },
                );
            }
        }
    }
}

fn check_loop_safepoints(
    function: &CFunction,
    reachable: &[bool],
    dom: &[bool],
    errors: &mut Vec<VerifyError>,
) {
    let n = function.blocks.len();
    let mut missing = BTreeSet::new();
    for (bi, block) in function.blocks.iter().enumerate() {
        if !reachable[bi] {
            continue;
        }
        let block_id = BlockId(bi as u32);
        let mut has_backedge = false;
        visit_terminator_targets(&block.term, |target| {
            let ti = target.index();
            if ti < reachable.len() && reachable[ti] && is_dominated(dom, n, bi, ti) {
                has_backedge = true;
            }
        });
        if !has_backedge {
            continue;
        }
        let has_safepoint = block
            .insts
            .iter()
            .any(|inst| matches!(inst.kind, InstKind::Safepoint | InstKind::SafepointWaived));
        if !has_safepoint && missing.insert(block_id) {
            push_error(
                errors,
                VerifyError::MissingLoopSafepoint { block: block_id },
            );
        }
    }
}

// ---- tests -------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use levitas_core::value::Value;

    fn func(name: &str) -> CFunction {
        let mut function = CFunction::new(name);
        function.constants = vec![Value::None, Value::Bool(true)];
        function.names = vec!["x".into(), "Point".into()];
        function
    }

    fn reachable_block(params: Vec<ValueId>, insts: Vec<Inst>, term: Terminator) -> Block {
        Block::new(params, insts, term)
    }

    fn verify_ok(function: &CFunction) {
        assert_eq!(verify_function(function), Ok(()));
    }

    fn verify_err(function: &CFunction) -> Vec<VerifyError> {
        verify_function(function).expect_err("expected verification failure")
    }

    #[test]
    fn accepts_minimal_owned_function() {
        let mut function = func("minimal");
        function.entry = BlockId(0);
        function.params = vec![ValueId(0)];
        function.annotate_value(ValueId(0), ValueClass::Owned);
        function.annotate_value(ValueId(1), ValueClass::Scalar);
        function.blocks = vec![reachable_block(
            vec![ValueId(0)],
            vec![
                Inst::new(InstKind::Const(ConstId(0)), vec![ValueId(1)], Line::new(1)),
                Inst::new(
                    InstKind::Drop(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(1),
                ),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(1)))),
        )];
        verify_ok(&function);
    }

    #[test]
    fn accepts_block_parameters_at_joins() {
        let mut function = func("join");
        function.entry = BlockId(0);
        function.params = vec![ValueId(0)];
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.annotate_value(ValueId(1), ValueClass::Scalar);
        function.annotate_value(ValueId(2), ValueClass::Scalar);
        function.annotate_value(ValueId(3), ValueClass::Scalar);
        function.blocks = vec![
            reachable_block(
                vec![ValueId(0)],
                Vec::new(),
                Terminator::Branch {
                    cond: Operand::Value(ValueId(0)),
                    then_target: (BlockId(1), vec![Operand::Value(ValueId(0))]),
                    else_target: (BlockId(2), vec![Operand::Value(ValueId(0))]),
                },
            ),
            reachable_block(
                vec![ValueId(1)],
                Vec::new(),
                Terminator::Jump(BlockId(3), vec![Operand::Value(ValueId(1))]),
            ),
            reachable_block(
                vec![ValueId(2)],
                Vec::new(),
                Terminator::Jump(BlockId(3), vec![Operand::Value(ValueId(2))]),
            ),
            reachable_block(
                vec![ValueId(3)],
                Vec::new(),
                Terminator::Return(Some(Operand::Value(ValueId(3)))),
            ),
        ];
        verify_ok(&function);
    }

    #[test]
    fn rejects_duplicate_definition() {
        let mut function = func("duplicate");
        function.entry = BlockId(0);
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.blocks = vec![reachable_block(
            Vec::new(),
            vec![
                Inst::new(InstKind::Const(ConstId(0)), vec![ValueId(0)], Line::new(1)),
                Inst::new(
                    InstKind::Truthy(Operand::Value(ValueId(0))),
                    vec![ValueId(0)],
                    Line::new(1),
                ),
            ],
            Terminator::Return(None),
        )];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::DuplicateDefinition(ValueId(0))));
    }

    #[test]
    fn rejects_use_not_dominated() {
        let mut function = func("dominance");
        function.entry = BlockId(0);
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.annotate_value(ValueId(1), ValueClass::Scalar);
        function.annotate_value(ValueId(2), ValueClass::Scalar);
        function.blocks = vec![
            reachable_block(
                Vec::new(),
                vec![Inst::new(
                    InstKind::Const(ConstId(1)),
                    vec![ValueId(0)],
                    Line::new(1),
                )],
                Terminator::Branch {
                    cond: Operand::Value(ValueId(0)),
                    then_target: (BlockId(1), Vec::new()),
                    else_target: (BlockId(2), Vec::new()),
                },
            ),
            reachable_block(
                Vec::new(),
                vec![Inst::new(
                    InstKind::Truthy(Operand::Value(ValueId(0))),
                    vec![ValueId(1)],
                    Line::new(2),
                )],
                Terminator::Jump(BlockId(3), Vec::new()),
            ),
            reachable_block(
                Vec::new(),
                vec![Inst::new(
                    InstKind::Truthy(Operand::Value(ValueId(1))),
                    vec![ValueId(2)],
                    Line::new(3),
                )],
                Terminator::Jump(BlockId(3), Vec::new()),
            ),
            reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
        ];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::UseNotDominated {
            value: ValueId(1),
            def_block: BlockId(1),
            use_block: BlockId(2),
        }));
    }

    #[test]
    fn rejects_use_before_definition_in_same_block() {
        let mut function = func("order");
        function.entry = BlockId(0);
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.annotate_value(ValueId(1), ValueClass::Scalar);
        function.blocks = vec![reachable_block(
            Vec::new(),
            vec![
                Inst::new(
                    InstKind::Truthy(Operand::Value(ValueId(0))),
                    vec![ValueId(1)],
                    Line::new(1),
                ),
                Inst::new(InstKind::Const(ConstId(1)), vec![ValueId(0)], Line::new(1)),
            ],
            Terminator::Return(None),
        )];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::UseBeforeDefinition {
            value: ValueId(0),
            block: BlockId(0),
        }));
    }

    #[test]
    fn rejects_block_param_arity_mismatch_and_invalid_target() {
        let mut function = func("arity");
        function.entry = BlockId(0);
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.blocks = vec![
            reachable_block(
                Vec::new(),
                Vec::new(),
                Terminator::Jump(BlockId(1), Vec::new()),
            ),
            reachable_block(
                vec![ValueId(0)],
                Vec::new(),
                Terminator::Jump(BlockId(9), Vec::new()),
            ),
        ];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::BlockParamArityMismatch {
            from: BlockId(0),
            target: BlockId(1),
            expected: 1,
            found: 0,
        }));
        assert!(errors.contains(&VerifyError::InvalidTerminatorTarget {
            block: BlockId(1),
            target: BlockId(9),
        }));
    }

    #[test]
    fn rejects_unreachable_block() {
        let mut function = func("unreachable");
        function.entry = BlockId(0);
        function.blocks = vec![
            reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
            reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
        ];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::UnreachableBlock(BlockId(1))));
    }

    #[test]
    fn rejects_owned_value_without_consumption() {
        let mut function = func("owned");
        function.entry = BlockId(0);
        function.params = vec![ValueId(0)];
        function.annotate_value(ValueId(0), ValueClass::Owned);
        function.blocks = vec![reachable_block(
            vec![ValueId(0)],
            Vec::new(),
            Terminator::Return(None),
        )];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::LinearValueUnconsumed {
            value: ValueId(0),
            block: BlockId(0),
        }));
    }

    #[test]
    fn rejects_linear_use_after_drop() {
        let mut function = func("after_drop");
        function.entry = BlockId(0);
        function.params = vec![ValueId(0)];
        function.annotate_value(ValueId(0), ValueClass::Owned);
        function.annotate_value(ValueId(1), ValueClass::Owned);
        function.blocks = vec![reachable_block(
            vec![ValueId(0)],
            vec![
                Inst::new(
                    InstKind::Drop(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(1),
                ),
                Inst::new(
                    InstKind::Clone(Operand::Value(ValueId(0))),
                    vec![ValueId(1)],
                    Line::new(2),
                ),
                Inst::new(
                    InstKind::Drop(Operand::Value(ValueId(1))),
                    Vec::new(),
                    Line::new(2),
                ),
            ],
            Terminator::Return(None),
        )];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::LinearUseAfterConsume {
            value: ValueId(0),
            block: BlockId(0),
        }));
    }

    #[test]
    fn accepts_ownership_split_across_branches() {
        let mut function = func("branch_drop");
        function.entry = BlockId(0);
        function.params = vec![ValueId(0)];
        function.annotate_value(ValueId(0), ValueClass::Owned);
        function.blocks = vec![
            reachable_block(
                vec![ValueId(0)],
                Vec::new(),
                Terminator::Branch {
                    cond: Operand::Const(ConstId(1)),
                    then_target: (BlockId(1), Vec::new()),
                    else_target: (BlockId(2), Vec::new()),
                },
            ),
            reachable_block(
                Vec::new(),
                vec![Inst::new(
                    InstKind::Drop(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(2),
                )],
                Terminator::Return(None),
            ),
            reachable_block(
                Vec::new(),
                vec![Inst::new(
                    InstKind::Drop(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(3),
                )],
                Terminator::Return(None),
            ),
        ];
        verify_ok(&function);
    }

    #[test]
    fn rejects_missing_drop_on_one_branch() {
        let mut function = func("branch_missing");
        function.entry = BlockId(0);
        function.params = vec![ValueId(0)];
        function.annotate_value(ValueId(0), ValueClass::Owned);
        function.blocks = vec![
            reachable_block(
                vec![ValueId(0)],
                Vec::new(),
                Terminator::Branch {
                    cond: Operand::Const(ConstId(1)),
                    then_target: (BlockId(1), Vec::new()),
                    else_target: (BlockId(2), Vec::new()),
                },
            ),
            reachable_block(
                Vec::new(),
                vec![Inst::new(
                    InstKind::Drop(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(2),
                )],
                Terminator::Return(None),
            ),
            reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
        ];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::LinearValueUnconsumed {
            value: ValueId(0),
            block: BlockId(2),
        }));
    }

    #[test]
    fn accepts_await_resume_and_drop_after_suspension() {
        let mut function = func("await");
        function.is_async = true;
        function.entry = BlockId(0);
        function.params = vec![ValueId(0)];
        function.annotate_value(ValueId(0), ValueClass::Owned);
        function.annotate_value(ValueId(1), ValueClass::Scalar);
        function.blocks = vec![
            reachable_block(
                vec![ValueId(0)],
                Vec::new(),
                Terminator::Await {
                    task: Operand::Value(ValueId(0)),
                    resume: (BlockId(1), ValueId(1)),
                    error_edge: None,
                    line: Line::new(4),
                },
            ),
            reachable_block(
                vec![ValueId(1)],
                vec![Inst::new(
                    InstKind::Drop(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(5),
                )],
                Terminator::Return(Some(Operand::Value(ValueId(1)))),
            ),
        ];
        verify_ok(&function);
    }

    #[test]
    fn rejects_await_resume_shape() {
        let mut function = func("await_bad");
        function.entry = BlockId(0);
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.blocks = vec![
            reachable_block(
                Vec::new(),
                Vec::new(),
                Terminator::Await {
                    task: Operand::Const(ConstId(0)),
                    resume: (BlockId(1), ValueId(5)),
                    error_edge: None,
                    line: Line::new(1),
                },
            ),
            reachable_block(vec![ValueId(0)], Vec::new(), Terminator::Return(None)),
        ];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::AwaitResumeParamMismatch {
            block: BlockId(0),
            expected: ValueId(0),
            found: ValueId(5),
        }));
    }

    #[test]
    fn accepts_and_checks_error_edges() {
        let mut function = func("errors");
        function.entry = BlockId(0);
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.annotate_value(ValueId(1), ValueClass::Scalar);
        function.blocks = vec![
            reachable_block(
                Vec::new(),
                vec![
                    Inst::new(
                        InstKind::Binary {
                            op: levitas_core::ops::BinaryOp::Add,
                            lhs: Operand::Const(ConstId(0)),
                            rhs: Operand::Const(ConstId(1)),
                        },
                        vec![ValueId(0)],
                        Line::new(1),
                    )
                    .with_error_edge(BlockId(1)),
                ],
                Terminator::Return(Some(Operand::Value(ValueId(0)))),
            ),
            reachable_block(vec![ValueId(1)], Vec::new(), Terminator::Return(None)),
        ];
        verify_ok(&function);

        // A non-throwing op may not carry an error edge.
        function.blocks[0].insts[0].kind = InstKind::Const(ConstId(0));
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::ErrorEdgeOnNonThrowingOp {
            block: BlockId(0),
            inst: 0,
        }));

        // A landing block must have one error parameter.
        function.blocks[0].insts[0].kind = InstKind::Truthy(Operand::Const(ConstId(0)));
        function.blocks[0].insts[0].results.clear();
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::WrongResultCount {
            block: BlockId(0),
            inst: 0,
            expected: 1,
            found: 0,
        }));
        assert!(errors.contains(&VerifyError::ErrorEdgeOnNonThrowingOp {
            block: BlockId(0),
            inst: 0,
        }));
    }

    #[test]
    fn rejects_bad_store_target_and_table_refs() {
        let mut function = func("refs");
        function.entry = BlockId(0);
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.locals.clear();
        function.captures.clear();
        function.cleanups.clear();
        function.patterns.clear();
        function.params = Vec::new();
        function.blocks = vec![reachable_block(
            Vec::new(),
            vec![
                Inst::new(InstKind::Const(ConstId(29)), vec![ValueId(0)], Line::new(1)),
                Inst::new(
                    InstKind::StoreSlot {
                        slot: SlotRef::Import {
                            slot: ImportSlot(0),
                            name: NameId(9),
                        },
                        value: Operand::Value(ValueId(0)),
                    },
                    Vec::new(),
                    Line::new(1),
                ),
                Inst::new(
                    InstKind::CleanupPoint(CleanupId(4)),
                    Vec::new(),
                    Line::new(1),
                ),
                Inst::new(
                    InstKind::ClearRange { base: 5, end: 2 },
                    Vec::new(),
                    Line::new(1),
                ),
                Inst::new(
                    InstKind::GetAttr {
                        base: Operand::Value(ValueId(0)),
                        attr: NameId(8),
                        export: None,
                    },
                    vec![ValueId(0)],
                    Line::new(1),
                ),
            ],
            Terminator::Return(None),
        )];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::ConstantOutOfRange(ConstId(29))));
        assert!(errors.contains(&VerifyError::NameOutOfRange(NameId(9))));
        assert!(errors.contains(&VerifyError::CleanupOutOfRange(CleanupId(4))));
        assert!(errors.contains(&VerifyError::InvalidClearRange {
            block: BlockId(0),
            inst: 3,
            base: 5,
            end: 2,
        }));
        assert!(errors.contains(&VerifyError::InvalidStoreTarget {
            block: BlockId(0),
            inst: 1,
            slot: SlotRef::Import {
                slot: ImportSlot(0),
                name: NameId(9),
            },
        }));
    }

    #[test]
    fn rejects_drop_of_scalar_or_const() {
        let mut function = func("drop");
        function.entry = BlockId(0);
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.blocks = vec![reachable_block(
            Vec::new(),
            vec![
                Inst::new(InstKind::Const(ConstId(0)), vec![ValueId(0)], Line::new(1)),
                Inst::new(
                    InstKind::Drop(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(1),
                ),
                Inst::new(
                    InstKind::Drop(Operand::Const(ConstId(0))),
                    Vec::new(),
                    Line::new(1),
                ),
            ],
            Terminator::Return(None),
        )];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::DropOfNonLinearValue {
            block: BlockId(0),
            inst: 1,
            value: ValueId(0),
            class: ValueClass::Scalar,
        }));
        assert!(errors.contains(&VerifyError::DropOfConstant {
            block: BlockId(0),
            inst: 2,
            value: ConstId(0),
        }));
    }

    #[test]
    fn loop_backedge_requires_safepoint() {
        let mut function = func("loop");
        function.entry = BlockId(0);
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.blocks = vec![
            reachable_block(
                Vec::new(),
                vec![Inst::new(
                    InstKind::Const(ConstId(1)),
                    vec![ValueId(0)],
                    Line::new(1),
                )],
                Terminator::Jump(BlockId(1), Vec::new()),
            ),
            reachable_block(
                Vec::new(),
                Vec::new(),
                Terminator::Branch {
                    cond: Operand::Value(ValueId(0)),
                    then_target: (BlockId(2), Vec::new()),
                    else_target: (BlockId(3), Vec::new()),
                },
            ),
            reachable_block(
                Vec::new(),
                Vec::new(),
                Terminator::Jump(BlockId(1), Vec::new()),
            ),
            reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
        ];
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::MissingLoopSafepoint { block: BlockId(2) }));

        function.blocks[2]
            .insts
            .push(Inst::new(InstKind::Safepoint, Vec::new(), Line::new(3)));
        verify_ok(&function);
    }

    #[test]
    fn checks_extended_operations_and_param_bound_indices() {
        let mut function = func("extended");
        function.param_decls = vec![ParamDecl {
            name: "x".into(),
            local: LocalId(0),
            has_default: true,
            default: None,
        }];
        function.locals = vec![crate::interpreter::vm::ir::LocalDecl { name: "iter".into() }];
        function.entry = BlockId(0);
        let classes = [
            (0, ValueClass::Scalar),
            (1, ValueClass::Owned),
            (2, ValueClass::Scalar),
            (3, ValueClass::Scalar),
            (4, ValueClass::Scalar),
            (5, ValueClass::Scalar),
            (6, ValueClass::Scalar),
            (7, ValueClass::Scalar),
        ];
        for (id, class) in classes {
            function.annotate_value(ValueId(id), class);
        }
        function.blocks = vec![reachable_block(
            Vec::new(),
            vec![
                Inst::new(InstKind::ParamBound(0), vec![ValueId(0)], Line::new(1)),
                Inst::new(InstKind::ValidateMapKey(Operand::Const(ConstId(0))), Vec::new(), Line::new(2)),
                Inst::new(InstKind::ValidateEnumerate(Operand::Const(ConstId(0))), Vec::new(), Line::new(2)),
                Inst::new(InstKind::IterPrepare { iter: Operand::Const(ConstId(0)), slot: LocalId(0) }, Vec::new(), Line::new(3)),
                Inst::new(InstKind::IterNext { slot: LocalId(0) }, vec![ValueId(1), ValueId(2)], Line::new(3)),
                Inst::new(InstKind::Drop(Operand::Value(ValueId(1))), Vec::new(), Line::new(3)),
                Inst::new(InstKind::RangePrepare { start: Operand::Const(ConstId(0)), stop: Operand::Const(ConstId(0)), step: None }, vec![ValueId(3)], Line::new(4)),
                Inst::new(InstKind::RangeNext { state: Operand::Value(ValueId(3)) }, vec![ValueId(4), ValueId(5), ValueId(6)], Line::new(4)),
                Inst::new(InstKind::LoadUndefined(NameId(0)), vec![ValueId(7)], Line::new(5)),
                Inst::new(InstKind::Raise { kind: NameId(0), message: NameId(1) }, Vec::new(), Line::new(6)),
            ],
            Terminator::Return(None),
        )];
        verify_ok(&function);

        function.blocks[0].insts[0] = Inst::new(InstKind::ParamBound(9), vec![ValueId(0)], Line::new(1));
        function.blocks[0].insts[3] = Inst::new(InstKind::IterPrepare { iter: Operand::Const(ConstId(0)), slot: LocalId(4) }, Vec::new(), Line::new(3));
        function.names.push("extra".into());
        function.blocks[0].insts.push(Inst::new(
            InstKind::Construct {
                head: ConstructHead::Dotted {
                    head: Operand::Const(ConstId(0)),
                    variant_selected: Operand::Const(ConstId(0)),
                    variant: NameId(9),
                },
                fields: vec![(NameId(8), Operand::Const(ConstId(0)))],
            },
            vec![ValueId(0)],
            Line::new(7),
        ));
        let errors = verify_err(&function);
        assert!(errors.contains(&VerifyError::ParamIndexOutOfRange {
            block: BlockId(0),
            inst: 0,
            index: 9,
            params: 1,
        }));
        assert!(errors.contains(&VerifyError::LocalOutOfRange(LocalId(4))));
        assert!(errors.contains(&VerifyError::NameOutOfRange(NameId(9))));
        assert!(errors.contains(&VerifyError::DuplicateDefinition(ValueId(0))));
    }
}
