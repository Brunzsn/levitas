//! End-to-end core bytecode execution tests.

use crate::interpreter::Interpreter;
use levitas_core::host::{HostContext, HostType, NativeModule, NativeResult};
use levitas_core::Arity;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

fn core_run(source: &str) -> Result<Option<String>, (String, String, usize)> {
    let mut interp = Interpreter::new();
    match interp.run_core_source(source) {
        Ok(value) => Ok(value.map(|v| v.repr())),
        Err(err) => Err((err.kind().to_string(), err.msg().to_string(), err.line())),
    }
}

fn legacy_run(source: &str) -> Result<Option<String>, (String, String, usize)> {
    let mut interp = Interpreter::new();
    let stmts = match levitas_syntax::parse_source(source) {
        Ok(stmts) => stmts,
        Err(e) => return Err(("parse".to_string(), e.message, e.line)),
    };
    match interp.run_legacy_repl_for_test(&stmts) {
        Ok(value) => Ok(value.map(|v| v.repr())),
        Err(err) => Err((err.kind().to_string(), err.msg().to_string(), err.line())),
    }
}

fn assert_same(source: &str) {
    let core = core_run(source);
    let legacy = legacy_run(source);
    assert_eq!(core, legacy, "core vs legacy mismatch for source:\n{source}");
}

#[test]
fn core_arithmetic_and_variables_match_legacy() {
    assert_same("x = 2 + 3 * 4\ny = x - 5\ny");
    assert_same("x = 10\nx += 5\nx");
    assert_same("a = 7\nb = 3\na / b");
    assert_same("a = 7\nb = 0\na / b");
    assert_same("s = \"ab\" + \"cd\"\ns");
}

#[test]
fn core_control_flow_and_functions_match_legacy() {
    assert_same(
        "function add(a, b) { return a + b }\nfunction loop(n) {\n total = 0\n while n > 0 {\n  if n == 2 { n -= 1\n continue }\n  total += n\n  n -= 1\n }\n return total\n}\nadd(2, 3) + loop(5)",
    );
    assert_same("function outer(a) {\n inner = (b) => b + a\n return inner\n}\nf = outer(10)\nf(5)");
    assert_same("function fact(n) { if n <= 1 { return 1 } return n * fact(n - 1) }\nfact(5)");
}

#[test]
fn core_collections_and_strings_match_legacy() {
    assert_same("xs = [1, 2, 3]\nxs[1] = 9\nxs");
    assert_same("m = {\"a\": 1, \"b\": 2}\nm[\"a\"] = 5\nm");
    assert_same("s = \"hello\"\ns[1:4]");
    assert_same("name = \"world\"\nf\"hello {name}!\"");
    assert_same("x = 1\ny = \"a\"\nx + y");
}

#[test]
fn core_loops_match_legacy() {
    assert_same("t = 0\nfor x in [1, 2, 3] { t += x }\nt");
    assert_same("t = 0\nfor i in range(1, 6, 2) { t += i }\nt");
    assert_same("t = 0\nfor [i, v] in enumerate([4, 5]) { t += i * 10 + v }\nt");
    assert_same("t = 0\nfor i in range(3) {\n if i == 1 { continue }\n t += i\n}\nt");
}

#[test]
fn core_records_enums_and_match_match_legacy() {
    assert_same(
        "record Point { x, y }\nenum Shape { Circle { r }, Point, Rect { w, h } }\np = Point { x: 1, y: 2 }\np.x + p.y",
    );
    assert_same(
        "enum Shape { Circle { r }, Point, Rect { w, h } }\nfunction describe(v) {\n return match v {\n  Shape.Circle { r } if r > 2 => \"big\"\n  Shape.Circle { r } => r\n  Shape.Point => \"point\"\n  Shape.Rect { w, h } => w + h\n  _ => \"other\"\n }\n}\ndescribe(Shape.Circle { r: 3 })",
    );
    assert_same(
        "enum Color { Red, Blue { x } }\nc = Color.Blue { x: 7 }\nfunction f(v) { return match v { Color.Red => 0\n Color.Blue { x } => x } }\nf(c)",
    );
    assert_same(
        "record Point { x, y }\nfunction f(v) { return match v { 1 => \"one\"\n  \"a\" => \"str\"\n  _ => \"other\" } }\nf(1) + f(\"a\") + f(2)",
    );
    assert_same(
        "enum E { A { x }, B }\nfunction f(v) { return match v { E.A { x } => x } }\nf(E.B)",
    );
}

