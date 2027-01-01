//! Destination-side transfer resolvers: module/function/native rebinding for
//! module environment transfer, channel materialization, and isolate results.

use super::*;
use levitas_core::transfer::{EnumTypeKey, RecordTypeKey};
use levitas_core::value::{catalog_record_type, prelude_record_type, EnumTypeVal, RecordTypeVal};

fn record_schema_matches(fields: &[String], expected: &[&str]) -> bool {
    fields.len() == expected.len()
        && fields
            .iter()
            .zip(expected.iter())
            .all(|(actual, expected)| actual == expected)
}

/// Compiler-known records created at runtime (enumerate Pair, channel
/// RecvResult, process results) are not always present as bytecode constants.
/// Resolve their stable declaration ids to the shared canonical descriptor
/// without inserting a per-interpreter registry entry or scanning every
/// module/proto on each materialization.
fn known_record_type(key: &RecordTypeKey) -> Option<Rc<RecordTypeVal>> {
    let schema = match key.decl_id.as_str() {
        "prelude:Pair" => ("Pair", &["first", "second"][..]),
        "prelude:IteratorStep" | "prelude:RecvResult" => {
            let name = if key.decl_id == "prelude:IteratorStep" {
                "IteratorStep"
            } else {
                "RecvResult"
            };
            (name, &["done", "value"][..])
        }
        "std.process:ProcessResult" => (
            "ProcessResult",
            &["exit_code", "signal", "success", "timed_out", "stdout", "stderr"][..],
        ),
        "std.process:ProcessStatus" => (
            "ProcessStatus",
            &["exit_code", "signal", "success", "timed_out"][..],
        ),
        _ => return None,
    };
    if key.name != schema.0 || !record_schema_matches(&key.fields, schema.1) {
        return None;
    }
    if key.decl_id == "std.process:ProcessResult" || key.decl_id == "std.process:ProcessStatus" {
        catalog_record_type(schema.0)
    } else {
        prelude_record_type(schema.0)
    }
}

/// Persistent per-interpreter nominal declaration registry. Every transfer
/// resolver for one isolate shares this registry so an unseen transferred
/// declaration materializes to one stable Rc for all repeated snapshots
/// (channel receives, isolate returns, copied modules) instead of a fresh
/// allocation per materialization.
#[derive(Default)]
pub(crate) struct NominalTypeRegistry {
    records: HashMap<RecordTypeKey, Rc<RecordTypeVal>>,
    enums: HashMap<EnumTypeKey, Rc<EnumTypeVal>>,
    /// Insertion-version -> key for live record declarations. Versions are
    /// monotone and let a failed throwaway compile unit release exactly the
    /// entries it added, even after later units have allocated their own.
    record_versions: std::collections::BTreeMap<u64, RecordTypeKey>,
    enum_versions: std::collections::BTreeMap<u64, EnumTypeKey>,
    next_version: u64,
}

impl NominalTypeRegistry {
    pub(crate) fn len(&self) -> usize {
        self.records.len() + self.enums.len()
    }

    /// Current insertion watermark. Anything added after this watermark
    /// belongs to the compile unit whose checkpoint was taken here.
    pub(crate) fn version(&self) -> u64 {
        self.next_version
    }

    /// Remove every registry entry inserted with a version in
    /// [`start`, `end`). Used when a failed or quarantined compile unit's
    /// protos and environment are discarded.
    pub(crate) fn release_range(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let records: Vec<(u64, RecordTypeKey)> = self
            .record_versions
            .range(start..end)
            .map(|(version, key)| (*version, key.clone()))
            .collect();
        for (version, key) in records {
            self.records.remove(&key);
            self.record_versions.remove(&version);
        }
        let enums: Vec<(u64, EnumTypeKey)> = self
            .enum_versions
            .range(start..end)
            .map(|(version, key)| (*version, key.clone()))
            .collect();
        for (version, key) in enums {
            self.enums.remove(&key);
            self.enum_versions.remove(&version);
        }
    }

