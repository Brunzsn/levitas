#![forbid(unsafe_code)]

//! Integration tests for the public embedding API (SPEC 10.6).

use levitas::{
    Arity, AsyncNativeStart, BoxedStdio, Callback, DedicatedThreadIsolateSpawner, ErrorReport,
    HostAsyncDriver, HostContext, HostDescriptor, HostError, HostOp, HostOpContext, HostType,
    HostWaker, Interpreter, InterpreterBuilder, IsolateJoinHandle, IsolateSpawner, LazyTimerDriver,
    MethodKind, NativeFunctionType, NativeModule, NativeResult, NativeType, Number, Poll,
    ScriptStdio, Value,
};
use std::cell::{Cell, RefCell};
use std::io::{self, Cursor, Read, Write};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod common;

use common::{CaptureWriter, TempProject};

struct FailReader;
impl Read for FailReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "boom"))
    }
}

struct FailWriter;
impl Write for FailWriter {
    fn write(&mut self, _data: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "writer boom"))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn captured() -> (InterpreterBuilder, CaptureWriter) {
    let out = CaptureWriter::default();
    (Interpreter::builder().output(out.clone()), out)
}

// ---- native test functions ---------------------------------------------

fn add_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    Ok(Value::int(args[0].as_i64()? + args[1].as_i64()?))
}
fn inc_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    Ok(Value::int(args[0].as_i64()? + 1))
}
fn apply_fn(ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    ctx.call(&args[0], &[args[1].clone()])
}

fn calc_module() -> NativeModule {
    NativeModule::new("myapp.calc")
        .function("add", Arity::exact(2), add_fn)
        .constant("answer", Value::int(42))
}

// ---- host types ----------------------------------------------------------

struct Counter {
    value: RefCell<i64>,
}
fn counter_get(_ctx: &mut dyn HostContext, c: &Counter, _args: &[Value]) -> NativeResult {
    Ok(Value::int(*c.value.borrow()))
}
fn counter_inc(_ctx: &mut dyn HostContext, c: &Counter, _args: &[Value]) -> NativeResult {
    let mut v = c.value.borrow_mut();
    *v += 1;
    Ok(Value::int(*v))
}
fn counter_add(_ctx: &mut dyn HostContext, c: &Counter, args: &[Value]) -> NativeResult {
    let mut v = c.value.borrow_mut();
    *v += args[0].as_i64()?;
    Ok(Value::int(*v))
}
fn counter_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<Counter>::new("counter_value")
        .module_name("myapp.hosts")
        .read_only_method("get", Arity::exact(0), counter_get)
        .mutating_method("inc", Arity::exact(0), counter_inc)
        .mutating_method("add", Arity::exact(1), counter_add)
        .build()
}
fn make_counter(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    counter_descriptor()?.wrap(Counter {
        value: RefCell::new(args[0].as_i64()?),
    })
}

struct Seq {
    cur: Cell<i64>,
    end: i64,
}
fn seq_step(s: &Seq) -> Result<Option<Value>, HostError> {
    let cur = s.cur.get();
    if cur < s.end {
        s.cur.set(cur + 1);
        Ok(Some(Value::int(cur)))
    } else {
        Ok(None)
    }
}
fn seq_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<Seq>::new("seq_value")
        .module_name("myapp.hosts")
        .iterator(seq_step)
        .build()
}
fn make_seq(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    seq_descriptor()?.wrap(Seq {
        cur: Cell::new(0),
        end: args[0].as_i64()?,
    })
}

struct Closable {
    closed: Cell<bool>,
}
fn closable_close(c: &Closable) -> Result<(), HostError> {
    c.closed.set(true);
    Ok(())
}
fn closable_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<Closable>::new("closable_value")
        .module_name("myapp.hosts")
        .close(closable_close)
        .build()
}
fn make_closable(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    closable_descriptor()?.wrap(Closable {
        closed: Cell::new(false),
    })
}

fn cross_module_descriptor(module: Option<&str>) -> Result<Rc<HostDescriptor>, HostError> {
    let mut builder = HostType::<Counter>::new("shared_handle")
        .read_only_method("get", Arity::exact(0), counter_get);
    if let Some(module) = module {
        builder = builder.module_name(module);
    }
    builder.build()
}

fn make_cross_a(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    cross_module_descriptor(Some("myapp.a"))?.wrap(Counter {
        value: RefCell::new(1),
    })
}

fn make_cross_b(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    cross_module_descriptor(Some("myapp.b"))?.wrap(Counter {
        value: RefCell::new(2),
    })
}

fn make_cross_c(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    cross_module_descriptor(None)?.wrap(Counter {
        value: RefCell::new(3),
    })
}

fn hosts_module() -> NativeModule {
    NativeModule::new("myapp.hosts")
        .function("counter", Arity::exact(1), make_counter)
        .function("seq", Arity::exact(1), make_seq)
        .function("apply", Arity::exact(2), apply_fn)
        .function("closable", Arity::exact(0), make_closable)
        .host_type(counter_descriptor().expect("counter handle descriptor"))
        .host_type(seq_descriptor().expect("seq handle descriptor"))
        .host_type(closable_descriptor().expect("closable handle descriptor"))
}

// ---- callback capture ----------------------------------------------------

thread_local! {
    static CAPTURED_CB: RefCell<Option<Callback>> = const { RefCell::new(None) };
}
fn store_cb(ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let cb = ctx.callback(&args[0]);
    CAPTURED_CB.with(|c| *c.borrow_mut() = Some(cb));
    Ok(Value::None)
}
fn invoke_stored(ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    let cb = CAPTURED_CB.with(|c| c.borrow().clone());
    match cb {
        Some(cb) => ctx.invoke(&cb, &[]),
        None => Err(HostError::host("no callback stored")),
    }
}
fn cb_module() -> NativeModule {
    NativeModule::new("myapp.cb")
        .function("store_cb", Arity::exact(1), store_cb)
        .function("invoke_stored", Arity::exact(0), invoke_stored)
}

// ---- entry points: source/file -------------------------------------------

#[test]
fn run_source_prints_to_configured_output() {
    let (builder, out) = captured();
    let mut interp = builder.build().expect("build");
    interp
        .run_source("print(\"hi\", 40 + 2)\nprint(\"type\", type(1.5))\n")
        .expect("run");
    assert_eq!(out.text(), "hi 42\ntype float\n");
}

#[test]
fn default_interpreter_new_runs_quiet_source() {
    let mut interp = Interpreter::new();
    assert_eq!(interp.project_root(), std::env::current_dir().expect("cwd").as_path());
    interp.run_source("x: int = 1\n").expect("run");
}

#[test]
fn args_are_seen_by_script() {
    let (builder, out) = captured();
    let mut interp = builder.args(["hello", "world"]).build().expect("build");
    interp.run_source("print(args())\n").expect("run");
    assert_eq!(out.text(), "[\"hello\", \"world\"]\n");
}

#[test]
fn run_file_discovers_project_root_and_passes_args() {
    let project = TempProject::new("runfile-root");
    project.write("levitas.toml", "");
    project.write("util.lv", "v: int = 77\n");
    project.write("sub/main.lv", "import util\nprint(util.v)\nprint(args())\n");
    let (builder, out) = captured();
    let mut interp = builder.args(["x"]).build().expect("build");
    interp.run_file(project.path("sub/main.lv")).expect("run file");
    assert_eq!(out.text(), "77\n[\"x\"]\n");
}

#[test]
fn run_file_read_error_report() {
    let missing = std::env::temp_dir().join("levitas-embed-definitely-missing-xyz.lv");
    let _ = std::fs::remove_file(&missing);
    let (builder, _out) = captured();
    let mut interp = builder.build().expect("build");
    let err = interp.run_file(&missing).expect_err("read must fail");
    assert_eq!(err.kind(), "io");
    assert_eq!(err.line(), 0);
    assert!(err.message().starts_with(&format!("cannot read '{}':", missing.display())), "{}", err.message());
    assert!(err.render().starts_with("Error: cannot read '"), "{}", err.render());
}

#[test]
fn project_root_setting_resolves_file_imports_from_source() {
    let project = TempProject::new("root-source");
    project.write("util.lv", "v: int = 55\n");
    let (builder, out) = captured();
    let mut interp = builder.project_root(&project.dir).build().expect("build");
    interp
        .run_source("from util import v\nprint(v)\n")
        .expect("run");
    assert_eq!(out.text(), "55\n");
}

// ---- stdio ----------------------------------------------------------------

#[test]
fn input_uses_configured_reader_with_prompt_flush() {
    let out = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .input(Cursor::new(b"alice\nbob\n".to_vec()))
        .output(out.clone())
        .build()
        .expect("build");
    interp
        .run_source("a: string = input(\"Name? \")\nb: string = input()\nprint(a)\nprint(b)\nprint(length(a))\n")
        .expect("run");
    assert_eq!(out.text(), "Name? alice\nbob\n5\n");
    assert!(out.flushes.get() >= 1, "prompt must be flushed before reading");
}

#[test]
fn input_eof_returns_empty_string() {
    let out = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .input(Cursor::new(Vec::<u8>::new()))
        .output(out.clone())
        .build()
        .expect("build");
    interp.run_source("print(input())\nprint(\"done\")\n").expect("run");
    assert_eq!(out.text(), "\ndone\n");
}

#[test]
fn input_read_error_is_catchable_io_error() {
    let (builder, out) = captured();
    let mut interp = builder.input(FailReader).build().expect("build");
    interp
        .run_source("function main() -> none {\n  try { x = input() } catch e { print(e.kind); print(e.message) }\n}\nmain()\n")
        .expect("run");
    assert_eq!(out.text(), "io\ninput() failed: boom\n");
}

#[test]
fn print_write_error_is_uncaught_io_report_not_panic() {
    let mut interp = Interpreter::builder()
        .output(FailWriter)
        .build()
        .expect("build");
    let err = interp.run_source("print(\"x\")\n").expect_err("print must fail");
    assert_eq!(err.kind(), "io");
    assert_eq!(err.message(), "print() failed: writer boom");
    assert_eq!(err.render(), "Error: line 1: print() failed: writer boom");
}

#[test]
fn stdio_method_supplies_both_handles() {
    let out = CaptureWriter::default();
    let stdio = BoxedStdio::new(
        Box::new(Cursor::new(b"zed\n".to_vec())),
        Box::new(out.clone()),
    );
    let mut interp = Interpreter::builder()
        .stdio(Box::new(stdio))
        .build()
        .expect("build");
    interp.run_source("print(input())\n").expect("run");
    assert_eq!(out.text(), "zed\n");
}

