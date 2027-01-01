#![forbid(unsafe_code)]

use levitas_types::{check_file, check_files, check_source, CheckOptions, CheckResult, ModuleKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempProject {
    dir: PathBuf,
}

impl TempProject {
    fn new(name: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "levitas-types-test-{}-{}-{}",
            std::process::id(),
            name,
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        TempProject { dir }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, content).expect("write file");
        path
    }

    fn root(&self) -> PathBuf {
        self.dir.clone()
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn check_ok(source: &str) -> CheckResult {
    let result = check_source(source, &CheckOptions::default());
    assert!(
        !result.has_errors(),
        "expected clean check, got diagnostics:\n{}",
        result
            .diagnostics
            .iter()
            .map(|d| d.render_with_notes())
            .collect::<Vec<_>>()
            .join("\n")
    );
    result
}

fn check_err(source: &str) -> CheckResult {
    let result = check_source(source, &CheckOptions::default());
    assert!(
        result.has_errors(),
        "expected compile error, but check passed: {:?}",
        result.diagnostics
    );
    result
}

fn assert_error_contains(result: &CheckResult, needle: &str) {
    let all = result
        .diagnostics
        .iter()
        .map(|d| format!("{} {}", d.message, d.notes.join(" ")))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        result.has_errors() && all.to_lowercase().contains(&needle.to_lowercase()),
        "expected diagnostic containing {:?}, got:\n{}",
        needle,
        result
            .diagnostics
            .iter()
            .map(|d| d.render_with_notes())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

fn err_contains(source: &str, needle: &str) -> CheckResult {
    let result = check_err(source);
    assert_error_contains(&result, needle);
    result
}

fn project_check_ok(project: &TempProject, entry: &Path) -> CheckResult {
    let options = CheckOptions::new().root(project.root());
    let result = check_file(entry, &options);
    assert!(
        !result.has_errors(),
        "expected clean project check, got:\n{}",
        result
            .diagnostics
            .iter()
            .map(|d| d.render_with_notes())
            .collect::<Vec<_>>()
            .join("\n")
    );
    result
}

fn project_check_err(project: &TempProject, entry: &Path) -> CheckResult {
    let options = CheckOptions::new().root(project.root());
    let result = check_file(entry, &options);
    assert!(result.has_errors(), "expected project compile error");
    result
}

// ---------------------------------------------------------------------------
// Annotations and contracts
// ---------------------------------------------------------------------------

#[test]
fn annotated_program_passes_and_records_interface() {
    let result = check_ok(
        r#"
record Point { x: int, y: int }
enum Color { Red, Blue }
function add(a: int, b: int = 2) -> int { return a + b }
value: int = 3
function main() -> none {
    p: Point = Point { x: 1, y: 2 }
    c: Color = Color.Red
    print(add(1), p.x, c, value)
}
"#,
    );
    let entry = result.entry_interfaces()[0];
    assert!(entry.exports.contains_key("add"));
    assert!(entry.exports.contains_key("value"));
    assert!(entry.types.contains_key("Point"));
    assert!(entry.types.contains_key("Color"));
}

#[test]
fn exported_contracts_require_annotations() {
    err_contains("function f(x) -> int { return 1 }", "exported function");
    err_contains("function f(x: int) { return 1 }", "return type annotation");
    err_contains("x = 1\n", "explicit type annotation");
    err_contains("record P { x: int, y }\n", "explicit type annotation");
    err_contains("enum E { A { v } }\n", "explicit type annotation");
    check_ok("_private = 1\n_x: int = 2\n");
    check_ok("function _private(x) -> int { return x + 1 }\n");
}

#[test]
fn top_level_pattern_bindings_infer_and_export() {
    let project = TempProject::new("top_infer");
    project.write("levitas.toml", "");
    let lib = project.write(
        "lib.lv",
        r#"
[a, b] = [1, 2]
for k in ({"x": 1}) { }
match 3 {
    3 => print("three")
    n: int => print(n)
}
record Box { value: string }
"#,
    );
    project.write(
        "main.lv",
        r#"
from lib import a, b, k, n, Box
function main() -> none {
    v: int = n
    print(a, b, k, v)
}
"#,
    );
    let result = project_check_ok(&project, &lib);
    let lib_module = result.modules.iter().find(|m| m.dotted == "lib").unwrap();
    assert!(lib_module.interface.exports.contains_key("a"));
    assert!(lib_module.interface.exports.contains_key("k"));
    assert!(lib_module.interface.exports.contains_key("n"));
}

// ---------------------------------------------------------------------------
// Static numeric/boolean operators
// ---------------------------------------------------------------------------

#[test]
fn split_number_operators_type_cleanly() {
    check_ok(
        r#"
function f() -> none {
    a: int = 1
    b: int = 2
    c: float = 1.0
    d: float = 2.0
    i: int = a + b - a * b % b
    bits: int = -a + ~b + (a & b) + (a | b) + (a ^ b) + (a << 1) + (b >> 1)
    f1: float = c + d - c * d % d
    f2: float = a / b
    f3: float = c / d
    f4: float = a ** b
    f5: float = c ** d
    print(i, bits, f1, f2, f3, f4, f5)
}
"#,
    );
}

#[test]
fn split_number_operators_reject_mixing_and_wrong_operands() {
    err_contains("function f() -> none { x = 1 + 1.0\n print(x) }", "cannot mix int and float");
    err_contains("function f() -> none { x = 1 - 1.0\n print(x) }", "cannot mix int and float");
    err_contains("function f() -> none { x = 1 % 1.0\n print(x) }", "cannot mix int and float");
    err_contains("function f() -> none { x = 1 / 1.0\n print(x) }", "cannot mix int and float");
    err_contains("function f() -> none { x = 1 ** 1.0\n print(x) }", "cannot mix int and float");
    err_contains("function f() -> none { x = 1 < 1.0\n print(x) }", "cannot mix int and float");
    err_contains("function f() -> none { x = 1 == 1.0\n print(x) }", "type mismatch");
    err_contains("function f() -> none { x = 1 & 1.0\n print(x) }", "cannot be applied");
    err_contains("function f() -> none { x = ~1.0\n print(x) }", "type mismatch");
    err_contains("function f() -> none { x = -\"a\"\n print(x) }", "cannot be applied");
    err_contains("function f() -> none { x: int = 1 / 2\n print(x) }", "type mismatch");
}

#[test]
fn boolean_operators_require_bool_conditions() {
    err_contains("function f() -> none { if 1 { } }", "must be bool");
    err_contains("function f() -> none { while \"x\" { break } }", "must be bool");
    err_contains("function f() -> none { x = 1 and true\n print(x) }", "expected bool");
    err_contains("function f() -> none { x = true or 2\n print(x) }", "expected bool");
    err_contains("function f() -> none { x = not 1\n print(x) }", "expected bool");
    err_contains("function f() -> none { x = if 1 { true } else { false }\n print(x) }", "must be bool");
    err_contains("enum E { A }\nfunction f(e: E) -> int { return match e { E.A if 1 => 0 } }", "must be bool");
}

// ---------------------------------------------------------------------------
// Containers, operators, indexing, slicing, membership
// ---------------------------------------------------------------------------

#[test]
fn container_operators_and_indexing_pass() {
    check_ok(
        r#"
function main() -> none {
    xs: list<int> = [1, 2, 3]
    ys = xs + [4]
    zs = [0] * 3
    rev = 3 * xs
    ss = "ab" + "cd"
    s2 = "x" * 3
    s3 = 3 * "x"
    bs = b"a" + b"b"
    b2 = b"a" * 2
    l2: list<int> = xs[1:3]
    l3: list<int> = xs[::-1]
    s4: string = ss[0:2]
    b3: bytes = bs[1:]
    first: int = l2[0]
    ch: string = s4[0]
    byte: int = b3[0]
    m: map<string, int> = {"a": 1}
    mv: int = m["a"]
    has_a: bool = "a" in m
    has_x: bool = 1 in xs
    sub: bool = "a" in ss
    b_has: bool = 97 in bs
    b_sub: bool = b"a" in bs
    print(ys, zs, rev, ss, s2, s3, bs, b2, l3, first, ch, byte, mv, has_a, has_x, sub, b_has, b_sub)
}
"#,
    );
}

#[test]
fn container_misuse_is_rejected() {
    err_contains("function f() -> none { xs: list<int> = [1]\n s = \"a\" in xs\n }", "expected int");
    err_contains("function f() -> none { xs: list<int> = [1]\n s = xs[\"a\"]\n }", "expected int");
    err_contains("function f() -> none { s = \"abc\"[0.0]\n }", "expected int");
    err_contains("function f() -> none { s = [1][0:1:1.0]\n }", "expected int");
    err_contains("function f() -> none { s = 1 in 2\n }", "right operand");
    err_contains("function f() -> none { s = \"a\" in b\"ab\"\n }", "expected");
    err_contains("function f() -> none { xs: list<int> = [1]\n s = xs * \"a\"\n }", "cannot be applied");
    err_contains("function f() -> none { xs: list<int> = [1]\n ys: list<string> = [\"a\"]\n z = xs + ys\n }", "type mismatch");
    err_contains("function f() -> none { x = 1[0]\n }", "cannot index");
    err_contains("function f() -> none { x = 1[0:1]\n }", "cannot slice");
}

#[test]
fn empty_collection_inference_uses_context_or_later_uses() {
    check_ok(
        r#"
function f() -> int {
    xs = []
    xs.append(1)
    ys: list<string> = []
    m = {}
    m["a"] = 2
    n: map<string, int> = {}
    return xs[0] + m["a"]
}
"#,
    );
    let r = check_err("function f() -> none { xs = []\n m = {}\n }");
    assert_error_contains(&r, "cannot infer");
    err_contains("function f() -> none { g = (x) => x\n }", "cannot infer");
}

// ---------------------------------------------------------------------------
// Functions, defaults, keyword args, lambdas, function types, recursion
// ---------------------------------------------------------------------------

#[test]
fn defaults_and_keyword_calls_typecheck() {
    check_ok(
        r#"
function f(a: int, b: int = a + 1, c: int = 3) -> int {
    return a + b + c
}
function main() -> none {
    print(f(1), f(1, 5), f(1, c=9), f(c=9, a=1), f(a=1, c=9))
}
"#,
    );
    err_contains("function f(a: int, b: int = 2) -> int { return a + b }\nfunction main() -> none { print(f()) }", "missing required");
    err_contains("function f(a: int, b: int = 2) -> int { return a + b }\nfunction main() -> none { print(f(1,2,3)) }", "expects at most");
    err_contains("function f(a: int, b: int = 2) -> int { return a + b }\nfunction main() -> none { print(f(1, c=2)) }", "unexpected keyword");
    err_contains("function f(a: int, b: int = 2) -> int { return a + b }\nfunction main() -> none { print(f(1, a=2)) }", "multiple values");
    err_contains("function f(a: int) -> int { return a }\nfunction main() -> none { print(f(\"x\")) }", "expected int");
    err_contains("function f(a: int, b: int = 2) -> int { return a + b }\nfunction main() -> none { print(f(1, a=2, a=3)) }", "duplicate keyword");
}

#[test]
fn defaults_are_typed_and_cannot_read_uninitialized_locals_or_later_params() {
    err_contains("function f(a: int = b, b: int = 2) -> int { return a }", "used before assignment");
    err_contains("function f(a: int = x) -> int { x = 1\n return a + x }", "used before assignment");
    err_contains("function f(a: int = \"x\") -> int { return a }", "expected int");
    check_ok("function f(a: int, b: int = a + 1) -> int { return a + b }\nfunction main() -> none { print(f(1)) }");
}

#[test]
fn lambdas_infer_from_expected_context_and_preserve_parameter_contracts() {
    check_ok(
        r#"
function use(f: (x: int, y: int) -> int) -> int {
    return f(1, 2) + f(x=3, y=4)
}
function optional_type(f: (x: int, y: int = ...) -> int) -> int {
    return f(1) + f(1, y=2)
}
function main() -> none {
    f: (x: int, y: int) -> int = (x: int, y: int) => x + y
    print(use((x, y) => x + y))
    print(optional_type((x: int, y: int = 3) => x + y))
    add = (x: int, y: int = 1) => x + y
    print(add(1), add(1, y=2), add(x=2))
}
"#,
    );
    err_contains("function main() -> none { f: (x: int) -> int = (y: int) => \"no\"\n print(f(1)) }", "type mismatch");
    err_contains(
        "function use(f: (x: int) -> int) -> none { print(f(1)) }\nfunction main() -> none { use((x: int) => \"no\") }",
        "type mismatch",
    );
    err_contains(
        "function main() -> none { f: (x: int, y: int = ...) -> int = (x: int) => x\n print(f(1)) }",
        "type mismatch",
    );
}

#[test]
fn calling_non_callables_and_recursive_signatures() {
    err_contains("function f() -> none { x = 1\n x() }", "cannot call");
    err_contains("function _f(x) { return _f(x) }", "recursive function");
    err_contains("function _g(x) { return _h(x) }\nfunction _h(x) { return _g(x) }", "recursive function");
    check_ok("function _f(x: int) -> int { return _f(x) }\nfunction _g(x: int) -> int { return _h(x) }\nfunction _h(x: int) -> int { return _g(x) }");
    check_ok(
        r#"
function outer() -> int {
    function fact(n: int) -> int {
        if n <= 1 { return 1 }
        return n * fact(n - 1)
    }
    return fact(5)
}
function main() -> none { print(outer()) }
"#,
    );
}

// ---------------------------------------------------------------------------
// Generics and constraints
// ---------------------------------------------------------------------------

#[test]
fn generic_functions_records_and_enums_instantiate() {
    check_ok(
        r#"
record Box<T: Eq> { value: T }
enum Maybe<T> {
    Nothing,
    Just { value: T },
}
function id<T>(x: T) -> T { return x }
function first<A, B>(p: Pair<A, B>) -> A { return p.first }
function main() -> none {
    b: Box<int> = Box { value: 1 }
    y: int = id(2)
    p = Pair { first: "a", second: 1 }
    s: string = first(p)
    m: Maybe<int> = Maybe.Just { value: 3 }
    print(b.value, y, s)
    n = match m {
        Maybe.Nothing => 0
        Maybe.Just { value } => value
    }
    print(n)
}
"#,
    );
    check_ok("record Box<T: Eq> { value: T }\nfunction f() -> Box<list<int>> { return Box { value: [1] } }");
    err_contains("record Box<T> { value: T }\nfunction f() -> none { b: Box = Box { value: 1 }\n }", "expects 1 type argument");
    err_contains("record Box<T> { value: T }\nfunction f() -> none { b: Box<int, string> = Box { value: 1 }\n }", "expects 1 type argument");
    err_contains("function f<T: Bogus>(x: T) -> T { return x }", "unknown generic constraint");
    check_ok("function f<T: Eq>(x: T) -> T { return x }\nfunction main() -> none { print(f(1)) }");
}

#[test]
fn generic_constraints_are_checked_and_propagated() {
    check_ok(
        r#"
record R { x: int }
function eq<T: Eq>(a: T, b: T) -> bool { return a == b }
function ord<T: Ord>(a: T, b: T) -> bool { return a < b }
function key<T: Key>(v: T) -> map<T, int> {
    m: map<T, int> = {}
    return m
}
function main() -> none {
    print(eq(1, 2), eq(1.0, 2.0), ord("a", "b"), ord(1.0, 2.0))
    n = key("a")
    r = R { x: 1 }
    print(eq(r, R { x: 2 }))
    print(eq([1], [2]))
    print(eq(Pair { first: 1, second: "a" }, Pair { first: 1, second: "a" }))
    print(min(1, 2), max("a", "b"))
}
"#,
    );
    err_contains(
        "record R { f: (x: int) -> int }\nfunction key<T: Key>(x: T) -> none { }\nfunction main() -> none { key(R { f: (x: int) => x }) }",
        "does not satisfy Key",
    );
    err_contains("function bad<T>(x: T) -> bool { return x == x }", "does not satisfy Eq");
    err_contains("function bad<T>(x: T, y: T) -> bool { return x < y }", "does not satisfy Ord");
    err_contains("function main() -> none { print(min(true, false)) }", "does not satisfy Ord");
    err_contains("function main() -> none { m: map<(x: int) -> int, int> = {}\n }", "does not satisfy Key");
    err_contains("function main() -> none { print(min(1, 2.0)) }", "type mismatch");
    err_contains("function main() -> none { print(1 == 1.0) }", "type mismatch");
    err_contains("function main() -> none { xs: list<int> = [1]\n print(xs.remove(\"a\")) }", "expected int");
    check_ok("function main() -> none { xs: list<string> = [\"a\"]\n xs.sort()\n }");
}

#[test]
fn constraint_checks_distinguish_generic_instantiations() {
    // Issue #229: Q<int> and Q<(x: int) -> int> are distinct instantiations of
    // the same nominal record. Checking the good field first must not mark the
    // nominal id as satisfied for every argument list.
    err_contains(
        r#"
record Q<T> { v: T }
record R { good: Q<int>, bad: Q<(x: int) -> int> }
function main() -> none {
    m: map<R, int> = {}
}
"#,
        "does not satisfy Key",
    );
    // Reversing declaration order rejects the bad field directly as a control.
    err_contains(
        "record Q<T> { v: T }\nrecord R { bad: Q<(x: int) -> int>, good: Q<int> }\nfunction main() -> none { m: map<R, int> = {} }",
        "does not satisfy Key",
    );
    // Good-only control must still be accepted.
    check_ok(
        "record Q<T> { v: T }\nrecord R { good: Q<int> }\nfunction main() -> none { m: map<R, int> = {} }",
    );
    // Enum variant payloads share the same visited-key issue.
    err_contains(
        "record Q<T> { v: T }\nenum E { Ok { good: Q<int>, bad: Q<(x: int) -> int> }, Empty }\nfunction main() -> none { m: map<E, int> = {} }",
        "does not satisfy Key",
    );
    check_ok(
        "record Q<T> { v: T }\nenum E { Ok { good: Q<int> }, Empty }\nfunction main() -> none { m: map<E, int> = {} }",
    );
    // Eq uses the same structural walk: Q<int> satisfies Eq but Q<U> with an
    // unconstrained generic parameter does not.
    err_contains(
        r#"
record Q<T> { v: T }
record R<U> { good: Q<int>, bad: Q<U> }
function f<U>(a: R<U>, b: R<U>) -> bool {
    return a == b
}
"#,
        "does not satisfy Eq",
    );
    check_ok(
        r#"
record Q<T> { v: T }
record R<U> { good: Q<int> }
function f<U>(a: R<U>, b: R<U>) -> bool {
    return a == b
}
"#,
    );
}

#[test]
fn recursive_generic_constraint_checks_terminate_and_respect_arguments() {
    // Regular recursive generic nominal types still terminate.
    check_ok(
        r#"
enum Tree<T> {
    Leaf { value: T },
    Node { left: Tree<T>, right: Tree<T> },
}
function main() -> none {
    m: map<Tree<int>, int> = {}
}
"#,
    );
    err_contains(
        r#"
enum Tree<T> {
    Leaf { value: T },
    Node { left: Tree<T>, right: Tree<T> },
}
function main() -> none {
    m: map<Tree<(x: int) -> int>, int> = {}
}
"#,
        "does not satisfy Key",
    );
    check_ok(
        r#"
record Node<T> { value: T, next: Node<T>? }
function main() -> none {
    m: map<Node<int>, int> = {}
}
"#,
    );
    err_contains(
        r#"
record Node<T> { value: T, next: Node<T>? }
function main() -> none {
    m: map<Node<(x: int) -> int>, int> = {}
}
"#,
        "does not satisfy Key",
    );
    // Non-regular recursive instantiation growth must also terminate: the
    // constraint-relevant identity of the instantiation repeats even though
    // the syntactic argument type grows.
    check_ok(
        r#"
record Grow<T> { next: Grow<list<T>> }
function main() -> none {
    m: map<Grow<int>, int> = {}
}
"#,
    );
    err_contains(
        r#"
record Grow<T> { next: Grow<list<T>>, value: T }
function main() -> none {
    m: map<Grow<(x: int) -> int>, int> = {}
}
"#,
        "does not satisfy Key",
    );
    // Open solver-variable arguments (empty list element type) must also
    // collapse growing recursive instantiation to a finite key while still
    // preserving variable side effects and unresolved-variable diagnostics.
    err_contains(
        r#"
record Grow<T> { value: T, next: Grow<list<T>>? }
function main() -> none {
    g = Grow { value: [], next: none }
    m = {g: 1}
    print(m)
}
"#,
        "cannot infer",
    );
}

// ---------------------------------------------------------------------------
// Optionals, narrowing, type tests, any
// ---------------------------------------------------------------------------

#[test]
fn optional_widening_and_narrowing_flow() {
    check_ok(
        r#"
function f(x: int?) -> int {
    if x == none { return 0 }
    return x + 1
}
function g(x: string?) -> int {
    if x != none and x.length() > 0 {
        return x.length()
    }
    return 0
}
function h(x: int?) -> int {
    if x is int { return x + 1 }
    return 0
}
function opt() -> int? { return none }
function wid() -> int? { return 1 }
function main() -> none {
    a: int? = none
    b: int? = 2
    print(f(none), f(b), g("ab"), h(b), opt(), wid())
}
"#,
    );
    err_contains("function f(x: int?) -> int { return x + 1 }", "cannot be applied");
    err_contains("function f(x: int?) -> none { y: int = x\n }", "type mismatch");
    err_contains("function f() -> none { x: int = 1\n if x is string { print(x) }\n }", "impossible type test");
    err_contains("function f() -> none { x: int? = 1\n if x is string { print(x) }\n }", "impossible type test");
    err_contains("function f() -> none { x: string = \"a\"\n if x is list<int> { } }", "impossible type test");
    err_contains("function f(x: int?) -> none { if x == none { } else { x = none\n print(x + 1) } }", "cannot be applied");
}

#[test]
fn type_test_and_optional_narrowing_across_if_else_short_circuit() {
    check_ok(
        r#"
function f(x: int?) -> string {
    if x is none {
        return "none"
    } else {
        return string(x + 1)
    }
}
function g(x: int?) -> int {
    if x == none or x > 10 {
        return 0
    }
    return x
}
function main() -> none { print(f(none), f(1), g(none), g(5)) }
"#,
    );
}

#[test]
fn any_is_boundary_only_and_requires_narrowing() {
    check_ok(
        r#"
from std.json import parse, stringify
function ok() -> none {
    raw = parse("{}")
    print(stringify(raw))
    if raw is map<string, any> {
        v = raw["x"]
        if v is int { print(v + 1) }
        if v is list<any> {
            w = v[0]
            if w is string { print(w.upper()) }
        }
    }
    match raw {
        lv: list<any> => print(lv.length())
        mv: map<string, any> => print(mv.length())
        _ => print("other")
    }
}
"#,
    );
    err_contains("from std.json import parse\nfunction f() -> none { raw = parse(\"1\")\n x: int = raw\n }", "narrow it");
    err_contains("from std.json import parse\nfunction f() -> none { raw = parse(\"1\")\n print(raw + 1)\n }", "narrow it");
    err_contains("from std.json import parse\nfunction f() -> none { raw = parse(\"1\")\n raw.foo()\n }", "narrow it");
    err_contains("from std.json import parse\nfunction f() -> none { raw = parse(\"1\")\n raw[0]\n }", "narrow it");
    err_contains("function f() -> none { x: any = 1\n }", "cannot use 'any'");
    err_contains("function f() -> none { xs: list<any> = []\n }", "cannot use 'any'");
    err_contains("from std.json import parse\nfunction f() -> none { raw = parse(\"1\")\n print(raw) }", "narrow it");
    check_ok("from std.json import stringify\nfunction f() -> none { x = 1\n y = stringify(x)\n }");
}

// ---------------------------------------------------------------------------
// Matching and exhaustiveness
// ---------------------------------------------------------------------------

#[test]
fn match_exhaustiveness_and_pattern_typing() {
    check_ok(
        r#"
enum E { A, B { x: int }, C { y: string } }
record R { x: int, y: string }
function f(e: E) -> int {
    return match e {
        E.A => 0
        E.B { x } if x > 0 => x
        E.B { x: 0 } => 1
        E.B => 2
        E.C { y } => y.length()
    }
}
function opt(x: int?) -> int {
    return match x {
        none => 0
        v => v + 1
    }
}
function block_arm(x: bool) -> int? {
    return match x {
        true => 1
        false => { print("no") }
    }
}
function single(e: E) -> int {
    return match e { E.A => 1
 _ => 0 }
}
function main() -> none { print(f(E.A), opt(none), block_arm(true)) }
"#,
    );
    err_contains("enum E { A, B }\nfunction f(e: E) -> int { return match e { E.A => 1 } }", "non-exhaustive");
    err_contains("enum E { A, B }\nfunction f(e: E) -> int { return match e { E.A => 1\n E.B if true => 2 } }", "non-exhaustive");
    err_contains("function f(x: int?) -> int { return match x { none => 0 } }", "non-exhaustive");
    err_contains("function f(x: bool) -> int { return match x { true => 1 } }", "non-exhaustive");
    err_contains("from std.json import parse\nfunction f() -> int { raw = parse(\"1\")\n return match raw { v: int => v } }", "non-exhaustive");
    err_contains("function f() -> int { return match 1 { 1 => 1 } }", "non-exhaustive");
    err_contains("enum E { A }\nfunction f(e: E) -> none { match e { E.Nope => {} } }", "no variant");
    err_contains("enum E { A { x: int } }\nfunction f(e: E) -> none { match e { E.A { nope } => {} } }", "no field");
    err_contains("record R { x: int }\nfunction f(r: R) -> none { match r { 1 => {} } }", "cannot match");
    let r = check_ok("enum E { A }\nfunction f(e: E) -> int { return match e { _ => 0\n E.A => 1 } }");
    assert!(r.diagnostics.iter().any(|d| !d.is_error()));
    check_ok("enum E { A { x: int } }\nfunction f(e: E) -> int { return match e { E.A { x } => x } }");
    err_contains(
        "enum E { A { x: int }, B { x: string } }\nfunction f(e: E) -> int { return match e { E.A { x } => x\n E.B { x } => 0 } }",
        "type mismatch",
    );
}

#[test]
fn typed_binding_coverage_requires_a_guaranteed_match() {
    // Regression for #226: a type test that may match (any vs int, or an
    // unbound inference variable) must not count as covering a match arm.
    err_contains(
        r#"
from std.json import parse
function main() -> none {
    raw = parse("{\"k\":\"str\"}")
    if raw is map<string, any> {
        v = raw.get("k")
        match v { n: int => print(n) none => print("missing") }
    }
}
main()
"#,
        "missing present value",
    );
    err_contains(
        "function _f(x) { match x { n: int => n } }",
        "non-exhaustive",
    );
    err_contains(
        "function _f(x) { return match x { n: int => n } }",
        "non-exhaustive",
    );
    // A wildcard fallback still makes the dynamic match exhaustive.
    check_ok(
        r#"
from std.json import parse
function main() -> none {
    raw = parse("{\"k\":\"str\"}")
    if raw is map<string, any> {
        v = raw.get("k")
        match v { n: int => print(n) none => print("missing") _ => print("other") }
    }
}
main()
"#,
    );
    // Concrete scrutinees still allow guaranteed typed-binding coverage.
    check_ok(
        r#"
function f(x: int) -> int {
    return match x { n: int => n }
}
function g(x: int?) -> int {
    return match x { none => 0
        n: int => n }
}
function h(x: int?) -> int {
    return match x { n: int? => 7 }
}
"#,
    );
}

// ---------------------------------------------------------------------------
// Definite assignment / flow / control errors
// ---------------------------------------------------------------------------

#[test]
fn definite_assignment_across_branches_loops_and_defaults() {
    check_ok(
        r#"
function f(c: bool, xs: list<int>) -> int {
    y = 0
    if c { x = 1 } else { x = 2 }
    y += x
    for z in xs { y += z }
    x = 9
    y += x
    return y
}
function g(c: bool) -> int {
    x = 0
    while c {
        x += 1
        break
    }
    return x
}
"#,
    );
    err_contains("function f(c: bool) -> int { if c { x = 1 }\n return x }", "used before assignment");
    err_contains("function f(c: bool) -> int { while c { y = x\n x = 1 }\n return 0 }", "used before assignment");
    err_contains("function f(xs: list<int>) -> int { for z in xs {}\n return z }", "used before assignment");
    err_contains("function f() -> int { x: int? = none\n return x + 1 }", "cannot be applied");
}

#[test]
fn definite_assignment_checked_for_top_level_module_globals() {
    // Predeclared typed globals are not readable before initialization.
    err_contains(
        "print(x)\nx: int = 1",
        "global variable 'x' is used before assignment",
    );
    err_contains(
        "_y = x\nx: int = 1",
        "global variable 'x' is used before assignment",
    );
    // Place reads also require initialization.
    err_contains(
        "x += 1\nx: int = 0",
        "global variable 'x' is used before assignment",
    );
    err_contains(
        "x[0] = 1\nx: list<int> = [0]",
        "global variable 'x' is used before assignment",
    );
    err_contains(
        "x.append(1)\nx: list<int> = []",
        "global variable 'x' is used before assignment",
    );
    // Conditional, loop, and catch bindings are not definite after the construct.
    err_contains(
        "function _flag() -> bool { return false }\nif _flag() { x: int = 1 }\nprint(x)",
        "global variable 'x' is used before assignment",
    );
    err_contains(
        "function _flag() -> bool { return false }\nwhile _flag() { x: int = 1 }\nprint(x)",
        "global variable 'x' is used before assignment",
    );
    err_contains(
        "function _flag() -> bool { return false }\nif _flag() { _x = 1 }\nprint(_x)",
        "global variable '_x' is used before assignment",
    );
    err_contains(
        "for _i in [1] { }\nprint(_i)",
        "global variable '_i' is used before assignment",
    );
    err_contains(
        "function _may() -> int { return 1 }\ntry { _may() } catch _e { }\nprint(_e)",
        "global variable '_e' is used before assignment",
    );
    // A top-level function name is initialized when its definition runs.
    err_contains(
        "print(f())\nfunction f() -> int { return 1 }",
        "global variable 'f' is used before assignment",
    );
    // Definite assignment accepts fully initialized paths.
    check_ok(
        r#"
if true { x: int = 1 }
print(x)
function _flag() -> bool { return false }
if _flag() { y: int = 1 } else { y: int = 2 }
print(y)
while true { z: int = 1; break }
print(z)
for _i in [1] { print(_i) }
function f() -> int { return 1 }
print(f())
function later() -> int { return w }
w: int = 1
print(later())
"#,
    );
    // A simple assignment initializes a predeclared global even when the
    // typed binding appears later textually.
    check_ok("_x = 1\nprint(_x)\n_x: int = 2\nprint(_x)");
    check_ok("[_a, _b] = [1, 2]\nprint(_a, _b)");
}

#[test]
fn return_paths_and_control_context() {
    check_ok(
        r#"
function a(c: bool) -> int {
    if c { return 1 }
    return 2
}
function b(c: bool) -> int {
    if c { return 1 } else { return 2 }
}
function infinite() -> int {
    while true { return 1 }
}
function exits() -> int { exit(3) }
function throws() -> int { throw "boom" }
function opt(c: bool) -> int? {
    if c { return 1 }
}
function main() -> none { print(a(true), b(false), infinite(), exits(), throws(), opt(false)) }
"#,
    );
    err_contains("function f(c: bool) -> int { if c { return 1 } }", "missing return");
    check_ok("function f() -> int { if true { return 1 } }");
    err_contains("function f(c: bool) -> string { if c { return \"a\" }\n return 2 }", "type mismatch");
    err_contains("function f() -> int { return }", "type mismatch");
    err_contains("function f() -> none { return 1 }", "type mismatch");
    err_contains("return 1\n", "'return' outside a function");
    err_contains("break\n", "'break' outside a loop");
    err_contains("continue\n", "'continue' outside a loop");
    err_contains("function f() -> none { break }", "'break' outside a loop");
    err_contains("function f() -> none { throw 3 }", "throw expects");
    check_ok("function f() -> none { throw \"x\" }");
    check_ok("function f(e: error) -> none { throw e }");
}

#[test]
fn try_catch_finally_typing_and_flow() {
    check_ok(
        r#"
function f() -> int {
    x = 0
    try {
        x = 1
        throw "no"
    } catch e {
        y: string = e.message
        k: string = e.kind
        print(y, k)
    } finally {
        x += 1
    }
    return x
}
"#,
    );
    err_contains(
        "function f(c: bool) -> int { try { if c { throw \"a\" } } catch e { z = e }\n return z }",
        "used before assignment",
    );
    err_contains("function f() -> none { try { } catch e { e = 1 } }", "");
}

// ---------------------------------------------------------------------------
// Mutation and read-only rules
// ---------------------------------------------------------------------------

#[test]
fn mutation_places_typecheck() {
    check_ok(
        r#"
record P { x: int }
function f() -> none {
    xs: list<int> = [1]
    xs[0] = 2
    xs[0] += 1
    b: bytes = b"ab"
    b[0] = 65
    b[0] += 1
    m: map<string, int> = {"a": 1}
    m["a"] = 2
    m["b"] += 3
    p = P { x: 1 }
    p.x = 2
    p.x += 1
    s = "a"
    s += "b"
    s *= 2
    xs.append(3)
    xs.sort()
    m.set("c", 4)
    print(xs, b, m, p, s)
}
"#,
    );
    err_contains("function f() -> none { s = \"abc\"\n s[0] = \"x\" }", "strings are immutable");
    err_contains("function f() -> none { b = b\"ab\"\n b[0][0] = 1 }", "cannot mutate through a bytes index");
    err_contains("enum E { A { v: int } }\nfunction f() -> none { e = E.A { v: 1 }\n e.v = 2 }", "immutable");
    err_contains("record P { x: int }\nfunction f() -> none { p = P { x: 1 }\n p.y = 2 }", "no field");
    err_contains("record P { x: int }\nfunction f() -> none { p = P { x: 1 }\n p.x = \"s\" }", "type mismatch");
    err_contains("function f() -> none { xs = [1]\n xs[0] = \"s\" }", "type mismatch");
    err_contains("function f() -> none { m = {\"a\": 1}\n m[2] = 3 }", "type mismatch");
    err_contains("function f() -> none { b = b\"a\"\n b[0] = \"x\" }", "type mismatch");
    err_contains("function f() -> none { n: int = 1\n n /= 2 }", "type mismatch");
    err_contains("function f() -> none { x = 1\n x = \"s\" }", "type mismatch");
}

#[test]
fn captured_and_imported_bindings_are_read_only() {
    check_ok(
        r#"
from std.cell import cell
from std.channel import channel
function outer() -> int {
    xs = [1]
    c: cell<int> = cell(0)
    ch: channel<int> = channel(1)
    function inner() -> int {
        c.set(5)
        ch.close()
        xs.length()
        return c.get()
    }
    return inner()
}
"#,
    );
    err_contains("function outer() -> none { xs = [1]\n function inner() -> none { xs[0] = 9 } }", "cannot mutate captured binding");
    err_contains("function outer() -> none { xs = [1]\n function inner() -> none { xs.append(2) } }", "cannot mutate captured binding");
    err_contains("function outer() -> none { xs = [1]\n function inner() -> none { xs[0] += 1 } }", "cannot mutate captured binding");
}

#[test]
fn imported_bindings_and_namespaces_are_read_only() {
    let project = TempProject::new("readonly_mods");
    project.write("levitas.toml", "");
    project.write(
        "lib.lv",
        r#"
items: list<int> = [1]
record P { x: int }
function add(a: int, b: int = 10) -> int { return a + b }
_secret: int = 1
"#,
    );
    let cases = [
        ("import_mut.lv", "from lib import items\nfunction f() -> none { items.append(2) }\n", "read-only"),
        ("import_place.lv", "from lib import items\nfunction f() -> none { items[0] = 2 }\n", "read-only"),
        ("import_assign.lv", "from lib import items\nitems = [1]\n", "cannot bind import"),
        ("ns_assign.lv", "import lib\nfunction f() -> none { lib.items = [2] }\n", "read-only"),
        ("ns_mut.lv", "import lib\nfunction f() -> none { lib.items.append(2) }\n", "read-only"),
        ("ns_place.lv", "import lib\nfunction f() -> none { lib.items[0] = 2 }\n", "read-only"),
        ("ns_private.lv", "import lib\nfunction f() -> none { print(lib._secret) }\n", "private"),
        ("ns_missing.lv", "import lib\nfunction f() -> none { print(lib.nope) }\n", "no exported name"),
        ("from_private.lv", "from lib import _secret\n", "private"),
        ("from_missing.lv", "from lib import nope\n", "no exported name"),
    ];
    for (file, src, needle) in cases {
        let path = project.write(file, src);
        let result = project_check_err(&project, &path);
        assert_error_contains(&result, needle);
    }
    let ok = project.write(
        "ok.lv",
        r#"
import lib
from lib import items, P, add
function main() -> none {
    p: P = P { x: 1 }
    n: int = add(items[0], 2)
    k: int = lib.add(1, 2)
    print(p.x, n, k, lib.items.length(), items.copy().length())
}
"#,
    );
    project_check_ok(&project, &ok);
}

// ---------------------------------------------------------------------------
// Builtins, methods, stdlib, host types
// ---------------------------------------------------------------------------

#[test]
fn builtins_and_methods_match_catalog() {
    check_ok(
        r#"
from std.channel import channel
from std.cell import cell
function main() -> none {
    print(length("abc"), length(b"ab"), length([1]), length({"a": 1}))
    print(type(1), type(1.0), type("x"), type(true), type(none))
    print(string(1), string(1.0), string([1]), string(none), string(b"a"))
    print(bytes("hi"), bytes(b"a"), bytes([65, 66]))
    print(integer(1.9), integer(true), integer("42"))
    print(float(1), float(true), float("2.5"))
    print(boolean(0), boolean(none), boolean([1]))
    print(enumerate([10, 20]), enumerate("ab"), enumerate(b"ab"), enumerate({"a": 1}))
    print(range(3), range(1, 4), range(0, 6, 2))
    print(abs(-2), abs(-2.0), min(3, 1, 2), max("a", "b"))
    print(args())
    print(now() > 0.0)
    xs: list<int> = [3, 1, 2]
    xs.append(4)
    xs.push(5)
    xs.extend([6])
    n: int = xs.pop()
    xs.insert(0, 9)
    xs.remove(9)
    i: int = xs.index(4)
    c: int = xs.count(4)
    g: int = xs.get(0)
    xs.sort()
    xs.sort((x: int) => -x)
    xs.clear()
    cp = xs.copy()
    m: map<string, int> = {"a": 1, "b": 2}
    ks: list<string> = m.keys()
    vs: list<int> = m.values()
    items: list<Pair<string, int>> = m.items()
    got: int? = m.get("a")
    defv: int = m.get("z", 0)
    has: bool = m.contains("a") or m.has("b")
    m.set("c", 3)
    old: int = m.pop("c")
    old2: int = m.remove("z", 9)
    m.clear()
    mcp = m.copy()
    s = " Hello World "
    print(s.upper(), s.lower(), s.strip(), s.trim(), s.lstrip(), s.rstrip(), s.length())
    print(s.split(), s.split(" "), ",".join([1, 2]), s.replace("l", "L"))
    print(s.contains("H"), s.starts_with(" "), s.ends_with(" "), s.find("W"), s.copy())
    b: bytes = b"abc"
    print(b.length(), b.get(0), b.contains(97), b.contains(b"bc"), b.find(98), b.find(b"c"))
    print(b.hex(), b.decode(), b.to_list())
    b.append(100)
    b.push(101)
    b.extend(b"fg")
    bx: int = b.pop()
    by: int = b.pop(0)
    b.clear()
    b.reverse()
    bcp: bytes = b.copy()
    cellv: cell<int> = cell(1)
    cellv.set(2)
    cellval: int = cellv.get()
    ch: channel<int> = channel(1)
    st: task<none> = ch.send(1)
    rt: task<RecvResult<int>> = ch.receive()
    ch.close()
}
"#,
    );
    err_contains("function f() -> none { xs: list<bool> = [true]\n xs.sort() }", "does not satisfy Ord");
    err_contains("function f() -> none { x = min() }", "missing required");
    err_contains("function f() -> none { print(length(1)) }", "no overload");
    err_contains("function f() -> none { print(bytes(1)) }", "no overload");
    err_contains("function f() -> none { print(abs(\"x\")) }", "no overload");
    err_contains("function f() -> none { print(range(\"x\")) }", "expected int");
    err_contains("function f() -> none { print(min(1, \"x\")) }", "type mismatch");
    err_contains("function f() -> none { print(length(x=1)) }", "does not accept keyword arguments");
    err_contains("function f() -> none { xs: list<int> = [1]\n xs.length(1) }", "expects 0 argument");
    err_contains("function f() -> none { xs: list<int> = [1]\n xs.nope() }", "no method");
    err_contains("function f() -> none { m: map<string, int> = {\"a\": 1}\n m.get(1) }", "expected string");
    err_contains("function f() -> none { s = \"x\"\n s.append(\"y\") }", "has no method");
    err_contains("function f() -> none { b = b\"a\"\n b.contains(1.0) }", "int or bytes");
    err_contains("from std.cell import cell\nfunction f() -> none { c: cell<int> = cell(1)\n c.set(\"x\") }", "expected int");
    err_contains("function f() -> none { m = {1: 2}\n x = m.name\n }", "non-string key");
}

#[test]
fn stdlib_module_signatures_and_generics() {
    check_ok(
        r#"
from std.json import parse, stringify
from std.math import pi, e, idiv, divmod, floor, ceil, round
from std.env import get, has, set, remove, vars
from std.fs import join, basename, dirname, extension, read_text, write_text, append_text, read_bytes, write_bytes, append_bytes, exists, remove as fremove, rename, list_dir, read_dir, mkdir, mkdir_all, cwd, stderr, open, lines, chunks
from std.time import unix, unix_ms, sleep
from std.task import spawn, scope, shield, cancel, yield_now
from std.channel import channel
from std.isolate import spawn as ispawn
from std.process import run, shell, spawn as pspawn, which, pid, ProcessResult, ProcessStatus
function work(x: int) -> int { return x + 1 }
async function awork(x: int) -> int { return x * 2 }
function aanswer() -> int { return 1 }
async function answer_task() -> int { return 2 }
function main() -> none {
    raw = parse("{}")
    print(stringify(raw), stringify(PointLike { x: 1 }))
    print(pi, e, idiv(7, 2), divmod(7, 2), floor(2.5), floor(2), ceil(1.2), round(2.5))
    s: string? = get("A")
    d: string = get("A", "default")
    print(s, d, has("A"), remove("A"), vars())
    set("A", "B")
    print(join("a", "b", "c"), basename("x"), dirname("x"), extension("x"), read_text("x"), exists("x"))
    write_text("x", "y")
    append_text("x", "z")
    print(read_bytes("x"), list_dir("x"), read_dir("x"), cwd())
    write_bytes("x", b"a")
    append_bytes("x", b"b")
    mkdir("x")
    mkdir_all("x")
    rename("x", "y")
    fremove("x")
    stderr("hi", 1)
    f: file = open("x", "r+")
    f.close()
    it: iterator<string> = lines("x")
    it2: iterator<bytes> = chunks("x", 4)
    print(it.next(), it2.next(), unix(), unix_ms())
    s1: task<none> = sleep(1)
    s2: task<none> = sleep(1.0)
    ch: channel<int> = channel(2)
    ch.close()
    t: task<none> = yield_now()
    tk: task<int> = spawn(answer_task())
    tk2: task<int> = scope(work, 1)
    tk3: task<int> = shield(awork, 1)
    cancel(tk)
    iso: task<int> = ispawn(work, 1)
    iso2: task<int> = ispawn(awork, 1)
    r: ProcessResult = run("git", ["status"])
    r2: ProcessResult = run("worker", {"stdin": "x", "env": {"A": "b"}, "timeout_ms": 5000, "check": true})
    r3: ProcessResult = run("worker", ["--once"], {"stdin": "x", "timeout_ms": 5000, "check": true})
    r4: ProcessResult = shell("echo hi", {"check": true})
    p = pspawn("cat", {"stdin": "pipe", "stdout": "pipe"})
    status: ProcessStatus = p.wait(100)
    wout: ProcessResult = p.wait_with_output()
    w: string? = which("git")
    id: int = pid()
    print(r, r2, r3, r4, status, wout, w, id)
}
record PointLike { x: int }
"#,
    );
    err_contains("from std.env import get\nfunction f() -> none { x: string = get(\"A\")\n }", "type mismatch");
    err_contains("from std.env import get\nfunction f() -> none { x: int = get(\"A\", 1)\n }", "type mismatch");
    err_contains("from std.math import idiv\nfunction f() -> none { x = idiv(1.0, 2) }", "expected int");
    err_contains("from std.math import floor\nfunction f() -> none { x = floor(\"a\") }", "no overload");
    err_contains("from std.time import sleep\nfunction f() -> none { x = sleep(\"a\") }", "no overload");
    err_contains("from std.json import parse\nfunction f() -> none { x = parse(1) }", "expected string");
    err_contains("from std.task import scope\nfunction f(x: int) -> int { return x }\nfunction g() -> none { t = scope(f, \"bad\") }", "expected int");
    err_contains("from std.task import scope\nfunction g() -> none { t = scope(1) }", "must be callable");
    err_contains("from std.test import assert_eq\nfunction f() -> none { assert_eq(1, 1.0) }", "not found");
}

#[test]
fn host_types_properties_and_methods() {
    check_ok(
        r#"
from std.fs import open
from std.process import spawn, ProcessResult
function main() -> none {
    f: file = open("x", "w+")
    path: string = f.path
    b: bytes = f.read()
    b2: bytes = f.read(3)
    t: string = f.read_text()
    rb: bytes = f.read_bytes()
    ln: string? = f.read_line()
    f.write_text("x")
    f.write_bytes(b"x")
    f.flush()
    fit: iterator<string> = f.lines()
    fchunks: iterator<bytes> = f.chunks(2)
    step: IteratorStep<string> = fit.next()
    if not step.done {
        val: string? = step.value
        if val is string { print(val) }
    }
    fit.close()
    f.close()
    p = spawn("cat")
    pidv: int = p.pid
    pin: process_input? = p.stdin
    pout: process_output? = p.stdout
    perr: process_output? = p.stderr
    if pin is process_input {
        pin.write_text("x")
        pin.write_bytes(b"x")
        pin.flush()
        pin.close()
    }
    if pout is process_output {
        x: bytes = pout.read(1)
        x2: bytes = pout.read_bytes()
        x3: string = pout.read_text()
        x4: string? = pout.read_line()
        oit: iterator<string> = pout.lines()
        och: iterator<bytes> = pout.chunks(2)
        pout.close()
    }
    p.kill()
    st = p.wait(10)
    res: ProcessResult = p.wait_with_output()
    print(path, b, b2, t, rb, ln, pidv, pin, pout, perr, st, res)
}
"#,
    );
    err_contains("from std.fs import open\nfunction f() -> none { f: file = open(\"x\")\n f.path = \"y\" }", "read-only");
    err_contains("from std.fs import open\nfunction f() -> none { f: file = open(\"x\")\n f.read(\"x\") }", "expected int");
    err_contains("from std.fs import open\nfunction f() -> none { f: file = open(\"x\")\n f.nope() }", "no method");
    err_contains("from std.process import ProcessResult\nfunction f() -> none { r: ProcessResult = ProcessResult { exit_code: 1 } }", "missing field");
}

// ---------------------------------------------------------------------------
// Async, tasks, channels, cells
// ---------------------------------------------------------------------------

#[test]
fn async_tasks_channels_cells_typecheck() {
    check_ok(
        r#"
from std.cell import cell
from std.channel import channel
from std.task import spawn, scope, shield, cancel, yield_now
async function answer() -> int { return 42 }
function sync(x: int) -> int { return x * 2 }
async function go() -> none {
    t: task<int> = answer()
    v: int = await t
    t2: task<int> = spawn(answer())
    cancel(t2)
    t3: task<int> = scope(sync, 2)
    t4: task<int> = shield(answer)
    ch: channel<int> = channel(2)
    sendt: task<none> = ch.send(v)
    recvt: task<RecvResult<int>> = ch.receive()
    rr: RecvResult<int> = await recvt
    done: bool = rr.done
    val: int? = rr.value
    match val {
        none => print("done", done)
        x => print(x)
    }
    ch.close()
    yield_now()
    c: cell<int> = cell(1)
    c.set(v)
    print(c.get())
}
function top() -> none { print(answer()) }
await answer()
"#,
    );
    err_contains("async function f() -> int { return 1 }\nfunction g() -> none { t = f()\n x: int = t\n }", "type mismatch");
    err_contains("x: int = await 1\n", "task");
    err_contains("from std.channel import channel\nfunction f() -> none { ch = channel()\n ch.send(1)\n x: int = ch.send(2)\n }", "type mismatch");
    err_contains("from std.channel import channel\nfunction f() -> none { ch: channel<int> = channel()\n ch.send(\"x\") }", "expected int");
    err_contains("from std.task import scope\nasync function w(x: int) -> int { return x }\nfunction f() -> none { t = scope(w, 1, 2) }", "at most");
}

// ---------------------------------------------------------------------------
// Module graphs, imports, interfaces, plugins
// ---------------------------------------------------------------------------

#[test]
fn module_graph_resolution_imports_and_interfaces() {
    let project = TempProject::new("modgraph");
    project.write("levitas.toml", "");
    project.write(
        "utils/data.lv",
        r#"
record Point { x: int, y: int }
enum Color { Red, Blue }
function add(a: int, b: int = 10) -> int { return a + b }
items: list<int> = [1, 2]
_secret: int = 1
"#,
    );
    let main = project.write(
        "main.lv",
        r#"
import std.math
import utils.data as data
from utils.data import add, Point, Color, items
function run() -> none {
    p: Point = Point { x: 1, y: 2 }
    np: data.Point = data.Point { x: 2, y: 3 }
    c: Color = Color.Blue
    nc: data.Color = data.Color.Red
    n: int = add(1) + add(2, b=3) + data.add(4)
    print(p.x, np.x, c, nc, n, items[0], math.pi)
}
"#,
    );
    let result = project_check_ok(&project, &main);
    let entry = result.modules.iter().find(|m| m.path.as_deref().is_some_and(|p| p.ends_with("main.lv"))).unwrap();
    assert_eq!(entry.kind, ModuleKind::Source);
    let imported_names: Vec<_> = entry.imports.iter().map(|i| i.binding.as_str()).collect();
    assert!(imported_names.contains(&"Point"));
    assert!(imported_names.contains(&"data"));
    let dep = result.module_by_dotted("utils.data").expect("dep module");
    assert!(dep.interface.exports.contains_key("add"));
    assert!(dep.interface.types.contains_key("Point"));
    assert!(!dep.interface.exports.contains_key("_secret"));
}

#[test]
fn module_graph_errors_cycles_duplicates_collisions_and_placement() {
    let project = TempProject::new("moderrors");
    project.write("levitas.toml", "");
    project.write("a.lv", "import b\n");
    project.write("b.lv", "import a\n");
    project.write("lib.lv", "x: int = 1\n");
    project.write("lib2.lv", "x: int = 2\n");
    let cycle = project_check_err(&project, &project.dir.join("a.lv"));
    assert_error_contains(&cycle, "circular import");
    let dup = project.write("dup.lv", "from lib import x\nfrom lib2 import x as x\n");
    assert_error_contains(&project_check_err(&project, &dup), "duplicate import binding");
    let conflict = project.write("conflict.lv", "from lib import x\nx: int = 3\n");
    assert_error_contains(&project_check_err(&project, &conflict), "already defined in this module");
    let private = project.write("private.lv", "from lib import _nope\n");
    assert_error_contains(&project_check_err(&project, &private), "private");
    let missing = project.write("missing.lv", "from lib import nope\n");
    assert_error_contains(&project_check_err(&project, &missing), "no exported name");
    let missing_mod = project.write("missing_mod.lv", "import missing.module\n");
    assert_error_contains(&project_check_err(&project, &missing_mod), "not found");
    let nested = project.write("nested.lv", "if true {\n import lib\n}\n");
    assert_error_contains(&project_check_err(&project, &nested), "top level");
    let hoisted = project.write(
        "hoisted.lv",
        "function f() -> int { return x }\nfrom lib import x\nprint(x)\n",
    );
    project_check_ok(&project, &hoisted);
    let std_missing = project.write("std_missing.lv", "import std.nope\n");
    assert_error_contains(&project_check_err(&project, &std_missing), "not found");
}

#[test]
fn multiple_entries_check_each_module_once() {
    let project = TempProject::new("multi");
    project.write("levitas.toml", "");
    project.write("bad.lv", "x: int = \"no\"\n");
    project.write("uses.lv", "from bad import x\n");
    let options = CheckOptions::new().root(project.root());
    let files = vec![project.dir.join("bad.lv"), project.dir.join("uses.lv")];
    let result = check_files(&files, &options);
    assert!(result.has_errors());
    let bad_errors = result
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("type mismatch"))
        .count();
    assert_eq!(bad_errors, 1, "dependency checked once: {:?}", result.diagnostics);
}

#[test]
fn dynamic_plugin_missing_and_no_plugins() {
    let project = TempProject::new("plugins");
    project.write("levitas.toml", "");
    let file = project.write(
        "main.lv",
        "import myplugin\nfunction f() -> none { x = myplugin.thing\n print(x is int) }\n",
    );
    let enabled = CheckOptions::new().root(project.root()).dynamic_plugins(true);
    let result = check_file(&file, &enabled);
    assert!(result.has_errors());
    assert_error_contains(&result, "module 'myplugin' not found");
    let disabled = CheckOptions::new().root(project.root()).dynamic_plugins(false);
    let result = check_file(&file, &disabled);
    assert!(result.has_errors());
    assert_error_contains(&result, "dynamic plugin loading disabled");
}

#[test]
fn manifest_root_discovery_for_file_check_without_explicit_root() {
    let project = TempProject::new("manifest");
    project.write("levitas.toml", "");
    project.write("lib.lv", "v: int = 4\n");
    let main = project.write("sub/main.lv", "from lib import v\nprint(v)\n");
    let result = check_file(&main, &CheckOptions::default());
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
}

#[test]
fn module_namespace_readonly_and_copy_semantics() {
    let project = TempProject::new("ns");
    project.write("levitas.toml", "");
    project.write(
        "lib.lv",
        "items: list<int> = [1]\nfunction add(a: int) -> int { return a + 1 }\n",
    );
    let ok = project.write(
        "ok.lv",
        r#"
import lib
function f() -> none {
    print(lib.items.length(), lib.items.copy().length(), lib.add(2), lib == lib.copy())
    c = lib.items.copy()
    c.append(2)
    print(c)
}
"#,
    );
    project_check_ok(&project, &ok);
}

// ---------------------------------------------------------------------------
// Diagnostic rendering and spans
// ---------------------------------------------------------------------------

#[test]
fn diagnostics_have_line_column_path_and_expected_found_notes() {
    let project = TempProject::new("diag");
    project.write("levitas.toml", "");
    let file = project.write("main.lv", "function f() -> int {\n    x: int = \"bad\"\n    return x\n}\n");
    let result = project_check_err(&project, &file);
    let diag = result.diagnostics.first().unwrap();
    assert_eq!(diag.line, 2);
    assert!(diag.path.is_some());
    let rendered = diag.render_with_notes();
    assert!(rendered.contains(": 2:"));
    assert!(rendered.contains("error:"));
    assert!(rendered.contains("error:"));
    assert!(rendered.to_lowercase().contains("expected"));
    assert!(rendered.to_lowercase().contains("found"));
    assert!(result.diagnostics.first().unwrap().notes.iter().any(|n| n.contains("expected")));
    assert!(result.diagnostics.first().unwrap().notes.iter().any(|n| n.contains("found")));
}

#[test]
fn check_options_defaults_match_documented_policy() {
    let opts = CheckOptions::default();
    assert!(opts.dynamic_plugins);
    assert!(opts.root.is_none());
    let opts = CheckOptions::new().root("some/dir").dynamic_plugins(false);
    assert!(!opts.dynamic_plugins);
    assert_eq!(opts.root.as_deref(), Some(Path::new("some/dir")));
}


#[test]
fn closures_capture_types_and_capture_time_definite_assignment() {
    check_ok(
        r#"
function outer() -> int {
    n = 10
    function inner(a: int = n) -> int { return a }
    xs = [1]
    f = () => xs.length()
    return inner() + f()
}
"#,
    );
    err_contains(
        "function outer() -> int {\n    function inner() -> int { return x }\n    x = 1\n    return inner()\n}",
        "used before assignment",
    );
    err_contains(
        "function outer() -> none { xs = [1]\n function inner() -> none { xs[0] = 2 }\n }",
        "cannot mutate captured binding",
    );
    check_ok(
        r#"
from std.cell import cell
function outer() -> int {
    c: cell<int> = cell(0)
    function f() -> int {
        c.set(3)
        return c.get()
    }
    return f()
}
"#,
    );
}

#[test]
fn if_expression_branch_unification_and_missing_else() {
    check_ok(
        r#"
function f(c: bool) -> int? {
    x = if c { 1 }
    y: int? = if c { none } else { 2 }
    z: int = if c { 1 } else { 2 }
    return x
}
function main() -> none { print(f(true)) }
"#,
    );
    err_contains("function f(c: bool) -> none { x = if c { 1 } else { \"a\" }\n }", "type mismatch");
    err_contains("function f(c: bool) -> int { x: int = if c { 1 }\n return x }", "type mismatch");
}

#[test]
fn recursive_generic_enum_and_generic_constraint_propagation() {
    check_ok(
        r#"
enum Tree<T> {
    Leaf { value: T },
    Node { left: Tree<T>, right: Tree<T> },
}
function eq_list<T: Eq>(xs: list<T>, y: T) -> bool { return y in xs }
function main() -> none {
    t: Tree<int> = Tree.Node {
        left: Tree.Leaf { value: 1 },
        right: Tree.Leaf { value: 2 },
    }
    xs = []
    eq_list(xs, 1)
    print(t, eq_list([1, 2], 1))
}
"#,
    );
    err_contains(
        "enum Tree<T> { Leaf { value: T }, Node { left: Tree<T>, right: Tree<T> } }\nfunction f() -> Tree<int> { return Tree.Node { left: Tree.Leaf { value: \"a\" }, right: Tree.Leaf { value: 2 } } }",
        "type mismatch",
    );
    err_contains("function f<T>(xs: list<T>) -> none { xs.append(xs[0])\n xs.remove(xs[0])\n }", "does not satisfy Eq");
}

#[test]
fn first_class_functions_overloads_and_arrows() {
    check_ok(
        r#"
from std.math import floor
function main() -> none {
    f = length
    g = floor
    h = (x: int) => x + 1
    u: (x: string) -> string = x => x.upper()
    print(f("hi"), g(1.5), h(2), u("a"))
}
"#,
    );
    err_contains("function main() -> none { f = length\n f(1) }", "no overload");
    err_contains("function main() -> none { u: (x: string) -> string = (y: int) => \"a\"\n }", "type mismatch");
}

#[test]
fn namespace_enum_construction_and_shared_handles_through_imports() {
    let project = TempProject::new("ns_enum_cell");
    project.write("levitas.toml", "");
    project.write(
        "lib.lv",
        r#"
from std.cell import cell
enum Shape { Circle { radius: float }, Empty }
c: cell<int> = cell(0)
items: list<int> = [1]
"#,
    );
    let ok = project.write(
        "main.lv",
        r#"
import lib
from lib import c, items
function main() -> none {
    s: lib.Shape = lib.Shape.Circle { radius: 2.0 }
    n: float = match s {
        lib.Shape.Circle { radius } => radius
        lib.Shape.Empty => 0.0
    }
    lib.c.set(5)
    c.set(6)
    print(n, lib.c.get(), c.get(), items.length(), lib == lib.copy())
}
"#,
    );
    project_check_ok(&project, &ok);
    let bad = project.write(
        "bad.lv",
        "import lib\nfunction f() -> none { lib.items.append(2) }\n",
    );
    assert_error_contains(&project_check_err(&project, &bad), "read-only");
}

#[test]
fn try_finally_return_override_and_top_level_await_module() {
    check_ok(
        r#"
function f() -> int {
    try { return 1 } finally { return 2 }
}
async function g() -> int { return await task_value() }
async function task_value() -> int { return 3 }
async function main() -> none {
    x: int = await g()
    print(f(), x)
}
await main()
"#,
    );
}

#[test]
fn generic_constraint_propagation_through_list_variables() {
    check_ok(
        r#"
function use_eq<T: Eq>(xs: list<T>, v: T) -> bool { return v in xs }
function main() -> none {
    xs = []
    use_eq(xs, 1)
    xs.append(2)
    print(xs)
}
"#,
    );
}


#[test]
fn inference_from_unique_methods_and_builtin_callables_in_task_scope() {
    check_ok(
        r#"
from std.task import scope, shield
function _upper(x) -> string { return x.upper() }
function _gt(x) -> bool { return x > 1 }
function _plus(x) -> int { return x + 1 }
function main() -> none {
    t1: task<none> = scope(print, "x")
    t2: task<int> = scope(length, "hi")
    t3: task<int> = shield(floor, 1.5)
    print(_upper("a"), _gt(2), _plus(3))
}
from std.math import floor
"#,
    );
}


// ---------------------------------------------------------------------------
// Wave 2 verifier regression coverage
// ---------------------------------------------------------------------------

#[test]
fn top_level_match_and_catch_contracts_require_annotations() {
    err_contains("match 1 { v => print(v) }", "explicit type annotation");
    err_contains("try { throw \"x\" } catch e { print(e) }", "explicit type annotation");
    check_ok("match 1 { v: int => print(v) }");
    check_ok("match 1 { _v => print(_v) }");
    check_ok("try { throw \"x\" } catch _e { print(_e) }");
}

#[test]
fn function_type_parameter_names_and_keyword_policy() {
    check_ok(
        r#"
function use(f: (x: int, y: int) -> int) -> int { return f(1, y=2) }
function g(x: int, y: int) -> int { return x + y }
function main() -> none { print(use(g)) }
"#,
    );
    err_contains(
        "function use(f: (x: int) -> int) -> int { return f(1) }\nfunction g(y: int) -> int { return y }\nfunction main() -> none { use(g) }",
        "type mismatch",
    );
    err_contains(
        "from std.fs import join\nfunction f() -> none { x = join(first=\"a\", rest=\"b\") }",
        "does not accept keyword arguments",
    );
    check_ok(
        "from std.math import idiv\nfunction f() -> none { x = idiv(a=7, b=2)\n print(x) }",
    );
    check_ok(
        "from std.fs import read_text\nfunction f() -> none { s: string = read_text(path=\"x\")\n print(s) }",
    );
    check_ok(
        "from std.json import parse, stringify\nfunction f() -> none { raw = parse(text=\"{{}}\")\n s: string = stringify(value=raw)\n print(s) }",
    );
    check_ok(
        "from std.env import get\nfunction f() -> none { s: string? = get(name=\"A\")\n d: string = get(name=\"A\", default=\"d\")\n print(s, d) }",
    );
    check_ok(
        r#"
function sum(x: int, y: int = 1) -> int { return x + y }
function main() -> none { print(sum(x=1, y=2), sum(1, y=2)) }
"#,
    );
}

#[test]
fn forward_and_mutually_recursive_declarations_resolve_contracts() {
    check_ok(
        r#"
function make() -> Later { return Later { next: none, value: 1 } }
record Later { next: Later?, value: int }
enum Tree { Leaf { value: Later }, Node { left: Tree, right: Tree } }
function first(tree: Tree) -> Later {
    return match tree {
        Tree.Leaf { value } => value
        Tree.Node { left } => first(left)
    }
}
record A { b: B? }
record B { a: A? }
function main() -> none {
    x: A = A { b: none }
    y: B = B { a: x }
    print(make(), y)
}
"#,
    );
}

#[test]
fn generic_top_level_defaults_see_type_parameters() {
    check_ok(
        r#"
function choose<T>(x: T, fallback: T? = none, id: (v: T) -> T = (v: T) => v) -> T {
    return id(x)
}
function main() -> none { print(choose(1), choose("a", fallback=none)) }
"#,
    );
}

#[test]
fn optional_single_variant_enum_match_coverage() {
    check_ok(
        r#"
enum Only { One { v: int } }
function f(x: Only?) -> int {
    return match x {
        none => 0
        Only.One { v } => v
    }
}
function g(x: Only) -> int {
    return match x { Only.One { v } => v }
}
"#,
    );
    err_contains(
        "enum Only { One }\nfunction f(x: Only?) -> int { return match x { Only.One => 1 } }",
        "non-exhaustive",
    );
}

#[test]
fn namespace_alias_mutation_is_read_only_but_shared_handles_work() {
    let project = TempProject::new("ns_alias");
    project.write("levitas.toml", "");
    project.write(
        "lib.lv",
        "items: list<int> = [1]\nfrom std.cell import cell\nc: cell<int> = cell(0)\n",
    );
    let ok = project.write(
        "ok.lv",
        r#"
import lib
function f() -> none {
    ns = lib
    ns.c.set(5)
    n: int = ns.c.get() + ns.items[0]
    print(n)
}
"#,
    );
    project_check_ok(&project, &ok);
    let mut errs = Vec::new();
    errs.push(project.write(
        "e1.lv",
        "import lib\nfunction f() -> none { ns = lib\n ns.items[0] = 2 }\n",
    ));
    errs.push(project.write(
        "e2.lv",
        "import lib\nfunction f() -> none { ns = lib\n ns.items.append(2) }\n",
    ));
    errs.push(project.write(
        "e3.lv",
        "import lib\nfunction f() -> none { ns = lib\n ns.items = [2] }\n",
    ));
    for (index, file) in errs.iter().enumerate() {
        let result = project_check_err(&project, file);
        assert!(
            result.diagnostics.iter().any(|d| d.message.contains("read-only")),
            "case {index}: {:?}",
            result.diagnostics
        );
    }
}

#[test]
fn shadowed_namespace_binding_uses_local_methods() {
    let project = TempProject::new("ns_shadow");
    project.write("levitas.toml", "");
    project.write("lib.lv", "function append(x: int) -> int { return x + 1 }\n");
    let ok = project.write(
        "ok.lv",
        r#"
import lib
function f(lib: list<int>) -> none {
    lib.append(1)
    print(lib.length())
}
"#,
    );
    project_check_ok(&project, &ok);
}

#[test]
fn local_and_captured_value_bindings_shadow_type_paths() {
    check_ok(
        r#"
enum E { A }
record R { A: int }
record Q { first: int }
Pair: Q = Q { first: 7 }
function by_param(E: R) -> int { return E.A }
function by_local(r: R) -> int {
    E = r
    return E.A
}
function by_capture(E: R) -> int {
    f = () => E.A
    return f()
}
function map_value_shadow(R: map<string, int>) -> int { return R.A }
function global_prelude_shadow() -> int { return Pair.first }
function main() -> none {
    print(by_param(R { A: 41 }), by_local(R { A: 42 }), by_capture(R { A: 43 }))
}
"#,
    );
    // A local value binding shadows the prelude record name too, while the
    // caller can still construct the unshadowed prelude record.
    check_ok(
        r#"
function prelude_param(Pair: Pair<int, int>) -> int { return Pair.first }
function make_pair() -> Pair<int, int> { return Pair { first: 44, second: 45 } }
function main() -> none { print(prelude_param(make_pair())) }
"#,
    );
    err_contains(
        "enum E { A }\nrecord R { A: int }\nfunction f(E: R) -> E { return E.A }",
        "type mismatch",
    );
    err_contains(
        "enum E { A }\nfunction f(E: E) -> int { return E.A }",
        "cannot access '.A' on enum E",
    );
}

#[test]
fn local_value_bindings_shadow_construction_heads() {
    err_contains(
        "enum E { A }\nfunction f(E: int) -> E { return E.A {} }",
        "unknown record or enum type in construction",
    );
    err_contains(
        "record R { x: int }\nfunction f(R: int) -> R { return R { x: 1 } }",
        "construction head must name a record or enum type",
    );
    err_contains(
        "function f(Pair: Pair<int, int>) -> Pair<int, int> { return Pair { first: 1, second: 2 } }",
        "construction head must name a record or enum type",
    );
    err_contains(
        r#"
record R { x: int }
function f(R: int) -> int {
    g = function() -> R { return R { x: 1 } }
    return 0
}
"#,
        "construction head must name a record or enum type",
    );
}

#[test]
fn local_and_captured_value_bindings_shadow_pattern_enum_heads() {
    err_contains(
        "enum E { A }\nrecord R { A: int }\nfunction f(x: E, E: R) -> int { return match x { E.A => 1 } }",
        "variant pattern head 'E' is shadowed by a local binding, not an enum type",
    );
    err_contains(
        r#"
enum E { A }
function outer(E: int) -> int {
    function g(x: E) -> int { return match x { E.A => 1 } }
    return 0
}
"#,
        "variant pattern head 'E' is shadowed by a captured binding, not an enum type",
    );
}

#[test]
fn shadowed_imported_types_and_namespace_pattern_paths() {
    let project = TempProject::new("type_path_shadow");
    project.write("levitas.toml", "");
    project.write(
        "lib.lv",
        "enum E { A }\nrecord R { A: int }\nrecord Q { first: int }\nPair: Q = Q { first: 5 }\n",
    );
    let ok_import_type = project.write(
        "ok_import_type.lv",
        r#"
from lib import E, R
function f(E: R) -> int { return E.A }
function main() -> none { print(f(R { A: 41 })) }
"#,
    );
    project_check_ok(&project, &ok_import_type);
    let ok_prelude = project.write(
        "ok_prelude.lv",
        r#"
from lib import Pair
function f() -> int { return Pair.first }
"#,
    );
    project_check_ok(&project, &ok_prelude);
    let err_ns_pattern = project.write(
        "err_ns_pattern.lv",
        r#"
import lib
function f(x: lib.E, lib: int) -> int {
    return match x { lib.E.A => 1 }
}
"#,
    );
    let result = project_check_err(&project, &err_ns_pattern);
    assert!(
        result.diagnostics.iter().any(|d| d
            .message
            .contains("variant pattern head 'lib' is shadowed by a local binding, not a module namespace")),
        "{:?}",
        result.diagnostics
    );
}


#[test]
fn inferred_never_functions_propagate_bottom() {
    check_ok(
        r#"
function _spin() { while true { } }
function _halt() { exit(3) }
function f() -> int { return _spin() }
function g() -> string { _halt() }
function h() -> int { return _halt() }
function main() -> none { print(f()) }
"#,
    );
    check_ok(
        r#"
function _die() { throw "x" }
function value() -> int { return _die() }
"#,
    );
    err_contains(
        "function _spin() { while true { } }\nfunction f(c: bool) -> int { if c { _spin() } }",
        "missing return",
    );
}

#[test]
fn inferred_return_not_widened_after_caller_constrains_it() {
    // Issue #224: a caller checked before the unannotated callee body binds
    // the fresh return variable to int. Falling off the end must report a
    // missing return rather than silently rebinding the variable to int?.
    err_contains(
        r#"
function main() -> none {
    x: int = _f()
    print(x + 1)
}
function _f() {
}
main()
"#,
        "missing return",
    );
    // The same applies when the body itself returns a value on some paths.
    err_contains(
        r#"
function main() -> none {
    x: int = _f(true)
    print(x + 1)
}
function _f(c: bool) {
    if c { return 1 }
}
main()
"#,
        "missing return",
    );
    // Reverse declaration order still rejects the none mismatch.
    err_contains(
        r#"
function _f() {
}
function main() -> none {
    x: int = _f()
    print(x + 1)
}
main()
"#,
        "type mismatch",
    );
    // An optional expected type admits none and remains valid.
    check_ok(
        r#"
function main() -> none {
    x: int? = _f()
    if x != none { print(x) }
}
function _f() {
}
main()
"#,
    );
    // A concrete never constraint is not silently overwritten by none either.
    err_contains(
        r#"
function main() -> none {
    x: never = _f()
    print(x)
}
function _f() {
}
main()
"#,
        "missing return",
    );
    // Async calls constrain the unannotated return variable the same way.
    err_contains(
        r#"
async function main() -> none {
    t: task<int> = _f()
    print(await t)
}
async function _f() {
}
"#,
        "missing return",
    );
}

#[test]
fn unconstrained_inferred_return_still_widens_to_optional() {
    // Without an earlier non-optional constraint, falling off the end still
    // infers T? from the returned value.
    check_ok(
        r#"
function _f(c: bool) {
    if c { return 1 }
}
function main() -> none {
    x: int? = _f(true)
    if x != none { print(x) }
}
main()
"#,
    );
    // A later caller that requires int rejects the inferred optional type.
    err_contains(
        r#"
function _f(c: bool) {
    if c { return 1 }
}
function main() -> none {
    x: int = _f(true)
    print(x + 1)
}
main()
"#,
        "type mismatch",
    );
    // Widening must reach the representative variable of a generic alias, so
    // later uses of the earlier call result see int? instead of stale int.
    err_contains(
        r#"
function _id<T>(x: T) -> T { return x }
function _f(c: bool) {
    if c { return 1 }
}
_y = _id(_f())
function _later() -> none {
    print(_y + 1)
}
_later()
"#,
        "cannot be applied",
    );
}

#[test]
fn while_break_and_finally_definite_assignment_flows() {
    check_ok(
        r#"
function f() -> int {
    while true {
        x = 1
        break
    }
    return x
}
function g() -> int {
    try {
        throw "e"
    } catch e {
    } finally {
        y = 2
    }
    return y
}
function h() -> int {
    n = 0
    try {
        n = 1
    } finally {
        n += 1
    }
    return n
}
function j() -> int {
    while true {
        try {
            break
        } finally {
            z = 1
        }
    }
    return z
}
"#,
    );
    err_contains(
        "function f(c: bool) -> int { while true { if c { break }\n x = 1 }\n return x }",
        "used before assignment",
    );
    err_contains(
        "function f(c: bool) -> int { try { if c { x = 1 } else { throw \"e\" } } catch e { } finally { print(x) }\n return 0 }",
        "used before assignment",
    );
}

#[test]
fn expected_task_result_flows_into_scope_and_shield_lambdas() {
    check_ok(
        r#"
from std.task import scope, shield
async function main() -> none {
    t: task<int> = scope(() => 1)
    t2: task<int> = shield(function() { return 2 })
    n: int = await t + await t2
    print(n)
}
"#,
    );
    err_contains(
        "from std.task import scope\nfunction main() -> none { t: task<int> = scope(() => \"x\") }",
        "type mismatch",
    );
}

#[test]
fn arithmetic_unresolved_variables_are_rejected() {
    err_contains("function main() -> none { f = (a, b) => a + b }", "cannot infer");
    err_contains("function main() -> none { f = (a, b) => a - b }", "cannot infer");
    err_contains("function main() -> none { f = (a, b) => a * b }", "cannot infer");
    check_ok(
        r#"
function main() -> none {
    f = (a: int, b: int) => a + b
    g = (a: float, b: float) => a ** b
    print(f(1, 2), g(1.0, 2.0))
}
"#,
    );
}

#[test]
fn boundary_any_type_tests_maps_and_stderr_policy() {
    check_ok(
        r#"
from std.json import parse
function main() -> none {
    raw = parse("{}")
    if raw is map<string, any> {
        print(raw.length(), raw["k"] is int)
    }
    if raw is map<any, int> {
        print(raw.length())
    }
    if raw is list<any> {
        print(raw.length())
    }
}
"#,
    );
    err_contains(
        "from std.fs import stderr\nfrom std.json import parse\nfunction f() -> none { raw = parse(\"1\")\n stderr(raw) }",
        "cannot use value of type any",
    );
    let result = box_one_any_error(
        "from std.json import parse\nfunction f(c: bool) -> int { return if c { parse(\"1\") } else { 1 } }",
    );
    assert_eq!(
        result
            .diagnostics
            .iter()
            .filter(|d| d.message.contains("cannot use value of type any"))
            .count(),
        1,
        "{:?}",
        result.diagnostics
    );
}

fn box_one_any_error(source: &str) -> CheckResult {
    check_err(source)
}

#[test]
fn nested_imports_are_rejected_in_every_statement_context() {
    let project = TempProject::new("nested_imports");
    project.write("levitas.toml", "");
    project.write("lib.lv", "x: int = 1\n");
    let cases = [
        "if true { import lib }\n",
        "while false { import lib }\n",
        "for x in [1] { import lib }\n",
        "try { import lib } catch e { import lib } finally { import lib }\n",
        "match 1 { _ => { import lib } }\n",
        "g = function() { import lib }\n",
    ];
    for (index, source) in cases.iter().enumerate() {
        let file = project.write(&format!("nested{index}.lv"), source);
        let result = project_check_err(&project, &file);
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.message.contains("only allowed at the top level")),
            "case {index}: {:?}",
            result.diagnostics
        );
    }
}

