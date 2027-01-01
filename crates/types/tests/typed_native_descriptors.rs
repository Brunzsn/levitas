#![forbid(unsafe_code)]

use levitas_core::host::{
    Arity, AsyncNativeStart, HostContext, HostError, HostType, NativeCallableSig,
    NativeFunctionType, NativeModule, NativeParam, NativeType, NativeResult,
};
use levitas_core::Value;
use levitas_types::{check_source, CheckOptions};

struct Counter(i64);
struct Seq(Vec<i64>);

fn counter_get(_ctx: &mut dyn HostContext, c: &Counter, _args: &[Value]) -> NativeResult {
    Ok(Value::int(c.0))
}
fn counter_add(_ctx: &mut dyn HostContext, c: &Counter, args: &[Value]) -> NativeResult {
    let delta = args[0].as_i64()?;
    let value = c.0 + delta;
    Ok(Value::int(value))
}
fn counter_prop(_ctx: &mut dyn HostContext, c: &Counter) -> NativeResult {
    Ok(Value::int(c.0))
}
fn counter_later(
    _ctx: &mut dyn HostContext,
    c: &Counter,
    _args: &[Value],
) -> Result<AsyncNativeStart, HostError> {
    Ok(AsyncNativeStart::ready(Value::int(c.0 + 1)))
}
fn counter_display(c: &Counter) -> String {
    format!("counter({})", c.0)
}
fn seq_step(s: &Seq) -> Result<Option<Value>, HostError> {
    Ok(s.0.first().copied().map(Value::int))
}

fn counter_descriptor() -> std::rc::Rc<levitas_core::HostDescriptor> {
    HostType::<Counter>::new("counter")
        .display(counter_display)
        .read_only_method_typed(
            "get",
            Arity::exact(0),
            NativeCallableSig::new([], NativeType::Int),
            counter_get,
        )
        .mutating_method_typed(
            "add",
            Arity::exact(1),
            NativeCallableSig::new([NativeType::Int], NativeType::Int),
            counter_add,
        )
        .property_typed("value", NativeType::Int, counter_prop)
        .async_method_typed(
            "later",
            Arity::exact(0),
            NativeCallableSig::new([], NativeType::Int),
            counter_later,
        )
        .build()
        .expect("counter descriptor")
}

fn seq_descriptor() -> std::rc::Rc<levitas_core::HostDescriptor> {
    HostType::<Seq>::new("seq")
        .iterator_typed(NativeType::Int, seq_step)
        .build()
        .expect("seq descriptor")
}

fn raw_seq_descriptor() -> std::rc::Rc<levitas_core::HostDescriptor> {
    HostType::<Seq>::new("raw_seq")
        .iterator(seq_step)
        .build()
        .expect("raw_seq descriptor")
}

fn add_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    Ok(Value::int(args[0].as_i64()? + args[1].as_i64()?))
}
fn raw_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Ok(Value::None)
}
fn apply_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Ok(Value::int(0))
}
fn make_counter(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Ok(Value::float(0.0))
}
fn make_seq(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Ok(Value::float(0.0))
}
fn async_double(_ctx: &mut dyn HostContext, _args: &[Value]) -> Result<AsyncNativeStart, HostError> {
    Ok(AsyncNativeStart::ready(Value::int(0)))
}

