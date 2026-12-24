//! Record and enum construction helpers and per-type field indexes.

use super::*;
use std::rc::Weak;

pub(in crate::interpreter) fn enum_type_requires_variant(
    line: usize,
    decl: &EnumTypeVal,
) -> RuntimeError {
    let first = decl.variants().first().map(|v| v.name()).unwrap_or("Variant");
    err_kind(
        line,
        "type",
        format!(
            "enum type {} requires a variant name (write {}.{} {{ ... }})",
            decl.name(),
            decl.name(),
            first
        ),
    )
}

pub(in crate::interpreter) fn record_type_has_no_variants(
    line: usize,
    name: &str,
) -> RuntimeError {
    err_kind(line, "type", format!("record type {} has no variants", name))
}

pub(in crate::interpreter) fn cannot_construct_record(
    line: usize,
    value: &Value,
) -> RuntimeError {
    err_kind(
        line,
        "type",
        format!("cannot construct record from {} (type {})", value.repr(), value.type_name()),
    )
}

pub(in crate::interpreter) fn enum_has_no_variant(
    line: usize,
    enum_name: &str,
    variant: &str,
) -> RuntimeError {
    err_kind(line, "type", format!("enum {} has no variant '{}'", enum_name, variant))
}

pub(in crate::interpreter) fn variant_has_no_field(
    line: usize,
    enum_name: &str,
    variant: &str,
    field: &str,
) -> RuntimeError {
    err_kind(line, "type", format!("variant {}.{} has no field '{}'", enum_name, variant, field))
}

/// Per-type field-order indexes for record/enum construction, cached on the
/// interpreter so repeated constructions do not rescan the declared fields
/// (or, for enums, the declared variants) on every execution.
///
/// Keys are allocation addresses of the type values (nominal identity is the
/// Rc allocation); the stored Weak keeps no type alive and is checked with
/// Rc::ptr_eq on every hit, so a descriptor is only reused for the exact
/// allocation it was built from.
#[derive(Debug, Default)]
pub(crate) struct ConstructIndexCache {
    pub(in crate::interpreter) records: HashMap<usize, (Weak<RecordTypeVal>, Rc<RecordConstructIndex>)>,
    pub(in crate::interpreter) enums: HashMap<usize, (Weak<EnumTypeVal>, Rc<EnumConstructIndex>)>,
}

#[derive(Debug)]
pub(crate) struct RecordConstructIndex {
    pub(in crate::interpreter) slots_by_field: HashMap<String, Rc<[usize]>>,
}

impl RecordConstructIndex {
    pub(crate) fn declared_slots(&self, name: &str) -> Option<&[usize]> {
        self.slots_by_field.get(name).map(|slots| &**slots)
    }
}

#[derive(Debug)]
pub(crate) struct EnumConstructIndex {
    pub(in crate::interpreter) variant_by_name: HashMap<String, usize>,
    pub(in crate::interpreter) slots_by_variant_field: Vec<HashMap<String, Rc<[usize]>>>,
}

impl EnumConstructIndex {
    pub(crate) fn variant_index(&self, name: &str) -> Option<usize> {
        self.variant_by_name.get(name).copied()
    }

    pub(crate) fn declared_slots(&self, variant: usize, name: &str) -> Option<&[usize]> {
        self.slots_by_variant_field[variant].get(name).map(|slots| &**slots)
    }
}

fn construct_field_slots(fields: &[String]) -> HashMap<String, Rc<[usize]>> {
    let mut slots_by_field: HashMap<String, Vec<usize>> = HashMap::new();
    for (slot, name) in fields.iter().enumerate() {
        slots_by_field.entry(name.clone()).or_default().push(slot);
    }
    slots_by_field
        .into_iter()
        .map(|(name, slots)| (name, Rc::from(slots)))
        .collect()
}

impl ConstructIndexCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn record_index(&mut self, typ: &Rc<RecordTypeVal>) -> Rc<RecordConstructIndex> {
        let key = Rc::as_ptr(typ) as usize;
        if let Some((live, index)) = self.records.get(&key) {
            if live.upgrade().is_some_and(|current| Rc::ptr_eq(&current, typ)) {
                return index.clone();
            }
        }
        let index = Rc::new(RecordConstructIndex {
            slots_by_field: construct_field_slots(typ.fields()),
        });
        self.records.insert(key, (Rc::downgrade(typ), index.clone()));
        index
    }

    pub(crate) fn enum_index(&mut self, decl: &Rc<EnumTypeVal>) -> Rc<EnumConstructIndex> {
        let key = Rc::as_ptr(decl) as usize;
        if let Some((live, index)) = self.enums.get(&key) {
            if live.upgrade().is_some_and(|current| Rc::ptr_eq(&current, decl)) {
                return index.clone();
            }
        }
        let mut variant_by_name: HashMap<String, usize> = HashMap::new();
        let mut slots_by_variant_field = Vec::with_capacity(decl.variants().len());
        for (variant, vdecl) in decl.variants().iter().enumerate() {
            variant_by_name.entry(vdecl.name().to_string()).or_insert(variant);
            slots_by_variant_field.push(construct_field_slots(vdecl.fields()));
        }
        let index = Rc::new(EnumConstructIndex {
            variant_by_name,
            slots_by_variant_field,
        });
        self.enums.insert(key, (Rc::downgrade(decl), index.clone()));
        index
    }
}