#[test]
fn error_output_captures_std_fs_stderr() {
    let out = CaptureWriter::default();
    let err = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .output(out.clone())
        .error_output(err.clone())
        .enable_bundled_module("std.fs")
        .build()
        .expect("build");
    interp
        .run_source("import std.fs\nprint(\"ok\")\nfs.stderr(\"bad\", 1)\n")
        .expect("run");
    assert_eq!(out.text(), "ok\n");
    assert_eq!(err.text(), "bad 1\n");
}

// ---- bundled module selection ---------------------------------------------

fn fake_bundled() -> (NativeModule, NativeModule) {
    (
        NativeModule::new("std.fakea")
            .constant("v", Value::int(1))
            .function("inc", Arity::exact(1), inc_fn),
        NativeModule::new("std.fakeb").constant("v", Value::int(2)),
    )
}

#[test]
fn bundled_default_is_none_sandboxed() {
    let (a, b) = fake_bundled();
    let (builder, out) = captured();
    let mut interp = builder
        .register_bundled_module(a)
        .register_bundled_module(b)
        .build()
        .expect("build");
    // Only builtins exist: even registered bundled modules are not enabled.
    interp.run_source("print(1 + 1)\n").expect("builtins work");
    assert_eq!(out.text(), "2\n");
    let err = interp
        .run_source("import std.fakea\n")
        .expect_err("unenabled bundled module must not resolve");
    assert_eq!(err.kind(), "compile");
    assert!(err.message().contains("module 'std.fakea' not found"), "{}", err.message());
}

#[test]
fn bundled_subset_enables_only_named_modules() {
    let (a, b) = fake_bundled();
    let (builder, out) = captured();
    let mut interp = builder
        .register_bundled_module(a)
        .register_bundled_module(b)
        .bundled_modules(levitas::BundledModules::subset(["std.fakea"]))
        .build()
        .expect("build");
    interp
        .run_source(
            "import std.fakea\nfunction main() -> none {\n    v = fakea.v\n    if v is int { print(v) }\n    r = fakea.inc(41)\n    if r is int { print(r) }\n}\nmain()\n",
        )
        .expect("subset member resolves");
    assert_eq!(out.text(), "1\n42\n");
    let err = interp
        .run_source("import std.fakeb\n")
        .expect_err("non-selected bundled module must not resolve");
    assert!(err.message().contains("module 'std.fakeb' not found"), "{}", err.message());
}

#[test]
fn bundled_all_enables_every_registered_module() {
    let (a, b) = fake_bundled();
    let (builder, out) = captured();
    let mut interp = builder
        .register_bundled_module(a)
        .register_bundled_module(b)
        .enable_all_bundled_modules()
        .build()
        .expect("build");
    interp
        .run_source(
            "import std.fakea\nimport std.fakeb\nfunction main() -> none {\n    a = fakea.v\n    if a is int { print(a) }\n    b = fakeb.v\n    if b is int { print(b) }\n}\nmain()\n",
        )
        .expect("all bundled resolve");
    assert_eq!(out.text(), "1\n2\n");
}

#[test]
fn bundled_enable_bundled_module_chains() {
    let (a, _b) = fake_bundled();
    let (builder, out) = captured();
    let mut interp = builder
        .register_bundled_module(a)
        .enable_bundled_module("std.fakea")
        .build()
        .expect("build");
    interp
        .run_source(
            "from std.fakea import v\nfunction main() -> none {\n    if v is int { print(v) }\n}\nmain()\n",
        )
        .expect("run");
    assert_eq!(out.text(), "1\n");
}

#[test]
fn bundled_unknown_subset_name_fails_build() {
    let (a, _b) = fake_bundled();
    let builder = Interpreter::builder()
        .register_bundled_module(a)
        .bundled_modules(levitas::BundledModules::subset(["std.nope"]));
    let err = builder.build().expect_err("unknown bundled name must fail");
    assert!(err.message().contains("unknown bundled module 'std.nope'"), "{}", err.message());
    assert!(err.message().contains("std.fakea"), "{}", err.message());
}

#[test]
fn bundled_registry_is_lazy_until_imported() {
    // A bundled module whose init hook records execution must not run
    // at build/registration time, only on first import.
    static INIT_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn lazy_init(_ctx: &mut dyn HostContext) -> Result<Vec<levitas::NativeExport>, HostError> {
        INIT_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(vec![levitas::NativeExport::constant("v", Value::int(9))])
    }
    let module = NativeModule::new("std.lazyfake").init(lazy_init);
    let (builder, out) = captured();
    let mut interp = builder
        .register_bundled_module(module)
        .enable_all_bundled_modules()
        .build()
        .expect("build");
    assert_eq!(INIT_CALLS.load(Ordering::SeqCst), 0, "no init at build");
    interp.run_source("x: int = 1\n").expect("run without import");
    assert_eq!(INIT_CALLS.load(Ordering::SeqCst), 0, "no init without import");
    interp
        .run_source(
            "import std.lazyfake\nfunction main() -> none {\n    v = lazyfake.v\n    if v is int { print(v) }\n}\nmain()\n",
        )
        .expect("import");
    assert_eq!(out.text(), "9\n");
    assert_eq!(INIT_CALLS.load(Ordering::SeqCst), 1, "init once on first import");
    // From-import narrowing also works against the untyped init-hook boundary.
    interp
        .run_source(
            "from std.lazyfake import v\nfunction main() -> none {\n    if v is int { print(v) }\n}\nmain()\n",
        )
        .expect("from import");
    assert_eq!(out.text(), "9\n9\n");
}

#[test]
fn init_hook_only_and_private_static_export_modules_are_boundary_any() {
    fn init_only(_ctx: &mut dyn HostContext) -> Result<Vec<levitas::NativeExport>, HostError> {
        Ok(vec![levitas::NativeExport::constant("value", Value::int(9))])
    }
    fn init_private(_ctx: &mut dyn HostContext) -> Result<Vec<levitas::NativeExport>, HostError> {
        Ok(vec![levitas::NativeExport::constant("value", Value::int(11))])
    }
    let init_only_module = NativeModule::new("std.lazyonly").init(init_only);
    let private_module = NativeModule::new("std.lazypriv")
        .constant("_hidden", Value::int(0))
        .init(init_private);
    let (builder, out) = captured();
    let mut interp = builder
        .register_bundled_module(init_only_module)
        .register_bundled_module(private_module)
        .enable_all_bundled_modules()
        .build()
        .expect("build");
    interp
        .run_source(
            "import std.lazyonly\nfrom std.lazyonly import value as v1\nfrom std.lazypriv import value as v2\nfunction main() -> none {\n    a = lazyonly.value\n    if a is int { print(a) }\n    if v1 is int { print(v1) }\n    if v2 is int { print(v2) }\n}\nmain()\n",
        )
        .expect("init-hook-only boundary imports");
    assert_eq!(out.text(), "9\n9\n11\n");
}

// ---- native module registration -------------------------------------------

#[test]
fn registered_native_module_imports_and_calls() {
    let (builder, out) = captured();
    let mut interp = builder.native_module(calc_module()).build().expect("build");
    interp
        .run_source(
            "import myapp.calc\nfrom myapp.calc import add\nfunction main() -> none {\n    r = calc.add(20, 22)\n    if r is int { print(r) }\n    v = calc.answer\n    if v is int { print(v) }\n    print(type(calc.add))\n    print(calc.add)\n    r2 = add(1, 2)\n    if r2 is int { print(r2) }\n}\nmain()\n",
        )
        .expect("run");
    assert_eq!(out.text(), "42\n42\nfunction\n<native myapp.calc.add>\n3\n");
}

#[test]
fn native_registration_rejects_std_and_duplicates_at_build() {
    let err = Interpreter::builder()
        .native_module(NativeModule::new("std.evil"))
        .build()
        .expect_err("std registration must fail");
    assert!(err.message().contains("'std' is reserved"), "{}", err.message());

    let err = Interpreter::builder()
        .native_module(calc_module())
        .native_module(calc_module())
        .build()
        .expect_err("duplicate registration must fail");
    assert!(err.message().contains("already registered"), "{}", err.message());
}

#[test]
fn native_registry_takes_precedence_over_filesystem() {
    let project = TempProject::new("native-first");
    project.write("myapp/calc.lv", "answer: int = \"bad\"\n");
    let (builder, out) = captured();
    let mut interp = builder
        .project_root(&project.dir)
        .native_module(calc_module())
        .build()
        .expect("build");
    interp
        .run_source(
            "import myapp.calc\nfunction main() -> none {\n    v = calc.answer\n    if v is int { print(v) }\n}\nmain()\n",
        )
        .expect("run");
    assert_eq!(out.text(), "42\n", "registered native module wins over the file");
}

#[test]
fn script_calls_function_through_native_apply() {
    let (builder, out) = captured();
    let mut interp = builder.native_module(hosts_module()).build().expect("build");
    interp
        .run_source(
            "import myapp.hosts\nfunction double(x: int) -> int { return x * 2 }\nfunction main() -> none {\n    r = hosts.apply(double, 21)\n    if r is int { print(r) }\n}\nmain()\n",
        )
        .expect("run");
    assert_eq!(out.text(), "42\n");
}

// ---- host values, iterators, callbacks ------------------------------------

#[test]
fn host_value_methods_work_through_embedding() {
    let (builder, out) = captured();
    let mut interp = builder.native_module(hosts_module()).build().expect("build");
    interp
        .run_source(
            "import myapp.hosts\nfunction main() -> none {\n    c = hosts.counter(10)\n    if c is hosts.counter_value {\n        g = c.get()\n        if g is int { print(g) }\n        c.inc()\n        a = c.add(5)\n        if a is int { print(a) }\n        print(type(c))\n        g2 = c.get()\n        if g2 is int { print(g2) }\n    }\n}\nmain()\n",
        )
        .expect("run");
    assert_eq!(out.text(), "10\n16\nhost\n16\n");
}

#[test]
fn host_iterator_drives_for_loop() {
    let (builder, out) = captured();
    let mut interp = builder.native_module(hosts_module()).build().expect("build");
    interp
        .run_source(
            "import myapp.hosts\nfunction main() -> none {\n    s = hosts.seq(3)\n    if s is hosts.seq_value {\n        for x in s {\n            if x is int { print(x) }\n        }\n    }\n    s2 = hosts.seq(2)\n    if s2 is hosts.seq_value {\n        n = s2.next()\n        print(n)\n    }\n}\nmain()\n",
        )
        .expect("run");
    assert_eq!(out.text(), "0\n1\n2\nIteratorStep { done: false, value: 0 }\n");
}