#[test]
fn diagnostics_are_sorted_and_any_deduped() {
    let result = check_err(
        "function f() -> none {\n    x: int = \"bad\"\n    y: string = 2\n}\n",
    );
    let lines: Vec<usize> = result
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("type mismatch"))
        .map(|d| d.line)
        .collect();
    assert_eq!(lines, vec![2, 3], "{:?}", result.diagnostics);
    let rendered = result.diagnostics[0].render();
    assert!(rendered.contains(": 2:"), "{rendered}");
    assert!(rendered.contains("error:"), "{rendered}");
}


#[test]
fn module_slots_preserve_import_order_and_match_runtime_export_layout() {
    let project = TempProject::new("module_slots");
    project.write("levitas.toml", "");
    project.write(
        "lib.lv",
        "record Point { x: int }\nitems: list<int> = [1]\n_secret: int = 0\nfunction add(a: int) -> int { return a }\n",
    );
    let main = project.write(
        "main.lv",
        r#"
from lib import add, Point, items
import lib
import std.process
from std.math import pi, e
function main() -> none {
    p: Point = Point { x: 1 }
    print(add(1), p.x, items[0], lib.add(2), pi, e)
}
"#,
    );
    let result = project_check_ok(&project, &main);
    let entry = result.module_by_dotted("main").unwrap();
    assert_eq!(
        entry.import_bindings,
        vec!["add", "Point", "items", "lib", "process", "pi", "e"]
    );
    let lib = result.module_by_dotted("lib").unwrap();
    assert_eq!(lib.export_names, vec!["Point", "add", "items"]);
    let process = result.module_by_dotted("std.process").unwrap();
    assert!(process.interface.types.contains_key("ProcessResult"));
    assert!(process.interface.types.contains_key("ProcessStatus"));
    assert_eq!(
        process.export_names,
        vec![
            "ProcessResult",
            "ProcessStatus",
            "pid",
            "run",
            "shell",
            "spawn",
            "which"
        ]
    );
}


