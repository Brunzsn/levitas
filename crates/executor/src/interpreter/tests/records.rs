use super::*;

#[test]
fn typed_syntax_annotations_are_erased_at_runtime() {
    let src = "record Point { x: int, y: int }\nenum Shape { Circle { radius: float }, Empty }\nfunction add(a: int, b: int) -> int {\n  local: int = a + b\n  return local\n}\nfunction describe(shape: Shape) -> string {\n  label: string = match shape {\n    Shape.Circle { radius } => \"circle\"\n    Shape.Empty => \"empty\"\n  }\n  return label\n}\np: Point? = Point { x: 1, y: 2 }\n";
    assert_eq!(repr_of(&format!("{src}add(p.x, p.y)")), "3");
    assert_eq!(repr_of(&format!("{src}describe(Shape.Circle {{ radius: 2.0 }})")), "\"circle\"");
    assert_eq!(repr_of(&format!("{src}describe(Shape.Empty)")), "\"empty\"");
}

#[test]
fn record_declaration_and_construction() {
    let src = "record Point { x, y, }\np = Point { y: 2, x: 1 }\n";
    assert_eq!(repr_of(&format!("{src}p")), "Point { x: 1, y: 2 }");
    assert_eq!(repr_of(&format!("{src}type(p)")), "\"Point\"");
    assert_eq!(repr_of(&format!("{src}p.x")), "1");
    assert_eq!(repr_of(&format!("{src}string(p)")), "\"Point { x: 1, y: 2 }\"");
    assert_eq!(
        repr_of("record Point { x, y }\nPoint { y: 2, x: none }"),
        "Point { x: none, y: 2 }"
    );
    assert_eq!(
        repr_of("record Point { x, y }\nPoint { x: 1, y: 2, }"),
        "Point { x: 1, y: 2 }"
    );
}


#[test]
fn record_declaration_and_literal_across_lines() {
    assert_eq!(
        repr_of("record Point {\n    x,\n    y\n}\np = Point {\n    x: 1,\n    y: 2\n}\np"),
        "Point { x: 1, y: 2 }"
    );
}


#[test]
fn zero_field_record() {
    let src = "record Empty {}\ne = Empty {}";
    assert_eq!(repr_of(&format!("{src}\ne")), "Empty {}");
    assert_eq!(repr_of(&format!("{src}\ntype(e)")), "\"Empty\"");
    assert_eq!(repr_of(&format!("{src}\nboolean(e)")), "true");
    assert_eq!(repr_of(&format!("{src}\ne == Empty {{}}")), "true");
}


#[test]
fn record_declaration_errors() {
    err_contains("record Point { x, x }", "duplicate field 'x' in record Point");
    err_contains("record Point { x, y, x }", "duplicate field 'x' in record Point");
    err_contains(
        "function f() { record Point { x } }",
        "record declarations are only allowed at the top level",
    );
    err_contains(
        "if true { record Point { x } }",
        "record declarations are only allowed at the top level",
    );
    err_contains(
        "while true { record Point { x } }",
        "record declarations are only allowed at the top level",
    );
    err_contains(
        "function f() {\n  if true {\n    record P { x }\n  }\n}",
        "record declarations are only allowed at the top level",
    );
}


#[test]
fn construction_field_errors() {
    err_contains(
        "record Point { x, y }\np = Point { x: 1 }",
        "missing field 'y' for record Point",
    );
    err_contains(
        "record Point { x, y }\np = Point { x: 1, y: 2, z: 3 }",
        "record Point has no field 'z'",
    );
    err_contains(
        "record Point { x, y }\np = Point { x: 1, x: 2, y: 3 }",
        "duplicate field 'x' in record Point",
    );
    err_contains(
        "record Point { x }\np = Point {}",
        "missing field 'x' for record Point",
    );
}


#[test]
fn construction_evaluation_order_and_head_alias() {
    let base = "log = []\nfunction track(v) { log.append(v)\n return v }\nrecord Point { x, y }\n";
    assert_eq!(repr_of(&format!("{base}p = Point {{ y: track(2), x: track(1) }}\nlog")), "[2, 1]");
    assert_eq!(
        repr_of(&format!("{base}p = Point {{ y: track(2), x: track(1) }}\np")),
        "Point { x: 1, y: 2 }"
    );
    err_contains("record Point { x }\np = Missing { x: missing_var }", "undefined variable 'Missing'");
    assert_eq!(
        repr_of("record Point { x }\nAlias = Point\nAlias { x: 9 }"),
        "Point { x: 9 }"
    );
    assert_eq!(
        repr_of("record Point { x }\nholders = {\"Point\": Point}\nholders.Point { x: 3 }"),
        "Point { x: 3 }"
    );
}


#[test]
fn construction_head_errors() {
    err_contains(
        "record Point { x }\np = Point.Circle { x: 1 }",
        "record type Point has no variants",
    );
    err_contains(
        "record Point { x }\nn = 42\np = n { x: 1 }",
        "cannot construct record from 42 (type int)",
    );
    err_contains(
        "record Point { x }\ns = \"hi\"\np = s { x: 1 }",
        "cannot construct record from \"hi\" (type string)",
    );
    err_contains(
        "record Point { x }\np = Point { x: 1 }\nq = p { x: 2 }",
        "cannot construct record from Point { x: 1 } (type Point)",
    );
}