#[test]
fn callback_invokes_while_alive_and_is_host_error_after_interpreter_dropped() {
    // Same interpreter: stored callback invokes fine.
    let cb = {
        let (builder, out) = captured();
        let mut interp = builder.native_module(cb_module()).build().expect("build");
        interp
            .run_source(
                "import myapp.cb\nfunction main() -> none {\n    cb.store_cb(function() -> int { return 42 })\n    r = cb.invoke_stored()\n    if r is int { print(r) }\n}\nmain()\n",
            )
            .expect("run");
        assert_eq!(out.text(), "42\n");
        CAPTURED_CB.with(|c| c.borrow().clone()).expect("callback stored")
    };
    // Defining interpreter dropped above: the weak scope is gone.
    let err = cb.resolve().expect_err("callback scope is gone");
    assert_eq!(err.kind(), "host");
    assert!(err.message().contains("no longer alive"), "{}", err.message());

    // Through a new interpreter the callback is a catchable host error.
    let (builder, out) = captured();
    let mut interp2 = builder.native_module(cb_module()).build().expect("build");
    interp2
        .run_source(
            "import myapp.cb\nfunction main() -> none {\n    try {\n        r = cb.invoke_stored()\n        if r is int { print(r) }\n    } catch e {\n        print(e.kind)\n        print(e.message)\n    }\n}\nmain()\n",
        )
        .expect("run");
    assert_eq!(out.text(), "host\ncallback belongs to a different interpreter\n");
}

// ---- load_module ------------------------------------------------------------

#[test]
fn load_module_by_name_returns_namespace_and_exports() {
    let project = TempProject::new("loadmod");
    project.write("base.lv", "v: int = 100\n");
    project.write(
        "mod.lv",
        "import base\nfunction double(x: int) -> int { return x * 2 + base.v }\nanswer: int = 21\n_priv: int = 1\n",
    );
    let (builder, _out) = captured();
    let mut interp = builder.project_root(&project.dir).build().expect("build");
    let ns = interp.load_module("mod").expect("load");
    assert_eq!(ns.type_name(), "module");
    assert_eq!(format!("{}", ns), "<module mod>");
    assert_eq!(interp.get_module_export(&ns, "answer").expect("answer"), Value::int(21));
    let double = interp.get_module_export(&ns, "double").expect("double");
    assert_eq!(interp.call_function(&double, &[Value::int(1)]).expect("call"), Value::int(102));

    let err = interp.get_module_export(&ns, "nope").expect_err("missing export");
    assert_eq!(err.kind(), "key");
    assert_eq!(err.message(), "module 'mod' has no exported name 'nope'");
    let err = interp.get_module_export(&ns, "_priv").expect_err("private export");
    assert_eq!(err.message(), "name '_priv' in module 'mod' is private");
}

#[test]
fn load_module_native_and_missing_and_invalid() {
    let (builder, _out) = captured();
    let mut interp = builder.native_module(calc_module()).build().expect("build");
    let ns = interp.load_module("myapp.calc").expect("load native");
    assert_eq!(format!("{}", ns), "<module myapp.calc>");
    let add = interp.get_module_export(&ns, "add").expect("add");
    assert_eq!(
        interp.call_function(&add, &[Value::int(2), Value::int(3)]).expect("call"),
        Value::int(5)
    );

    let err = interp.load_module("nope").expect_err("missing module must fail");
    assert_eq!(err.kind(), "compile");
    assert!(err.message().contains("module 'nope' not found"), "{}", err.message());
    assert!(err.render().contains("error: module 'nope' not found"), "{}", err.render());

    for bad in ["", "a..b", ".a", "a.", "1abc"] {
        let err = interp.load_module(bad).expect_err("invalid name must fail");
        assert_eq!(err.kind(), "value", "name {:?}", bad);
        assert_eq!(err.message(), format!("invalid module name '{}'", bad));
    }
}

#[test]
fn load_module_initializes_once() {
    let project = TempProject::new("loadonce");
    project.write("counted.lv", "print(\"init-counted\")\nv: int = 3\n");
    let (builder, out) = captured();
    let mut interp = builder.project_root(&project.dir).build().expect("build");
    interp.load_module("counted").expect("first load");
    interp.load_module("counted").expect("second load");
    interp.run_source("import counted\nprint(counted.v)\n").expect("run");
    assert_eq!(out.text(), "init-counted\n3\n");
}

// ---- error reports ----------------------------------------------------------

#[test]
fn lex_error_report_has_path_line_column() {
    let (builder, _out) = captured();
    let mut interp = builder.build().expect("build");
    let err = interp.run_source("x = \"abc").expect_err("lex must fail");
    assert_eq!(err.kind(), "parse");
    assert_eq!(err.line(), 1);
    assert!(err.column() >= 1);
    assert_eq!(err.path(), Some("<source>"));
    assert!(err.render().starts_with("<source>: 1:"), "{}", err.render());
    assert!(err.message().contains("unterminated string"), "{}", err.message());
}

#[test]
fn parse_error_report_file_wrapper_form() {
    let project = TempProject::new("parsefile");
    project.write("main.lv", "x = \n");
    let entry = project.path("main.lv");
    let (builder, _out) = captured();
    let mut interp = builder.build().expect("build");
    let err = interp.run_file(&entry).expect_err("parse must fail");
    assert_eq!(err.kind(), "parse");
    assert_eq!(err.line(), 2);
    assert_eq!(err.column(), 1);
    assert_eq!(err.path(), Some(entry.display().to_string()).as_deref());
    assert!(err.render().starts_with(&format!("{}: 2:1: ", entry.display())), "{}", err.render());
    assert!(err.message().contains("expected expression"), "{}", err.message());
}

#[test]
fn runtime_error_reports_line_kind_message() {
    let (builder, out) = captured();
    let mut interp = builder.build().expect("build");
    let err = interp
        .run_source("_x: int = 1\n_y: float = 1 / 0\n")
        .expect_err("runtime must fail");
    assert_eq!(err.kind(), "zero_division");
    assert_eq!(err.line(), 2);
    assert_eq!(err.message(), "division by zero");
    assert_eq!(err.render(), "Error: line 2: division by zero");
    assert_eq!(out.text(), "");
}

#[test]
fn line_zero_runtime_error_report() {
    let (builder, _out) = captured();
    let mut interp = builder.build().expect("build");
    let err = interp.run_source("return 1\n").expect_err("return outside function");
    assert_eq!(err.kind(), "compile");
    assert_eq!(err.line(), 1);
    assert!(err.render().contains(": error: 'return' outside a function"), "{}", err.render());
}

#[test]
fn module_not_found_and_dependency_parse_reports() {
    let project = TempProject::new("loaderrs");
    project.write("bad.lv", "x = \n");
    let (builder, out) = captured();
    let mut interp = builder.project_root(&project.dir).build().expect("build");

    let err = interp.run_source("import nope.mod\n").expect_err("missing module");
    assert_eq!(err.kind(), "compile");
    let expected = project.dir.join("nope").join("mod.lv");
    assert_eq!(
        err.message(),
        format!("module 'nope.mod' not found (expected {})", expected.display())
    );

    let err = interp
        .run_source("print(\"before\")\nimport bad\n")
        .expect_err("dependency parse error");
    assert_eq!(err.kind(), "parse");
    assert_eq!(err.path(), Some(project.path("bad.lv").display().to_string()).as_deref());
    assert!(err.render().starts_with(&format!("{}: 2:1: ", project.path("bad.lv").display())), "{}", err.render());
    assert_eq!(out.text(), "", "load errors abort before any user code runs");
}

#[test]
fn uncaught_error_kinds_are_preserved() {
    let (builder, _out) = captured();
    let mut interp = builder.build().expect("build");
    let err = interp.run_source("print(nope)\n").expect_err("undefined name");
    assert_eq!(err.kind(), "compile");
    assert!(err.message().contains("undefined name 'nope'"), "{}", err.message());
    assert!(err.render().contains(": error: undefined name 'nope'"), "{}", err.render());

    let err = interp.run_source("throw \"boom\"\n").expect_err("throw");
    assert_eq!(err.kind(), "user");
    assert_eq!(err.message(), "boom");
}

// ---- call_function ------------------------------------------------------------

#[test]
fn call_function_positional_and_defaults() {
    let (builder, _out) = captured();
    let mut interp = builder.build().expect("build");
    interp
        .run_source(
            "function add(a: int, b: int = 10) -> int { return a + b }\nfunction greet(name: string, punct: string = \"!\") -> string { return \"hi \" + name + punct }\n",
        )
        .expect("run");
    let add = interp.get_global("add").expect("add global");
    assert_eq!(interp.call_function(&add, &[Value::int(5)]).expect("default b"), Value::int(15));
    assert_eq!(
        interp.call_function(&add, &[Value::int(5), Value::int(1)]).expect("both"),
        Value::int(6)
    );
    let greet = interp.get_global("greet").expect("greet global");
    assert_eq!(
        interp.call_function(&greet, &[Value::str("ada")]).expect("default punct"),
        Value::str("hi ada!")
    );
}

#[test]
fn call_function_arity_and_type_errors_preserve_kind_and_message() {
    let (builder, _out) = captured();
    let mut interp = builder.build().expect("build");
    interp
        .run_source("function add(a: int, b: int = 10) -> int { return a + b }\n")
        .expect("run");
    let add = interp.get_global("add").expect("add");

    let err = interp.call_function(&add, &[]).expect_err("missing required");
    assert_eq!(err.kind(), "arity");
    assert_eq!(err.message(), "function 'add' missing required argument(s): 'a'");

    let err = interp
        .call_function(&add, &[Value::int(1), Value::int(2), Value::int(3)])
        .expect_err("too many");
    assert_eq!(err.kind(), "arity");
    assert_eq!(err.message(), "function 'add' expects at most 2 argument(s), got 3");

    let err = interp.call_function(&Value::int(42), &[]).expect_err("non-callable");
    assert_eq!(err.kind(), "type");
    assert!(err.message().starts_with("cannot call value of type"), "{}", err.message());
}