// ---------------------------------------------------------------------------
// Wave 2 strict-verifier follow-up regressions
// ---------------------------------------------------------------------------

#[test]
fn never_bottom_leaves_target_vars_unconstrained_and_propagates() {
    err_contains(
        "function _f(c: bool) -> int { if c { x = exit(1) } else { x = \"hello\" }\n return x + 1 }",
        "cannot be applied",
    );
    check_ok(
        r#"
function _f(c: bool) {
    if c { return exit(1) }
    return 5
}
function _g() {
    x = exit(1)
}
"#,
    );
    check_ok(
        r#"
function _die() -> never { exit(1) }
function f() -> bool { return false and _die() }
function g() -> bool { return true or _die() }
function h() -> never { return true and _die() }
function i() -> never { return false or _die() }
function j() -> never { return _die() and true }
function main() -> none { print(f(), g()) }
"#,
    );
    check_ok(
        r#"
from std.task import scope
function _die() -> never { exit(1) }
function f() -> never { return scope(_die()) }
function g() -> none {
    for x in _die() { print(x) }
    for [a, b] in _die() { print(a, b) }
}
"#,
    );
    err_contains(
        "function _f() -> none { match exit(1) { x: NoSuchType => print(x) } }",
        "unknown type",
    );
    err_contains(
        "function _f() -> none { match exit(1) { _ if 1 => print(1) } }",
        "must be bool",
    );
    err_contains(
        "enum E { A }\nfunction _f() -> none { match exit(1) { E.Nope => print(1)\n _ => print(2) } }",
        "no variant",
    );
    err_contains(
        "function _f() -> none { match exit(1) { 1 => print(1) } }",
        "non-exhaustive",
    );
    err_contains(
        "match exit(1) { x => print(x) }",
        "explicit type annotation",
    );
    check_ok("function _f() -> none { match exit(1) { x: int => print(x) } }");
}