#[test]
fn core_errors_try_catch_finally_match_legacy() {
    assert_same(
        "function f() {\n try {\n  throw \"boom\"\n } catch e {\n  return \"caught\"\n } finally {\n  print(\"done\")\n }\n}\nf()",
    );
    assert_same(
        "function f() {\n x = 0\n try {\n  x = 1\n  throw \"e\"\n } catch e {\n  x = 2\n } finally {\n  x += 10\n }\n return x\n}\nf()",
    );
    assert_same(
        "function f() {\n try {\n  return 5\n } finally {\n  print(\"fin\")\n }\n}\nf()",
    );
    assert_same(
        "function f(a) { return a[0] }\ntry { f([]) } catch e { e.kind + \":\" + e.message }",
    );
    assert_same("throw \"bad\"");
    assert_same("x = 1 + \"a\"");
}

#[test]
fn core_methods_places_and_arguments_match_legacy() {
    assert_same(
        "function mutate(xs, a = 1) {\n xs[0] = a\n xs.append(a)\n xs[0] = xs[0] + 1\n return xs\n}\nmutate([10, 20], 5)",
    );
    assert_same(
        "function f(a, b = 2) { return a * 10 + b }\nf(3) + f(1, 2) + f(b = 7, a = 4)",
    );
    assert_same(
        "m = {\"a\": [1, 2]}\nm[\"a\"].push(3)\nm[\"a\"]",
    );
    assert_same(
        "record Point { x, y }\np = Point { x: 1, y: 2 }\np.x += 5\np",
    );
    assert_same(
        "xs = [3, 1, 2]\nxs.sort()\nxs",
    );
    assert_same(
        "xs = [\"bb\", \"a\", \"ccc\"]\nxs.sort((x) => x.length())\nxs",
    );
    assert_same("\"abc\".length() + [1,2].length()");
    assert_same("function f(a) { return a }\nf(1, 2)");
    assert_same("function f(a) { return a }\nf(1, unknown = 2)");
    assert_same("function f(a) { return a }\nf()");
}

#[test]
fn core_destructuring_and_patterns_match_legacy() {
    assert_same("[a, b] = [1, 2]\na * 10 + b");
    assert_same("[a] = [1, 2]");
    assert_same("[a, b] = 5");
    assert_same(
        "function sum(xs) { total = 0\n for [i, v] in enumerate(xs) { total += i * v }\n return total }\nsum([2, 3, 4])",
    );
    assert_same(
        "enum E { A { x }, B }\nvs = [E.A { x: 4 }, E.B]\nt = 0\nfor v in vs {\n match v { E.A { x } => { t += x }\n E.B => { t += 100 } }\n}\nt",
    );
}

#[test]
fn core_async_await_matches_legacy() {
    assert_same(
        "async function add1(x) { return x + 1 }\nasync function work() {\n a = await add1(1)\n b = await add1(a)\n return b\n}\nawait work()",
    );
    assert_same(
        "async function fail() { throw \"async boom\" }\nasync function work() {\n try { await fail() } catch e { return \"caught:\" + e.message }\n}\nawait work()",
    );
    assert_same(
        "async function inner() { return 5 }\nasync function outer() {\n x = 1\n y = await inner()\n return x + y\n}\nawait outer()",
    );
    assert_same(
        "async function work() {\n t = 0\n try {\n  for i in range(5) { t += i }\n } finally { t += 100 }\n return t\n}\nawait work()",
    );
}


