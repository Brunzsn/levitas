#![forbid(unsafe_code)]

//! Regression coverage for bounded native arity metadata in the type checker
//! (issue #249).

use levitas_core::host::{Arity, HostContext, NativeModule, NativeResult, MAX_ARITY};
use levitas_core::Value;
use levitas_types::{check_source, CheckOptions, Ty};

fn dummy(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Ok(Value::None)
}

#[test]
fn oversized_native_arity_metadata_does_not_materialize_unbounded_signatures() {
    let module = NativeModule::new("myapp.huge")
        .function("exact", Arity::Exact(1_000_000_000), dummy)
        .function("ranged", Arity::Range(0, Some(usize::MAX)), dummy)
        .function("open", Arity::Range(usize::MAX, None), dummy);
    let result = check_source(
        "import myapp.huge\nfunction main() -> none {\n    huge.exact()\n    huge.ranged()\n    huge.open()\n}\n",
        &CheckOptions::new().native_modules([module]),
    );
    let module = result
        .modules
        .iter()
        .find(|m| m.dotted == "myapp.huge")
        .expect("native module should be checked");
    for name in ["exact", "ranged", "open"] {
        let Some(Ty::Function(sig)) = module.interface.exports.get(name) else {
            panic!("export '{name}' should have a function type");
        };
        assert!(
            sig.params.len() <= MAX_ARITY,
            "{name} materialized {} parameters",
            sig.params.len()
        );
        let rest = sig
            .variadic
            .as_ref()
            .unwrap_or_else(|| panic!("{name} should degrade to a variadic signature"));
        assert!(
            rest.min <= MAX_ARITY,
            "{name} has unbounded variadic minimum {}",
            rest.min
        );
    }
    // Diagnostics for missing arguments stay bounded even for clamped minima.
    for diagnostic in &result.diagnostics {
        assert!(
            diagnostic.message.len() < 2048,
            "oversized diagnostic: {} bytes",
            diagnostic.message.len()
        );
    }
    assert!(
        result.diagnostics.iter().any(|diagnostic| {
            diagnostic.message.contains("...1")
                && diagnostic.message.contains("more variadic argument(s)")
        }),
        "expected a summarized variadic missing-argument diagnostic: {:?}",
        result.diagnostics
    );
}
