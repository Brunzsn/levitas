#![forbid(unsafe_code)]

//! Regression coverage for bounded native/plugin arity metadata (issue #249).

use levitas_core::host::{
    Arity, HostContext, HostType, NativeModule, NativeResult, MAX_ARITY,
};
use levitas_core::Value;

fn dummy(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Ok(Value::None)
}

struct Thing;

fn thing_method(
    _ctx: &mut dyn HostContext,
    _thing: &Thing,
    _args: &[Value],
) -> NativeResult {
    Ok(Value::None)
}

#[test]
fn native_module_rejects_oversized_arity_metadata() {
    let exact = NativeModule::new("myapp.huge").function("exact", Arity::Exact(MAX_ARITY + 1), dummy);
    let err = exact.validate().unwrap_err();
    assert!(err.contains("invalid arity for export 'exact'"), "{err}");
    assert!(err.contains("exceeds maximum supported arity"), "{err}");

    let ranged = NativeModule::new("myapp.huge")
        .function("ranged", Arity::Range(0, Some(usize::MAX)), dummy);
    let err = ranged.validate().unwrap_err();
    assert!(err.contains("invalid arity for export 'ranged'"), "{err}");
    assert!(err.contains("exceeds maximum supported arity"), "{err}");

    let open = NativeModule::new("myapp.huge").function("open", Arity::Range(MAX_ARITY + 1, None), dummy);
    let err = open.validate().unwrap_err();
    assert!(err.contains("invalid arity for export 'open'"), "{err}");

    // The exact supported bound remains valid.
    let boundary = NativeModule::new("myapp.huge")
        .function("exact", Arity::Exact(MAX_ARITY), dummy)
        .function("ranged", Arity::Range(0, Some(MAX_ARITY)), dummy)
        .function("open", Arity::Range(MAX_ARITY, None), dummy);
    assert_eq!(boundary.validate(), Ok(()));
}

#[test]
fn host_type_methods_reject_oversized_arity_metadata() {
    let err = HostType::<Thing>::new("thing")
        .read_only_method("huge", Arity::Range(0, Some(usize::MAX)), thing_method)
        .build()
        .unwrap_err();
    assert!(err.message().contains("invalid arity for method 'huge'"), "{}", err.message());
    assert!(err.message().contains("exceeds maximum supported arity"), "{}", err.message());

    let err = HostType::<Thing>::new("thing")
        .read_only_method("exact", Arity::Exact(MAX_ARITY + 1), thing_method)
        .build()
        .unwrap_err();
    assert!(err.message().contains("invalid arity for method 'exact'"), "{}", err.message());

    assert!(
        HostType::<Thing>::new("thing")
            .read_only_method("ok", Arity::Range(0, Some(MAX_ARITY)), thing_method)
            .build()
            .is_ok()
    );
}