#[test]
fn core_more_semantics_match_legacy() {
    assert_same("m = {\"a\": 1, \"a\": 2}\nm");
    assert_same("k = float(\"NaN\")\nm = {k: 1}\nm");
    assert_same("m = {\"a\": 1}\n[m, m.get(\"a\")]");
    assert_same("bytes([65, 66]).decode()");
    assert_same("s = \"héllo\"\ns[1] + s[1:3]");
    assert_same("function add(a, b) { return a + b }\nadd(1, 2)");
    assert_same("xs = [1]\nys = xs\nxs.append(2)\n[xs, ys]");
    assert_same("m = {\"a\": [1]}\nn = m\nm[\"a\"].push(2)\n[m, n]");
    assert_same("record P { x, y }\ntry { P { x: 1 } } catch e { e.kind + \":\" + e.message }");
    assert_same("record P { x, y }\ntry { P { x: 1, y: 2, x: 3 } } catch e { e.message }");
    assert_same("record P { x, y }\ntry { P { x: 1, y: 2, z: 3 } } catch e { e.message }");
    assert_same("enum E { A { x }, B }\ntry { E.A { x: 1, y: 2 } } catch e { e.message }");
    assert_same("enum E { A { x }, B }\nns = E\nns.A { x: 4 }");
    assert_same("record P { x, y }\nns = P\nns.P { x: 4, y: 5 }");
    assert_same(
        "log = []\nfunction mk(x) { log.append(x)\n return x }\nfunction f(a = mk(1), b = mk(2)) { return [a, b] }\nr = f()\n[r, log]",
    );
    assert_same(
        "function f(a, b = 2) { return a }\nf(b = 3, a = 1) + f(1) ",
    );
    assert_same(
        "function f() { try { return 1 } finally { return 2 } }\nf()",
    );
    assert_same(
        "function inner() { throw \"deep\" }\nfunction mid() { inner() }\ntry { mid() } catch e { e.message }",
    );
    assert_same(
        "t = 0\nfor i in range(3) { for j in range(3) { if j == 1 { continue }\n if i == 2 { break }\n t += i * 10 + j } }\nt",
    );
    assert_same("m = {\"a\": 1, \"b\": 2}\nt = 0\nfor k in m { t += 1 }\nt");
    assert_same("t = \"\"\nfor ch in \"ab\" { t += ch }\nt");
    assert_same("t = 0\nfor b in bytes([1, 2, 3]) { t += b }\nt");
    assert_same("enum E { A { x } }\nfunction f(v) { return match v { E.A { x } => x\n _ => 0 } }\nf(E.A { x: 9 })");
    assert_same("function f(x) { if x < 0 { return -x } return x }\nf(-4)");
}

#[test]
fn core_try_finally_with_loops_matches_legacy() {
    assert_same(
        "function work() {\n t = 0\n try {\n  for i in [1, 2] { t += i }\n } finally { t += 100 }\n return t\n}\nwork()",
    );
    assert_same(
        "async function work() {\n t = 0\n try {\n  for i in range(5) { t += i }\n } finally { t += 100 }\n return t\n}\nawait work()",
    );
}

#[test]
fn core_async_tasks_match_legacy() {
    assert_same(
        "async function a() { return 1 }\nasync function b() { return 2 }\nasync function work() {\n x = await a()\n y = await b()\n return x + y\n}\nawait work()",
    );
    assert_same(
        "async function yield_loop() {\n t = 0\n for i in range(3) {\n  t += i\n }\n return t\n}\nawait yield_loop()",
    );
    assert_same(
        "async function work() {\n x = 5\n try {\n  y = await (async () => x + 1)()\n  return y\n } finally {\n  print(\"cleanup\")\n }\n}\nawait work()",
    );
}

static DROPBOX_DROPS: AtomicUsize = AtomicUsize::new(0);
/// Drop-counting tests share the process-wide DROPBOX_DROPS counter, so they
/// must not overlap when the test harness runs them in parallel.
static DROP_TEST_LOCK: Mutex<()> = Mutex::new(());

struct DropBox;