    fn insert_record(&mut self, key: RecordTypeKey, typ: Rc<RecordTypeVal>) {
        let version = self.next_version;
        self.next_version += 1;
        self.records.insert(key.clone(), typ);
        self.record_versions.insert(version, key);
    }

    fn insert_enum(&mut self, key: EnumTypeKey, typ: Rc<EnumTypeVal>) {
        let version = self.next_version;
        self.next_version += 1;
        self.enums.insert(key.clone(), typ);
        self.enum_versions.insert(version, key);
    }

    pub(crate) fn resolve_record(&mut self, key: &RecordTypeKey) -> Rc<RecordTypeVal> {
        if let Some(existing) = self.records.get(key) {
            return existing.clone();
        }
        if let Some(known) = known_record_type(key) {
            return known;
        }
        let typ = key.to_type();
        self.insert_record(key.clone(), typ.clone());
        typ
    }

    pub(crate) fn resolve_enum(&mut self, key: &EnumTypeKey) -> Rc<EnumTypeVal> {
        if let Some(existing) = self.enums.get(key) {
            return existing.clone();
        }
        let typ = key.to_type();
        self.insert_enum(key.clone(), typ.clone());
        typ
    }

    pub(crate) fn canonical_or_insert_record(
        &mut self,
        typ: Rc<RecordTypeVal>,
    ) -> Rc<RecordTypeVal> {
        let key = RecordTypeKey::from_type(&typ);
        if let Some(existing) = self.records.get(&key) {
            return existing.clone();
        }
        self.insert_record(key, typ.clone());
        typ
    }

    pub(crate) fn canonical_or_insert_enum(
        &mut self,
        typ: Rc<EnumTypeVal>,
    ) -> Rc<EnumTypeVal> {
        let key = EnumTypeKey::from_type(&typ);
        if let Some(existing) = self.enums.get(&key) {
            return existing.clone();
        }
        self.insert_enum(key, typ.clone());
        typ
    }

}

/// Construct a destination-bound VmFunctionVal from a snapshot identity.
pub(crate) fn vm_function_value(
    dest_interpreter_id: u64,
    module_id: usize,
    identity: &VmFunctionIdentity,
    captures: Vec<Option<Value>>,
) -> Value {
    Value::VmFunction(Rc::new(VmFunctionVal {
        name: identity.name.as_ref().map(|name| Rc::from(name.as_str())),
        proto_id: identity.proto_id,
        captures: Captures::from(captures),
        module_id,
        module_identity: identity.module_identity.as_ref().map(|id| Rc::from(id.as_str())),
        interpreter_id: dest_interpreter_id,
    }))
}

/// Resolve a capture-free named module function to its destination binding.
pub(crate) fn named_module_binding(
    env_bound: &HashMap<(usize, String, usize), Value>,
    captures: &[Option<Value>],
    identity: &VmFunctionIdentity,
    dest_module: Option<usize>,
) -> Option<Value> {
    if !captures.is_empty() {
        return None;
    }
    let name = identity.name.as_ref()?;
    let dest_module = dest_module?;
    env_bound
        .get(&(dest_module, name.clone(), identity.proto_id))
        .cloned()
}

/// Look up a destination native export by module/export identity.
pub(crate) fn find_native_export(
    native_exports: &HashMap<String, HashMap<String, Value>>,
    identity: &NativeFunctionIdentity,
) -> Option<Value> {
    native_exports
        .get(&identity.module)
        .and_then(|exports| exports.get(&identity.name))
        .cloned()
}

pub(crate) fn native_export_or_missing(
    native_exports: &HashMap<String, HashMap<String, Value>>,
    identity: &NativeFunctionIdentity,
) -> Result<Value, HostError> {
    find_native_export(native_exports, identity).ok_or_else(|| {
        HostError::host(format!(
            "native module '{}' export '{}' is not available in the destination isolate",
            identity.module, identity.name
        ))
    })
}