#[test]
fn record_type_value_semantics() {
    let src = "record Point { x }\n";
    assert_eq!(repr_of(&format!("{src}type(Point)")), "\"type\"");
    assert_eq!(repr_of(&format!("{src}string(Point)")), "\"<record Point>\"");
    assert_eq!(repr_of(&format!("{src}Point")), "<record Point>");
    assert_eq!(repr_of(&format!("{src}Point == Point")), "true");
    assert_eq!(repr_of(&format!("{src}Point == Point.copy()")), "true");
    assert_eq!(repr_of(&format!("{src}boolean(Point)")), "true");
    err_contains(&format!("{src}Point.foo()"), "type has no method 'foo'");
    err_contains(&format!("{src}y = Point.foo"), "type has no attribute 'foo' (methods must be called)");
    err_contains(&format!("{src}Point()"), "cannot call value of type type (<record Point>)");
}


#[test]
fn record_type_redeclaration_and_reassignment() {
    let src = "record Point { x }\nold_type = Point\nold_val = Point { x: 1 }\nrecord Point { x }\n";
    assert_eq!(repr_of(&format!("{src}old_type == Point")), "false");
    assert_eq!(repr_of(&format!("{src}old_type == old_type.copy()")), "true");
    assert_eq!(repr_of(&format!("{src}old_val == Point {{ x: 1 }}")), "false");
    assert_eq!(repr_of(&format!("{src}old_val == old_val.copy()")), "true");
    assert_eq!(repr_of(&format!("{src}old_val")), "Point { x: 1 }");
    assert_eq!(repr_of(&format!("{src}type(old_val)")), "\"Point\"");
    let src2 = "record Point { x }\np = Point { x: 1 }\nPoint = 42\n";
    assert_eq!(repr_of(&format!("{src2}type(Point)")), "\"int\"");
    assert_eq!(repr_of(&format!("{src2}p")), "Point { x: 1 }");
    assert_eq!(repr_of(&format!("{src2}type(p)")), "\"Point\"");
}


#[test]
fn field_read_and_unknown_field() {
    let src = "record Point { x, y }\np = Point { x: 1, y: 2 }\n";
    assert_eq!(repr_of(&format!("{src}p.x")), "1");
    err_contains(&format!("{src}p.z"), "record Point has no field 'z'");
    err_contains(&format!("{src}p.z = 3"), "record Point has no field 'z'");
    err_contains(&format!("{src}p.z += 3"), "record Point has no field 'z'");
    err_contains("record Inner { v }\nrecord Outer { pos }\no = Outer { pos: Inner { v: 1 } }\no.pos.z = 2", "record Inner has no field 'z'");
}


#[test]
fn record_field_lookup_small_large_and_nested_149() {
    // Small record (linear lookup): reads, writes, compound.
    assert_eq!(repr_of("record Point { x, y }\np = Point { x: 1, y: 2 }\np.x = 10\np.y += 5\n[p.x, p.y]"), "[10, 7]");
    // Just above the linear limit (cheap-hash lookup):
    // first, middle, and last fields read and written.
    assert_eq!(repr_of("record Five { a, b, c, d, e }\nf = Five { a: 1, b: 2, c: 3, d: 4, e: 5 }\nf.a = 100\nf.e += 1\n[f.a, f.e, f.c]"), "[100, 6, 3]");
    // 8-field record nested in a small outer record: writes
    // through the nested path copy-on-write, so the aliased
    // flat record keeps its original values.
    let wide = "record Wide { f0, f1, f2, f3, f4, f5, f6, f7 }\n";
    let wide_vals = "Wide { f0: 0, f1: 1, f2: 2, f3: 3, f4: 4, f5: 5, f6: 6, f7: 7 }";
    assert_eq!(repr_of(&format!("{wide}record Outer {{ inner }}\nw = {wide_vals}\no = Outer {{ inner: w }}\no.inner.f0 = 100\no.inner.f7 += 1\n[w.f0, o.inner.f0, o.inner.f7]")), "[0, 100, 8]");
    // Missing fields: exact message on read, write, and
    // compound-assign, for linear and hashed sizes alike.
    err_contains("record Point { x, y }\np = Point { x: 1, y: 2 }\np.z", "record Point has no field 'z'");
    err_contains("record Point { x, y }\np = Point { x: 1, y: 2 }\np.z = 3", "record Point has no field 'z'");
    err_contains("record Point { x, y }\np = Point { x: 1, y: 2 }\np.z += 3", "record Point has no field 'z'");
    err_contains(&format!("{wide}w = {wide_vals}\nw.f8"), "record Wide has no field 'f8'");
    err_contains(&format!("{wide}w = {wide_vals}\nw.f8 = 1"), "record Wide has no field 'f8'");
    err_contains(&format!("{wide}w = {wide_vals}\nw.f8 += 1"), "record Wide has no field 'f8'");
    // Nested missing fields keep the inner type name.
    err_contains(&format!("{wide}record Outer {{ inner }}\no = Outer {{ inner: {wide_vals} }}\no.inner.nope = 1"), "record Wide has no field 'nope'");
    err_contains(&format!("{wide}record Outer {{ inner }}\no = Outer {{ inner: {wide_vals} }}\nx = o.inner.nope"), "record Wide has no field 'nope'");
    // Kind, message, and line are exact for a hashed-path
    // write (line 3) and a linear-path read (line 3).
    let e = run_source(&format!("{wide}w = {wide_vals}\nw.f8 = 1")).unwrap_err();
    assert_eq!((e.kind(), e.msg(), e.line()), ("key", "record Wide has no field 'f8'", 3));
    let e = run_source("record Point { x, y }\np = Point { x: 1, y: 2 }\np.z").unwrap_err();
    assert_eq!((e.kind(), e.msg(), e.line()), ("key", "record Point has no field 'z'", 3));
}