impl Drop for DropBox {
    fn drop(&mut self) {
        DROPBOX_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

fn dropbox_display(_b: &DropBox) -> String {
    "<dropbox>".to_string()
}

fn make_dropbox_fn(_ctx: &mut dyn HostContext, _args: &[levitas_core::Value]) -> NativeResult {
    let desc = HostType::<DropBox>::new("dropbox")
        .display(dropbox_display)
        .build()?;
    desc.wrap(DropBox)
}

fn drops_fn(_ctx: &mut dyn HostContext, _args: &[levitas_core::Value]) -> NativeResult {
    Ok(levitas_core::Value::int(
        DROPBOX_DROPS.load(Ordering::SeqCst) as i64,
    ))
}

fn drop_test_module() -> NativeModule {
    NativeModule::new("test.drops")
        .function("make", Arity::Exact(0), make_dropbox_fn)
        .function("drops", Arity::Exact(0), drops_fn)
}

fn drop_test_interp() -> Interpreter {
    let mut interp = Interpreter::new();
    interp
        .register_native_module(drop_test_module())
        .expect("register drop module");
    interp.register_bundled_modules().expect("bundled modules");
    interp
}

#[test]
fn core_drop_and_cleanup_match_legacy() {
    let _guard = DROP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scripts = [
        "from test.drops import make, drops\nfunction f() { v = make(); v = none\n return drops() - base }\nbase = drops()\nf()",
        "from test.drops import make, drops\nfunction f() { x = make()\n throw \"boom\" }\nbase = drops()\ntry { f() } catch e { }\ndrops() - base",
        "from test.drops import make, drops\nfunction f() { x = make()\n return 1 }\nbase = drops()\nh = f()\ndrops() - base",
        "from test.drops import make, drops\nbase = drops()\nxs = [make(), make()]\nbase2 = drops()\nxs = none\ndrops() - base2",
    ];
    for source in scripts {
        let mut core = drop_test_interp();
        let core_out = core
            .run_core_source(source)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        let mut legacy = drop_test_interp();
        let stmts = levitas_syntax::parse_source(source).expect("parse");
        let legacy_out = legacy
            .run_legacy_repl_for_test(&stmts)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        assert_eq!(core_out, legacy_out, "drop mismatch for source:\n{source}");
    }
}

fn bundled_interp() -> Interpreter {
    let mut interp = Interpreter::new();
    interp
        .register_bundled_modules()
        .expect("register bundled modules");
    interp
}

fn assert_same_bundled(source: &str) {
    let mut core = bundled_interp();
    let core_out = core
        .run_core_source(source)
        .map(|v| v.map(|v| v.repr()))
        .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
    let mut legacy = bundled_interp();
    let stmts = levitas_syntax::parse_source(source).expect("parse");
    let legacy_out = legacy
        .run_legacy_repl_for_test(&stmts)
        .map(|v| v.map(|v| v.repr()))
        .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
    assert_eq!(core_out, legacy_out, "core vs legacy mismatch for source:\n{source}");
}

#[test]
fn core_bundled_tasks_cells_and_cancellation_match_legacy() {
    assert_same_bundled(
        "from std.task import spawn, yield_now\nasync function child() { await yield_now()\n return 7 }\nasync function main() {\n t = spawn(child())\n return await t\n}\nawait main()",
    );
    assert_same_bundled(
        "from std.task import cancel, spawn, yield_now\nasync function victim() {\n try { await yield_now() } catch e { return e.kind + \":\" + e.message }\n return \"not-cancelled\"\n}\nasync function main() {\n v = victim()\n spawn(v)\n await yield_now()\n cancel(v)\n return await v\n}\nawait main()",
    );
    assert_same_bundled(
        "from std.task import scope\nasync function child(x) { return x + 1 }\nasync function main() { return await scope(child, 4) }\nawait main()",
    );
    assert_same_bundled(
        "from std.cell import cell\nc = cell(1)\nc.set(c.get() + 2)\nc.get()",
    );
    assert_same_bundled(
        "async function f() {\n i = 0\n try { while i < 3 { i += 1 } } finally { print(\"fin\") }\n return i\n}\nawait f()",
    );
}

#[test]
fn core_imports_match_legacy() {
    let dir = std::env::temp_dir().join(format!(
        "levitas_core_import_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("util.lv"),
        "function inc(x) { return x + 1 }\nbase = 5\n",
    )
    .expect("write module");
    let header = "import util\nfrom util import inc, base";
    let source = "[util.inc(1), inc(2), base]";
    let mut core = Interpreter::new();
    core.set_project_root(dir.clone());
    core.run_core_source(header)
        .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()))
        .expect("core header");
    let core_out = core
        .run_core_source(source)
        .map(|v| v.map(|v| v.repr()))
        .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
    let mut legacy = Interpreter::new();
    legacy.set_project_root(dir.clone());
    let header_stmts = levitas_syntax::parse_source(header).expect("parse");
    legacy
        .run_legacy_repl_for_test(&header_stmts)
        .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()))
        .expect("legacy header");
    let stmts = levitas_syntax::parse_source(source).expect("parse");
    let legacy_out = legacy
        .run_legacy_repl_for_test(&stmts)
        .map(|v| v.map(|v| v.repr()))
        .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(core_out, legacy_out);
    assert_eq!(core_out.ok().flatten().as_deref(), Some("[2, 3, 5]"));
}