fn typed_module() -> NativeModule {
    let callback = NativeType::function(NativeFunctionType::positional(
        vec![NativeParam::new(NativeType::Int)],
        NativeType::Int,
    ));
    NativeModule::new("myapp.hosts")
        .function_typed(
            "add",
            Arity::exact(2),
            NativeCallableSig::new([NativeType::Int, NativeType::Int], NativeType::Int),
            add_fn,
        )
        .function_typed(
            "apply",
            Arity::exact(2),
            NativeCallableSig::new([callback, NativeType::Int], NativeType::Int),
            apply_fn,
        )
        .function("raw", Arity::exact(0), raw_fn)
        .async_function_typed(
            "later",
            Arity::exact(1),
            NativeCallableSig::new([NativeType::Int], NativeType::Int),
            async_double,
        )
        .function_typed(
            "counter",
            Arity::exact(0),
            NativeCallableSig::new([], NativeType::host("counter")),
            make_counter,
        )
        .function_typed(
            "seq",
            Arity::exact(0),
            NativeCallableSig::new([], NativeType::host("seq")),
            make_seq,
        )
        .function_typed(
            "raw_seq",
            Arity::exact(0),
            NativeCallableSig::new([], NativeType::host("raw_seq")),
            make_seq,
        )
        .constant("raw_answer", Value::int(1))
        .constant_typed("answer", NativeType::Int, Value::int(42))
        .host_type(counter_descriptor())
        .host_type(seq_descriptor())
        .host_type(raw_seq_descriptor())
}

fn check_with_typed_module(source: &str) -> levitas_types::CheckResult {
    check_source(
        source,
        &CheckOptions::new().native_module(typed_module()),
    )
}