#[test]
fn call_function_script_errors_cross_as_host_error_with_original_kind() {
    let (builder, _out) = captured();
    let mut interp = builder.build().expect("build");
    interp
        .run_source(
            "function boom() -> float { return 1 / 0 }\nfunction bad() -> none { throw \"boom\" }\n",
        )
        .expect("run");
    let boom = interp.get_global("boom").expect("boom");
    let err = interp.call_function(&boom, &[]).expect_err("division by zero");
    assert_eq!(err.kind(), "zero_division");
    assert_eq!(err.message(), "division by zero");

    let bad = interp.get_global("bad").expect("bad");
    let err = interp.call_function(&bad, &[]).expect_err("user throw crosses boundary");
    assert_eq!(err.kind(), "user");
    assert_eq!(err.message(), "boom");
}

#[test]
fn call_function_on_async_returns_unstarted_task_without_running_body() {
    let (builder, out) = captured();
    let mut interp = builder.enable_all_bundled_modules().build().expect("build");
    interp
        .run_source(
            "from std.task import spawn\nasync function af(a: int, b: int = 10) -> int { print(\"af-body\", a + b); return a + b }\nfunction spawn_it(t: task<int>) -> none { spawn(t); return none }\n",
        )
        .expect("run");
    let af = interp.get_global("af").expect("af global");
    // Binding checks run immediately through the embedding boundary...
    let err = interp.call_function(&af, &[]).expect_err("missing required");
    assert_eq!(err.kind(), "arity");
    assert_eq!(err.message(), "function 'af' missing required argument(s): 'a'");
    // ...but the body (and the default) do not run: the call itself
    // returns an unstarted task handle.
    let task = interp.call_function(&af, &[Value::int(5)]).expect("async call");
    assert_eq!(task.type_name(), "task");
    assert_eq!(format!("{}", task), "<task>");
    assert_eq!(out.text(), "", "async body must not run at call time");
    // The embedding await_task entry point drives the unstarted task
    // to completion, running deferred defaults and body exactly once.
    let result = interp.await_task(&task).expect("await task");
    assert_eq!(result, Value::int(15));
    assert_eq!(out.text(), "af-body 15\n");
    // Awaiting the completed task again returns the cached result
    // without running the body again.
    let cached = interp.await_task(&task).expect("cached result");
    assert_eq!(cached, Value::int(15));
    assert_eq!(out.text(), "af-body 15\n");
    // A task produced through the script helper still drives via spawn
    // and drains its owned scope as before.
    let task2 = interp.call_function(&af, &[Value::int(7)]).expect("second async call");
    let spawn_it = interp.get_global("spawn_it").expect("spawn_it global");
    let driven = interp.call_function(&spawn_it, &[task2]).expect("drive");
    assert_eq!(driven, Value::None);
    assert_eq!(out.text(), "af-body 15\naf-body 17\n");
}

#[test]
fn run_source_top_level_await_and_std_task() {
    let (builder, _out) = captured();
    let mut interp = builder.enable_all_bundled_modules().build().expect("build");
    interp
        .run_source(
            "from std.task import spawn, yield_now\nlog: list<string> = []\nasync function worker(name: string) -> none { log.append(name + \"1\"); await yield_now(); log.append(name + \"2\") }\na: task<none> = worker(\"a\")\nb: task<none> = worker(\"b\")\nspawn(a)\nspawn(b)\nawait yield_now()\nlog.append(\"root-after-yield\")\nawait a\nawait b\n",
        )
        .expect("run with top-level await and std.task");
    let log = interp.get_global("log").expect("log global");
    assert_eq!(log.repr(), "[\"a1\", \"b1\", \"root-after-yield\", \"a2\", \"b2\"]");
}
#[test]
fn call_function_builtins_and_host_methods() {
    let (builder, _out) = captured();
    let mut interp = builder.native_module(hosts_module()).build().expect("build");
    // Builtin callable by name value.
    let length = Value::Builtin("length".to_string());
    assert_eq!(
        interp
            .call_function(&length, &[Value::list(vec![Value::int(1), Value::int(2)])])
            .expect("builtin"),
        Value::int(2)
    );
    // Script-side: host method and builtin invoked from script code.
    interp
        .run_source(
            "import myapp.hosts\nfunction main() -> none {\n    c = hosts.counter(3)\n    if c is hosts.counter_value {\n        r = c.inc()\n        if r is int { print(r) }\n    }\n    print(length([1, 2, 3]))\n}\nmain()\n",
        )
        .expect("run");
}

// ---- interpreter identity -----------------------------------------------------

#[test]
fn cross_interpreter_function_call_is_host_error() {
    let (builder_a, _out_a) = captured();
    let mut a = builder_a.build().expect("build a");
    a.run_source("function f(x: int = 7) -> int { return x }\n").expect("run a");
    let f = a.get_global("f").expect("f");

    let (builder_b, _out_b) = captured();
    let mut b = builder_b.build().expect("build b");
    let err = b.call_function(&f, &[Value::int(1)]).expect_err("cross-interpreter call must fail");
    assert_eq!(err.kind(), "host");
    assert_eq!(err.message(), "cannot call function from a different interpreter");

    // The defining interpreter can still call it.
    assert_eq!(a.call_function(&f, &[]).expect("own call"), Value::int(7));
}

#[test]
fn retained_function_after_interpreter_dropped_is_host_error_not_uaf() {
    let f = {
        let mut a = Interpreter::builder().build().expect("build a");
        a.run_source("function kept() -> int { return 7 }\n").expect("run a");
        a.get_global("kept").expect("kept")
    };
    // 'a' is dropped here; the retained value must be inert but safe.
    assert_eq!(f.type_name(), "function");
    assert_eq!(format!("{}", f), "<fn kept>");
    assert!(f == f.clone());

    let mut b = Interpreter::builder().build().expect("build b");
    let err = b.call_function(&f, &[]).expect_err("dropped interpreter function must fail");
    assert_eq!(err.kind(), "host");
    assert_eq!(err.message(), "cannot call function from a different interpreter");
}

#[test]
fn script_calling_foreign_function_is_catchable_host_error() {
    let mut a = Interpreter::builder().build().expect("build a");
    a.run_source("function foreign() -> int { return 1 }\n").expect("run a");
    let foreign = a.get_global("foreign").expect("foreign");

    let (builder_b, out_b) = captured();
    let holder = NativeModule::new("myapp.holder").constant_typed(
        "foreign",
        NativeType::function(NativeFunctionType::new(Vec::new(), NativeType::Int)),
        foreign,
    );
    let mut b = builder_b.native_module(holder).build().expect("build b");
    b.run_source(
        "import myapp.holder\nfunction main() -> none {\n    f = holder.foreign\n    if f is () -> int {\n        try { f() } catch e { print(e.kind); print(e.message) }\n    }\n}\nmain()\n",
    )
    .expect("run b");
    assert_eq!(out_b.text(), "host\ncannot call function from a different interpreter\n");
}

#[test]
fn cross_interpreter_native_function_and_module_are_host_errors() {
    let mut a = Interpreter::builder()
        .native_module(calc_module())
        .build()
        .expect("build a");
    let ns = a.load_module("myapp.calc").expect("load");
    let add = a.get_module_export(&ns, "add").expect("add");

    let mut b = Interpreter::builder().build().expect("build b");
    let err = b
        .call_function(&add, &[Value::int(1), Value::int(2)])
        .expect_err("cross-interpreter native call must fail");
    assert_eq!(err.kind(), "host");
    assert!(err.message().contains("different interpreter"), "{}", err.message());

    let err = b.get_module_export(&ns, "add").expect_err("cross-interpreter module must fail");
    assert_eq!(err.kind(), "host");
    assert_eq!(err.message(), "module belongs to a different interpreter");
}

#[test]
fn cross_interpreter_same_module_namespaces_are_host_errors() {
    // Both interpreters load the same native module at the same arena slot/id
    // and have identical module identity strings; ownership must still reject
    // the foreign namespace instead of resolving against the wrong interpreter.
    let mut a = Interpreter::builder()
        .native_module(calc_module())
        .build()
        .expect("build a");
    let mut b = Interpreter::builder()
        .native_module(calc_module())
        .build()
        .expect("build b");
    let ns_a = a.load_module("myapp.calc").expect("load a");
    let ns_b = b.load_module("myapp.calc").expect("load b");
    assert_ne!(ns_a, ns_b, "namespaces from different interpreters must not be equal");
    let err = b
        .get_module_export(&ns_a, "add")
        .expect_err("foreign namespace must fail");
    assert_eq!(err.kind(), "host");
    assert_eq!(err.message(), "module belongs to a different interpreter");
    assert!(b.get_module_export(&ns_b, "add").is_ok());
}

#[test]
fn load_module_after_run_file_uses_discovered_root() {
    let project = TempProject::new("load-after-run");
    project.write("levitas.toml", "");
    project.write("util.lv", "v: int = 5\n");
    project.write("sub/main.lv", "import util\nprint(util.v)\n");
    let (builder, out) = captured();
    let mut interp = builder.build().expect("build");
    interp.run_file(project.path("sub/main.lv")).expect("run file");
    assert_eq!(out.text(), "5\n");
    let ns = interp.load_module("util").expect("load util via discovered root");
    assert_eq!(interp.get_module_export(&ns, "v").expect("v"), Value::int(5));
    let err = interp.get_module_export(&Value::int(1), "v").expect_err("not a module");
    assert_eq!(err.kind(), "type");
}

#[test]
fn import_free_run_file_sets_entry_dir_root_for_load_module() {
    // No imports in the entry file: per SPEC 9.2 no manifest probes run,
    // and the entry file's directory is the project-root fallback. A
    // follow-up load_module must resolve under that root, not the cwd.
    let project = TempProject::new("importfree-root");
    project.write("levitas.toml", "");
    project.write("sub/main.lv", "print(\"main\")\n");
    project.write("sub/util.lv", "v: int = 33\n");
    let (builder, out) = captured();
    let mut interp = builder.build().expect("build");
    interp.run_file(project.path("sub/main.lv")).expect("run file");
    assert_eq!(out.text(), "main\n");
    assert_eq!(interp.project_root().file_name().and_then(|s| s.to_str()), Some("sub"));
    let ns = interp.load_module("util").expect("load util under entry dir root");
    assert_eq!(interp.get_module_export(&ns, "v").expect("v"), Value::int(33));
}