#[test]
fn generic_type_parameters_are_rejected_in_runtime_type_tests() {
    err_contains(
        "function _f<T>(x: T) -> bool { return x is T }",
        "generic type parameter",
    );
    err_contains(
        "function _f<T>(xs: list<T>) -> bool { return xs is list<T> }",
        "generic type parameter",
    );
    err_contains(
        "record Box<T> { value: T }\nfunction _f<T>(x: Box<T>) -> bool { return x is Box<T> }",
        "generic type parameter",
    );
    err_contains(
        "enum Maybe<T> { None, Some { value: T } }\nfunction _f<T>(x: Maybe<T>) -> bool { return x is Maybe<T> }",
        "generic type parameter",
    );
    err_contains(
        "function _f<T>(x: T) -> none { match x { v: T => print(v)\n _ => print(1) } }",
        "generic type parameter",
    );
    check_ok(
        r#"
function _f<T>(x: T) -> bool { return x is int }
"#,
    );
}

#[test]
fn nested_finally_and_catch_completion_flows() {
    check_ok(
        r#"
function _die() -> never { throw "x" }
function return_through_finally() -> int {
    try {
        try {
            return 1
        } finally {
            x = 2
        }
    } finally {
        print(x)
    }
}
function throw_through_finally() -> int {
    try {
        try {
            x = 1
            throw "e"
        } finally {
            y = 2
        }
    } catch e {
        print(x, y)
    } finally {
        print(x)
    }
    return 0
}
function continue_through_finally() -> none {
    while true {
        try {
            try {
                continue
            } finally {
                z = 3
            }
        } finally {
            print(z)
        }
    }
}
function never_statement_finally() -> none {
    try {
        x = 1
        _die()
    } finally {
        print(x)
    }
}
function never_return_finally() -> int {
    try {
        x = 1
        return _die()
    } finally {
        print(x)
    }
}
function never_throw_finally() -> int {
    try {
        x = 1
        throw _die()
    } finally {
        print(x)
    }
}
function never_assign_finally() -> none {
    try {
        x = 1
        y = _die()
    } finally {
        print(x)
    }
}
function catch_throw_site() -> int {
    try {
        x = 1
        throw "e"
    } catch e {
        return x
    }
}
"#,
    );
    err_contains(
        "function _die() -> never { exit(1) }\nfunction _f() -> none { try { x = _die() } finally { print(x) } }",
        "used before assignment",
    );
    err_contains(
        "function _f() -> int { if false { x = 1 }\n try { throw \"e\" } catch e { return x } }",
        "used before assignment",
    );
}