/// Rebuild a native function fallback value for a destination interpreter,
/// preserving closure-backed sync/async exports before static producers.
fn native_function_value(dest_interpreter_id: u64, identity: &NativeFunctionIdentity) -> Value {
    let module = identity.module.clone();
    let name = identity.name.clone();
    let val = if let Some(closure) = &identity.closure {
        NativeFnVal::new_sync_closure(
            module,
            name,
            identity.arity,
            closure.clone(),
            dest_interpreter_id,
        )
    } else if let Some(async_closure) = &identity.async_closure {
        NativeFnVal::new_async_closure(
            module,
            name,
            identity.arity,
            async_closure.clone(),
            dest_interpreter_id,
        )
    } else if let Some(f) = identity.async_func {
        NativeFnVal::new_async(module, name, identity.arity, f, dest_interpreter_id)
    } else {
        NativeFnVal::new_sync(module, name, identity.arity, identity.func, dest_interpreter_id)
    }
    .with_params(identity.params.clone())
    .with_result_type(identity.result_type.clone());
    Value::NativeFunction(Rc::new(val))
}

/// Executor transfer resolver for channel messages (SPEC 10.7):
/// every send -- even within one isolate -- builds a core
/// TransferSnapshot through the build-side hooks and the receiver
/// materializes through this resolver, so cells copy independently
/// and cycles/aliasing are preserved by snapshot node identity.
/// Build-side identity is the core default (function code identity,
/// native module/export, record/enum descriptors, host policies:
/// Local rejected, Shared/Transfer via descriptor); each user
/// function also carries its defining module's stable identity
/// string (VmFunctionVal::module_identity). Materialize rebinds
/// through THIS isolate's environments: user functions resolve
/// their defining module identity to this isolate's copied module
/// environment, native functions to this isolate's freshly
/// initialized exports by module/export identity, and record/enum
/// types to this isolate's existing declarations where they match
/// nominally.
pub(crate) struct ChannelTransferResolver {
    pub(crate) dest_interpreter_id: u64,
    /// Defining-module identity string -> this isolate's module id,
    /// resolved for snapshot functions sent by another isolate.
    pub(crate) identity_modules: HashMap<String, usize>,
    /// Destination module-environment bindings for capture-free named
    /// functions, keyed by (destination module id, name, proto id):
    /// materializing such a function returns this very value, so the
    /// received handle is identical to the destination's own binding.
    pub(crate) env_bound: HashMap<(usize, String, usize), Value>,
    pub(crate) native_exports: HashMap<String, HashMap<String, Value>>,
    /// `None` for snapshot-building resolvers (channel send), which only
    /// produce symbolic type keys and never materialize destination types.
    pub(crate) nominal_types: Option<Rc<RefCell<NominalTypeRegistry>>>,
}

impl ChannelTransferResolver {
    pub(crate) fn for_build(interpreter_id: u64) -> Self {
        ChannelTransferResolver {
            dest_interpreter_id: interpreter_id,
            identity_modules: HashMap::new(),
            env_bound: HashMap::new(),
            native_exports: HashMap::new(),
            nominal_types: None,
        }
    }
}

impl TransferResolver for ChannelTransferResolver {
    fn resolve_record_type(&self, key: &RecordTypeKey) -> Result<Rc<RecordTypeVal>, HostError> {
        match &self.nominal_types {
            Some(types) => Ok(types.borrow_mut().resolve_record(key)),
            None => Ok(key.to_type()),
        }
    }

    fn resolve_enum_type(&self, key: &EnumTypeKey) -> Result<Rc<EnumTypeVal>, HostError> {
        match &self.nominal_types {
            Some(types) => Ok(types.borrow_mut().resolve_enum(key)),
            None => Ok(key.to_type()),
        }
    }