#[test]
fn core_owned_pattern_guards_match_legacy() {
    assert_same(
        "enum E { A { x }, B }\nfunction f(v) { return match v { E.A { x } if x > 5 => \"big\"\n E.A { x } => \"small\"\n E.B => \"b\" } }\nf(E.A { x: 1 }) + \"/\" + f(E.A { x: 9 }) + \"/\" + f(E.B)",
    );
    assert_same(
        "enum E { A { x }, B }\nfunction f(v) { return match v { E.A { x } => x\n _ => 0 } }\nf(E.A { x: 7 })",
    );
}

#[test]
fn core_operators_and_errors_match_legacy() {
    assert_same("[-5, not false, not 0, not none, ~0]");
    assert_same("[7 / 2, 7 % 3, 2 ** 10, 1 << 4, -16 >> 2, 6 & 3, 6 | 3, 6 ^ 3]");
    assert_same("7 / 2 + 1.5");
    assert_same("[1 == 1.0, 1 != 2, 1 < 2, 2 <= 2, 3 > 2, 3 >= 4, 1 in [1,2], \"a\" in {\"a\": 1}]");
    assert_same("\"ab\" * 3");
    assert_same("[1, 2] + [3]");
    assert_same("true and 1 or 2");
    assert_same("false or none or \"x\"");
    assert_same("1 + true");
    assert_same("-\"x\"");
    assert_same("2 ** -1");
    assert_same("1 << -1");
    assert_same("1 << 100");
    assert_same("9223372036854775807 + 1");
    assert_same("y = z");
    assert_same("function f() { return 1 }\nfunction g() { return f() }\ng(1)");
    assert_same("record P { x, y }\np = P { x: 1, y: 2 }\ntry { p.nope } catch e { e.kind + \":\" + e.message }");
    assert_same("[1, 2][5]");
    assert_same("[1, 2][\"a\"]");
    assert_same("\"abc\"[1:2:0]");
    assert_same("s = \"ab\"\ntry { s[0] = \"x\" } catch e { e.kind + \":\" + e.message }");
    assert_same("function f(x) { return match x { 1 => \"one\" } }\nf(2)");
    assert_same("function f(v) { x = 1\n function g() { x = 2\n return x }\n return g() }\nf(1)");
}

#[test]
fn core_finally_control_flow_match_legacy() {
    assert_same(
        "function f() {\n out = []\n for i in range(4) {\n  try {\n   if i == 1 { continue }\n   if i == 3 { break }\n   out.append(i)\n  } finally {\n   out.append(100 + i)\n  }\n }\n return out\n}\nf()",
    );
    assert_same(
        "function f() {\n out = []\n try {\n  out.append(1)\n  return out\n } finally {\n  out.append(2)\n }\n}\nf()",
    );
    assert_same(
        "function f() {\n try { throw \"a\" } finally { throw \"b\" }\n}\ntry { f() } catch e { e.message }",
    );
    assert_same(
        "function f() {\n try { return 1 } finally { throw \"x\" }\n}\ntry { f() } catch e { e.message }",
    );
    assert_same(
        "function f() {\n x = 0\n try {\n  try { throw \"inner\" } finally { x += 1 }\n } catch e { x += 10 }\n return x\n}\nf()",
    );
}