#[test]
fn record_method_restrictions_and_callable_field() {
    let src = "record R { cb, val }\nfunction inc(x) { return x + 1 }\nr = R { cb: inc, val: 41 }\n";
    assert_eq!(repr_of(&format!("{src}result = (r.cb)(r.val)\nresult")), "42");
    assert_eq!(repr_of(&format!("{src}f = r.cb\nf(41)")), "42");
    assert_eq!(repr_of(&format!("{src}r.copy().val")), "41");
    err_contains(&format!("{src}r.cb(41)"), "R has no method 'cb'");
    err_contains(&format!("{src}r.length()"), "R has no method 'length'");
    err_contains(&format!("{src}r.anything(1)"), "R has no method 'anything'");
}


#[test]
fn records_with_exact_numbers_and_paren_dispatch() {
    // Exact integer fields keep full i64 precision (SPEC 4.1/4.4).
    assert_eq!(repr_of("record Point { x }\nPoint { x: 9007199254740993 }"), "Point { x: 9007199254740993 }");
    assert_eq!(repr_of("record Point { x }\np = Point { x: 9007199254740993 }\np.x + 1"), "9007199254740994");
    assert_eq!(repr_of("record Point { x }\nPoint { x: 9007199254740993 } == Point { x: 9007199254740992.0 }"), "false");
    // Split numeric equality: int and float record fields/keys never
    // compare equal; same-type fields/keys compare structurally.
    assert_eq!(repr_of("record Point { x }\nPoint { x: 1 } == Point { x: 1.0 }"), "false");
    assert_eq!(repr_of("record Point { x }\nPoint { x: 1 } == Point { x: 1 }"), "true");
    assert_eq!(repr_of("record Point { x }\nPoint { x: 1.0 } == Point { x: 1.0 }"), "true");
    assert_eq!(repr_of("record Point { x }\nm = {Point { x: 1 }: \"intkey\"}\nm[Point { x: 1 }]"), "\"intkey\"");
    assert_eq!(repr_of("record Point { x }\nm = {Point { x: 1 }: \"intkey\"}\nr = \"\"\ntry { m[Point { x: 1.0 }] } catch e { r = e.kind }\nr"), "\"key\"");
    // Bitwise operators work on exact integer fields.
    assert_eq!(repr_of("record Point { x }\nPoint { x: 12 }.x & 10"), "8");
    assert_eq!(repr_of("record Point { x }\np = Point { x: 12 }\n~p.x"), "-13");
    // Checked exact overflow inside a record place assignment.
    assert_eq!(
        repr_of("record Point { x }\ntry { q = Point { x: 9223372036854775807 }\n q.x += 1 } catch e { result = [e.kind, e.message] }\nresult"),
        "[\"value\", \"integer overflow\"]"
    );
    // Parenthesized record reads and copies dispatch normally.
    assert_eq!(repr_of("record Point { x }\np = Point { x: 12 }\n(p).x"), "12");
    assert_eq!(repr_of("record Point { x }\np = Point { x: 12 }\n(p.copy()).x"), "12");
    assert_eq!(repr_of("record Point { x }\n(Point { x: 5 }).x"), "5");
    // Mutating a captured record field list through a closure is
    // rejected as a captured binding (kind immutable, SPEC 6.4/7.1),
    // while read-only methods on captured records still work.
    assert_eq!(
        repr_of("record Box { items }\nfunction make(b) { return () => b.items.append(1) }\ntry { make(Box { items: [] })() } catch e { result = [e.kind, e.message] }\nresult"),
        "[\"immutable\", \"cannot mutate captured binding 'b' (captured by value; use a cell)\"]"
    );
    assert_eq!(
        repr_of("record Box { items }\nfunction make(b) { return () => b.items.length() }\nmake(Box { items: [1, 2] })()"),
        "2"
    );
}