    fn resolve_named_module_function(
        &self,
        identity: &VmFunctionIdentity,
        captures: &[Option<Value>],
    ) -> Result<Option<Value>, HostError> {
        let dest_module = if identity.source_interpreter_id == self.dest_interpreter_id {
            Some(identity.module_id)
        } else {
            identity
                .module_identity
                .as_ref()
                .and_then(|module_identity| self.identity_modules.get(module_identity).copied())
        };
        Ok(named_module_binding(&self.env_bound, captures, identity, dest_module))
    }

    fn resolve_vm_function(
        &self,
        identity: &VmFunctionIdentity,
        captures: Vec<Option<Value>>,
    ) -> Result<Value, HostError> {
        let module_id = if identity.source_interpreter_id == self.dest_interpreter_id {
            identity.module_id
        } else if let Some(module_identity) = &identity.module_identity {
            *self.identity_modules.get(module_identity).ok_or_else(|| {
                HostError::host("channel message function refers to a module outside the transfer graph")
            })?
        } else {
            return Err(HostError::host("channel message function refers to a module outside the transfer graph"));
        };
        Ok(vm_function_value(self.dest_interpreter_id, module_id, identity, captures))
    }

    fn resolve_native_function(&self, identity: &NativeFunctionIdentity) -> Result<Value, HostError> {
        // Destination-fresh rebinding when this resolver was built
        // with this isolate's native exports (materialize path);
        // otherwise fall back to the stored producer pointer bound
        // to this isolate (same-process native functions).
        if let Some(value) = find_native_export(&self.native_exports, identity) {
            return Ok(value);
        }
        Ok(native_function_value(self.dest_interpreter_id, identity))
    }
    // Builtins rebound by name, host values per descriptor policy
    // (core defaults).
}

/// Destination-side resolver: rebinds snapshot identities to this
/// isolate's copied module environments and fresh native instances.
pub(crate) struct DestResolver<'a> {
    pub(crate) dest_interpreter_id: u64,
    pub(crate) module_map: HashMap<usize, usize>,
    pub(crate) env_bound: &'a HashSet<(usize, String, usize)>,
    pub(crate) native_exports: HashMap<String, HashMap<String, Value>>,
    pub(crate) canonical: RefCell<HashMap<(usize, String, usize), Value>>,
    pub(crate) nominal_types: Rc<RefCell<NominalTypeRegistry>>,
}