#[test]
fn namespace_values_and_nested_mutation_rules() {
    let project = TempProject::new("ns_values");
    project.write("levitas.toml", "");
    project.write(
        "lib.lv",
        "items: list<int> = [1]\nfrom std.cell import cell\nc: cell<int> = cell(0)\nfunction add(a: int) -> int { return a + 1 }\nrecord Holder<T> { value: T }\n",
    );
    let ok = project.write(
        "ok.lv",
        r#"
import lib
function _get_ns() {
    return lib
}
function ok() -> int {
    ns = lib
    a: int = ns.add(1)
    b: int = (lib).add(2)
    c: int = _get_ns().add(3)
    lib.c.set(4)
    xs = [lib]
    xs[0].c.set(5)
    return lib.c.get() + a + b + c
}
"#,
    );
    project_check_ok(&project, &ok);
    let cases = [
        ("e1.lv", "import lib\nfunction f() -> none { xs = [lib]\n xs[0].items.append(1) }\n"),
        ("e2.lv", "import lib\nfunction f() -> none { (lib).items.append(1) }\n"),
        ("e3.lv", "import lib\nfunction _get_ns() { return lib }\nfunction f() -> none { _get_ns().items.append(1) }\n"),
        ("e4.lv", "import lib\nfunction f() -> none { xs = [lib]\n xs[0].items[0] = 2 }\n"),
        ("e5.lv", "import lib\nfunction f() -> none { h = lib.Holder { value: lib }\n h.value.items.append(1) }\n"),
        ("e6.lv", "import lib\nfunction f() -> none { lib.Holder { value: lib }.value.items.append(1) }\n"),
        ("e7.lv", "import lib\nfunction f() -> none { (lib).items[0] = 2 }\n"),
    ];
    for (name, source) in cases {
        let file = project.write(name, source);
        let result = project_check_err(&project, &file);
        assert!(
            result.diagnostics.iter().any(|d| d.message.contains("read-only")),
            "{name}: {:?}",
            result.diagnostics
        );
    }
}