#[test]
fn records_with_defaults_and_kwargs() {
    // A record-typed default is constructed fresh at call time on every
    // call (never cached/shared): mutating one call's default record
    // does not leak into the next call.
    let fresh = "record Point { x }\nfunction f(p = Point { x: 1 }) { p.x += 1\n return p }\na = f()\nb = f()\na.x = 99\nresult = [a, b]\nresult";
    assert_eq!(repr_of(fresh), "[Point { x: 99 }, Point { x: 2 }]");
    // The default is not evaluated at definition time, and is evaluated
    // once per call that omits the argument.
    let base = "log = []\nfunction track(v) { log.append(v)\n return v }\nrecord Point { x }\nfunction g(p = Point { x: track(7) }) { return p.x }\n";
    assert_eq!(repr_of(&format!("{base}log")), "[]");
    assert_eq!(repr_of(&format!("{base}g()\ng()\nlog")), "[7, 7]");
    // A default may read an earlier parameter holding a record.
    assert_eq!(
        repr_of("record Point { x, y }\nfunction h(p, q = Point { x: p.x + 1, y: 0 }) { return q }\nh(Point { x: 4, y: 9 })"),
        "Point { x: 5, y: 0 }"
    );
    // Records pass positionally and by keyword, in any keyword order.
    let kw = "record Point { x, y }\nfunction make(p, q = Point { x: 0, y: 0 }) { return q }\n";
    assert_eq!(repr_of(&format!("{kw}make(Point {{ x: 1, y: 2 }})")), "Point { x: 0, y: 0 }");
    assert_eq!(repr_of(&format!("{kw}make(Point {{ x: 1, y: 2 }}, q = Point {{ x: 3, y: 4 }})")), "Point { x: 3, y: 4 }");
    assert_eq!(repr_of(&format!("{kw}make(q = Point {{ x: 5, y: 6 }}, p = Point {{ x: 1, y: 2 }})")), "Point { x: 5, y: 6 }");
    err_contains(&format!("{kw}make(p = Point {{ x: 1, y: 2 }}, z = 1)"), "unexpected keyword argument 'z'");
    // Argument evaluation order: positional first, then the keyword
    // value, whose record construction initializers run left-to-right.
    let order = "log = []\nfunction track(v) { log.append(v)\n return v }\nrecord Point { x, y }\nfunction take(a, q) { return q }\ntake(track(1), q = Point { x: track(2), y: track(3) })\nlog";
    assert_eq!(repr_of(order), "[1, 2, 3]");
    // An arrow default may construct a record; captured records work as defaults.
    assert_eq!(repr_of("record Point { x }\ng = (p = Point { x: 3 }) => p.x\ng()"), "3");
    assert_eq!(repr_of("record Point { x }\nfunction make(p) { return (q = p) => q.x }\nmake(Point { x: 9 })()"), "9");
    // Method calls reject keywords (after receiver resolution, before
    // dispatch); positional calls on records still report no method.
    let rec = "record Point { x }\np = Point { x: 1 }\n";
    err_contains(&format!("{rec}p.copy(v = 1)"), "copy() does not accept keyword arguments");
    err_contains(&format!("{rec}p.foo(v = 1)"), "foo() does not accept keyword arguments");
    err_contains(&format!("{rec}p.foo(1)"), "Point has no method 'foo'");
    // Method arguments evaluate before the receiver is read: the
    // track() side effect happens even though reading p.z then fails.
    assert_eq!(
        repr_of("log = []\nfunction track(v) { log.append(v)\n return v }\nrecord Point { x }\np = Point { x: 1 }\ntry { p.z.copy(track(7)) } catch e { result = [e.kind, e.message] }\nresult"),
        "[\"key\", \"record Point has no field 'z'\"]"
    );
    assert_eq!(
        repr_of("log = []\nfunction track(v) { log.append(v)\n return v }\nrecord Point { x }\np = Point { x: 1 }\ntry { p.z.copy(track(7)) } catch e { result = log }\nresult"),
        "[7]"
    );
}


#[test]
fn records_in_try_catch_elif_and_fstrings() {
    // Record construction errors are catchable with stable kinds.
    assert_eq!(
        repr_of("record Point { x, y }\ntry { p = Point { x: 1 } } catch e { result = [e.kind, e.message] }\nresult"),
        "[\"value\", \"missing field 'y' for record Point\"]"
    );
    assert_eq!(
        repr_of("record Point { x }\np = Point { x: 1 }\ntry { q = p.z } catch e { result = [e.kind, e.message] }\nresult"),
        "[\"key\", \"record Point has no field 'z'\"]"
    );
    assert_eq!(
        repr_of("record Point { x }\nn = 42\ntry { q = n { x: 1 } } catch e { result = [e.kind, e.message] }\nresult"),
        "[\"type\", \"cannot construct record from 42 (type int)\"]"
    );
    // finally runs after a caught record error.
    assert_eq!(
        repr_of("record Point { x }\np = Point { x: 1 }\nresult = 0\ntry { q = p.z } catch e { result = 1 } finally { result += 10 }\nresult"),
        "11"
    );
    // elif chains (statement and expression) over record conditions.
    assert_eq!(
        repr_of("record Point { ok }\nresult = 0\nif (Point { ok: false }).ok { result = 1 } elif (Point { ok: true }).ok { result = 2 } else { result = 3 }\nresult"),
        "2"
    );
    assert_eq!(
        repr_of("record Point { ok }\nv = if (Point { ok: false }).ok { 1 } elif (Point { ok: true }).ok { 2 } else { 3 }\nv"),
        "2"
    );
    // Formatted strings interpolate records and record types by Display,
    // and construction literals work inside interpolations.
    let displayed = ok_value("record Point { x, y }\np = Point { x: 1, y: 2 }\nf\"p={p} type={Point} x={p.x}\"");
    match &displayed {
        Value::Str(s) => assert_eq!(&**s, "p=Point { x: 1, y: 2 } type=<record Point> x=1"),
        other => panic!("expected string, got {}", other.repr()),
    }
    let built = ok_value("record Point { x, y }\nf\"{Point { x: 7, y: 8 } }\"");
    match &built {
        Value::Str(s) => assert_eq!(&**s, "Point { x: 7, y: 8 }"),
        other => panic!("expected string, got {}", other.repr()),
    }
    // Comparisons remain non-associative; parenthesized grouping works.
    err_contains(
        "record Point { x }\np = Point { x: 1 }\nq = Point { x: 1 }\np == q == true",
        "comparison operators cannot be chained",
    );
    assert_eq!(
        repr_of("record Point { x }\np = Point { x: 1 }\nq = Point { x: 1 }\nresult = (p == q) == true\nresult"),
        "true"
    );
}