#[test]
fn core_repl_persistence_matches_legacy() {
    let mut core = Interpreter::new();
    let mut legacy = Interpreter::new();
    let chunks = ["x = 2", "function f(y) { return x + y }", "f(5)", "x = 10\nf(1)"];
    for chunk in chunks {
        let core_out = core
            .run_core_source(chunk)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        let stmts = levitas_syntax::parse_source(chunk).expect("parse");
        let legacy_out = legacy
            .run_legacy_repl_for_test(&stmts)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        assert_eq!(core_out, legacy_out, "chunk: {chunk}");
    }
}

#[test]
fn core_drop_through_calls_methods_and_patterns_matches_legacy() {
    let _guard = DROP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scripts = [
        "from test.drops import make, drops\nfunction f(x) { return 1 }\nbase = drops()\nf(make())\ndrops() - base",
        "from test.drops import make, drops\nfunction f(x) { return 2 }\nbase = drops()\nv = f(make())\ndrops() - base",
        "from test.drops import make, drops\nfunction f() { return make() }\nbase = drops()\nv = f()\nmid = drops() - base\nv = none\n[mid, drops() - base]",
        "from test.drops import make, drops\nfunction f(x) { return x }\nbase = drops()\nv = f(make())\ndrops() - base",
        "from test.drops import make, drops\nbase = drops()\nxs = [make()]\nxs2 = [make()]\ntry { throw \"x\" } catch e { }\nxs = none\nxs2 = none\ndrops() - base",
        "from test.drops import make, drops\nbase = drops()\nxs = [make()]\nys = xs\nxs = none\ndrops() - base",
        "from test.drops import make, drops\nbase = drops()\napply = (x) => 0\napply(make())\ndrops() - base",
        "from test.drops import make, drops\nbase = drops()\nxs = [make()]\nfor x in xs { }\nxs = none\ndrops() - base",
        "from test.drops import make, drops\nbase = drops()\nfor x in [make()] { }\ndrops() - base",
    ];
    for source in scripts {
        let mut core = drop_test_interp();
        let core_out = core
            .run_core_source(source)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        let mut legacy = drop_test_interp();
        let stmts = levitas_syntax::parse_source(source).expect("parse");
        let legacy_out = legacy
            .run_legacy_repl_for_test(&stmts)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        assert_eq!(core_out, legacy_out, "drop mismatch for source:\n{source}");
    }
}

#[test]
fn core_cancel_in_loop_and_finally_matches_legacy() {
    assert_same_bundled(
        "from std.task import cancel, spawn, yield_now\nasync function victim() {\n i = 0\n try { while i < 1000 { i += 1 } } catch e { return [e.kind, i] }\n return [\"done\", i]\n}\nasync function main() {\n v = victim()\n spawn(v)\n await yield_now()\n cancel(v)\n return await v\n}\nawait main()",
    );
    assert_same_bundled(
        "from std.task import cancel, spawn, yield_now\nasync function victim() {\n log = []\n try {\n  await yield_now()\n } finally {\n  log.append(\"fin\")\n }\n return log\n}\nasync function main() {\n v = victim()\n spawn(v)\n await yield_now()\n cancel(v)\n try { await v } catch e { return [e.kind, e.message] }\n}\nawait main()",
    );
}


#[test]
fn core_empty_ranges_and_top_level_flow_catchability_match_legacy() {
    assert_same("i=9\nr=[]\nfor i in range(3,1) { r.append(i) }\n[r,i]");
    assert_same("i=9\nr=[]\nfor i in [] { r.append(i) }\n[r,i]");
    assert_same("i=9\nr=[]\nfor i in range(0,5,0) { r.append(i) }\n[r,i]");
    assert_same("from std.task import yield_now\nasync function f() { await yield_now()\n }\nawait f()");
    assert_same("try { return 5 } catch e { print(\"caught\") }");
    assert_same("try { break } catch e { print(\"caught\") }");
    assert_same("try { continue } catch e { print(\"caught\") }");
    assert_same("function f(){ try { break } catch e { return \"caught\" } }\ntry { f() } catch e { e.message }");
    assert_same("function f(){ try { break } finally { print(\"fin\") } }\ntry { f() } catch e { e.message }");
    assert_same("try { return 1 } finally { print(\"fin\") }");
    assert_same("try { throw \"boom\" } catch e { e.kind + \":\" + e.message }");
    assert_same("try { throw 5 } catch e { e.kind + \":\" + e.message }");
    assert_same("try { return 1/0 } catch e { e.kind }");
}