#[test]
fn repeated_run_source_is_fresh_entry_module_import_free() {
    let (builder, out) = captured();
    let mut interp = builder.build().expect("build");
    interp
        .run_source("x: int = 41\nfunction f() -> int { return x }\nprint(x)\n")
        .expect("first run");
    assert_eq!(out.text(), "41\n");
    assert!(interp.get_global("f").is_some());

    // Second import-free run starts from a fresh entry module: the
    // previous run's globals must not leak into it.
    let err = interp.run_source("print(x)\n").expect_err("x must not leak across runs");
    assert_eq!(err.kind(), "compile");
    assert!(err.message().contains("undefined name 'x'"), "{}", err.message());
    assert_eq!(out.text(), "41\n", "rejected compile must not execute anything");

    // The interpreter remains usable afterwards; the next fresh entry
    // module clears the previous entry's globals.
    interp.run_source("print(2)\n").expect("third run");
    assert!(interp.get_global("x").is_none(), "entry globals cleared per run");
    assert!(interp.get_global("f").is_none(), "entry functions cleared per run");
    assert_eq!(out.text(), "41\n2\n");
}

#[test]
fn repeated_run_source_is_fresh_entry_module_with_imports() {
    let project = TempProject::new("fresh-imports");
    project.write("util.lv", "v: int = 55\n");
    let (builder, out) = captured();
    let mut interp = builder.project_root(&project.dir).build().expect("build");
    interp.run_source("from util import v\nprint(v)\n").expect("first run");
    assert_eq!(out.text(), "55\n");
    let err = interp.run_source("print(v)\n").expect_err("import binding must not leak across runs");
    assert_eq!(err.kind(), "compile");
    assert!(err.message().contains("undefined name 'v'"), "{}", err.message());
    assert_eq!(out.text(), "55\n", "rejected compile must not execute anything");
    interp.run_source("print(2)\n").expect("fresh run after rejection");
    assert!(interp.get_global("v").is_none());
}

#[test]
fn bundled_std_math_default_rejects_subset_and_all_enable() {
    assert!(
        levitas::bundled_module_names().iter().any(|n| n == "std.math"),
        "registry must include std.math, got {:?}",
        levitas::bundled_module_names()
    );
    // Default (none): capability sandboxing rejects std.math.
    let (builder, _out) = captured();
    let mut interp = builder.build().expect("build");
    let err = interp
        .run_source("import std.math\n")
        .expect_err("std.math must not resolve by default");
    assert_eq!(err.kind(), "compile");
    assert!(err.message().contains("module 'std.math' not found"), "{}", err.message());

    // Subset selection enables exactly std.math.
    let (builder, out) = captured();
    let mut interp = builder
        .bundled_modules(levitas::BundledModules::subset(["std.math"]))
        .build()
        .expect("build subset");
    interp
        .run_source("import std.math\nprint(math.idiv(7, 2))\nprint(math.floor(2.7))\nprint(math.pi > 3.14)\n")
        .expect("std.math subset run");
    assert_eq!(out.text(), "3\n2\ntrue\n");

    // Enable-all picks the real bundled registry up too.
    let (builder, out) = captured();
    let mut interp = builder.enable_all_bundled_modules().build().expect("build all");
    interp
        .run_source("from std.math import idiv\nprint(idiv(-7, 2))\n")
        .expect("std.math all run");
    assert_eq!(out.text(), "-4\n");
}

#[test]
fn runtime_parse_kind_error_renders_as_runtime_not_position() {
    // A native runtime failure with kind "parse" is not a lex/parse
    // position error: it renders as 'Error: line N: ...' (SPEC 11.1).
    let (builder, _out) = captured();
    let mut interp = builder.enable_all_bundled_modules().build().expect("build");
    let err = interp
        .run_source("from std.json import parse\n_x = parse(\"{bad\")\n")
        .expect_err("json parse failure");
    assert_eq!(err.kind(), "parse");
    assert_eq!(err.line(), 2);
    assert_eq!(err.column(), 0);
    assert!(err.render().starts_with("Error: line 2: "), "{}", err.render());
    assert!(err.message().contains("expected string key"), "{}", err.message());
}

#[test]
fn number_values_round_trip_through_call_function() {
    let mut interp = Interpreter::builder().build().expect("build");
    interp
        .run_source("function id(x: float) -> float { return x }\nfunction half(x: int) -> float { return x / 2 }\n")
        .expect("run");
    let id = interp.get_global("id").expect("id");
    assert_eq!(
        interp.call_function(&id, &[Value::Number(Number::Float(2.5))]).expect("id"),
        Value::float(2.5)
    );
    let half = interp.get_global("half").expect("half");
    assert_eq!(
        interp.call_function(&half, &[Value::int(7)]).expect("half"),
        Value::float(3.5)
    );
    let err_report: ErrorReport = interp.run_source("x = \n").expect_err("parse");
    assert_eq!(err_report.kind(), "parse");
}
#[test]
fn builder_bundled_selection_includes_std_cell() {
    // All bundled modules: std.cell works alongside std.math/std.json.
    let mut all = Interpreter::builder()
        .enable_all_bundled_modules()
        .build()
        .expect("build all");
    all.run_source(
        "from std.cell import cell\nfrom std.math import idiv\nfrom std.json import parse\nc: cell<int> = cell(idiv(-7, 2))\n_d = parse(\"[1]\")\nfunction getc() -> int { return c.get() }\n",
    )
    .expect("run all");
    let getc = all.get_global("getc").expect("getc");
    assert_eq!(all.call_function(&getc, &[]).expect("call getc"), Value::int(-4));

    // Subset: only std.cell enabled; std.math stays not-found.
    let mut sub = Interpreter::builder()
        .enable_bundled_module("std.cell")
        .build()
        .expect("build subset");
    sub.run_source("from std.cell import cell\nfunction make() -> int { return cell(41).get() }\n")
        .expect("run subset");
    let make = sub.get_global("make").expect("make");
    assert_eq!(sub.call_function(&make, &[]).expect("call make"), Value::int(41));
    assert!(sub.run_source("import std.math\n").is_err());

    // None (default): std.cell is not-found like any other std module.
    let mut none = Interpreter::builder().build().expect("build none");
    assert!(none.run_source("import std.cell\n").is_err());
}


#[test]
fn compile_gate_prevents_side_effects_and_reports_locations() {
    let project = TempProject::new("gate-side-effects");
    let marker = project.path("marker.txt");
    let marker_lit = marker.display().to_string().replace('\\', "\\\\");
    project.write(
        "main.lv",
        &format!(
            "import std.fs\nprint(\"before\")\nfs.write_text(\"{}\", \"written\")\nfunction first() -> int {{\n    return \"no\"\n}}\nfunction second() -> bool {{\n    return 1\n}}\n",
            marker_lit
        ),
    );
    let entry = project.path("main.lv");
    let (builder, out) = captured();
    let mut interp = builder
        .enable_all_bundled_modules()
        .build()
        .expect("build");
    let err = interp.run_file(&entry).expect_err("compile gate must reject");
    assert_eq!(err.kind(), "compile");
    assert_eq!(out.text(), "", "no print may run before the gate passes");
    assert!(!marker.exists(), "no filesystem side effect may run");
    assert_eq!(err.path(), Some(entry.display().to_string()).as_deref());
    assert!(err.line() >= 1 && err.column() >= 1);
    assert!(
        err.diagnostics().len() >= 2,
        "multiple independent errors in one pass: {:?}",
        err.diagnostics()
    );
    let rendered = err.render();
    assert!(
        rendered.contains(&format!(
            "{}: {}:{}: error:",
            entry.display(),
            err.line(),
            err.column()
        )),
        "{rendered}"
    );
    assert!(rendered.contains("error:"), "{rendered}");
}

#[test]
fn load_module_compile_gate_rejects_before_initialization() {
    let project = TempProject::new("load-gate");
    let marker = project.path("marker.txt");
    let marker_lit = marker.display().to_string().replace('\\', "\\\\");
    let source = format!(
        "import std.fs\nprint(\"init\")\nfs.write_text(\"{}\", \"written\")\nfunction value() -> int {{\n    return \"bad\"\n}}\n",
        marker_lit
    );
    project.write("broken.lv", &source);
    let (builder, out) = captured();
    let mut interp = builder
        .project_root(&project.dir)
        .enable_all_bundled_modules()
        .build()
        .expect("build");
    let err = interp.load_module("broken").expect_err("compile gate must reject");
    assert_eq!(err.kind(), "compile");
    assert_eq!(out.text(), "", "module body must not initialize");
    assert!(!marker.exists(), "module body side effect must not run");
    let path = project.path("broken.lv");
    assert_eq!(err.path(), Some(path.display().to_string()).as_deref());
    assert!(err.line() >= 1 && err.column() >= 1);
    assert!(
        err.render().contains(&format!("{}: ", path.display()))
            && err.render().contains(": error:"),
        "{}",
        err.render()
    );
}

#[test]
fn public_check_and_compile_apis_expose_diagnostics_without_executing() {
    let project = TempProject::new("check-api");
    project.write("util.lv", "value: int = 41\n");
    let (builder, out) = captured();
    let interp = builder.project_root(&project.dir).build().expect("build");

    let clean = interp.check_source(
        "from util import value\nfunction main() -> none { print(value) }\nmain()\n",
    );
    assert!(!clean.has_errors(), "{:?}", clean.diagnostics);

    let bad = interp.check_source_named(
        "unit.lv",
        "function main() -> none {\n    x: int = \"no\"\n}\n",
    );
    assert!(bad.has_errors());
    assert!(
        bad.diagnostics.iter().any(|d| {
            d.path.as_deref() == Some("unit.lv")
                && d.line == 2
                && d.col >= 1
                && d.message.contains("type mismatch")
        }),
        "{:?}",
        bad.diagnostics
    );

    project.write("bad.lv", "function f() -> int {\n    return \"x\"\n}\n");
    let file = project.path("bad.lv");
    let file_result = interp.check_file(&file);
    assert!(file_result.has_errors());
    assert!(
        file_result.diagnostics.iter().any(|d| {
            d.path.as_deref() == Some(file.display().to_string().as_str())
                && d.line >= 1
                && d.col >= 1
        }),
        "{:?}",
        file_result.diagnostics
    );

    let err = interp
        .compile_source("function f() -> int {\n    return \"no\"\n}\n")
        .expect_err("compile fails");
    assert_eq!(err.kind(), "compile");
    assert_eq!(err.path(), Some("<source>"));
    assert!(err.line() >= 1 && err.column() >= 1);
    assert!(interp.compile_file(&file).is_err());

    let missing = interp.check_source("import absent\n");
    assert!(missing.has_errors());
    assert!(
        missing
            .diagnostics
            .iter()
            .any(|d| d.path.as_deref() == Some("<source>") && d.line == 1 && d.col >= 1),
        "{:?}",
        missing.diagnostics
    );

    // No bundled modules are enabled on this interpreter: std.* is disabled.
    let disabled_std = interp.check_source("import std.math\n");
    assert!(disabled_std.has_errors());
    assert!(
        disabled_std
            .diagnostics
            .iter()
            .any(|d| d.message.contains("module 'std.math' not found")),
        "{:?}",
        disabled_std.diagnostics
    );

    assert_eq!(out.text(), "", "check/compile APIs never execute code");
}