#[test]
fn record_cow_simple_and_compound() {
    let src = "record Point { x, y }\np = Point { x: 1, y: 2 }\nq = p\nq.x = 99\nq.y += 1\n";
    assert_eq!(repr_of(&format!("{src}p")), "Point { x: 1, y: 2 }");
    assert_eq!(repr_of(&format!("{src}q")), "Point { x: 99, y: 3 }");
    assert_eq!(repr_of(&format!("{src}result = [p, q]\nresult")), "[Point { x: 1, y: 2 }, Point { x: 99, y: 3 }]");
    assert_eq!(repr_of(&format!("{src}p.copy() == p")), "true");
}


#[test]
fn record_cow_nested_and_list_fields() {
    let src = "record Inner { v }\nrecord Outer { pos, items }\ninner = Inner { v: 1 }\no1 = Outer { pos: inner, items: [10, 20] }\no2 = o1\no2.pos.v = 99\no2.items[0] = 77\no2.items.append(30)\no2.pos.v += 1\n";
    assert_eq!(repr_of(&format!("{src}o1")), "Outer { pos: Inner { v: 1 }, items: [10, 20] }");
    assert_eq!(repr_of(&format!("{src}o2")), "Outer { pos: Inner { v: 100 }, items: [77, 20, 30] }");
    assert_eq!(repr_of(&format!("{src}inner")), "Inner { v: 1 }");
    let src2 = "record Inner { v }\nrecord Outer { pos }\no = Outer { pos: Inner { v: 1 } }\narr = [o]\narr2 = arr.copy()\narr[0].pos.v = 55\n";
    assert_eq!(repr_of(&format!("{src2}arr")), "[Outer { pos: Inner { v: 55 } }]");
    assert_eq!(repr_of(&format!("{src2}arr2")), "[Outer { pos: Inner { v: 1 } }]");
    assert_eq!(repr_of(&format!("{src2}o")), "Outer { pos: Inner { v: 1 } }");
    let src3 = "record Box { items }\na = Box { items: [3, 1, 2] }\nb = a\na.items.sort()\n";
    assert_eq!(repr_of(&format!("{src3}a")), "Box { items: [1, 2, 3] }");
    assert_eq!(repr_of(&format!("{src3}b")), "Box { items: [3, 1, 2] }");
}


#[test]
fn record_mutation_through_function_and_global() {
    let src = "record Point { x }\nfunction bump(p) { p.x += 10\n return p }\norig = Point { x: 1 }\nchanged = bump(orig)\n";
    assert_eq!(repr_of(&format!("{src}orig")), "Point { x: 1 }");
    assert_eq!(repr_of(&format!("{src}changed")), "Point { x: 11 }");
    let src2 = "record Box { items }\ng = Box { items: [] }\nfunction add() { g.items.append(5) }\nadd()\n";
    assert_eq!(repr_of(&format!("{src2}g")), "Box { items: [5] }");
    let src3 = "record Point { x }\nfunction make(v) { p = Point { x: v }\n return () => p.x }\n";
    assert_eq!(repr_of(&format!("{src3}make(7)()")), "7");
}


#[test]
fn record_equality() {
    let src = "record Point { x, y }\np = Point { x: 1, y: 2 }\n";
    assert_eq!(repr_of(&format!("{src}p == Point {{ y: 2, x: 1 }}")), "true");
    assert_eq!(repr_of(&format!("{src}p != Point {{ x: 1, y: 3 }}")), "true");
    assert_eq!(repr_of(&format!("{src}p == {{\"x\": 1, \"y\": 2}}")), "false");
    assert_eq!(repr_of(&format!("{src}p == [1, 2]")), "false");
    assert_eq!(repr_of(&format!("{src}p == \"x\"")), "false");
    assert_eq!(
        repr_of("record A { x }\nrecord B { x }\nA { x: 1 } == B { x: 1 }"),
        "false"
    );
    assert_eq!(
        repr_of("record Inner { v }\nrecord Outer { pos }\nOuter { pos: Inner { v: 1 } } == Outer { pos: Inner { v: 1 } }"),
        "true"
    );
}


