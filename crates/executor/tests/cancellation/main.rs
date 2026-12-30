#![forbid(unsafe_code)]

//! Cooperative cancellation, shielding, and full structured scope
//! closing (SPEC 6.7 Cancellation / Shielding / Structured scope
//! closing, 10.5 `std.task`, 10.6 `check_cancelled`, 11.4): sticky
//! pending requests, delivery only at cancellation points and VM
//! safepoints, shield masking (including awaiting shielded tasks),
//! `scope`/`shield` adoption, unobserved-error teardown ordering,
//! cancellation during scope waiting, and finally overrides.

use levitas_core::host::{AsyncNativeStart, HostContext, HostError, NativeModule, NativeResult};

use std::sync::atomic::{AtomicUsize, Ordering};

use levitas_core::{Arity, RuntimeError, Value};

use levitas_executor::Interpreter;

use levitas_syntax::{lexer, parser};


fn check_fn(ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    ctx.check_cancelled()?;
    Ok(Value::Bool(true))
}


fn loop_check_fn(ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let n = args[0].as_i64().unwrap_or(0);
    for _ in 0..n {
        ctx.check_cancelled()?;
    }
    Ok(Value::int(n))
}


fn call1_fn(ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    ctx.call(&args[0], &[args[1].clone()])
}


fn call1_check_fn(ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let value = ctx.call(&args[0], &[args[1].clone()])?;
    ctx.check_cancelled()?;
    Ok(value)
}


static ASYNC_READY_CALLS: AtomicUsize = AtomicUsize::new(0);


fn async_ready_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> Result<AsyncNativeStart, HostError> {
    ASYNC_READY_CALLS.fetch_add(1, Ordering::SeqCst);
    Ok(AsyncNativeStart::ready(args[0].clone()))
}


fn async_calls_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Ok(Value::int(ASYNC_READY_CALLS.load(Ordering::SeqCst) as i64))
}


fn rt_module() -> NativeModule {
    NativeModule::new("myapp.rt")
        .function("check", Arity::Exact(0), check_fn)
        .function("loop_check", Arity::Exact(1), loop_check_fn)
        .function("call1", Arity::Exact(2), call1_fn)
        .function("call1_check", Arity::Exact(2), call1_check_fn)
        .function("async_calls", Arity::Exact(0), async_calls_fn)
        .async_function("async_ready", Arity::Exact(1), async_ready_fn)
}


fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let tokens = lexer::lex(src).expect("lex");
    parser::parse(tokens).expect("parse")
}


fn interp() -> Interpreter {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp.register_native_module(rt_module()).expect("rt module");
    interp
}


fn eval_repr(interp: &mut Interpreter, src: &str) -> String {
    let stmts = parse(src);
    interp
        .run_repl(&stmts)
        .expect("script should run")
        .expect("expected trailing value")
        .repr()
}


fn eval_err(interp: &mut Interpreter, src: &str) -> RuntimeError {
    let stmts = parse(src);
    interp.run_repl(&stmts).expect_err("script should fail")
}


const TASK_PRELUDE: &str =
    "from std.task import cancel, spawn, yield_now, shield, scope\nfrom std.cell import cell\nholder = cell(none)\n";


/// Run a cancellation test script with the standard task/cell imports
/// preloaded on a fresh interpreter, returning both result and interpreter.
fn run_task_with_interp(body: &str) -> (String, Interpreter) {
    let mut interp = interp();
    let value = eval_repr(&mut interp, &format!("{TASK_PRELUDE}{body}"));
    (value, interp)
}


/// Run a cancellation test script with the standard task/cell imports
/// preloaded on a fresh interpreter.
fn run_task(body: &str) -> String {
    run_task_with_interp(body).0
}


/// Run a cancellation test expected to fail, with task/cell preloaded.
fn run_task_err(body: &str) -> RuntimeError {
    let mut interp = interp();
    eval_err(&mut interp, &format!("{TASK_PRELUDE}{body}"))
}


/// Build a standard async `main` wrapper around setup code.
fn main_scaffold(setup: &str, main_body: &str) -> String {
    format!(
        "{setup}\nasync function main() {{\n{main_body}\n}}\nawait main()\n"
    )
}


/// Build an async `victim`/`main` pair around setup code.
fn victim_main_scaffold(setup: &str, victim_body: &str, main_body: &str) -> String {
    format!(
        "{setup}\nasync function victim() {{\n{victim_body}\n}}\nasync function main() {{\n{main_body}\n}}\nawait main()\n"
    )
}


/// Build an async `main` wrapper around setup code, followed by `tail`.
fn main_with_tail_scaffold(setup: &str, main_body: &str, tail: &str) -> String {
    format!(
        "{setup}\nasync function main() {{\n{main_body}\n}}\n{tail}\n"
    )
}


/// Build a single-argument async `victim`/`main` pair around setup code.
fn victim_main_with_params_scaffold(
    setup: &str,
    params: &str,
    victim_body: &str,
    main_body: &str,
) -> String {
    format!(
        "{setup}\nasync function victim({params}) {{\n{victim_body}\n}}\nasync function main() {{\n{main_body}\n}}\nawait main()\n"
    )
}


/// Build the standard `holder` cell plus async `victim`/`main` scaffold.
fn victim_scaffold(
    extra_imports: &str,
    setup: &str,
    victim_body: &str,
    main_body: &str,
    tail: &str,
) -> String {
    format!(
        r#"{extra_imports}
{setup}
async function victim() {{
    h = holder.get()
{victim_body}
}}
async function main() {{
    v = victim()
    holder.set(v)
{main_body}
}}
{tail}
"#
    )
}

mod safepoints;
mod shield_scope;
mod finally_awaiters;