// ---- async host-operation driver configuration (SPEC 10.6) ---------------

#[derive(Clone, Default)]
struct FakeDriver {
    calls: Arc<Mutex<Vec<String>>>,
}

impl HostAsyncDriver for FakeDriver {
    fn name(&self) -> &str {
        "fake-levitas-driver"
    }
    fn register_waker(&self, waker: &HostWaker) -> Result<(), HostError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("register:{}", waker.identity() != 0));
        Ok(())
    }
    fn schedule_wake(&self, delay: Duration, _waker: HostWaker) -> Result<(), HostError> {
        self.calls.lock().unwrap().push(format!("schedule:{}", delay.as_millis()));
        Ok(())
    }
    fn unregister_waker(&self, _waker: &HostWaker) {
        self.calls.lock().unwrap().push("unregister".to_string());
    }
}

#[test]
fn builder_host_async_driver_default_none_and_configured() {
    // Default: no driver, no startup work needed for sync scripts.
    let (builder, out) = captured();
    let mut interp = builder.build().expect("build default");
    assert!(!interp.has_host_async_driver());
    assert!(interp.host_async_driver().is_none());
    interp.run_source("print(\"sync ok\")\n").expect("sync run");
    assert_eq!(out.text(), "sync ok\n");
    assert!(!Interpreter::new().has_host_async_driver());

    // Configured via Arc<dyn HostAsyncDriver>: surfaced, named, usable.
    let fake = FakeDriver::default();
    let calls = fake.calls.clone();
    let (builder, out2) = captured();
    let mut interp = builder
        .host_async_driver(Arc::new(fake))
        .build()
        .expect("build with driver");
    assert!(interp.has_host_async_driver());
    let driver = interp.host_async_driver().expect("driver surfaced");
    assert_eq!(driver.name(), "fake-levitas-driver");
    driver.register_waker(&HostWaker::noop()).expect("register");
    driver.schedule_wake(Duration::from_millis(5), HostWaker::noop()).expect("schedule");
    driver.unregister_waker(&HostWaker::noop());
    assert_eq!(
        calls.lock().unwrap().clone(),
        vec!["register:true".to_string(), "schedule:5".to_string(), "unregister".to_string()]
    );
    // Sync scripts still run unchanged with a driver configured.
    interp.run_source("print(\"with driver\")\n").expect("sync run with driver");
    assert_eq!(out2.text(), "with driver\n");
}

#[test]
fn builder_host_async_driver_generic_and_clear() {
    let fake = FakeDriver::default();
    let calls = fake.calls.clone();
    let interp = Interpreter::builder()
        .with_host_async_driver(fake)
        .build()
        .expect("build generic");
    assert!(interp.has_host_async_driver());
    assert_eq!(interp.host_async_driver().expect("driver").name(), "fake-levitas-driver");
    assert!(calls.lock().unwrap().is_empty());

    let cleared = Interpreter::builder()
        .host_async_driver(Arc::new(FakeDriver::default()))
        .clear_host_async_driver()
        .build()
        .expect("build cleared");
    assert!(!cleared.has_host_async_driver());
    assert!(cleared.host_async_driver().is_none());
}

// ---- async native materialization and lazy execution ----------------------

static ASYNC_PRODUCER_CALLS: AtomicUsize = AtomicUsize::new(0);

struct LaterOp {
    owned: i64,
}
impl HostOp for LaterOp {
    fn poll(&mut self, _context: &mut HostOpContext) -> Poll<NativeResult> {
        Poll::Ready(Ok(Value::int(self.owned)))
    }
    fn cancel(&mut self) {}
}

fn later_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> Result<AsyncNativeStart, HostError> {
    ASYNC_PRODUCER_CALLS.fetch_add(1, Ordering::SeqCst);
    let owned = args[0].as_i64()?;
    Ok(AsyncNativeStart::Pending(Box::new(LaterOp { owned })))
}

fn ping_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Ok(Value::int(7))
}

fn asyncmod_module() -> NativeModule {
    NativeModule::new("myapp.asyncmod")
        .async_function("later", Arity::exact(1), later_fn)
        .function("ping", Arity::exact(0), ping_fn)
}

#[test]
fn async_native_materializes_lazy_task_and_producer_runs_at_start() {
    ASYNC_PRODUCER_CALLS.store(0, Ordering::SeqCst);
    let (builder, out) = captured();
    let mut interp = builder
        .native_module(asyncmod_module())
        .build()
        .expect("build with async module");

    // Metadata/materialization through the Rust embedding surface.
    let ns = interp.load_module("myapp.asyncmod").expect("load asyncmod");
    let later = interp.get_module_export(&ns, "later").expect("later export");
    assert_eq!(later.type_name(), "function");
    assert_eq!(later.repr(), "<native myapp.asyncmod.later>");
    match &later {
        Value::NativeFunction(nf) => {
            assert!(nf.is_async());
            assert_eq!(nf.arity, Arity::exact(1));
        }
        other => panic!("expected native function, got {}", other.type_name()),
    }

    // call_function: arity is checked at the call site; a well-formed
    // call returns a new unstarted lazy task, producer not yet run.
    let err = interp.call_function(&later, &[]).unwrap_err();
    assert_eq!(err.kind(), "arity");
    assert_eq!(err.message(), "later() expects 1 argument(s), got 0");
    let task = interp.call_function(&later, &[Value::int(41)]).expect("async call returns a task");
    assert_eq!(task.type_name(), "task");
    assert_eq!(ASYNC_PRODUCER_CALLS.load(Ordering::SeqCst), 0, "producer must not run outside task start");

    // Script surface: import, type/display, sync exports unaffected;
    // calling returns a lazy task, awaiting runs the producer once.
    interp
        .run_source(
            "import myapp.asyncmod\nasync function main() -> none {\n    print(type(asyncmod.later))\n    print(asyncmod.later)\n    t = asyncmod.later(41)\n    print(type(t))\n    r = await t\n    if r is int { print(r) }\n    p = asyncmod.ping()\n    if p is int { print(p) }\n}\nawait main()\n",
        )
        .expect("run asyncmod script");
    let text = out.text();
    assert!(text.starts_with("function\n<native myapp.asyncmod.later>\ntask\n41\n"), "{}", text);
    assert!(text.ends_with("7\n"), "{}", text);
    assert_eq!(ASYNC_PRODUCER_CALLS.load(Ordering::SeqCst), 1, "producer runs once, at task start");

    // Arity errors against the native descriptor are compile-gate rejections.
    let before = out.text();
    let err = interp
        .run_source(
            "import myapp.asyncmod\nasync function main() -> none {\n    asyncmod.later()\n}\nawait main()\n",
        )
        .expect_err("arity mismatch must be rejected by the compile gate");
    assert_eq!(err.kind(), "compile");
    assert!(
        err.render().contains("missing required argument") || err.render().contains("expects"),
        "{}",
        err.render()
    );
    assert_eq!(out.text(), before, "rejected compile must not run");
    assert_eq!(ASYNC_PRODUCER_CALLS.load(Ordering::SeqCst), 1);
}

struct AsyncThing {
    value: i64,
}

fn thing_fetch(_ctx: &mut dyn HostContext, t: &AsyncThing, args: &[Value]) -> Result<AsyncNativeStart, HostError> {
    let owned = t.value + args[0].as_i64()?;
    Ok(AsyncNativeStart::Pending(Box::new(LaterOp { owned })))
}

fn async_thing_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<AsyncThing>::new("async_thing")
        .module_name("myapp.hostthings")
        .async_method("fetch", Arity::exact(1), thing_fetch)
        .build()
}

fn make_async_thing(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    async_thing_descriptor()?.wrap(AsyncThing { value: 10 })
}

fn hostthings_module() -> NativeModule {
    NativeModule::new("myapp.hostthings")
        .function("make", Arity::exact(0), make_async_thing)
        .host_type(async_thing_descriptor().expect("async thing descriptor"))
}

#[test]
fn async_host_method_descriptor_and_lazy_task_call() {
    let desc = HostType::<AsyncThing>::new("async_thing")
        .async_method("fetch", Arity::exact(1), thing_fetch)
        .build()
        .expect("descriptor");
    assert_eq!(desc.method_kind("fetch"), Some(MethodKind::Async));
    assert!(desc.is_async_method("fetch"));
    assert_eq!(desc.async_method_names(), vec!["fetch".to_string()]);

    let (builder, out) = captured();
    let mut interp = builder.native_module(hostthings_module()).build().expect("build");
    interp
        .run_source(
            "import myapp.hostthings\nasync function main() -> none {\n    thing = hostthings.make()\n    if thing is hostthings.async_thing {\n        t = thing.fetch(1)\n        print(type(t))\n        r = await t\n        if r is int { print(r) }\n    }\n}\nawait main()\n",
        )
        .expect("run hostthings");
    let text = out.text();
    assert_eq!(text, "task\n11\n", "{}", text);

    let err = interp
        .run_source(
            "import myapp.hostthings\nasync function main() -> none {\n    thing = hostthings.make()\n    if thing is hostthings.async_thing {\n        thing.fetch()\n    }\n}\nawait main()\n",
        )
        .expect_err("method arity mismatch must be rejected");
    assert_eq!(err.kind(), "compile");
    assert!(err.render().contains("fetch"), "{}", err.render());
}

#[test]
fn builder_lazy_timer_driver_powers_std_time_sleep() {
    let (builder, out) = captured();
    let driver = Arc::new(LazyTimerDriver::new());
    assert!(!driver.thread_started(), "constructing the driver starts no thread");
    let mut interp = builder
        .enable_bundled_module("std.time")
        .host_async_driver(driver.clone() as Arc<dyn HostAsyncDriver>)
        .build()
        .expect("build with lazy timer driver");
    assert!(!driver.thread_started(), "building starts no thread");
    interp.run_source("print(1 + 1)\n").expect("sync script");
    assert!(!driver.thread_started(), "sync scripts start no timer thread");
    interp
        .run_source("import std.time\nprint(type(time.sleep))\nprint(time.unix() > 0.0)\nawait time.sleep(15)\nprint(\"slept\")\n")
        .expect("sleep script");
    assert_eq!(out.text(), "2\nfunction\ntrue\nslept\n");
    assert!(driver.thread_started(), "first sleep starts the timer thread");
    assert_eq!(driver.pending_wakes(), 0);
}