#[test]
fn record_and_type_map_keys() {
    let src = "record Point { x, y }\nm = {}\nm[Point { x: 1, y: 2 }] = \"a\"\n";
    assert_eq!(repr_of(&format!("{src}m[Point {{ y: 2, x: 1 }}]")), "\"a\"");
    assert_eq!(repr_of(&format!("{src}m.get(Point {{ x: 9, y: 9 }}, \"missing\")")), "\"missing\"");
    assert_eq!(repr_of(&format!("{src}Point {{ x: 1, y: 2 }} in m")), "true");
    assert_eq!(repr_of(&format!("{src}Point {{ x: 9, y: 9 }} in m")), "false");
    assert_eq!(
        repr_of("record Point { x }\nlit = {Point { x: 1 }: \"lit\"}\nlit[Point { x: 1 }]"),
        "\"lit\""
    );
    let src2 = "record Point { x }\nm = {}\nm[Point] = \"typekey\"\n";
    assert_eq!(repr_of(&format!("{src2}m[Point.copy()]")), "\"typekey\"");
    assert_eq!(repr_of(&format!("{src2}Point in m")), "true");
    let src3 = "record Point { x }\nm = {Point { x: 1 }: \"a\", Point { x: 2 }: \"b\", Point { x: 1 }: \"c\"}\n";
    assert_eq!(repr_of(&format!("{src3}result = [m[Point {{ x: 1 }}], length(m)]\nresult")), "[\"c\", 2]");
    err_contains(
        "record Point { x }\nold = Point\nrecord Point { x }\nm = {old { x: 1 }: \"a\"}\nm[Point { x: 1 }]",
        "key not found:",
    );
}


#[test]
fn nan_record_map_keys_rejected() {
    err_contains(
        "record Point { x, y }\nm = {Point { x: float(\"NaN\"), y: 1 }: 1}",
        "cannot use NaN as a map key",
    );
    err_contains(
        "record Point { x }\nm = {}\nm[Point { x: [float(\"NaN\")] }] = 1",
        "cannot use NaN as a map key",
    );
    err_contains(
        "record Point { x }\nm = {}\nrec = Point { x: float(\"NaN\") }\nm.get(rec)",
        "cannot use NaN as a map key",
    );
    err_contains(
        "record Point { x }\nm = {}\nrec = Point { x: float(\"NaN\") }\nrec in m",
        "cannot use NaN as a map key",
    );
    err_contains(
        "m = {}\nm[float(\"NaN\")] = 1",
        "cannot use NaN as a map key",
    );
    err_contains("record Point { x }\nm = {}\nrec = Point { x: float(\"NaN\") }\nm.set(rec, 1)", "cannot use NaN as a map key");
    err_contains("record Point { x }\nm = {}\nrec = Point { x: float(\"NaN\") }\nm.contains(rec)", "cannot use NaN as a map key");
    assert_eq!(repr_of("record Point { x }\nPoint { x: float(\"NaN\") }"), "Point { x: NaN }");
}


#[test]
fn record_display_repr_and_truthiness() {
    let src = "record Inner { s }\nrecord Outer { inner, xs }\no = Outer { xs: [Inner { s: \"a\" }], inner: Inner { s: \"b\" }}\n";
    assert_eq!(repr_of(&format!("{src}o")), "Outer { inner: Inner { s: \"b\" }, xs: [Inner { s: \"a\" }] }");
    let displayed = ok_value(&format!("{src}string(o)"));
    match &displayed {
        Value::Str(s) => assert_eq!(&**s, "Outer { inner: Inner { s: \"b\" }, xs: [Inner { s: \"a\" }] }"),
        other => panic!("expected string, got {}", other.repr()),
    }
    assert_eq!(repr_of(&format!("{src}result = [o]\nresult")), "[Outer { inner: Inner { s: \"b\" }, xs: [Inner { s: \"a\" }] }]");
    assert_eq!(repr_of(&format!("{src}boolean(o)")), "true");
    assert_eq!(repr_of(&format!("{src}result = if o {{ 1 }} else {{ 2 }}\nresult")), "1");
    assert_eq!(repr_of("record User { name }\nUser { name: \"ada\" }"), "User { name: \"ada\" }");
}


#[test]
fn record_restriction_errors() {
    let src = "record Point { x }\np = Point { x: 1 }\n";
    err_contains(&format!("{src}for i in p {{ print(i) }}"), "cannot iterate over Point");
    err_contains(&format!("{src}p[0]"), "cannot index Point { x: 1 } (type Point)");
    err_contains(&format!("{src}p[0:1]"), "cannot slice Point { x: 1 } (type Point)");
    err_contains(&format!("{src}length(p)"), "length() of Point { x: 1 } (type Point)");
    err_contains(&format!("{src}p < p"), "cannot compare Point and Point");
    err_contains(&format!("{src}p <= p"), "cannot compare Point and Point");
    err_contains(&format!("{src}min(p, p)"), "cannot compare Point and Point");
    err_contains(&format!("{src}max(p, p)"), "cannot compare Point and Point");
    err_contains(&format!("{src}enumerate(p)"), "enumerate() expects a list, string, map or bytes, got Point");
    err_contains(&format!("{src}p()"), "cannot call value of type Point (Point { x: 1 })");
    err_contains(&format!("{src}p[0] = 2"), "cannot assign index on Point { x: 1 } (type Point)");
    err_contains("record Point { x }\nlength(Point)", "length() of <record Point> (type type)");
    err_contains("record Point { x }\nfor i in Point { print(i) }", "cannot iterate over type");
    err_contains("record Point { x }\nPoint[0]", "cannot index <record Point> (type type)");
    err_contains("record Point { x }\nPoint < Point", "cannot compare type and type");
}


