#![forbid(unsafe_code)]

use levitas_types::{
    check_source, CheckOptions, FuncType, HostKind, HostMethodArity, HostMethodDecl, HostTypeDecl,
    ModuleInterface, NativeModuleSignature, ParamSig, Ty, TypeExport,
};
use std::collections::BTreeMap;

fn req(name: &str, ty: Ty) -> ParamSig {
    ParamSig {
        name: Some(name.to_string()),
        ty,
        optional: false,
    }
}

fn anon(ty: Ty) -> ParamSig {
    ParamSig {
        name: None,
        ty,
        optional: false,
    }
}

fn positional_fn(name: &str, params: Vec<ParamSig>, ret: Ty) -> Ty {
    Ty::function(FuncType {
        params,
        ret,
        is_async: false,
        variadic: None,
        allow_keywords: false,
        name: Some(name.to_string()),
    })
}

fn host_method(name: &str, params: Vec<ParamSig>, ret: Ty) -> HostMethodDecl {
    let arity = HostMethodArity::Exact(params.len());
    HostMethodDecl {
        name: name.to_string(),
        arity,
        is_async: false,
        sig: Some(FuncType {
            params,
            ret,
            is_async: false,
            variadic: None,
            allow_keywords: false,
            name: Some(name.to_string()),
        }),
    }
}

fn test_signature() -> NativeModuleSignature {
    let module = "acme.host".to_string();
    let counter_ty = Ty::Host(HostKind::Plugin {
        module: module.clone(),
        name: "counter".to_string(),
    });
    let callback = FuncType {
        params: vec![anon(Ty::Int)],
        ret: Ty::Int,
        is_async: false,
        variadic: None,
        allow_keywords: true,
        name: None,
    };
    let interface = ModuleInterface {
        name: module.clone(),
        exports: BTreeMap::from([
            (
                "add".to_string(),
                positional_fn("add", vec![req("a", Ty::Int), req("b", Ty::Int)], Ty::Int),
            ),
            (
                "apply".to_string(),
                positional_fn(
                    "apply",
                    vec![req("f", Ty::function(callback)), req("x", Ty::Int)],
                    Ty::Int,
                ),
            ),
            (
                "counter".to_string(),
                positional_fn("counter", vec![req("initial", Ty::Int)], counter_ty),
            ),
        ]),
        types: BTreeMap::from([(
            "counter".to_string(),
            TypeExport::Host {
                module: module.clone(),
                name: "counter".to_string(),
            },
        )]),
        boundary_any: false,
    };
    NativeModuleSignature::new("acme.host", interface).host_type(HostTypeDecl {
        module,
        name: "counter".to_string(),
        methods: vec![
            host_method("get", vec![], Ty::Int),
            host_method("add", vec![req("delta", Ty::Int)], Ty::Int),
        ],
        properties: vec!["value".to_string()],
        // `ghost` is deliberately type-declared but not in `properties`;
        // property lookup must reject it instead of exposing it.
        property_types: BTreeMap::from([
            ("value".to_string(), Ty::Int),
            ("ghost".to_string(), Ty::Int),
        ]),
        is_iterator: false,
        iterator_item: None,
        has_close: false,
    })
}

fn check_with_signature(source: &str) -> levitas_types::CheckResult {
    let options = CheckOptions::new().native_module(test_signature());
    check_source(source, &options)
}

fn all_diagnostics(result: &levitas_types::CheckResult) -> String {
    result
        .diagnostics
        .iter()
        .map(|d| format!("{} {}", d.message, d.notes.join(" ")))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn native_module_signature_checks_host_methods_properties_and_callbacks() {
    let ok = check_with_signature(
        r#"
import acme.host as h
function increment(n: int) -> int {
    return n + 1
}
function run() -> int {
    c: h.counter = h.counter(0)
    v: int = c.value
    total: int = c.get() + c.add(2) + v
    return h.apply(increment, total) + h.add(1, 2)
}
"#,
    );
    assert!(
        !ok.has_errors(),
        "expected clean native signature check, got:\n{}",
        all_diagnostics(&ok)
    );
}

#[test]
fn native_module_signature_enforces_typed_host_members_and_positional_calls() {
    let bad_arg = check_with_signature(
        r#"
import acme.host as h
function run() -> int {
    c: h.counter = h.counter(0)
    return c.add("bad")
}
"#,
    );
    assert!(bad_arg.has_errors());
    assert!(
        all_diagnostics(&bad_arg).contains("expected int"),
        "{}",
        all_diagnostics(&bad_arg)
    );

    let bad_property = check_with_signature(
        r#"
import acme.host as h
function run() -> int {
    c: h.counter = h.counter(0)
    return c.value
}
"#,
    );
    assert!(!bad_property.has_errors(), "{}", all_diagnostics(&bad_property));

    let typed_property = check_with_signature(
        r#"
import acme.host as h
function run() -> none {
    c: h.counter = h.counter(0)
    s: string = c.value
}
"#,
    );
    assert!(typed_property.has_errors());
    assert!(
        all_diagnostics(&typed_property).contains("type mismatch"),
        "{}",
        all_diagnostics(&typed_property)
    );

    let undeclared_property = check_with_signature(
        r#"
import acme.host as h
function run() -> int {
    c: h.counter = h.counter(0)
    return c.ghost
}
"#,
    );
    assert!(undeclared_property.has_errors());
    assert!(
        all_diagnostics(&undeclared_property).contains("no property 'ghost'"),
        "{}",
        all_diagnostics(&undeclared_property)
    );

    let keyword_call = check_with_signature(
        r#"
import acme.host as h
function run() -> int {
    return h.add(a=1, b=2)
}
"#,
    );
    assert!(keyword_call.has_errors());
    assert!(
        all_diagnostics(&keyword_call).contains("does not accept keyword arguments"),
        "{}",
        all_diagnostics(&keyword_call)
    );
}