#[test]
fn core_top_level_flow_errors_match_legacy() {
    assert_same("return 5");
    assert_same("return");
    assert_same("break");
    assert_same("continue");
}

#[test]
fn core_dynamic_ranges_and_enumerate_errors_match_legacy() {
    assert_same(
        "function f(n) { t = 0\n for i in range(n) { t += i }\n return t }\nf(5)",
    );
    assert_same(
        "function f(n, m, s) { t = 0\n for i in range(n, m, s) { t += i }\n return t }\nf(2, 9, 2)",
    );
    assert_same(
        "function f(n) { t = 0\n for i in range(n) { t += i }\n return t }\nf(\"x\")",
    );
    assert_same(
        "function f(n, m, s) { t = 0\n for i in range(n, m, s) { t += i }\n return t }\nf(0, 5, 0)",
    );
    assert_same(
        "function f(xs) { t = 0\n for [i, v] in enumerate(xs) { t += i + v }\n return t }\nf(5)",
    );
    assert_same(
        "function f(xs) { t = 0\n for [i, v] in enumerate(xs) { t += i + v }\n return t }\nf([3, 4])",
    );
    assert_same(
        "enum E { A { x }, B }\nfunction f() { return E.Nope { x: 1 } }\nf()",
    );
    assert_same(
        "enum E { A { x }, B }\nfunction f(v) { return match v { x => x } }\nf(E.A { x: 3 })",
    );
}

struct HostCounter {
    value: std::cell::RefCell<i64>,
}

fn host_counter_display(c: &HostCounter) -> String {
    format!("<counter {}>", c.value.borrow())
}

fn host_counter_get(_ctx: &mut dyn HostContext, c: &HostCounter, _args: &[levitas_core::Value]) -> NativeResult {
    Ok(levitas_core::Value::int(*c.value.borrow()))
}

fn host_counter_inc(_ctx: &mut dyn HostContext, c: &HostCounter, _args: &[levitas_core::Value]) -> NativeResult {
    let mut v = c.value.borrow_mut();
    *v += 1;
    Ok(levitas_core::Value::int(*v))
}

fn host_counter_add(_ctx: &mut dyn HostContext, c: &HostCounter, args: &[levitas_core::Value]) -> NativeResult {
    let n = args[0].as_i64()?;
    let mut v = c.value.borrow_mut();
    *v += n;
    Ok(levitas_core::Value::int(*v))
}

fn host_counter_value(_ctx: &mut dyn HostContext, c: &HostCounter) -> NativeResult {
    Ok(levitas_core::Value::int(*c.value.borrow()))
}

fn make_host_counter(_ctx: &mut dyn HostContext, args: &[levitas_core::Value]) -> NativeResult {
    let n = args.first().and_then(|v| v.as_i64().ok()).unwrap_or(0);
    let desc = HostType::<HostCounter>::new("counter")
        .display(host_counter_display)
        .read_only_method("get", Arity::Exact(0), host_counter_get)
        .mutating_method("inc", Arity::Exact(0), host_counter_inc)
        .mutating_method("add", Arity::Exact(1), host_counter_add)
        .property("value", host_counter_value)
        .build()?;
    desc.wrap(HostCounter {
        value: std::cell::RefCell::new(n),
    })
}

struct HostSeq {
    items: Vec<levitas_core::Value>,
    pos: std::cell::Cell<usize>,
}

fn host_seq_step(s: &HostSeq) -> Result<Option<levitas_core::Value>, levitas_core::host::HostError> {
    let i = s.pos.get();
    if i >= s.items.len() {
        Ok(None)
    } else {
        s.pos.set(i + 1);
        Ok(Some(s.items[i].clone()))
    }
}