#[test]
fn construction_block_header_positions() {
    let src = "record Point { ok, x }\nresult = 0\nif (Point { ok: true, x: 1 }).ok { result = 1 }\n";
    assert_eq!(repr_of(&format!("{src}result")), "1");
    assert_eq!(
        repr_of("record Point { ok }\nv = if (Point { ok: false }).ok { 10 } else { 20 }\nv"),
        "20"
    );
    let srcw = "record Point { ok, x }\ni = 0\nwhile (Point { ok: true, x: i }).x < 2 { i += 1 }\n";
    assert_eq!(repr_of(&format!("{srcw}i")), "2");
    assert_eq!(
        repr_of("record Outer { items }\ntotal = 0\nfor v in (Outer { items: [1, 2, 3] }).items { total += v }\ntotal"),
        "6"
    );
    err_contains(
        "record Point { ok }\nif Point { ok: true }.ok { print(1) }",
        "expected expression",
    );
    err_contains(
        "record Point { x }\nfor i in Point { x: 1 } { print(i) }",
        "expected expression",
    );
    err_contains(
        "record Point { x }\nwhile Point { x: 1 }.x { print(1) }",
        "expected expression",
    );
    // A variable at the end of a header condition is not mistaken
    // for a construction head: the brace opens the block.
    assert_eq!(
        repr_of("record Point { x }\np = Point { x: 9 }\nq = Point { x: 9 }\nresult = 0\nif p == q { result = 1 }\nresult"),
        "1"
    );
    // Parenthesized on the right-hand side works; directly it does not.
    assert_eq!(
        repr_of("record Point { x }\np = Point { x: 9 }\nresult = 0\nif p == (Point { x: 9 }) { result = 1 }\nresult"),
        "1"
    );
    err_contains(
        "record Point { x }\np = Point { x: 9 }\nif p == Point { x: 9 } { print(1) }",
        "expected expression",
    );
}


#[test]
fn construction_in_various_contexts() {
    assert_eq!(
        repr_of("record Point { x, y }\nfunction make() { return Point { x: 1, y: 2 } }\nmake()"),
        "Point { x: 1, y: 2 }"
    );
    assert_eq!(
        repr_of("record Point { x }\nfunction identity(v) { return v }\nidentity(Point { x: 5 }).x"),
        "5"
    );
    assert_eq!(
        repr_of("record Point { x }\nxs = [Point { x: 3 }]\nxs[0]"),
        "Point { x: 3 }"
    );
    assert_eq!(
        repr_of("record Point { x }\nm = {\"p\": Point { x: 5 }}\nm.p"),
        "Point { x: 5 }"
    );
    assert_eq!(
        repr_of("record Point { x }\nPoint { x: 1 }.x"),
        "1"
    );
    assert_eq!(
        repr_of("record Point { x }\nPoint { x: 1 }.copy()"),
        "Point { x: 1 }"
    );
}


#[test]
fn map_dot_access_unchanged_with_records() {
    assert_eq!(
        repr_of("record Point { x }\nm = {\"fn\": Point { x: 9 }}\nm.fn.x"),
        "9"
    );
    assert_eq!(
        repr_of("function inc(x) { return x + 1 }\nm = {\"f\": inc}\ng = m.f\ng(41)"),
        "42"
    );
    err_contains(
        "function inc(x) { return x + 1 }\nm = {\"f\": inc}\nm.f(41)",
        "map has no method 'f'",
    );
    assert_eq!(
        repr_of("record Holder { m }\nh = Holder { m: {\"a\": 1} }\nh.m.a"),
        "1"
    );
    let src = "record Holder { m }\nh = Holder { m: {\"a\": 1} }\nh.m.a = 2\n";
    assert_eq!(repr_of(&format!("{src}h")), "Holder { m: {\"a\": 2} }");
}

#[test]
fn map_literal_large_construction_folds_and_preserves_order() {
    // OP_MAKE_MAP over a generated literal above the construction
    // threshold: int 1 and float 1.0 are distinct keys, order is
    // insertion order, and lookups stay exact.
    let mut src = String::from("m = {1: \"a\"");
    for i in 0..512 {
        src.push_str(&format!(", \"k{i}\": {i}"));
    }
    src.push_str(", 1.0: \"b\"}\nks = m.keys()\n[length(m), m[1.0], m[\"k511\"], ks[0], ks[1], ks[512]]");
    assert_eq!(eval_repr(&src), "[514, \"b\", 511, 1, \"k0\", \"k511\"]");
    // A NaN key above the threshold is still rejected through
    // the VM map-literal path.
    let mut src = String::from("m = {");
    for i in 0..20 {
        if i > 0 {
            src.push_str(", ");
        }
        src.push_str(&format!("\"k{i}\": {i}"));
    }
    src.push_str(", float(\"NaN\"): 1}");
    assert_error(&src, "cannot use NaN as a map key");
}


