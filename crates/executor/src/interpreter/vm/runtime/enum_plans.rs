//! Weak per-enum-type resolution plans for pattern heads and enum
//! construction.
//!
//! Resolution validates variant/field names once per live enum type
//! allocation and caches only the resulting declaration-order indices.
//! Cache slots hold `Weak<EnumTypeVal>` entries and are checked by
//! allocation identity (Rc::ptr_eq semantics), so they never keep a
//! declaration alive and a stale address reused by a new declaration is
//! never trusted. Dead entries are pruned on insert; live entries are
//! bounded by the compiled sites and enum declarations actually used.
//! The caches live on the interpreter (never in shared Proto metadata),
//! so transfer/isolate destinations start with fresh plans even when
//! they share compiled protos.

use super::*;
use super::construct::{enum_has_no_variant, variant_has_no_field, EnumConstructIndex};
use std::fmt;
use std::rc::Weak;

/// Same-allocation check for a weak cache key and a live declaration:
/// the weak reference must still have a strong owner (so a freed
/// allocation reused at the same address cannot match) and point at the
/// exact declaration allocation.
#[inline]
fn weak_points_to(weak: &Weak<EnumTypeVal>, decl: &Rc<EnumTypeVal>) -> bool {
    weak.strong_count() > 0 && weak.as_ptr() == Rc::as_ptr(decl)
}

/// One site's per-live-enum-type plans. Entries are kept in first-seen
/// order and looked up by pointer identity, so a site whose head is a
/// dynamic enum-type binding reuses one plan per allocation without
/// name/hash lookups.
struct PlanSlot<T> {
    entries: Vec<(Weak<EnumTypeVal>, Rc<T>)>,
}

impl<T> Default for PlanSlot<T> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<T: fmt::Debug> fmt::Debug for PlanSlot<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.entries.iter()).finish()
    }
}

impl<T> PlanSlot<T> {
    fn find(&self, decl: &Rc<EnumTypeVal>) -> Option<&Rc<T>> {
        self.entries
            .iter()
            .rev()
            .find(|(weak, _)| weak_points_to(weak, decl))
            .map(|(_, plan)| plan)
    }

    fn insert(&mut self, weak: Weak<EnumTypeVal>, plan: Rc<T>) {
        let key = weak.as_ptr();
        // Drop entries whose declaration is gone and replace any stale
        // entry for the same live allocation.
        self.entries.retain(|(entry_weak, _)| {
            entry_weak.strong_count() > 0 && entry_weak.as_ptr() != key
        });
        self.entries.push((weak, plan));
    }
}

/// Per-proto table of site slots, aligned lazily with `vm_protos`.
struct ProtoPlanTable<T> {
    protos: Vec<Vec<PlanSlot<T>>>,
}

impl<T> Default for ProtoPlanTable<T> {
    fn default() -> Self {
        Self { protos: Vec::new() }
    }
}

impl<T: fmt::Debug> fmt::Debug for ProtoPlanTable<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.protos.iter()).finish()
    }
}

impl<T> ProtoPlanTable<T> {
    fn plan_ref(&self, proto_id: usize, site: usize, decl: &Rc<EnumTypeVal>) -> Option<&T> {
        let slot = self.protos.get(proto_id)?.get(site)?;
        slot.find(decl).map(|plan| &**plan)
    }

    fn plan_rc(&self, proto_id: usize, site: usize, decl: &Rc<EnumTypeVal>) -> Option<Rc<T>> {
        self.protos
            .get(proto_id)?
            .get(site)?
            .find(decl)
            .cloned()
    }

    fn store(&mut self, proto_id: usize, site: usize, decl: &Rc<EnumTypeVal>, plan: Rc<T>) {
        if self.protos.len() <= proto_id {
            self.protos.resize_with(proto_id + 1, Vec::new);
        }
        let slots = &mut self.protos[proto_id];
        if slots.len() <= site {
            slots.resize_with(site + 1, PlanSlot::default);
        }
        slots[site].insert(Rc::downgrade(decl), plan);
    }
}

/// Resolved checks of one `VariantHeadMeta` against one declaration:
/// each check's declared variant index and field positions parallel to
/// `VariantCheck::fields`.
#[derive(Debug)]
pub(crate) struct ResolvedVariantHead {
    checks: Vec<ResolvedVariantCheck>,
}