#[test]
fn process_record_types_have_runtime_compatible_static_interfaces() {
    check_ok(
        r#"
from std.process import ProcessResult, ProcessStatus
from std.json import parse
function f() -> bool {
    r: ProcessResult = ProcessResult { exit_code: 0, signal: none, success: true, timed_out: false, stdout: b"", stderr: b"" }
    s: ProcessStatus = ProcessStatus { exit_code: none, signal: none, success: false, timed_out: true }
    raw = parse("{}")
    print(r is ProcessResult, s is ProcessStatus, r.exit_code, raw is ProcessResult)
    return r is ProcessResult
}
"#,
    );
    let project = TempProject::new("process_types");
    project.write("levitas.toml", "");
    let file = project.write(
        "main.lv",
        "import std.process as proc\nfrom std.process import ProcessResult\nfunction f() -> bool {\n r: ProcessResult = proc.ProcessResult { exit_code: 0, signal: none, success: true, timed_out: false, stdout: b\"\", stderr: b\"\" }\n return r is proc.ProcessResult\n}\n",
    );
    project_check_ok(&project, &file);
}

#[test]
fn std_named_native_keywords_are_accepted_consistently() {
    check_ok(
        r#"
from std.math import idiv, divmod, floor, ceil, round
from std.fs import read_text, write_text, open, list_dir, mkdir
from std.json import parse, stringify
from std.env import get, set, has, remove
from std.time import sleep
from std.task import spawn, cancel
from std.channel import channel
from std.cell import cell
function main() -> none {
    print(idiv(a=7, b=2), divmod(a=7, b=2), floor(x=2.5), ceil(x=1.2), round(x=2.5))
    print(read_text(path="x"), list_dir(path="."))
    write_text(path="x", text="y")
    mkdir(path="x")
    f: file = open(path="x", mode="r")
    f.close()
    raw = parse(text="{}")
    print(stringify(value=raw))
    print(get(name="A"), get(name="A", default="d"), has(name="A"))
    set(name="A", value="B")
    remove(name="A")
    t: task<none> = spawn(task=sleep(ms=1))
    cancel(task=t)
    ch: channel<int> = channel(capacity=1)
    ch.close()
    c: cell<int> = cell(initial=1)
    print(c.get())
}
"#,
    );
    err_contains(
        "from std.fs import join\nfunction f() -> none { x = join(first=\"a\", rest=\"b\") }",
        "does not accept keyword arguments",
    );
    err_contains(
        "from std.process import which\nfunction f() -> none { x = which(bin=\"git\") }",
        "unexpected keyword",
    );
}