impl TransferResolver for DestResolver<'_> {
    fn resolve_named_module_function(
        &self,
        identity: &VmFunctionIdentity,
        captures: &[Option<Value>],
    ) -> Result<Option<Value>, HostError> {
        let Some(name) = &identity.name else {
            return Ok(None);
        };
        // Only true module-environment bindings resolve through the
        // copied environment. They are top-level functions: created
        // once by the module body with no captures. Any other named
        // function (a closure stored in a global, an inner function)
        // falls through to capture-based rebinding below.
        if !captures.is_empty()
            || !self.env_bound.contains(&(identity.module_id, name.clone(), identity.proto_id))
        {
            return Ok(None);
        }
        let dest_module = self.module_map.get(&identity.module_id).copied().ok_or_else(|| {
            HostError::host("transfer snapshot function refers to a module outside the transfer graph")
        })?;
        let key = (dest_module, name.clone(), identity.proto_id);
        if let Some(existing) = self.canonical.borrow().get(&key) {
            return Ok(Some(existing.clone()));
        }
        let value = vm_function_value(self.dest_interpreter_id, dest_module, identity, Vec::new());
        self.canonical.borrow_mut().insert(key, value.clone());
        Ok(Some(value))
    }

    fn resolve_vm_function(
        &self,
        identity: &VmFunctionIdentity,
        captures: Vec<Option<Value>>,
    ) -> Result<Value, HostError> {
        let dest_module = self.module_map.get(&identity.module_id).copied().ok_or_else(|| {
            HostError::host("transfer snapshot function refers to a module outside the transfer graph")
        })?;
        Ok(vm_function_value(self.dest_interpreter_id, dest_module, identity, captures))
    }

    fn resolve_native_function(&self, identity: &NativeFunctionIdentity) -> Result<Value, HostError> {
        native_export_or_missing(&self.native_exports, identity)
    }

    fn resolve_record_type(&self, key: &RecordTypeKey) -> Result<Rc<RecordTypeVal>, HostError> {
        Ok(self.nominal_types.borrow_mut().resolve_record(key))
    }

    fn resolve_enum_type(&self, key: &EnumTypeKey) -> Result<Rc<EnumTypeVal>, HostError> {
        Ok(self.nominal_types.borrow_mut().resolve_enum(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use levitas_core::host::{
        AsyncNativeStart, HostContext, NativeAsyncClosure, NativeClosure, NativeResult,
    };

    fn dummy_sync(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
        Ok(Value::None)
    }

    fn closure_identity(
        closure: Option<NativeClosure>,
        async_closure: Option<NativeAsyncClosure>,
    ) -> NativeFunctionIdentity {
        NativeFunctionIdentity {
            module: "myapp.plugin".to_string(),
            name: "export".to_string(),
            arity: levitas_core::Arity::exact(0),
            params: Vec::new(),
            result_type: None,
            func: dummy_sync,
            async_func: None,
            closure,
            async_closure,
            source_interpreter_id: 41,
        }
    }

    #[test]
    fn fallback_native_function_preserves_sync_and_async_closures() {
        let resolver = ChannelTransferResolver::for_build(9);
        let sync = closure_identity(
            Some(NativeClosure::new(|_ctx, _args| Ok(Value::int(7)))),
            None,
        );
        let value = resolver.resolve_native_function(&sync).expect("sync closure rebind");
        let Value::NativeFunction(func) = value else {
            panic!("expected native function");
        };
        assert!(func.closure.is_some(), "sync closure must be preserved");
        assert!(!func.is_async());
        assert_eq!(func.interpreter_id, 9);

        let async_id = closure_identity(
            None,
            Some(NativeAsyncClosure::new(|_ctx, _args| {
                Ok(AsyncNativeStart::Ready(Ok(Value::int(8))))
            })),
        );
        let value = resolver
            .resolve_native_function(&async_id)
            .expect("async closure rebind");
        let Value::NativeFunction(func) = value else {
            panic!("expected native function");
        };
        assert!(
            func.async_closure.is_some(),
            "async closure must be preserved"
        );
        assert!(func.is_async(), "closure-backed async export stays async");
        assert_eq!(func.interpreter_id, 9);
    }

    #[test]
    fn unseen_nominal_record_and_enum_fallbacks_are_stable_per_registry() {
        use levitas_core::value::EnumVariantVal;
        let mut registry = NominalTypeRegistry::default();
        let record_key = RecordTypeKey {
            decl_id: "later:record".to_string(),
            name: "Later".to_string(),
            fields: vec!["x".to_string()],
        };
        let r1 = registry.resolve_record(&record_key);
        let r2 = registry.resolve_record(&record_key);
        assert!(Rc::ptr_eq(&r1, &r2), "unseen record fallback must be stable");
        let other_record = RecordTypeKey {
            decl_id: "later:record".to_string(),
            name: "Other".to_string(),
            fields: vec!["y".to_string()],
        };
        assert!(!Rc::ptr_eq(&r1, &registry.resolve_record(&other_record)));

        let enum_key = EnumTypeKey {
            decl_id: "later:enum".to_string(),
            name: "LaterEnum".to_string(),
            variants: vec![EnumVariantVal::new("A", vec![])],
        };
        let e1 = registry.resolve_enum(&enum_key);
        let e2 = registry.resolve_enum(&enum_key);
        assert!(Rc::ptr_eq(&e1, &e2), "unseen enum fallback must be stable");
        let other_enum = EnumTypeKey {
            decl_id: "later:enum".to_string(),
            name: "OtherEnum".to_string(),
            variants: vec![EnumVariantVal::new("B", vec![])],
        };
        assert!(!Rc::ptr_eq(&e1, &registry.resolve_enum(&other_enum)));
    }
}