#[test]
fn map_dot_call_is_always_method_dispatch() {
    assert_eq!(err_msg("m = {\"f\": (x) => x + 1}
m.f(1)"), "map has no method 'f'");
    assert_eq!(val("m = {\"f\": (x) => x + 1}
m[\"f\"](41)"), num(42.0));
    assert_eq!(val("m = {\"f\": (x) => x + 1}
m.get(\"f\")(41)"), num(42.0));
    assert_eq!(
        val("m = {\"length\": 99, \"a\": 1};
[m.length(), m.length, m.a]"),
        list(vec![num(2.0), num(99.0), num(1.0)])
    );
    assert_eq!(err_msg("m = {\"a\": 1}
m.b"), "key not found: \"b\"");
    assert_eq!(val("m = {\"f\": (x) => x}\ntype(m.f)"), s("function"));
}


#[test]
fn map_dot_access_with_mixed_key_types() {
    // Dot reads/writes match only string keys, by content; numeric,
    // bool and bytes keys stay reachable only through indexing.
    assert_eq!(
        val("m = {1: \"one\", true: \"yes\", b\"k\": \"bytes\", \"x\": 10}\nm.x"),
        num(10.0)
    );
    // Dot read and the equivalent string-index read hit the same entry.
    assert_eq!(
        val("m = {\"x\": 10}\n[m.x, m[\"x\"]]"),
        list(vec![num(10.0), num(10.0)])
    );
    // Misses keep the exact key-not-found message with the quoted
    // name, even when only non-string keys are present.
    assert_eq!(err_msg("m = {1: \"one\", \"x\": 10}\nm.y"), "key not found: \"y\"");
    assert_eq!(err_msg("m = {b\"k\": 1}\nm.k"), "key not found: \"k\"");
    // Dot-set of an existing string key replaces in place: length and
    // non-string keys are unchanged.
    assert_eq!(
        val("m = {1: \"one\", true: \"yes\", \"x\": 10}\nm.x = 20\n[m[1], m[true], m.x, m.length()]"),
        list(vec![s("one"), s("yes"), num(20.0), num(3.0)])
    );
    // Dot-set of a new name appends a string key; a numeric key with
    // lookalike text is not matched by a string index.
    assert_eq!(
        val("m = {1: \"one\"}\nm.x = 5\n[m[1], m.x, m.length()]"),
        list(vec![s("one"), num(5.0), num(2.0)])
    );
    assert_eq!(
        val("m = {1: \"one\"}\nm[\"1\"] = 11\n[m[1], m[\"1\"], m.length()]"),
        list(vec![s("one"), num(11.0), num(2.0)])
    );
    // Insertion order: new dot keys append, existing dot sets keep position.
    assert_repr("m = {\"b\": 1, \"a\": 2}\nm.c = 3\nm.a = 9\nm", "{\"b\": 1, \"a\": 9, \"c\": 3}");
    // Local-rooted dot-set (VM fast path) behaves the same in a loop.
    assert_eq!(
        val("function run() { m = {\"x\": 0}\nfor i in range(3) { m.x = i }\nreturn m.x }\nrun()"),
        num(2.0)
    );
}


#[test]
fn map_dot_nested_paths_and_cow_alias_isolation() {
    assert_eq!(val("a = {\"b\": {\"c\": 42}}\na.b.c"), num(42.0));
    assert_eq!(
        val("a = {\"b\": {\"c\": 42}}\na.b.c = 7\na"),
        map_of(vec![(s("b"), map_of(vec![(s("c"), num(7.0))]))])
    );
    assert_eq!(
        val("a = {\"b\": {\"c\": 42}}\na.b.d = 8\na"),
        map_of(vec![(s("b"), map_of(vec![(s("c"), num(42.0)), (s("d"), num(8.0))]))])
    );
    assert_eq!(
        val("a = {\"b\": {\"c\": 42}}\na.b.c += 1\na.b.c"),
        num(43.0)
    );
    // Intermediate and final misses keep the exact key-not-found message.
    assert_eq!(err_msg("a = {\"b\": {\"c\": 42}}\na.z.c = 1"), "key not found: \"z\"");
    assert_eq!(err_msg("a = {\"b\": {\"c\": 42}}\na.b.z"), "key not found: \"z\"");
    assert_eq!(err_msg("a = {\"b\": {\"c\": 42}}\na.z.c"), "key not found: \"z\"");
    // COW isolation: dot-set clones an aliased map first (make_map_mut),
    // for existing and new keys, at the top level and nested.
    assert_eq!(
        val("m = {\"x\": 1}\nn = m\nn.x = 99\nn.y = 2\n[m, n]"),
        list(vec![
            map_of(vec![(s("x"), num(1.0))]),
            map_of(vec![(s("x"), num(99.0)), (s("y"), num(2.0))]),
        ])
    );
    assert_eq!(
        val("a = {\"b\": {\"c\": 1}}\nb = a\nb.b.c = 9\n[a, b]"),
        list(vec![
            map_of(vec![(s("b"), map_of(vec![(s("c"), num(1.0))]))]),
            map_of(vec![(s("b"), map_of(vec![(s("c"), num(9.0))]))]),
        ])
    );
}