#[test]
fn catch_entry_merges_never_and_fallible_operation_flows() {
    check_ok(
        r#"
function _die() -> never { throw "x" }
function may() -> int { return 1 }
function a() -> int { try { x = 1; _die() } catch e { return x } }
function b() -> int { try { x = 1; return _die() } catch e { return x } }
function c() -> int { try { x = 1; throw _die() } catch e { return x } }
function d() -> int { try { x = 1; 1 / 0 } catch e { return x }
    return 0 }
function e() -> int { try { x = 1; may() } catch err { return x }
    return 0 }
"#,
    );
    err_contains(
        "function _die() -> never { throw \"x\" }\nfunction f() -> int { try { _die()\n x = 1 } catch e { return x } }",
        "used before assignment",
    );
    err_contains(
        "function _die() -> never { throw \"x\" }\nfunction f() -> int { try { if _die() { x = 1 } } catch e { return x } }",
        "used before assignment",
    );
}


#[test]
fn paren_compound_destructuring_dead_branch_and_type_test_flow_edges() {
    check_ok(
        r#"
import std.json
function may() -> int { return 1 }
function paren_call() -> int {
    try { x = 1; (may()) } catch e { return x }
    return 0
}
function paren_div() -> int {
    try { x = 1; (1 / 0) } catch e { return x }
    return 0
}
function paren_index(xs: list<int>) -> int {
    try { x = 1; (xs[99]) } catch e { return x }
    return 0
}
async function paren_await(t: task<int>) -> int {
    try { x = 1; (await t) } catch e { return x }
    return 0
}
function compound_div() -> int {
    try { x = 1; y = 1.0; y /= 0.0 } catch e { return x }
    return 0
}
function compound_rem() -> int {
    try { x = 1; y = 1; y %= 0 } catch e { return x }
    return 0
}
function compound_overflow() -> int {
    try { x = 1; y = 9223372036854775807; y += 1 } catch e { return x }
    return 0
}
function destructure_fail() -> int {
    try { x = 1; [a, b] = [1, 2] } catch e { return x }
    return 0
}
function type_test_throw() -> int {
    try { x = 1; (1 is int) } catch e { return x }
    return 0
}
function typed_pattern_throw() -> int {
    raw = json.parse("1")
    try { x = 1; match raw { v: int => x
        _ => 0 } } catch e { return x }
    return 0
}
function module_read_before_assignment() -> int {
    try {
        read = json.parse
        x = 1
        may()
    } catch e { return x }
    return 0
}
"#,
    );
    err_contains(
        "function f() -> int { try { y = 1; y /= 0; x = 1 } catch e { return x }\n return 0 }",
        "used before assignment",
    );
    err_contains(
        "function may() -> int { return 1 }\nfunction f() -> int { try { if false { x = 1; print(1) }\n (1 is int) } catch e { return x }\n return 0 }",
        "used before assignment",
    );
    err_contains(
        "function may() -> int { return 1 }\nfunction f() -> int { try { while false { x = 1; print(1) }\n (1 is int) } catch e { return x }\n return 0 }",
        "used before assignment",
    );
}