#[test]
fn builder_spawner_driver_and_thread_safe_stdio_compose_in_child_isolate() {
    struct SharedStdio {
        out: Arc<Mutex<Vec<u8>>>,
    }
    impl ScriptStdio for SharedStdio {
        fn read_line(&mut self, _buf: &mut String) -> Result<usize, io::Error> {
            Ok(0)
        }
        fn write(&mut self, text: &str) -> Result<(), io::Error> {
            self.out.lock().unwrap().extend_from_slice(text.as_bytes());
            Ok(())
        }
        fn flush(&mut self) -> Result<(), io::Error> {
            Ok(())
        }
        fn write_stderr(&mut self, text: &str) -> Result<(), io::Error> {
            use std::io::Write;
            std::io::stderr().write_all(text.as_bytes())
        }
        fn flush_stderr(&mut self) -> Result<(), io::Error> {
            use std::io::Write;
            std::io::stderr().flush()
        }
    }
    struct RecordingSpawner {
        calls: Arc<AtomicUsize>,
    }
    impl IsolateSpawner for RecordingSpawner {
        fn spawn_isolate_thread(
            &self,
            job: Box<dyn FnOnce() + Send + 'static>,
        ) -> Result<IsolateJoinHandle, HostError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            DedicatedThreadIsolateSpawner::new().spawn_isolate_thread(job)
        }
        fn name(&self) -> &str {
            "recording-spawner"
        }
    }

    let out = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicUsize::new(0));
    let driver = Arc::new(LazyTimerDriver::new());
    let mut interp = Interpreter::builder()
        .enable_bundled_module("std.time")
        .enable_bundled_module("std.isolate")
        .thread_safe_stdio(Box::new(SharedStdio { out: out.clone() }))
        .host_async_driver(driver.clone() as Arc<dyn HostAsyncDriver>)
        .isolate_spawner(Arc::new(RecordingSpawner { calls: calls.clone() }))
        .build()
        .expect("build with spawner, driver, thread-safe stdio");
    assert_eq!(interp.isolate_spawner().expect("spawner surfaced").name(), "recording-spawner");
    assert!(interp.has_host_async_driver());

    // Synchronous work starts neither an isolate thread nor the timer.
    interp.run_source("print(1)\n").expect("sync script");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "no isolate thread for a sync script");
    assert!(!driver.thread_started(), "no timer thread for a sync script");

    // The child isolate runs through the recording spawner, inherits
    // the lazy timer driver (its sleep wakes it) and the thread-safe
    // stdio (its print lands in the same buffer), and returns by value.
    interp
        .run_source(
            "from std.isolate import spawn\nfrom std.time import sleep\nasync function work(x: int) -> int { print(\"child\"); await sleep(10); return x + 1 }\nt: task<int> = spawn(work, 41)\nprint(await t)\n",
        )
        .expect("isolate sleep script");
    assert_eq!(String::from_utf8(out.lock().unwrap().clone()).expect("utf8"), "1\nchild\n42\n");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "exactly one isolate thread created");
    assert!(driver.thread_started(), "child sleep used the inherited lazy timer driver");
    assert_eq!(driver.pending_wakes(), 0);
}

#[test]
fn isolate_spawn_task_type_tests_respect_callable_asyncness_before_completion() {
    let mut interp = Interpreter::builder()
        .enable_bundled_module("std.task")
        .enable_bundled_module("std.isolate")
        .thread_safe_stdio(Box::new(levitas::ProcessStdio::new()))
        .build()
        .expect("build isolate task type-test interpreter");
    interp
        .run_source(
            r#"
from std.isolate import spawn
async function inner() -> int { return 5 }
async function outer() -> task<int> { return inner() }
function wrap() -> task<int> { return inner() }
function is_int_task<T>(x: T) -> bool { return x is task<int> }
function is_nested_int_task<T>(x: T) -> bool { return x is task<task<int>> }
async function main() -> list<bool> {
    ea = spawn(outer)
    sa = spawn(wrap)
    flags = [
        is_int_task(ea),
        is_nested_int_task(ea),
        is_int_task(sa),
        is_nested_int_task(sa),
    ]
    try { await ea } catch e { }
    await sa
    return flags
}
result: list<bool> = await main()
"#,
        )
        .expect("run isolate callable asyncness script");
    assert_eq!(
        interp.get_global("result").expect("result").repr(),
        "[false, true, true, false]"
    );
}

#[test]
fn foreign_async_native_call_function_is_host_error_and_producer_never_runs() {
    static FOREIGN_PROD: AtomicUsize = AtomicUsize::new(0);
    fn foreign_later(_ctx: &mut dyn HostContext, args: &[Value]) -> Result<AsyncNativeStart, HostError> {
        FOREIGN_PROD.fetch_add(1, Ordering::SeqCst);
        Ok(AsyncNativeStart::ready(Value::int(args[0].as_i64()?)))
    }
    FOREIGN_PROD.store(0, Ordering::SeqCst);
    let module = NativeModule::new("myapp.foreignasync")
        .async_function("later", Arity::exact(1), foreign_later);
    let (builder, out) = captured();
    let mut a = builder.native_module(module).build().expect("build a");
    let ns = a.load_module("myapp.foreignasync").expect("load in a");
    let later = a.get_module_export(&ns, "later").expect("later export");

    let mut b = Interpreter::builder().build().expect("build b");
    let err = b.call_function(&later, &[Value::int(1)]).unwrap_err();
    assert_eq!(err.kind(), "host");
    assert!(err.message().contains("different interpreter"), "{}", err.message());
    assert_eq!(FOREIGN_PROD.load(Ordering::SeqCst), 0, "foreign call never starts the producer");

    // The defining interpreter still calls it lazily and correctly.
    let task = a.call_function(&later, &[Value::int(3)]).expect("async call in a");
    assert_eq!(task.type_name(), "task");
    assert_eq!(FOREIGN_PROD.load(Ordering::SeqCst), 0, "still lazy until driven");
    a.run_source(
        "import myapp.foreignasync\nasync function main() -> none {\n    r = await foreignasync.later(3)\n    if r is int { print(r) }\n}\nawait main()\n",
    )
    .expect("run in a");
    assert_eq!(out.text(), "3\n");
    assert_eq!(FOREIGN_PROD.load(Ordering::SeqCst), 1);
}


#[test]
fn native_module_imports_are_gated_before_side_effects() {
    let (builder, out) = captured();
    let mut interp = builder
        .native_module(calc_module())
        .build()
        .expect("build");
    let err = interp
        .run_source(
            "import myapp.calc\nprint(\"before\")\nfunction bad() -> int {\n    return calc.add(1)\n}\n",
        )
        .expect_err("native call arity error must be rejected by the gate");
    assert_eq!(err.kind(), "compile");
    assert_eq!(out.text(), "", "no body may run before the compile gate passes");
    assert!(
        err.render().contains("missing required argument") || err.render().contains("add"),
        "{}",
        err.render()
    );
}

#[test]
fn public_check_module_validates_names_and_checks_native_modules() {
    let (builder, _out) = captured();
    let interp = builder
        .native_module(calc_module())
        .build()
        .expect("build");
    let invalid = interp.check_module("bad\nname");
    assert!(invalid.has_errors());
    assert!(
        invalid
            .diagnostics
            .iter()
            .any(|d| d.message.contains("invalid module name")),
        "{:?}",
        invalid.diagnostics
    );
    let native = interp.check_module("myapp.calc");
    assert!(!native.has_errors(), "{:?}", native.diagnostics);
    let missing = interp.check_module("nope");
    assert!(missing.has_errors());
    assert!(
        missing.diagnostics.iter().any(|d| {
            d.path.as_deref() == Some("nope")
                && d.message.contains("module 'nope' not found")
        }),
        "{:?}",
        missing.diagnostics
    );
    // load_module reports the requested module instead of a synthetic entry.
    let mut interp2 = Interpreter::builder()
        .native_module(calc_module())
        .build()
        .expect("build");
    let err = interp2.load_module("nope").expect_err("missing module");
    assert_eq!(err.path(), Some("nope"));
    assert!(!err.render().contains("<source>"), "{}", err.render());
}

#[test]
fn compile_apis_return_verified_program_handle() {
    let (builder, out) = captured();
    let interp = builder.project_root(".").build().expect("build");
    let program = interp
        .compile_source("function main() -> none { print(1 + 1) }\nmain()\n")
        .expect("compile valid source");
    assert_eq!(program.modules().len(), 1);
    assert!(!program.check_result().has_errors());
    assert_eq!(program.compiled_modules().len(), 1);
    assert!(!program.compiled_modules()[0].protos.is_empty());
    assert!(program.total_proto_count() >= 1);
    assert_eq!(out.text(), "", "compile is verification only");
    let bad = interp
        .compile_source("function f() -> int { return \"no\" }\n")
        .expect_err("compile gate failure");
    assert_eq!(bad.kind(), "compile");
    assert!(bad.line() >= 1 && bad.column() >= 1);
}

#[test]
fn compile_gate_checks_current_sources_stricter_than_runtime_cache() {
    let project = TempProject::new("cache-parity");
    project.write("util.lv", "v: int = 1\n");
    let (builder, out) = captured();
    let mut interp = builder
        .project_root(&project.dir)
        .build()
        .expect("build");
    let ns = interp.load_module("util").expect("initial load");
    assert_eq!(interp.get_module_export(&ns, "v").expect("v"), Value::int(1));

    // Runtime caches the initialized module, but the compile gate always
    // revalidates the current on-disk source (documented stricter behavior).
    project.write("util.lv", "v: int = \"broken\"\n");
    let err = interp
        .run_source("from util import v\nfunction main() -> none { print(v) }\nmain()\n")
        .expect_err("current on-disk source is rechecked");
    assert_eq!(err.kind(), "compile");
    assert_eq!(out.text(), "", "rejected gate executes nothing");
    let ns2 = interp.load_module("util").expect_err("load_module revalidates source");
    assert_eq!(ns2.kind(), "compile");
    assert!(
        ns2.path()
            .is_some_and(|p| p.ends_with("util.lv")),
        "{:?}",
        ns2.path()
    );
}