#[derive(Debug)]
pub(crate) struct ResolvedVariantCheck {
    pub(crate) variant_index: usize,
    pub(crate) field_indices: Vec<usize>,
}

impl ResolvedVariantHead {
    pub(crate) fn check(&self, index: usize) -> Option<&ResolvedVariantCheck> {
        self.checks.get(index)
    }
}

/// Match-pattern head plan cache: indexed by proto id and
/// `VariantHeadMeta` index, with one weak-keyed plan per live enum
/// declaration allocation.
#[derive(Debug, Default)]
pub(crate) struct PatternPlanCache {
    table: ProtoPlanTable<ResolvedVariantHead>,
}

impl PatternPlanCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_valid(&self, proto_id: usize, meta_idx: usize, decl: &Rc<EnumTypeVal>) -> bool {
        self.table.plan_ref(proto_id, meta_idx, decl).is_some()
    }

    pub(crate) fn check(
        &self,
        proto_id: usize,
        meta_idx: usize,
        check_idx: usize,
        decl: &Rc<EnumTypeVal>,
    ) -> Option<&ResolvedVariantCheck> {
        self.table
            .plan_ref(proto_id, meta_idx, decl)?
            .check(check_idx)
    }

    pub(crate) fn plan_rc(
        &self,
        proto_id: usize,
        meta_idx: usize,
        decl: &Rc<EnumTypeVal>,
    ) -> Option<Rc<ResolvedVariantHead>> {
        self.table.plan_rc(proto_id, meta_idx, decl)
    }

    pub(crate) fn store(
        &mut self,
        proto_id: usize,
        meta_idx: usize,
        decl: &Rc<EnumTypeVal>,
        plan: ResolvedVariantHead,
    ) {
        self.table.store(proto_id, meta_idx, decl, Rc::new(plan));
    }
}

/// Resolve and validate every check in one head meta against `decl`,
/// preserving the check/variant/field validation order of
/// `OP_RESOLVE_VARIANT_HEAD`: variant existence first, then fields in
/// declaration order, for checks in meta order.
pub(crate) fn resolve_variant_head_plan(
    meta: &VariantHeadMeta,
    decl: &Rc<EnumTypeVal>,
    line: usize,
) -> IResult<ResolvedVariantHead> {
    let mut checks = Vec::with_capacity(meta.checks.len());
    for check in &meta.checks {
        let Some(variant_index) = decl.variant_position(&check.variant) else {
            return Err(enum_has_no_variant(line, decl.name(), &check.variant));
        };
        let Some(vdecl) = decl.variants().get(variant_index) else {
            return Err(enum_has_no_variant(line, decl.name(), &check.variant));
        };
        let mut field_indices = Vec::with_capacity(check.fields.len());
        for fname in &check.fields {
            let Some(field_index) = vdecl.field_position(fname) else {
                return Err(variant_has_no_field(line, decl.name(), &check.variant, fname));
            };
            field_indices.push(field_index);
        }
        checks.push(ResolvedVariantCheck { variant_index, field_indices });
    }
    Ok(ResolvedVariantHead { checks })
}

/// One supplied enum-construction field: the declared slots its name
/// fills (`None` when the name is not declared by the variant) and
/// whether it duplicates an earlier supplied field.
#[derive(Debug)]
pub(crate) struct ResolvedSuppliedField {
    pub(crate) slots: Option<Vec<usize>>,
    pub(crate) duplicate: bool,
}

/// Resolved enum-construction plan for one (site, declaration):
/// declared variant index, resolved supplied-field slot sets/duplicate
/// flags, and declaration-slot -> supplied-field source mapping.
#[derive(Debug)]
pub(crate) struct ResolvedEnumConstruct {
    pub(crate) variant_index: usize,
    pub(crate) supplied: Vec<ResolvedSuppliedField>,
    pub(crate) slot_sources: Vec<Option<usize>>,
}

/// Construction validation/index plan cache: indexed by proto id and
/// prepare-site index, with one weak-keyed plan per live enum
/// declaration allocation.
#[derive(Debug, Default)]
pub(crate) struct ConstructPlanCache {
    table: ProtoPlanTable<ResolvedEnumConstruct>,
}