#[test]
fn match_arm_pattern_throw_flows_respect_arm_reachability() {
    check_ok(
        r#"
function may() -> int { throw "x" }
function f() -> int {
    try {
        match 1 { _ => 0
                  w: int => w }
        x = 1
        may()
    } catch e { return x }
    return 0
}
"#,
    );
    err_contains(
        "function may() -> int { throw \"x\" }\nfunction f() -> int { try { match 1 { w: int => w }\n x = 1\n may() } catch e { return x }\n return 0 }",
        "used before assignment",
    );
    err_contains(
        "enum E { A }\nfunction may() -> int { throw \"x\" }\nfunction f(e: E) -> int { try { match e { E.A => 0 }\n x = 1\n may() } catch err { return x }\n return 0 }",
        "used before assignment",
    );
}

#[test]
fn for_loop_destructuring_records_throw_entry_flow() {
    err_contains(
        r#"
function may() -> int { return 1 }
function f() -> int {
    try {
        for [a] in [[1], [2, 3]] { }
        x = 1
        may()
    } catch e { return x }
    return 0
}
"#,
        "used before assignment",
    );
    err_contains(
        r#"
function may() -> int { return 1 }
function f(items: list<list<int>>) -> int {
    try {
        for [a, b] in items { }
        x = 1
        may()
    } catch e { return x }
    return 0
}
"#,
        "used before assignment",
    );
    check_ok(
        r#"
function may() -> int { return 1 }
function f() -> int {
    try {
        x = 1
        for [a] in [[1], [2, 3]] { }
        may()
    } catch e { return x }
    return 0
}
"#,
    );
    // A simple loop binding cannot fail on element shape, so it must not
    // manufacture a pre-assignment throw snapshot.
    check_ok(
        r#"
function may() -> int { return 1 }
function f() -> int {
    try {
        for a in [[1], [2, 3]] { }
        x = 1
        may()
    } catch e { return x }
    return 0
}
"#,
    );
}

#[test]
fn duplicate_match_arms_after_bool_and_enum_coverage_are_unreachable() {
    let bool_result = check_ok(
        r#"
function may() -> int { return 1 }
function unreachable_throw_pollution(b: bool) -> int {
    try {
        match b {
            true => {}
            false => {}
            true => { may() }
        }
        x = 1
        may()
    } catch e { return x }
    return 0
}
function duplicate_arm_does_not_pollute_flow(b: bool) -> int {
    match b {
        true => { x = 1 }
        false => { x = 2 }
        true => { }
    }
    return x
}
function reachable_arm_throw_snapshot(b: bool) -> int {
    try {
        match b {
            true => { x = 1; may() }
            false => { x = 2 }
        }
    } catch e { return x }
    return 0
}
"#,
    );
    let bool_warnings = bool_result
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("unreachable match arm"))
        .count();
    assert_eq!(bool_warnings, 2, "{:?}", bool_result.diagnostics);

    let enum_result = check_ok(
        r#"
enum E { A, B }
function may() -> int { return 1 }
function unreachable_enum_throw_pollution(e: E) -> int {
    try {
        x = 1
        match e {
            E.A => {}
            E.B => {}
            E.A => { may() }
        }
        may()
    } catch err { return x }
    return 0
}
function duplicate_enum_arm_does_not_pollute_flow(e: E) -> int {
    match e {
        E.A => { x = 1 }
        E.B => { x = 2 }
        E.A => { }
    }
    return x
}
"#,
    );
    let enum_warnings = enum_result
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("unreachable match arm"))
        .count();
    assert_eq!(enum_warnings, 2, "{:?}", enum_result.diagnostics);

    let optional_result = check_ok(
        r#"
enum E { A, B }
function optional_bool(x: bool?) -> int {
    match x {
        none => { y = 1 }
        true => { y = 2 }
        false => { y = 3 }
        true => { }
    }
    return y
}
function optional_enum(e: E?) -> int {
    match e {
        none => { y = 1 }
        E.A => { y = 2 }
        E.B => { y = 3 }
        E.A => { }
    }
    return y
}
"#,
    );
    let optional_warnings = optional_result
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("unreachable match arm"))
        .count();
    assert_eq!(optional_warnings, 2, "{:?}", optional_result.diagnostics);

    let typed_optional = check_ok(
        r#"
function optional_typed_after_none(x: int?) -> int {
    return match x {
        none => 0
        v: int => v + 1
    }
}
function optional_typed_duplicate_after_coverage(x: bool?) -> int {
    return match x {
        b: bool => 1
        none => 0
        c: bool => 2
    }
}
"#,
    );
    let typed_warnings = typed_optional
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("unreachable match arm"))
        .count();
    assert_eq!(typed_warnings, 1, "{:?}", typed_optional.diagnostics);

    err_contains(
        r#"
function may() -> int { return 1 }
function f(b: bool) -> int {
    try {
        match b {
            true => {}
            false => {}
            true => { x = 1; throw "dup" }
        }
        for [a] in [[1], [2, 3]] { }
        may()
    } catch e { return x }
    return 0
}
"#,
        "used before assignment",
    );

    let guarded = check_ok(
        r#"
function guarded_arms_are_reachable(b: bool, c: bool) -> int {
    match b {
        true if c => { x = 1 }
        true => { x = 2 }
        false => { x = 3 }
    }
    return x
}
function guarded_duplicate_after_coverage(b: bool, c: bool) -> int {
    return match b {
        true => 1
        false => 2
        true if c => 3
    }
}
"#,
    );
    let guarded_warnings: Vec<_> = guarded
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("unreachable match arm"))
        .collect();
    assert_eq!(guarded_warnings.len(), 1, "{:?}", guarded.diagnostics);
}

#[test]
fn never_match_preserves_assigned_flow_for_dead_code() {
    check_ok(
        r#"
function die() -> never { throw "x" }
function assigned_before(before: int) -> none {
    x = before
    match die() { _ => {} }
    print(x)
}
function assigned_in_arm() -> none {
    match die() { _ => { x = 1 } }
    print(x)
}
"#,
    );
}

#[test]
fn typed_match_arm_after_optional_narrowing_uses_narrowed_type() {
    let result = check_ok(
        r#"
function nested_optional(m: map<string, int?>) -> int {
    return match m.get("k") {
        none => 0
        v: int? => 1
    }
}
function nested_optional_uses_binding(m: map<string, int?>) -> int {
    return match m.get("k") {
        none => 0
        v: int? => match v {
            none => 1
            n: int => n
        }
    }
}
function nested_optional_duplicate_arm(m: map<string, int?>) -> int {
    return match m.get("k") {
        none => 0
        v: int? => 1
        w: int? => 2
    }
}
function covered_typed_arm_before_none(x: int?) -> int {
    return match x {
        v: int => 0
        w: int => 1
        none => 0
    }
}
"#,
    );
    let warnings = result
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("unreachable match arm"))
        .count();
    assert_eq!(warnings, 2, "{:?}", result.diagnostics);
}

#[test]
fn native_module_options_gate_resolution_precedence_and_std_subset() {
    use levitas_core::host::{Arity, HostContext, NativeModule, NativeResult};
    use levitas_core::Value;

    fn add_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
        Ok(Value::int(args[0].as_i64()? + args[1].as_i64()?))
    }

    let project = TempProject::new("native_iface");
    // A broken filesystem module with the same name must lose to the native registry.
    project.write("myapp/calc.lv", "answer: int = \"bad\"\n");
    let main = project.write(
        "main.lv",
        "import myapp.calc\nfunction f() -> int {\n    r = calc.add(1, 2)\n    if r is int { return r }\n    return 0\n}\n",
    );
    let calc = NativeModule::new("myapp.calc")
        .function("add", Arity::exact(2), add_fn)
        .constant("answer", Value::int(42));
    let opts = CheckOptions::new()
        .root(project.root())
        .native_modules([calc]);
    let ok = check_file(&main, &opts);
    assert!(!ok.has_errors(), "{:?}", ok.diagnostics);

    let bad = project.write(
        "bad.lv",
        "import myapp.calc\nfunction f() -> none { calc.add(1) }\n",
    );
    let rejected = check_file(&bad, &opts);
    assert!(rejected.has_errors());
    assert!(
        rejected
            .diagnostics
            .iter()
            .any(|d| d.message.contains("missing required argument") || d.message.contains("expects")),
        "{:?}",
        rejected.diagnostics
    );

    // An explicit empty native-module set disables std.* resolution.
    let empty = CheckOptions::new()
        .root(project.root())
        .native_modules(Vec::<NativeModule>::new());
    let std_use = project.write("std_use.lv", "import std.json\n");
    let rejected_std = check_file(&std_use, &empty);
    assert!(rejected_std.has_errors());
    assert!(
        rejected_std
            .diagnostics
            .iter()
            .any(|d| d.message.contains("module 'std.json' not found")),
        "{:?}",
        rejected_std.diagnostics
    );

    // Enabling std.json resolves through the rich signature catalog.
    let enabled_std = CheckOptions::new()
        .root(project.root())
        .native_modules([NativeModule::new("std.json")]);
    let std_ok = project.write(
        "std_ok.lv",
        "from std.json import stringify\nfunction f() -> string { return stringify(1) }\n",
    );
    let ok_std = check_file(&std_ok, &enabled_std);
    assert!(!ok_std.has_errors(), "{:?}", ok_std.diagnostics);
}

#[test]
fn bare_return_in_never_function_is_rejected() {
    err_contains(
        "function bad() -> never { return }\nfunction main() -> none { bad() }",
        "type mismatch",
    );
}

#[test]
fn short_circuit_with_never_rhs_stays_bool_for_dynamic_lhs() {
    err_contains(
        "function _die() -> never { exit(1) }\nfunction f(c: bool) -> int { c and _die() }",
        "missing return",
    );
    check_ok(
        "function _die() -> never { exit(1) }\nfunction f(c: bool) -> bool { return c and _die() }",
    );
}

#[test]
fn dynamic_runtime_type_tests_require_verifiable_runtime_descriptors() {
    // The issue #225 repro: refining a generic parameter to Box<int> cannot
    // verify the erased type argument at runtime.
    err_contains(
        r#"
record Box<T> { value: T }
function read_as_int<T>(x: T) -> int {
    if x is Box<int> { return x.value }
    return 0
}
"#,
        "cannot verify runtime type test",
    );
    err_contains(
        r#"
record Box<T> { value: T }
from std.json import parse
function f() -> bool {
    raw = parse("1")
    return raw is Box<int>
}
"#,
        "cannot verify runtime type test",
    );
    err_contains(
        "function f<T>(x: T) -> bool { return x is (a: int) -> int }",
        "cannot verify runtime type test",
    );
    err_contains(
        "function f<T>(x: T) -> bool { return x is channel<int> }",
        "cannot verify runtime type test",
    );
    err_contains(
        "function f<T>(x: T) -> bool { return x is iterator<int> }",
        "cannot verify runtime type test",
    );
    err_contains(
        "record Box<T> { value: T }\nfunction f<T>(x: T) -> bool { return x is list<Box<int>> }",
        "cannot verify runtime type test",
    );
    err_contains(
        "function f<T>(x: T) -> bool { return x is cell<(a: int) -> int> }",
        "cannot verify runtime type test",
    );
    err_contains(
        "function f<T>(x: T) -> bool { return x is cell<int> }",
        "cannot verify runtime type test",
    );
    err_contains(
        "function f<T>(x: T) -> bool { return x is cell<any> }",
        "cannot verify runtime type test",
    );
    err_contains(
        "function f<T>(x: T) -> bool { return x is channel<any> }",
        "cannot verify runtime type test",
    );
    err_contains(
        r#"
from std.cell import cell
function poison<T>(x: T, alias: cell<int>) -> int {
    if x is cell<any> { x.set("oops") }
    return alias.get()
}
"#,
        "cannot verify runtime type test",
    );
    err_contains(
        "from std.json import parse\nfunction f() -> bool { raw = parse(\"1\")\n return raw is cell<any> }",
        "cannot verify runtime type test",
    );
    err_contains(
        "from std.json import parse\nfunction f() -> bool { raw = parse(\"1\")\n return raw is (a: int) -> int }",
        "cannot verify runtime type test",
    );

    // Runtime-checkable dynamic tests stay allowed: primitives, recursive
    // containers, non-generic nominal identity, task result types with
    // precise inner descriptors, read-only iterator boundary shapes, and
    // immutable/COW boundary-shape `any` container arguments. Writable shared
    // handles (cell/channel) are rejected in every dynamic form.
    check_ok("function f<T>(x: T) -> bool { return x is int }");
    check_ok("function f<T>(x: T) -> bool { return x is list<int> }");
    check_ok("function f<T>(x: T) -> bool { return x is map<string, int> }");
    check_ok("function f<T>(x: T) -> bool { return x is task<int> }");
    check_ok("function f<T>(x: T) -> bool { return x is iterator<any> }");
    check_ok("record Point { x: int }\nfunction f<T>(x: T) -> bool { return x is Point }");
    check_ok("function f<T>(x: T) -> bool { return x is int? }");
    check_ok("from std.json import parse\nfunction f() -> bool { raw = parse(\"1\")\n return raw is map<string, any> }");
}