fn make_host_seq(_ctx: &mut dyn HostContext, args: &[levitas_core::Value]) -> NativeResult {
    let levitas_core::Value::List(items) = &args[0] else {
        return Err(levitas_core::host::HostError::type_error("expected list"));
    };
    let desc = HostType::<HostSeq>::new("seq").iterator(host_seq_step).build()?;
    desc.wrap(HostSeq {
        items: (**items).clone(),
        pos: std::cell::Cell::new(0),
    })
}

fn host_test_module() -> NativeModule {
    NativeModule::new("test.host")
        .function("make_counter", Arity::Exact(1), make_host_counter)
        .function("make_seq", Arity::Exact(1), make_host_seq)
}

fn host_interp() -> Interpreter {
    let mut interp = Interpreter::new();
    interp
        .register_native_module(host_test_module())
        .expect("register host module");
    interp
}

#[test]
fn core_host_objects_iterators_match_legacy() {
    let scripts = [
        "from test.host import make_counter\nc = make_counter(1)\nc.inc()\nc.add(4)\n[c.value, c.get()]",
        "from test.host import make_counter\nc = make_counter(0)\ntry { c.missing() } catch e { e.kind + \":\" + e.message }",
        "from test.host import make_counter\nc = make_counter(0)\ntry { c.missing } catch e { e.kind + \":\" + e.message }",
        "from test.host import make_seq\nt = 0\nfor x in make_seq([3, 4, 5]) { t += x }\nt",
        "from test.host import make_seq, make_counter\nc = make_counter(1)\nfor x in make_seq([1, 2, 3]) { c.add(x) }\nc.value",
    ];
    for source in scripts {
        let mut core = host_interp();
        let core_out = core
            .run_core_source(source)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        let mut legacy = host_interp();
        let stmts = levitas_syntax::parse_source(source).expect("parse");
        let legacy_out = legacy
            .run_legacy_repl_for_test(&stmts)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        assert_eq!(core_out, legacy_out, "host mismatch for source:\n{source}");
    }
}

#[test]
fn core_script_entry_and_global_stores_match_legacy() {
    // Script entry (`run` semantics) uses flow_line_zero for top-level flow.
    let source = "return 5";
    let stmts = levitas_syntax::parse_source(source).expect("parse");
    let mut core = Interpreter::new();
    let core_err = core.run_core(&stmts).expect_err("core flow error");
    let mut legacy = Interpreter::new();
    let legacy_err = legacy.run_legacy_stmts_for_test(&stmts).expect_err("legacy flow error");
    assert_eq!(
        (core_err.kind(), core_err.msg(), core_err.line()),
        (legacy_err.kind(), legacy_err.msg(), legacy_err.line())
    );

    assert_same(
        "g = 1\nfunction f(p) { g = p\n return [g, p] }\nr = f(5)\n[r, g]",
    );
    assert_same(
        "function make(n) { return (x) => x + n }\nfunction chain() { return (x) => (y) => x + y }\na = make(3)\nb = chain()(4)\na(2) + b(5)",
    );
}

#[test]
fn core_scoped_cycle_collection_matches_legacy() {
    let _guard = DROP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scripts = [
        "from std.cell import cell\nfrom test.drops import make, drops\nbase = drops()\nfunction cyc() { c = cell(none)\n c.set([c, make()]) }\ncyc()\ndrops() - base",
        "from std.cell import cell\nfrom test.drops import make, drops\nbase = drops()\nc = cell(none)\nc.set([c, make()])\nc = none\ndrops() - base",
    ];
    for source in scripts {
        let mut core = drop_test_interp();
        let core_out = core
            .run_core_source(source)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        let mut legacy = drop_test_interp();
        let stmts = levitas_syntax::parse_source(source).expect("parse");
        let legacy_out = legacy
            .run_legacy_repl_for_test(&stmts)
            .map(|v| v.map(|v| v.repr()))
            .map_err(|e| (e.kind().to_string(), e.msg().to_string(), e.line()));
        assert_eq!(core_out, legacy_out, "cycle drop mismatch for source:\n{source}");
    }
}