impl ConstructPlanCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_valid(
        &self,
        proto_id: usize,
        prepare_idx: usize,
        decl: &Rc<EnumTypeVal>,
    ) -> bool {
        self.table.plan_ref(proto_id, prepare_idx, decl).is_some()
    }

    pub(crate) fn plan_rc(
        &self,
        proto_id: usize,
        prepare_idx: usize,
        decl: &Rc<EnumTypeVal>,
    ) -> Option<Rc<ResolvedEnumConstruct>> {
        self.table.plan_rc(proto_id, prepare_idx, decl)
    }

    pub(crate) fn store(
        &mut self,
        proto_id: usize,
        prepare_idx: usize,
        decl: &Rc<EnumTypeVal>,
        plan: Rc<ResolvedEnumConstruct>,
    ) {
        self.table.store(proto_id, prepare_idx, decl, plan);
    }
}

/// Resolve the variant and supplied-field indices for an enum
/// construction. Only a missing variant errors here (preserving
/// OP_CONSTRUCT_PREPARE precedence); unknown/duplicate/missing field
/// errors stay deferred to OP_CONSTRUCT validation in declaration and
/// supplied order.
pub(crate) fn resolve_construct_plan<'a, I>(
    decl: &Rc<EnumTypeVal>,
    variant_name: &str,
    field_names: I,
    index: &EnumConstructIndex,
    line: usize,
) -> IResult<ResolvedEnumConstruct>
where
    I: IntoIterator<Item = &'a str>,
{
    let Some(variant_index) = index.variant_index(variant_name) else {
        return Err(enum_has_no_variant(line, decl.name(), variant_name));
    };
    let Some(vdecl) = decl.variants().get(variant_index) else {
        return Err(enum_has_no_variant(line, decl.name(), variant_name));
    };
    let declared_len = vdecl.fields().len();
    let mut supplied: Vec<ResolvedSuppliedField> = Vec::new();
    let mut slot_sources: Vec<Option<usize>> = vec![None; declared_len];
    for (supplied_idx, name) in field_names.into_iter().enumerate() {
        let slots = index.declared_slots(variant_index, name);
        let duplicate = match slots {
            Some(slots) => {
                let duplicate = supplied.iter().any(|prev| {
                    prev.slots.as_ref().is_some_and(|prev_slots| {
                        prev_slots.iter().any(|slot| slots.contains(slot))
                    })
                });
                for &slot in slots {
                    if let Some(source) = slot_sources.get_mut(slot) {
                        if source.is_none() {
                            *source = Some(supplied_idx);
                        }
                    }
                }
                duplicate
            }
            None => false,
        };
        supplied.push(ResolvedSuppliedField {
            slots: slots.map(|slots| slots.to_vec()),
            duplicate,
        });
    }
    Ok(ResolvedEnumConstruct { variant_index, supplied, slot_sources })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::construct::ConstructIndexCache;
    use levitas_core::value::EnumVariantVal;

    fn vdecl(fields: &[&str]) -> EnumVariantVal {
        EnumVariantVal::new("V", fields.iter().map(|f| f.to_string()).collect())
    }

    #[test]
    fn plan_caches_key_by_allocation_hold_types_weakly_and_reuse_live_types() {
        let decl = Rc::new(EnumTypeVal::new("E", vec![vdecl(&["x"])]));
        let mut cache = PatternPlanCache::new();
        let meta = VariantHeadMeta {
            checks: vec![VariantCheck { variant: "V".to_string(), fields: vec!["x".to_string()] }],
        };
        let plan = resolve_variant_head_plan(&meta, &decl, 7).expect("plan");
        assert_eq!(plan.check(0).map(|c| c.variant_index), Some(0));
        assert_eq!(plan.check(0).map(|c| c.field_indices.as_slice()), Some([0].as_slice()));
        cache.store(0, 0, &decl, plan);
        assert!(cache.is_valid(0, 0, &decl));
        assert_eq!(cache.check(0, 0, 0, &decl).map(|c| c.variant_index), Some(0));
        let plan_before = cache.plan_rc(0, 0, &decl).expect("cached plan");

        // A distinct declaration with identical contents has distinct
        // nominal identity: it is a miss, not reused.
        let twin = Rc::new(EnumTypeVal::new("E", vec![vdecl(&["x"])]));
        assert!(!cache.is_valid(0, 0, &twin));
        let twin_plan = resolve_variant_head_plan(&meta, &twin, 8).expect("twin plan");
        cache.store(0, 0, &twin, twin_plan);
        assert!(cache.is_valid(0, 0, &decl));
        assert!(cache.is_valid(0, 0, &twin));
        assert!(Rc::ptr_eq(&plan_before, &cache.plan_rc(0, 0, &decl).expect("still cached")));

        // The cache keeps only Weak references: dropping every strong
        // reference expires the entry (and the type).
        let weak = Rc::downgrade(&twin);
        drop(twin);
        assert!(weak.upgrade().is_none());
        let gone_decl = Rc::new(EnumTypeVal::new("Gone", vec![vdecl(&["x"])]));
        let gone_weak = Rc::downgrade(&gone_decl);
        let plan = resolve_variant_head_plan(&meta, &gone_decl, 9).expect("gone plan");
        cache.store(1, 0, &gone_decl, plan);
        assert!(cache.is_valid(1, 0, &gone_decl));
        drop(gone_decl);
        assert!(gone_weak.upgrade().is_none(), "cache must not keep the enum type alive");
    }

    #[test]
    fn construct_plan_keeps_duplicate_declared_slots_and_first_error_semantics() {
        // Host-built declaration with a repeated declared field name:
        // both declared slots are filled by one supplied name, and two
        // supplied occurrences are rejected as duplicates.
        let decl = Rc::new(EnumTypeVal::new("D", vec![EnumVariantVal::new(
            "V",
            vec!["x".to_string(), "x".to_string(), "y".to_string()],
        )]));
        let mut indices = ConstructIndexCache::new();
        let index = indices.enum_index(&decl);
        let plan = resolve_construct_plan(
            &decl,
            "V",
            ["x", "y", "z"].into_iter(),
            &index,
            4,
        )
        .expect("plan");
        assert_eq!(plan.variant_index, 0);
        assert_eq!(plan.supplied.len(), 3);
        assert_eq!(plan.supplied[0].slots.as_deref(), Some([0, 1].as_slice()));
        assert!(!plan.supplied[0].duplicate);
        assert!(!plan.supplied[1].duplicate);
        assert!(plan.supplied[2].slots.is_none());
        assert_eq!(plan.slot_sources, vec![Some(0), Some(0), Some(1)]);

        let dup_plan = resolve_construct_plan(&decl, "V", ["x", "x"].into_iter(), &index, 4)
            .expect("dup plan");
        assert!(dup_plan.supplied[1].duplicate);
        let err = resolve_construct_plan(&decl, "Nope", ["x"].into_iter(), &index, 4)
            .expect_err("missing variant");
        assert_eq!(err.kind(), "type");
        assert_eq!(err.msg(), "enum D has no variant 'Nope'");
        assert_eq!(err.line(), 4);
    }

    #[test]
    fn variant_plan_keeps_first_declaration_variant_and_field_indices() {
        let decl = Rc::new(EnumTypeVal::new(
            "E",
            vec![
                EnumVariantVal::new("V", vec!["x".to_string(), "y".to_string()]),
                EnumVariantVal::new("V", vec!["y".to_string()]),
            ],
        ));
        let meta = VariantHeadMeta {
            checks: vec![VariantCheck {
                variant: "V".to_string(),
                fields: vec!["y".to_string(), "x".to_string()],
            }],
        };
        let plan = resolve_variant_head_plan(&meta, &decl, 3).expect("plan");
        let check = plan.check(0).expect("check");
        // First declaration of V wins; field indices follow that variant.
        assert_eq!(check.variant_index, 0);
        assert_eq!(check.field_indices, vec![1, 0]);
        let bad = VariantHeadMeta {
            checks: vec![VariantCheck {
                variant: "V".to_string(),
                fields: vec!["nope".to_string()],
            }],
        };
        let err = resolve_variant_head_plan(&bad, &decl, 5).expect_err("bad field");
        assert_eq!(err.kind(), "type");
        assert_eq!(err.msg(), "variant E.V has no field 'nope'");
        assert_eq!(err.line(), 5);
    }
}