fn errors(result: &levitas_types::CheckResult) -> String {
    result
        .diagnostics
        .iter()
        .map(|d| d.message.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn typed_native_exports_check_without_any_narrowing() {
    let result = check_with_typed_module(
        r#"
import myapp.hosts
async function main() -> none {
    x = hosts.add(1, 2) + 3
    c = hosts.counter()
    if c is hosts.counter {
        n = c.get() + c.value + c.add(1)
        a = await c.later()
        s = hosts.seq()
        total = 0
        for item in s {
            total = total + item
        }
        d = await hosts.later(20) + 1
        print(x, n, a, total, d, hosts.answer + 1)
    }
}
await main()
"#,
    );
    assert!(result.diagnostics.is_empty(), "{}", errors(&result));
}

#[test]
fn typed_native_exports_reject_wrong_argument_types() {
    let result = check_with_typed_module(
        r#"
import myapp.hosts
function main() -> none {
    a = hosts.add("x", 2)
    c = hosts.counter()
    b = c.add("x")
    d = hosts.answer + "x"
    e = hosts.apply("not a function", 1)
}
main()
"#,
    );
    let text = errors(&result);
    assert!(text.contains("add") || text.contains("expected"), "{}", text);
    assert!(result.diagnostics.len() >= 3, "{}", text);
}

#[test]
fn untyped_native_exports_still_surface_any() {
    let result = check_with_typed_module(
        r#"
import myapp.hosts
function main() -> none {
    x = hosts.raw() + 1
    y = hosts.raw_answer + 1
}
main()
"#,
    );
    let text = errors(&result);
    assert!(text.contains("any"), "{}", text);
}

#[test]
fn typed_callback_parameters_are_checked() {
    let ok = check_with_typed_module(
        r#"
import myapp.hosts
function main() -> none {
    f = function(x: int) -> int { return x + 1 }
    print(hosts.apply(f, 41))
}
main()
"#,
    );
    assert!(ok.diagnostics.is_empty(), "{}", errors(&ok));
    let bad = check_with_typed_module(
        r#"
import myapp.hosts
function main() -> none {
    f = function(x: string) -> int { return 0 }
    print(hosts.apply(f, 41))
}
main()
"#,
    );
    assert!(!bad.diagnostics.is_empty(), "callback mismatch must be rejected");
}

fn shadow_file_module() -> NativeModule {
    let descriptor = HostType::<Counter>::new("file")
        .read_only_method_typed(
            "owner_only",
            Arity::exact(0),
            NativeCallableSig::new([], NativeType::Int),
            counter_get,
        )
        .build()
        .expect("shadow file descriptor");
    NativeModule::new("myapp.shadow_file")
        .function_typed(
            "make",
            Arity::exact(0),
            NativeCallableSig::new([], NativeType::host("file")),
            make_counter,
        )
        .host_type(descriptor)
}

#[test]
fn unqualified_host_type_metadata_prefers_declaring_module_host_type() {
    // CheckOptions accepts module descriptors directly; the metadata resolver
    // must prefer the declaring module's host type over a built-in name even
    // when a descriptor bypassed NativeModule::validate.
    let result = check_source(
        r#"
import myapp.shadow_file
function main() -> none {
    x = shadow_file.make()
    if x is shadow_file.file {
        v = x.owner_only()
        print(v)
    }
    x.read()
}
main()
"#,
        &CheckOptions::new().native_module(shadow_file_module()),
    );
    let text = errors(&result);
    assert!(
        text.contains("read") && text.contains("no method"),
        "built-in file method must not be available on the plugin host type: {text}"
    );
    assert!(
        !text.contains("owner_only"),
        "declared module host type method must remain available: {text}"
    );
}

#[test]
fn unqualified_host_type_metadata_falls_back_to_builtin_host_type() {
    let module = NativeModule::new("myapp.facade")
        .function_typed(
            "open_builtin",
            Arity::exact(0),
            NativeCallableSig::new([], NativeType::host("file")),
            make_counter,
        );
    module.validate().expect("module without nominal file host type is valid");
    let result = check_source(
        r#"
import myapp.facade
function main() -> none {
    f = facade.open_builtin()
    s = f.read_text()
    print(s)
}
main()
"#,
        &CheckOptions::new().native_module(module),
    );
    assert!(result.diagnostics.is_empty(), "{}", errors(&result));
}

#[test]
fn host_iterator_type_tests_respect_iterator_item() {
    let ok = check_with_typed_module(
        r#"
import myapp.hosts
function match_int(s: hosts.seq) -> int {
    return match s { it: iterator<int> => 1 }
}
function match_any(s: hosts.seq) -> int {
    return match s { it: iterator<any> => 1 }
}
function if_int(s: hosts.seq) -> bool {
    return s is iterator<int>
}
function if_opt_int(s: hosts.seq) -> bool {
    return s is iterator<int?>
}
function opt_host(s: hosts.seq?) -> int {
    return match s { it: iterator<int> => 1
        none => 0 }
}
function main() -> none {
    print(
        match_int(hosts.seq()),
        match_any(hosts.seq()),
        if_int(hosts.seq()),
        if_opt_int(hosts.seq()),
        opt_host(none)
    )
}
main()
"#,
    );
    assert!(ok.diagnostics.is_empty(), "{}", errors(&ok));

    for source in [
        r#"
import myapp.hosts
function f(s: hosts.seq) -> bool { return s is iterator<string> }
function main() -> none { print(f(hosts.seq())) }
main()
"#,
        r#"
import myapp.hosts
function f(s: hosts.seq) -> int { return match s { it: iterator<string> => 1 } }
function main() -> none { print(f(hosts.seq())) }
main()
"#,
        r#"
import myapp.hosts
function f(s: hosts.seq?) -> int { return match s { it: iterator<int> => 1 } }
function main() -> none { print(f(none)) }
main()
"#,
    ] {
        let bad = check_with_typed_module(source);
        let text = errors(&bad);
        assert!(!bad.diagnostics.is_empty(), "expected rejection:\n{source}");
        assert!(
            text.contains("impossible type test") || text.contains("non-exhaustive"),
            "unexpected diagnostics for source:\n{source}\n{text}"
        );
    }

    // An untyped host iterator (no declared item type, i.e. any) can pass a
    // concrete iterator test, but that test is not guaranteed coverage.
    let untyped_possible = check_with_typed_module(
        r#"
import myapp.hosts
function f(s: hosts.raw_seq) -> bool { return s is iterator<int> }
function main() -> none { print(f(hosts.raw_seq())) }
main()
"#,
    );
    assert!(
        untyped_possible.diagnostics.is_empty(),
        "{}",
        errors(&untyped_possible)
    );
    let untyped_match = check_with_typed_module(
        r#"
import myapp.hosts
function f(s: hosts.raw_seq) -> int { return match s { it: iterator<int> => 1 } }
function main() -> none { print(f(hosts.raw_seq())) }
main()
"#,
    );
    assert!(
        errors(&untyped_match).contains("non-exhaustive"),
        "{}",
        errors(&untyped_match)
    );
}