#[test]
fn native_host_protocol_metadata_and_normalized_module_identity() {
    let module = hosts_module();
    assert!(
        module
            .host_types()
            .iter()
            .all(|d| d.module() == Some("myapp.hosts")),
        "host types carry the containing NativeModule identity"
    );
    let auto = NativeModule::new("myapp.normalize")
        .host_type(HostType::<Counter>::new("auto_value").build().expect("descriptor"));
    assert_eq!(
        auto.host_types()[0].module(),
        Some("myapp.normalize"),
        "host_type without module_name adopts the containing module"
    );
    auto.validate().expect("normalized host type validates");
    let (builder, out) = captured();
    let mut interp = builder.native_module(module).build().expect("build");
    interp
        .run_source(
            r#"import myapp.hosts
function main() -> none {
    c = hosts.counter(2)
    if c is hosts.counter_value {
        g = c.get()
        if g is int { print(g) }
    }
    s = hosts.seq(1)
    if s is hosts.seq_value {
        n = s.next()
        print(n)
    }
    cl = hosts.closable()
    if cl is hosts.closable_value {
        print(type(cl))
        cl.close()
    }
}
main()
"#,
        )
        .expect("normalized host identities and protocol hooks work");
    assert_eq!(out.text(), "2\nIteratorStep { done: false, value: 0 }\nhost\n");

    interp
        .run_source(
            "import myapp.hosts\n_c = hosts.counter(1)\n_s = hosts.seq(1)\n_cl = hosts.closable()\n",
        )
        .expect("bind returned fixture values");
    for name in ["_c", "_s", "_cl"] {
        let module = match interp.get_global(name).expect("global") {
            Value::Host(host) => host.descriptor().module().map(str::to_string),
            other => panic!("expected host for {name}, got {}", other.type_name()),
        };
        assert_eq!(
            module.as_deref(),
            Some("myapp.hosts"),
            "returned host value {name} must carry the containing module identity"
        );
    }

    let close_rejected = interp.check_source(
        r#"import myapp.hosts
function main() -> none {
    s = hosts.seq(1)
    if s is hosts.seq_value { s.close() }
}
main()
"#,
    );
    assert!(close_rejected.has_errors());
    assert!(
        close_rejected
            .diagnostics
            .iter()
            .any(|d| d.message.contains("close") && d.message.contains("no method")),
        "{:?}",
        close_rejected.diagnostics
    );

    let next_rejected = interp.check_source(
        r#"import myapp.hosts
function main() -> none {
    c = hosts.closable()
    if c is hosts.closable_value { c.next() }
}
main()
"#,
    );
    assert!(next_rejected.has_errors());
    assert!(
        next_rejected
            .diagnostics
            .iter()
            .any(|d| d.message.contains("next") && d.message.contains("no method")),
        "{:?}",
        next_rejected.diagnostics
    );
}

#[test]
fn native_module_validation_rejects_host_type_collisions_and_protocol_method_collisions() {
    let colliding = NativeModule::new("myapp.collision")
        .function("dup_value", Arity::exact(0), make_closable)
        .host_type(
            HostType::<Closable>::new("dup_value")
                .close(closable_close)
                .build()
                .expect("descriptor"),
        );
    let err = colliding.build().expect_err("value/type collision must fail");
    assert!(err.contains("same name as a value export"), "{err}");

    let mismatched = HostType::<Closable>::new("mismatched_value")
        .module_name("other.module")
        .close(closable_close)
        .build()
        .expect("descriptor");
    let module = NativeModule::new("myapp.mismatch").host_type(mismatched);
    let err = module.build().expect_err("mismatched defining module must fail");
    assert!(
        err.contains("defining module") && err.contains("other.module"),
        "{err}"
    );

    let next_collision = HostType::<Counter>::new("iter_next")
        .iterator(|_c: &Counter| Ok(None))
        .read_only_method("next", Arity::exact(0), counter_get)
        .build()
        .expect("descriptor");
    let module = NativeModule::new("myapp.next_collision").host_type(next_collision);
    let err = module.build().expect_err("next protocol collision must fail");
    assert!(err.contains("method 'next'") && err.contains("iterator hook"), "{err}");

    let close_collision = HostType::<Counter>::new("closable_close")
        .close(|_c: &Counter| Ok(()))
        .read_only_method("close", Arity::exact(0), counter_get)
        .build()
        .expect("descriptor");
    let module = NativeModule::new("myapp.close_collision").host_type(close_collision);
    let err = module.build().expect_err("close protocol collision must fail");
    assert!(err.contains("method 'close'") && err.contains("close hook"), "{err}");
}

#[test]
fn compile_file_retains_compiled_artifacts_for_multi_module_native_graph() {
    let project = TempProject::new("compile-artifacts");
    project.write("util.lv", "value: int = 41\n");
    project.write(
        "main.lv",
        "import util\nimport myapp.calc\nfunction main() -> none {\n    r = calc.add(util.value, 1)\n    if r is int { print(r) }\n}\nmain()\n",
    );
    let (builder, out) = captured();
    let interp = builder
        .project_root(&project.dir)
        .native_module(calc_module())
        .build()
        .expect("build");
    let program = interp
        .compile_file(project.path("main.lv"))
        .expect("compile_file multi-module project");
    assert_eq!(out.text(), "", "compile is verification only");
    let main = program.compiled_module("main").expect("main artifact");
    let util = program.compiled_module("util").expect("util artifact");
    for artifact in [main, util] {
        assert!(!artifact.protos.is_empty());
        assert!(artifact.root_proto().is_some());
        assert_eq!(artifact.root_id, artifact.proto_base + artifact.protos.len() - 1);
    }
    assert!(program.total_proto_count() >= 2);
    assert!(
        program
            .check_result()
            .modules
            .iter()
            .any(|m| m.dotted == "myapp.calc" && m.kind == levitas::ModuleKind::Native),
        "{:?}",
        program.check_result().modules.iter().map(|m| (&m.dotted, m.kind)).collect::<Vec<_>>()
    );
}

#[test]
fn cross_module_native_host_types_use_strict_nominal_identity() {
    let module_a = NativeModule::new("myapp.a")
        .function("make", Arity::exact(0), make_cross_a)
        .host_type(cross_module_descriptor(Some("myapp.a")).expect("a descriptor"));
    let module_b = NativeModule::new("myapp.b")
        .function("make", Arity::exact(0), make_cross_b)
        .host_type(cross_module_descriptor(Some("myapp.b")).expect("b descriptor"));
    let module_c = NativeModule::new("myapp.c")
        .function("make", Arity::exact(0), make_cross_c)
        .host_type(cross_module_descriptor(None).expect("c descriptor"));
    let (builder, out) = captured();
    let mut interp = builder
        .native_module(module_a)
        .native_module(module_b)
        .native_module(module_c)
        .build()
        .expect("build");
    interp
        .run_source(
            r#"import myapp.a as ma
import myapp.b as mb
import myapp.c as mc
function main() -> none {
    a = ma.make()
    if a is mb.shared_handle { print("wrong") } else { print("a-not-b") }
    if a is ma.shared_handle { print("a") }
    b = mb.make()
    if b is mb.shared_handle { print("b") }
    if b is ma.shared_handle { print("wrong") } else { print("b-not-a") }
    c = mc.make()
    if c is mc.shared_handle {
        print("wrong")
    } else if c is ma.shared_handle {
        print("wrong-cross")
    } else {
        print("c-moduleless")
    }
}
main()
"#,
        )
        .expect("strict nominal host type tests");
    assert_eq!(out.text(), "a-not-b\na\nb\nb-not-a\nc-moduleless\n");

    interp
        .run_source(
            "import myapp.a as ma\nimport myapp.b as mb\nimport myapp.c as mc\n_a = ma.make()\n_b = mb.make()\n_c = mc.make()\n",
        )
        .expect("bind returned host values");
    let host_module = |name: &str| match interp.get_global(name).expect("global") {
        Value::Host(h) => h.descriptor().module().map(str::to_string),
        other => panic!("expected host, got {}", other.type_name()),
    };
    assert_eq!(host_module("_a").as_deref(), Some("myapp.a"));
    assert_eq!(host_module("_b").as_deref(), Some("myapp.b"));
    assert_eq!(host_module("_c"), None, "module-less value does not match nominal types");
}

#[test]
fn native_builtin_type_only_host_descriptors_are_not_exposed_to_checker() {
    let module = NativeModule::new("myapp.builtin")
        .host_type_builtin(cross_module_descriptor(None).expect("builtin descriptor"));
    assert_eq!(module.host_types()[0].module(), None);
    module.validate().expect("type-only builtin descriptor validates");
    let (builder, _out) = captured();
    let mut interp = builder.native_module(module).build().expect("build");

    let namespace = interp.check_source(
        "import myapp.builtin\nfunction main() -> none {\n    x = builtin.shared_handle\n}\nmain()\n",
    );
    assert!(namespace.has_errors());
    assert!(
        namespace
            .diagnostics
            .iter()
            .any(|d| d.message.contains("no exported name 'shared_handle'")),
        "{:?}",
        namespace.diagnostics
    );

    let from_import = interp.check_source("from myapp.builtin import shared_handle\n");
    assert!(from_import.has_errors());
    assert!(
        from_import
            .diagnostics
            .iter()
            .any(|d| d.message.contains("no exported name 'shared_handle'")),
        "{:?}",
        from_import.diagnostics
    );

    let runtime = interp.run_source(
        "import myapp.builtin\nfunction main() -> none {\n    x = builtin.shared_handle\n}\nmain()\n",
    );
    assert!(runtime.is_err(), "runtime namespace lookup must not expose builtin host types");

    // Standard-library catalog interfaces remain available when enabled.
    let catalog_interp = Interpreter::builder()
        .enable_all_bundled_modules()
        .build()
        .expect("build catalog interpreter");
    let catalog = catalog_interp.check_source(
        "from std.json import stringify\nfunction f() -> string { return stringify(1) }\n",
    );
    assert!(!catalog.has_errors(), "{:?}", catalog.diagnostics);
    let fs_catalog = catalog_interp.check_source("from std.fs import open\n");
    assert!(!fs_catalog.has_errors(), "{:?}", fs_catalog.diagnostics);
}

#[test]
fn native_module_validation_rejects_duplicate_host_types() {
    let module = NativeModule::new("myapp.dup_hosts")
        .host_type(cross_module_descriptor(None).expect("first"))
        .host_type(cross_module_descriptor(None).expect("second"));
    let err = module.build().expect_err("duplicate host types must fail");
    assert!(err.contains("duplicate host type"), "{err}");
}
