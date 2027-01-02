# Levitas Language Specification

Version: **0.2.0** (`lv 0.2.0`)

Status: **Current specification.** Levitas is a strictly statically typed
language with a mandatory parse/typecheck compile gate before execution. Types
are erased before bytecode runs.

Levitas is a general-purpose, statically typed scripting language implemented
in Rust. It is designed to be **welcoming to people coming from high-level
languages** while staying **fast to start, small in memory, memory-safe, and
predictable at runtime**. Static types are checked before any program code
runs; types are erased before bytecode execution, so the runtime keeps Levitas's
value semantics, deterministic reference counting, and compact VM. Because the
interpreter is written in Rust, its standard library and third-party native
modules can be backed by Rust code.

### How to read this document

The specification is organized by topic. Sections §2 through §14 are
**normative** for Levitas. Language status, policy, and remaining gaps are in
§§15–16.

| Part | Sections | Meaning |
|---|---|---|
| I — Orientation | §1 | Identity, goals, stable principles, and the newcomer's guide to deliberate differences. |
| II — Language | §§2–11 | Lexical structure, grammar, values and types, static type system, operators, statements and evaluation, methods, builtins, modules, standard library/native modules, and errors/diagnostics. |
| III — Runtime and tooling | §§12–13 | CLI, REPL, linter, test runner, formatter, compile/check/build workflow; performance, footprint, and execution model. |
| IV — Plugins and distribution | §14 | Plugin projects and manifests, dependency resolution, `levitas.lock` and the global store, registry and publishing, and `lv build` artifacts. |
| V — Status and policy | §§15–16 | Core commitments, under-consideration candidates, non-goals, implementation status, and compatibility policy. |

Terms used throughout:

- **Normative** — required behavior specified in this document.
- **Compile gate** — the mandatory parse + whole-module-graph typecheck that
  must succeed before any module body executes. `lv check`, `lv run`,
  `lv build`, `lv test`, and the REPL all use it.
- **Under consideration** — a candidate feature with no commitment (§15.2).
- **Non-goal** — deliberately rejected for the core language (§15.3).
- **Reference detail** — an implementation behavior recorded for completeness;
  not a compatibility guarantee (for example, exact diagnostic wording).

---

## 1. Identity, Goals, and Scope

### 1.1 What Levitas is

Levitas is a statically typed scripting language in the Python/Lua family, built
for automation, glue code, data wrangling, teaching, and embedding in Rust
applications. It combines:

- **Static types with inference.** Every binding, parameter, field, return,
  and expression has a compile-time type. Exported functions and top-level
  bindings, record fields, and enum payloads carry explicit contracts; locals,
  lambdas, and unambiguous private helpers are inferred. Types are nominal for
  records/enums and generic through explicit type parameters with
  compiler-known `Eq`, `Ord`, and `Key` constraints (§4.13).
- **A compile gate before execution.** Programs are parsed, resolved, and
  typechecked across the entire reachable module graph before any module body
  runs; a type error rejects the program with diagnostics. `lv check` runs
  only this front end, `lv run` checks before running, and `lv build` runs
  the complete checker plus IR/bytecode compilation and verification (§12).
- **A readable, low-ceremony surface.** `for ... in`, `if`/`else`,
  `function`, brace-delimited blocks, indexing, slicing, Python-style bounds,
  and word-form boolean operators (`and`, `or`, `not`).
- **Value semantics by default.** Every value is immutable from the outside.
  Assignment, parameter passing, returns, and closure capture copy a shared
  handle; mutation path-copies before writing, so aliases never observe each
  other's mutations. Explicit shared mutable state is opt-in through
  `std.cell` boxes and native host handles (§10.4, §10.5).
- **A lean, predictable runtime.** Deterministic reference counting without a
  general tracing garbage collector, deterministic errors, erased types at
  runtime, and no hidden global service required to run a script.
- **Concurrency without a global lock.** Parallel work runs in isolates with
  private heaps and no GIL; cooperative async tasks provide structured
  concurrency within an isolate. Explicit shared state stays opt-in (§6.7,
  §10.7).
- **Memory-safe and leak-free without a general GC.** The interpreter and
  native modules are written in Rust, so memory safety is enforced by
  ownership and the Rust type system rather than by a tracing collector.
  Levitas values are reference-counted handles whose graph is acyclic except
  for cycles that pass through shared handles (`cell`, `task`, or
  `channel`); those cycles are reclaimed by the scoped shared-handle collector
  and the thread-safe channel-graph collector with zero overhead for scripts
  that never create one (§10.5, §10.7). Leaks and dangling references are
  defects, not accepted costs of convenience.
- **A fast, small footprint.** Levitas targets the fastest cold start and the
  lowest peak memory among mainstream scripting languages (§13).
- **Rust-backed reach.** The standard library and native modules are written in
  Rust and exposed through a uniform host interface (§10).
- **One toolchain.** The `lv` binary includes the checker/compiler, runner,
  REPL, linter, test runner, and formatter (§12).

Levitas 0.2.0 keeps a small core, not the finished identity. The language
includes modules, recoverable error handling, nominal records/enums/pattern
matching, bytes, generic types, explicit shared state, host/native modules,
and concurrency, while the standard library and tooling continue to grow under
the properties in §1.3.

### 1.2 Design goals

1. **Approachable.** Syntax and defaults should feel natural to people coming
   from Python, JavaScript, Ruby, or Lua. Deliberate differences are few,
   motivated, and documented (§1.4). Diagnostics should teach rather than
   scold.
2. **Statically checked.** Type errors, missing names, bad arity, invalid
   mutations, non-exhaustive matches, and misuse of `any` are rejected before
   runtime. The static system is strict: there is no implicit dynamic fallback;
   `any` is confined to explicit host/JSON/plugin/embedding boundaries and
   requires explicit narrowing (§4.13).
3. **Robust.** Real programs need modules, a standard library, recoverable
   errors, static tooling (`check`, `lint`, `test`, `fmt`), and clear
   failure modes. Convenience must never come from silent coercion or
   surprising aliasing.
4. **Memory-safe and leak-free without a general GC.** Memory safety is
   upheld by Rust ownership and validated at native boundaries; unreachable
   memory is reclaimed deterministically by reference counting. Cycles are
   possible only through shared handles (`cell`, `task`, or `channel`) and
   are reclaimed by the scoped shared-handle collector plus the thread-safe
   channel-graph collector for cross-isolate channels; scripts that never
   create such handles pay zero GC cost. Long-running scripts and embedders
   must not leak runtime-managed memory or released host resources.
5. **Fast to start, small in memory.** Cold start and peak memory are
   first-class product features, not incidental outcomes. They are measured
   and regression-gated (§13); the compile gate must stay lean and predictable.
6. **Fast enough for real work.** Checked programs compile to the same compact
   register bytecode and run with practical execution speed, without
   sacrificing cold start, memory, safety, or semantics (§13).
7. **Rust-backed ecosystem.** Scripts get native functionality through
   standard, embedder-registered, and dynamically loaded native modules, with
   opaque host values when a resource is not a plain Levitas value (§10).
8. **All-in-one toolchain.** Checking, compiling, linting, testing, and
   formatting ship in the `lv` binary itself (§12).
9. **Concurrent and predictable.** Isolates execute Levitas code in parallel
   with private heaps and no GIL, while cooperative async tasks multiplex
   within an isolate. Concurrency has explicit semantics: lazy async calls,
   structured task ownership and nested task scopes, deterministic
   single-isolate scheduling, persistent cooperative cancellation with
   explicit shielding for cleanup, and explicit value transfer across isolate
   boundaries (§6.7, §10.7).

### 1.3 Stable principles (what evolution must preserve)

- **Static types and compile-time verification.** Every expression has a
  compile-time type. A whole reachable module graph is typechecked before any
  module body executes. Records and enums are nominal; generics are explicit
  with compiler-known `Eq`, `Ord`, and `Key` constraints; `int` and
  `float` are distinct with no implicit numeric coercion; `any` exists only
  at declared dynamic boundaries and must be narrowed explicitly (§4.13).
- **Copy-on-write value semantics by default.** Aliases never observe each
  other's mutations of Levitas containers. `std.cell` handles and native host
  values are the explicit, documented exceptions because they represent shared
  mutable boxes or external resources (§10.4, §10.5).
- **Explicit shared state only.** Ordinary bindings, captures, and imports are
  value snapshots or read-only views; shared mutation requires a `cell` or a
  host value. Across isolates, ordinary values are copied and `cell` values
  become independent copies; channels and explicitly shared host values are
  the only concurrent handles. There is no global interpreter lock and no
  shared-heap threading of ordinary values (§6.7, §10.7).
- **Nominal data types and exhaustive pattern matching.** Data modelling uses
  COW `record` product types and closed `enum` sum types with named, typed
  fields, optional generic parameters, qualified variants, and
  identity-by-declaration typing. `match` is statically checked: arms must be
  exhaustive over known variants (and `none`/`T?`), guards are accounted for
  conservatively, and payload bindings narrow to field types. A runtime
  no-match error remains only where the scrutinee is `any` and the match is
  not exhaustive by type tests (§4.10, §4.11, §6.6).
- **Memory safety without a general tracing GC.** Safe Rust is the default in
  the interpreter and standard library; `unsafe` code, if any, is isolated at
  audited boundaries. Scripts cannot cause use-after-free, double-free,
  dangling references, or out-of-bounds memory access, and native boundaries
  validate opaque handles before use.
- **No general garbage collector; zero GC cost without shared handles.**
  Without shared handles, normal copy-on-write lists, maps, records, enums,
  bytes, strings, errors, and by-value closures form a strict DAG and are
  freed deterministically by reference counting. Every possible cycle must
  pass through at least one shared handle (`cell`, `task`, or `channel`), so
  a scoped collector traces only cycles rooted at those shared handles
  (including any records, enums, containers, closures, or queued values
  reachable from them), and a thread-safe channel-graph collector reclaims
  cycles that span isolate boundaries through shared channels (§10.7).
  Normal values carry no collector metadata overhead, and scripts that never
  create a cell, task, or channel pay zero collector cost.
- **Leak-freedom is part of correctness.** The scoped shared-handle collector
  reclaims unreachable cell/task-rooted and isolate-local channel-rooted
  cycles, and the channel-graph collector reclaims cross-isolate
  channel-rooted cycles; cycles through host callbacks or embedder
  registrations are prevented by ownership rules
  (§10.4). Structured task scopes and bounded channels ensure tasks and
  queued values cannot outlive their owners or grow without bound (§6.7,
  §10.7). Memory growth in long-running workloads is treated as a bug and
  gated by tests.
- **Lexical scoping, definite assignment, and type-safe bindings.** Locals are
  determined per function and have one type per binding; closures capture by
  value; captured or imported bindings are read-only and checked at compile
  time; reading a possibly-uninitialized local is a compile error; caller
  frames are never visible.
- **Explicit semantics, no coercion.** No implicit numeric/string coercion;
  `int` and `float` do not mix; conditions require `bool`; equality and
  ordering require matching operand types; `boolean(x)` is the explicit
  truthiness conversion; errors are reported rather than ignored.
- **Explicit text/binary separation.** `string` is an immutable sequence of
  Unicode scalar values; `bytes` is a COW buffer of octets with integer byte
  values 0–255. Conversions between them are explicit UTF-8 operations
  (`bytes(s)`, `b.decode()`), never implicit, and byte values are range-checked
  rather than silently truncated (§4.12).
- **Explicit formatting.** Formatted strings are opt-in `f"..."` / `f'...'`
  literals with `{expr}` Display interpolation and `{{}}` literal braces;
  ordinary strings never interpolate, and there are no format specifications
  or printf verbs (§2.6).
- **A compile gate, not a heavy build system.** `lv run` always typechecks the
  whole reachable module graph before any module body runs; `lv check` runs
  the front end only; `lv build` runs the full checker plus IR/bytecode
  compilation and verification. No external compiler toolchain or daemon is
  required, and no on-disk artifact is required to run a script.
- **Didactic diagnostics.** Error messages explain the problem and, where
  useful, the fix, with source locations and expected/found types.
- **Specification fidelity.** Implementations must preserve the observable
  semantics defined in §§2–11, including diagnostics, copy-on-write behavior,
  and memory guarantees (§13).

### 1.4 Coming from Python, JavaScript, Ruby, or Lua

These are the deliberate differences a high-level-language user is most likely
to meet first. Each is a consequence of the principles above, not an accident:

- **Programs are statically checked before they run.** Every expression has a
  type. Type mismatches, undefined names, wrong arity, bad keyword names,
  invalid field/method access, non-exhaustive matches, and invalid mutations
  are compile errors. Local types are inferred; exported declarations carry
  explicit contracts (§4.13).
- **Conditions are `bool`.** `if`/`while` conditions and the operands of
  `and`, `or`, and `not` must be `bool`; truthiness of other values is not
  implicit. Use `boolean(x)` for the old truthiness conversion (only
  `false` and `none` are falsy).
- **`and` / `or` take and return booleans, not operands.** They short-circuit,
  but `a or b` cannot be used as a default-value operator. Use `T?` and an
  `if x == none` check or a `match`.
- **No implicit numeric coercion; `int` and `float` are distinct.** `1` is
  `int` and `1.0` is `float`. Arithmetic and comparisons require matching
  types; integer and float values never mix implicitly. `/` and `**` produce
  `float`; exact integer helpers live in `std.math`. Use `float(i)` and
  `integer(f)` explicitly. Runtime `type()` reports `"int"` and `"float"`
  (§4.1, §4.4, §5.2).
- **Assignment in a function is function-wide local and has one type.** Any
  bare or compound assignment to a name anywhere in a function makes that name
  local for the whole function (Python-like). Every assignment to the binding
  must have the same static type. Reading it before assignment on some path is
  a compile error, and it never mutates an enclosing function's variable.
  Mutating a module global container in place (`g.append(1)`) is allowed when
  `g` is not local. Captured bindings, imported bindings, and module namespaces
  are read-only for ordinary assignment and COW place mutation
  (§6.4, §9.3).
- **Closures capture by value at definition time.** Later reassignments in the
  defining scope are not visible to the closure. Shared mutable state between
  closures is explicit through `std.cell`: `from std.cell import cell`,
  `c = cell(0)`, `c.get()`, `c.set(v)` (§10.5).
- **There is no block scope.** `if`, `while`, `for`, and `match`
  bodies/arms share the enclosing function frame; a loop variable or pattern
  binding remains bound after the construct. Bindings assigned in different
  branches unify to a single static type.
- **Newlines terminate statements.** A newline ends a statement after a
  complete expression unless inside `()`, `[]`, or an expression `{}`, or
  the line ends with a continuation token (operator, comma, `=`, `=>`, etc.).
  Leading `.name` continues a fluent chain across lines, and `elif` / `else`
  may start a new line after `}`. A `(` or `[` on a new line does not continue
  the previous expression: `a` then `(b)` is two statements (§3.1).
- **Formatted strings are explicit.** Only `f"..."` / `f'...'` interpolate
  expressions, written `{expr}`; plain strings are never reinterpreted, so
  braces in JSON or pattern text stay literal. Use `{{}` and `}}` for literal
  braces in a formatted string. Interpolated values use Display formatting
  (`print` rules); every statically known type is displayable — no format
  specifications, conversion flags, or printf verbs (§2.6).
- **Functions have defaults and keyword arguments, but no variadics.**
  Parameters with default values must follow required parameters; defaults are
  typed and evaluated at call time, left to right, only for omitted arguments,
  and may use earlier parameters. Callers may pass keyword arguments
  (`f(timeout=30)`) after positional arguments, matched by parameter name and
  allowed in any order. Keyword names, arity, and argument types are checked
  at compile time; built-in functions, built-in methods, and host-value methods
  are positional-only, while native module functions accept keyword arguments
  when their descriptor declares parameter names and are positional-only
  otherwise. There is no `*args` / `**kwargs` or keyword-only parameter syntax
  yet (§6.3).
- **Failures are catchable; compile errors are not.** `try { ... } catch e { ... }
  finally { ... }` and `throw` handle runtime errors as `error` values with
  `.message` and `.kind`; `catch e` binds `error`, and `throw` accepts an
  `error` or a `string`. Lex/parse/type errors, load errors, and `exit()`
  are not catchable (§3.2, §6.2).
- **Methods must be called directly.** `x.method()` works; extracting
  `f = x.method` is an error. Method names, argument types, and return types
  are checked statically. Read-only methods evaluate their receiver by value,
  so they work on captured or imported values. Mutating methods of
  copy-on-write containers (lists, maps, bytes) need a mutable place;
  mutating `cell` and host-value methods act through their shared handle and
  also work on captured/imported bindings and temporaries (§7.1, §10.3,
  §10.5).
- **Map dot-calls are method calls, not key lookups.** Maps remain pure
  dictionaries: `handler.run(5)` on a map with key `"run"` is a compile-time
  method error; use `handler["run"](5)`. Keys named like map methods (for
  example `"get"`) call the built-in method, and parentheses do not bypass
  this. Records (§4.10) are the named, fixed-field data abstraction: `p.x`
  reads a declared field and unknown fields are compile errors; maps stay pure
  dictionaries.
- **Enums are nominal, closed, and matched exhaustively at compile time.**
  `enum Shape { Circle { radius: float }, Empty }` declares a sum type with
  named, typed payload fields; variants are always qualified
  (`Shape.Circle { radius: 2.0 }`), construction requires every field, and
  there are no positional payloads or methods. A `match` tests arms top to
  bottom with literal, binding, wildcard (`_`), typed binding, and nested
  variant patterns plus optional guards. The checker requires exhaustiveness
  over known variants (and `none`/`T?`); a missing arm is a compile error. A
  block arm body evaluates to `none`; use a single-expression arm to produce a
  value (§4.11, §6.6).
- **Bytes are not strings.** `bytes` (`b"..."`) is a COW sequence of octets
  that is mutable through places, distinct from the immutable Unicode
  `string`. `b[i]` is an `int` 0–255 and iteration yields `int`s;
  `b"a" != "a"`. Text conversion is explicit UTF-8 (`bytes(s)`,
  `b.decode()`), encoding errors are raised, and `print(b"hi")` shows the repr
  `b"hi"`, never raw bytes. Byte values are range-checked and never silently
  truncated (§4.12).
- **Iterators are typed and stepped explicitly.** An iterator host value of
  type `iterator<T>` advances with `next()`, which returns a typed step
  carrying `done: bool` and `value: T?` (or an equivalent typed record); while
  producing elements `done` is `false` and `value` is present, and once
  exhausted `done` is `true` with `value == none`. Check the flag, not the
  value. `for x in it { ... }` consumes `iterator<T>` values lazily, one
  element per iteration, while lists, maps, strings, and bytes still iterate a
  snapshot. Host failures raise catchable errors rather than reporting done.
  There is no `yield` generator syntax yet; if added it implements the same
  protocol (§10.3).
- **Comparisons do not chain.** `1 < 2 < 3`, `a == b == c`, `a < b == c`, and
  `x in ys in zs` are syntax errors; use parentheses (§3.3).
- **Optional values are built in.** `T?` is the built-in optional type: a
  `T` widens implicitly to `T?`, `none` inhabits every `T?`, and
  `is`/`none` checks or `match` narrow it. Missing-key APIs such as
  `map.get(k)` return `V?` (§4.13, §5.5, §7.4).
- **Async is explicit, lazy, and typed; parallel is isolates.** An
  `async function f(...) -> T` call returns `task<T>`; `await` takes
  `task<T>` and yields `T`. Nothing runs until the task is `await`ed or
  started with `std.task.spawn`, and every task is owned by the task that
  started it. Cancellation is cooperative and persistent; use
  `std.task.shield` for async cleanup that must not be interrupted. There is
  no GIL: `std.isolate.spawn` runs work in a separate isolate with its own
  heap, and values cross isolate boundaries by copy (or explicit shared
  handles), never by shared memory (§6.7, §10.7).
- **NaN cannot be a map key.** A map key that is or contains NaN raises
  `cannot use NaN as a map key` where it is not statically prevented (§4.8).
- **Containers compare structurally; functions compare by identity.** Maps
  iterate in insertion order but compare equal without regard to order.
  Records and enum values compare structurally but only within the same
  declaration and only between operands of the same static type (§4.10,
  §4.11). Cells, host values, tasks, channels, and modules compare by identity.

### 1.5 Implementation status

Levitas 0.2.0 provides the whole-graph compile gate, type syntax and checker,
split `int`/`float` runtime semantics, typed stdlib/host catalog, and gate
integration across `lv check`/`lv build`/`lv run`/`lv test`/REPL and the
public embedding API. Remaining library/tooling gaps are listed in §15.4.

---

## 2. Lexical Structure

### 2.1 Source text

A program is a sequence of Unicode characters (a UTF-8 file or REPL input).
Line numbers start at 1; column numbers start at 1 and count Unicode scalar
values (`char`s). Errors report `line:col`.

### 2.2 Whitespace and comments

- Any Unicode whitespace (`char::is_whitespace`) is skipped between tokens.
- **Line comment:** `//` through the end of the line (newline not consumed).
- **Block comment:** `/* ... */`. Block comments **nest**: each `/*` increments
  depth and each `*/` decrements it. An unterminated block comment is a lex
  error at the opening `/*` position, flagged as end-of-input (`is_eof`).

### 2.3 Keywords

These identifiers are reserved and are always keywords:

```
import    from    as      export    function  async   await   if      else
while     for     in      return    break   continue true    false
none      and     or      not       record  try     catch   finally
throw     enum    match   elif      is
```

`is` is the type-test operator (§4.13). Built-in type names (`none`,
`bool`, `int`, `float`, `string`, `bytes`, `list`, `map`, `error`,
`task`, `channel`, `cell`, `iterator`, `never`, `any`) are contextual type
identifiers: they are recognized in type positions and may still be used as
ordinary value names where no conflict exists, except that each built-in name
is shadowed by ordinary local/global bindings in expression positions.

Everything else matching the identifier rule is a variable/name.

### 2.4 Identifiers

```
ident := ( ASCII_ALPHA | '_' ) ( ASCII_ALPHANUM | '_' )*
```

Only ASCII letters, ASCII digits, and `_` are permitted. Non-ASCII characters
cannot appear in identifiers (they produce `unexpected character '…'`).

### 2.5 Number literals

Number literals are decimal with no sign (sign is a unary operator).
Levitas has two distinct numeric types, `int` (exact signed 64-bit) and
`float` (IEEE-754 double), written with distinct literal forms (§4.1, §4.4,
§5.2):

- **Integer literals** have digits `0-9` only (no decimal point, no exponent),
  have static type `int`, and are parsed as exact `i64` values. An integer
  literal outside the signed 64-bit range is a lex error:
  `integer literal out of range` (write a float literal with `.0` or an
  exponent, or use `float()`, for larger values).
- **Float literals** have a fractional part or exponent, have static type
  `float`, and are parsed as `f64`:
  - optional fractional part `.` **only when followed by a digit**. `1.`
    lexes as integer `1` followed by `.` (Dot).
  - a leading-dot literal is accepted when `.` is followed by a digit: `.5`
    is float `0.5`.
  - optional exponent `e`/`E` with optional `+`/`-`, consumed **only when
    at least one digit follows**. Thus `1e` lexes as `int` `1` then identifier
    `e`; `1e+3` is `float` `1000.0`; `1e-2` is `float` `0.01`; `1.0` is
    `float`.
- Float text is parsed with Rust `str::parse::<f64>()`; an unlikely parse
  failure falls back to `0.0`. There is no literal syntax for `inf` or `nan`
  (they can still arise via arithmetic or conversion builtins).
- No underscores or hex/binary/octal literals are supported (under
  consideration, §15.2).

### 2.6 String and bytes literals

**String literals**

Ordinary strings are delimited by double quotes `"…"` or single quotes `'…'`.
Both quote styles behave identically and never interpolate (no raw strings, no
multi-line strings; formatted strings are separate literals described below).

Supported escape sequences inside a string:

| Escape | Meaning |
|---|---|
| `\n` | newline (U+000A) |
| `\t` | tab (U+0009) |
| `\r` | carriage return (U+000D) |
| `\0` | NUL (U+0000) |
| `\\` | backslash |
| `\"` | double quote |
| `\'` | single quote |

- Any other escape is a lex error: `unknown escape sequence '\X'`.
- An unescaped newline inside a string is a lex error:
  `unterminated string (newline in string)`.
- Reaching EOF before the closing quote (including after a trailing `\`) is a
  lex error: `unterminated string`, flagged as `is_eof`.

**Bytes literals**

A bytes literal is `b"..."` or `b'...'`: the lowercase letter `b` immediately
followed by a quote (with no whitespace) starts a bytes literal; identifier
`b` elsewhere remains an ordinary identifier. It evaluates to a `bytes` value
(§4.12).

- Raw source characters inside a bytes literal must be printable ASCII
  (U+0020–U+007E). A raw non-ASCII character is a lex error:
  `non-ASCII character in bytes literal (use \xNN escapes)`; a raw control
  character (other than newline) is a lex error:
  `control character in bytes literal (use an escape)`.
- Supported escapes are `\n`, `\t`, `\r`, `\0`, `\\`, `\"`, `\'` (same
  meanings as in string literals) plus `\xNN`, where `NN` is exactly two
  hexadecimal digits (upper or lower case), denoting the byte with that
  value.
- `\x` not followed by two hexadecimal digits is a lex error:
  `invalid hex escape in bytes literal (expected two hex digits)`. Any other
  escape is `unknown escape sequence '\X'`.
- A raw newline inside a bytes literal is a lex error:
  `unterminated bytes literal (newline in bytes literal)`. Reaching EOF before
  the closing quote (including after a trailing `\`) is a lex error:
  `unterminated bytes literal`, flagged as `is_eof`.
- `\xNN` escapes are not valid in ordinary string literals, and `\u` escapes
  are not valid in bytes literals.

**Formatted string literals**

A formatted string literal is `f"..."` or `f'...'`: the lowercase letter `f`
immediately followed by a quote (with no whitespace) starts a formatted
string; identifier `f` elsewhere remains an ordinary identifier. It evaluates
to a `string` value by concatenating literal text with the Display formatting
(§4.7) of each interpolated expression:

```levitas
name = "ada"
print(f"Hello, {name}! {1 + 2}")   // Hello, ada! 3
print(f"{{literal braces}}")       // {literal braces}
```

- Literal text supports the same escapes as ordinary string literals
  (`\n`, `\t`, `\r`, `\0`, `\\`, `\"`, `\'`); any other escape is
  `unknown escape sequence '\X'`. `\xNN` and `\u` escapes are not supported in
  formatted strings.
- `{{` and `}}` in literal text produce one literal `{` or `}`. A single `{`
  starts an interpolation; a single `}` outside an interpolation is a parse
  error: `unmatched '}' in formatted string (use '}}' for a literal brace)`.
- An interpolation is `{` expression `}`. The text between the braces is lexed
  and parsed as one complete Levitas expression using the normal rules
  (whitespace allowed; strings, bytes literals, nested formatted strings,
  calls, indexing, map/record/enum construction literals, `if` expressions,
  `match` expressions, and lambdas are all allowed). Matching the closing `}`
  respects nested `()`, `[]`, `{}` of expressions and nested string/bytes
  literals; braces inside the expression are ordinary expression braces and
  are not doubled. The `{{` / `}}` escapes apply only to literal text outside
  interpolations. An interpolation with no expression (`{}`) is a parse error:
  `empty interpolation in formatted string`.
- A formatted string literal cannot span source lines; a raw newline anywhere
  before the closing quote is a lex error
  `unterminated formatted string (newline in formatted string)`, and EOF
  before the closing quote is `unterminated formatted string` (flagged
  `is_eof`). An interpolation that reaches the closing quote or EOF before its
  closing `}` is a parse error: `unterminated interpolation in formatted
  string`.
- Expressions are evaluated **left to right, exactly once**, interleaved with
  the literal text, when the formatted string is evaluated. Each value is
  converted with Display formatting (`string(value)`): strings are inserted
  raw without quotes, `int`/`float` values use §4.6, and containers, bytes, functions,
  records, enums, and other values use their §4.7 Display text. Errors raised
  by an interpolated expression propagate normally.
- There are no format specifications, conversion flags, alignment/width
  fields, or debug specifiers in formatted strings (§15.2); `{expr}`
  interpolates Display output only. `b"..."` bytes literals never interpolate.
- A formatted string literal is not a literal pattern for `match` (§6.6); only
  plain string and bytes literals are literal patterns.

### 2.7 Operators and punctuation

```
=   +=  -=  *=  /=  %=  **=   =>      .   ,   :   ;   ->   ?
+   -   *   **  /   %   &   |   ^   ~   <<  >>
and or not is                    (   )   [   ]   {   }
==  !=  <   <=  >   >=
```

Notes:

- `**` is power and `**=` is power-assign. `*=` is not confused with `**`.
- `->` appears only in type syntax (function return types and function type
  expressions). `?` appears only in type syntax as the optional suffix
  (`T?`); it is not an expression operator.
- `is` is the type-test operator in expressions (`value is T`) and typed match
  patterns (`v: T`), §4.13.
- `!` alone is **not** an operator: it is a lex error
  `unexpected character '!' (use 'not' for negation, '!=' still works)`.
  `!=` is a valid token.
- `&`, `|`, `^`, `~`, `<<`, and `>>` are bitwise operators on
  `int` values (§5.2); `and`, `or`, and `not` are boolean operators on
  `bool` values.
- Any other unrecognized character (including `@`, `#`, `$`, backtick,
  non-ASCII symbols) is `unexpected character 'X'`.
- The lexer always appends a single `Eof` token at the end of input.

### 2.8 Lex error format

`LexError` carries `msg`, `line`, `col`, and `is_eof`. Its display form is
`line:col: msg`. `is_eof` is true only for unterminated block comments and
unterminated string/bytes/formatted-string literals (including
terminated-by-EOF escapes and interpolations); false otherwise.

---

## 3. Grammar

The following EBNF is descriptive of the recursive-descent parser. Whitespace
and comments may appear between any two tokens.

```ebnf
program        := statement* EOF ;

block          := '{' ( ';'* statement )* ';'* '}' ;
;; Semicolons are ignored everywhere between statements.

statement      := fn_def
                | record_decl
                | enum_decl
                | if_stmt
                | while_stmt
                | for_stmt
                | try_stmt
                | throw_stmt
                | return_stmt
                | 'break'
                | 'continue'
                | typed_binding
                | assignment
                | expression_stmt
                | ';' ;

typed_binding  := IDENT ':' type '=' expr ;
;; Optional explicit type on a local/top-level variable binding (§4.13).

fn_def         := [ 'async' ] 'function' IDENT type_params? '(' param_list? ')' return_type? block ;
;; Only when 'function' (optionally preceded by 'async') is immediately
;; followed by IDENT.
type_params    := '<' type_param ( ',' type_param )* ','? '>' ;
type_param     := IDENT ( ':' constraint ( '+' constraint )* )? ;
constraint     := IDENT ;                       ;; Eq | Ord | Key
return_type    := '->' type ;

record_decl    := 'record' IDENT type_params? '{' typed_field_list? '}' ;
;; Only at the top level of a program or module (not inside blocks/functions).
typed_field_list := typed_field ( ',' typed_field )* ','? ;
typed_field    := IDENT ':' type ;

enum_decl      := 'enum' IDENT type_params? '{' enum_variant ( ',' enum_variant )* ','? '}' ;
;; Only at the top level of a program or module. At least one variant; variant
;; names unique in the enum; field names unique in a variant.
enum_variant   := IDENT ( '{' typed_field_list? '}' )? ;

param_list     := param ( ',' param )* ','? ;
param          := IDENT ( ':' type )? ( '=' expr )? ;
;; Parameters with defaults must follow required parameters (parser error:
;; `required parameter 'b' cannot follow parameter 'a' with a default value`).
;; Parameter names must be unique (`duplicate parameter 'a'`). Type
;; annotations are optional in the grammar only so inference can fill private/
;; local declarations; exported contracts must annotate them (§4.13).

type           := type_atom '?'? ;
type_atom      := [ 'async' ] '(' fn_type_params? ')' '->' type
                | IDENT ( '.' IDENT )* type_args?
                | 'never'
                | 'any' ;
type_args      := '<' type ( ',' type )* ','? '>' ;
fn_type_params := fn_type_param ( ',' fn_type_param )* ','? ;
fn_type_param  := IDENT ':' type ( '=' '...' )? ;
;; T? is the built-in optional type (§4.13). `= ...` marks an optional
;; parameter in a function type; function types keep parameter names for
;; keyword-call checking.

if_stmt        := 'if' expr block ( 'elif' expr block )* ( 'else' if_stmt | 'else' block )? ;
;; `elif cond block` is exactly equivalent to `else if cond block`.

while_stmt     := 'while' expr block ;

for_stmt       := 'for' for_pattern 'in' expr block ;
for_pattern    := IDENT | list_literal ;   ;; list literal must contain only
                                           ;; identifiers / nested list literals

return_stmt    := 'return' ( expr )? ;     ;; value only if on the SAME line
                                           ;; as 'return' and can start an expr

try_stmt       := 'try' block catch_clause? finally_clause? ;
catch_clause   := 'catch' IDENT? block ;
finally_clause := 'finally' block ;
;; A try statement requires at least one of catch_clause or finally_clause.
throw_stmt     := 'throw' expr ;

assignment     := target assign_op expr ;
assign_op      := '=' | '+=' | '-=' | '*=' | '/=' | '%=' | '**=' ;
target         := variable | postfix_expr      ;; postfix must parse as Index/Get
                | list_literal                 ;; only for '=', pattern of names

expression_stmt := expr ;

expr           := or_expr ;

or_expr        := and_expr ( 'or' and_expr )* ;
and_expr       := not_expr ( 'and' not_expr )* ;
not_expr       := 'not' not_expr | comparison ;
comparison     := bit_or ( ( '==' | '!=' | '<' | '<=' | '>' | '>=' | 'in' ) bit_or
                          | 'is' type )? ;
;; Non-associative: a second comparison/equality/membership/type-test operator
;; without parentheses is a parse error.
bit_or         := bit_xor ( '|' bit_xor )* ;
bit_xor        := bit_and ( '^' bit_and )* ;
bit_and        := shift ( '&' shift )* ;
shift          := term ( ( '<<' | '>>' ) term )* ;
term           := factor ( ( '+' | '-' ) factor )* ;
factor         := unary ( ( '*' | '/' | '%' ) unary )* ;
unary          := ( '-' | '~' | 'await' ) unary | power ;
power          := postfix ( '**' unary )? ;     ;; right-associative
postfix        := primary postfix_op* ;
postfix_op     := '(' arg_list? ')'
                | '[' expr ']'
                | '[' slice ']'
                | '.' IDENT ;
arg_list       := arg ( ',' arg )* ','? ;
arg            := expr | IDENT '=' expr ;
;; A keyword argument is IDENT '=' expr. Positional arguments must precede
;; keyword arguments; keyword names must be unique in one call.
slice          := [ expr ] ':' [ expr ] [ ':' [ expr ] ] ;

primary        := NUMBER | STRING | BYTES | FSTRING | 'true' | 'false' | 'none'
                | function_expr
                | arrow_function
                | construct_literal
                | match_expr
                | '(' expr ')'
                | '[' ( expr ( ',' expr )* ','? )? ']'
                | '{' ( expr ':' expr ( ',' expr ':' expr )* ','? )? '}'
                | if_expr ;

;; BYTES is a bytes literal (b"..." / b'...'); FSTRING is a formatted string
;; literal (f"..." / f'...') (§2.6).

function_expr  := [ 'async' ] 'function' IDENT? type_params? '(' param_list? ')' return_type? block ;

arrow_function := [ 'async' ] IDENT '=>' expr
                | [ 'async' ] '(' param_list? ')' '=>' expr ;
;; 'async' is only valid before 'function' or an arrow lambda. 'await' is
;; only valid at top level or inside an async function (not inside a
;; synchronous function/lambda nested in them, and not in parameter default
;; expressions); violations are parse errors (§6.7).

construct_literal := IDENT ( '.' IDENT )* '{' ( record_field ( ',' record_field )* ','? )? '}' ;
record_field   := IDENT ':' expr ;
;; Record literal or enum variant literal (§4.10, §4.11): the head is resolved
;; nominally (record type or enum type/variant); initializers are evaluated
;; left-to-right. Not recognized in a block-header expression position
;; (`if`/`while` condition, `for` iterable, `match` scrutinee,
;; `if`-expression condition); wrap it in parentheses there (§3.1, §3.3).

if_expr        := 'if' expr '{' expr '}' ( 'elif' expr '{' expr '}' )*
                  ( 'else' if_expr | 'else' '{' expr '}' )? ;
;; `elif` is `else if` sugar; the else branch is optional and evaluates to none.

match_expr     := 'match' expr '{' match_arm+ '}' ;
;; At least one arm. The `{` after the scrutinee opens the arm list; a
;; construction or map literal at the start of the scrutinee needs parentheses.
match_arm      := pattern ( 'if' expr )? '=>' arm_body ;
arm_body       := expr | block ;
;; A block arm body evaluates to none (§6.6). Arms are separated like
;; statements: a newline (or `;`) ends an arm once its body is complete.
pattern        := '_'
                | IDENT
                | IDENT ':' type
                | 'none' | 'true' | 'false'
                | NUMBER | STRING | BYTES
                | '-' NUMBER
                | variant_pattern ;
;; `IDENT ':' type` is a typed binding pattern: it matches only when the value
;; passes the runtime type test for `type`, then binds the narrowed value.
variant_pattern := IDENT ( '.' IDENT )+ ( '{' pattern_fields? '}' )? ;
pattern_fields := pattern_field ( ',' pattern_field )* ','? ;
pattern_field  := IDENT ( ':' pattern )? ;
;; In `pattern_field`, a bare IDENT is shorthand binding the field of that
;; name; omitted braces / empty braces on a variant pattern constrain no fields.
```

Type annotations are checked by the static type checker (§4.13). At a module
boundary, exported function parameters/returns and exported top-level variable
bindings are contracts and must be annotated; record fields and enum payload
fields are always annotated. Private/local functions, lambdas, and local
variables may omit annotations when inference determines a unique type.

### 3.1 Statement termination and line sensitivity

Levitas uses **newline-aware statement termination**.

- A newline ends a statement once the preceding tokens form a complete
  statement/expression.
- **Ignored newlines:** newlines inside `(...)`, `[...]`, and expression `{...}`
  (map and construction literals) are whitespace and do not terminate
  statements. Newlines inside block comments do not terminate statements.
  Newlines inside block `{...}` bodies (and match arm lists) separate
  statements or arms normally.
- **Explicit continuation:** a statement continues onto the next line when the
  current line ends with a token that requires a right operand or continuation:
  - binary/bitwise operators: `+`, `-`, `*`, `/`, `%`, `**`, `==`, `!=`, `<`,
    `<=`, `>`, `>=`, `in`, `&`, `|`, `^`, `<<`, `>>`, `and`, `or`;
  - prefix operators `not` and `await` (and unary `-`/`~` cannot end a
    complete expression);
  - assignment operators `=`, `+=`, `-=`, `*=`, `/=`, `%=`, `**=`;
  - `,`, `.`, `=>`, and `:` inside a map literal;
  - an opening delimiter `(`, `[`, or `{` whose closing delimiter has not yet
    been reached (covered by the ignored-newlines rule).
- **Fluent chains:** a `.name` or `.name(...)` beginning a new line continues
  the previous expression:
  ```levitas
  s = raw
      .strip()
      .lower()
  ```
  This is unambiguous because a bare `.ident` cannot start a statement (`.5`
  is a number literal).
- **`elif`, `else`, `catch`, and `finally`:** `elif` and `else` / `else if`
  may begin a new line after the closing `}` of an `if`/`elif` block; `catch`
  and `finally` may begin a new line after the closing `}` of a `try`/`catch`
  block.
- **Block opening:** a construct that expects a block may place its `{` on the
  next line after the header (`if cond`, `elif cond`, `while cond`, `for ...`,
  `match value`, `function` headers, `else`, `try`, `catch e`, `finally`).
- **Match arms:** arms are newline-terminated like statements: once an arm's
  `pattern [if guard] => body` is complete, a newline (or optional `;`) ends
  the arm and the next pattern begins on the next line. A trailing `=>` at the
  end of a line continues with the body on the next line. In an arm body, a
  `{` immediately after `=>` opens a block arm body, not a map literal;
  parenthesize a map literal arm body: `_ => ({})`.
- **Construction literals and blocks:** in a block-header expression position
  — the condition of `if` or `while`, the iterable of `for`, the scrutinee of
  `match`, or the condition of an `if` expression — a `{` following an
  identifier or dotted name opens the block, not a construction literal. A
  construction literal (record or enum variant) or map literal used at the
  start of such an expression must be parenthesized:
  `if (Point { x: 1 }).ok { ... }`, `match (Shape.Circle { radius: 1 }) { ... }`.
  Elsewhere construction literals need no parentheses.
- **No implicit postfix continuation across lines:** a `(` or `[` starting a
  new line does **not** continue the previous expression.
  - `a` then `(b)` on the next line is two statements (an expression statement
    `a`, then `(b)`), not a call `a(b)`.
  - `x = y` then `[a] = pair` on the next line is two statements
    (`x = y`, then destructuring assignment `[a] = pair`), not `x = y[a]`.
  - `f()` then `[0]` on the next line is two statements, not indexing `f()[0]`.
- **Leading operators do not continue a line:** putting a binary operator at
  the start of the next line (`a` newline `+ b`, `a` newline `and b`) starts a
  new statement; place the operator at the end of the previous line or wrap the
  expression in parentheses. (`a` newline `- b` is two statements; the second
  is unary negation `-b`.)
- **Semicolons** remain optional statement separators on the same line and are
  otherwise skipped.
- **`return` value rule:** `return` takes a value only if the next token is on
  the *same line* as `return` and the token can start an expression
  (`can_start_expr`). A value may **not** start with `while`, `for`, `return`,
  `break`, `continue`, `elif`, `else`, `}`, `;`, or EOF.
  `return if cond { a } else { b }`, `return match x { ... }`, and
  `return function() { ... }` **are** allowed because `if`, `match`, and
  `function` can start an expression. `return` followed by a newline returns
  `none`.
- `if`, `elif`, `while`, `for`, `else`, and `function` **statements** always use
  braced blocks. There is no standalone block statement: `{ ... }` in
  expression position is a map literal.

### 3.2 Statement details

- **Function definition statement** `function name(params) -> R { body }` or
  `async function name<T>(params) -> R { body }`: recognized only when
  `function` (or `async function`) is followed by an identifier. Defines
  `name` in the current binding scope (innermost function frame's locals, or
  globals at top level) as a function value that captures visible locals by
  value. Type parameters and parameter/return annotations are checked
  statically; exported functions must annotate every parameter and the return
  type (§4.13). If `function` is not followed by an identifier in statement
  position, it is parsed as an expression statement containing a function
  expression. Async function definitions obey §6.7.
- **Record declaration statement** `record Name<T> { field: Type, ... }`:
  allowed only as a direct top-level statement of a program or module (and in
  the REPL root module); inside a function or any nested block it is a parse
  error (`record declarations are only allowed at the top level`). Every
  field has a required type annotation. Field names must be unique
  (`duplicate field 'x' in record Name`, a parse error). The declaration
  introduces a nominal type name and its record constructor (with inferred
  generic arguments at construction); the name is not an ordinary mutable
  value. Like other top-level declarations it is exported under the §9.3
  visibility rules and its checked field types are part of the module
  interface (§4.10).
- **Enum declaration statement** `enum Name<T> { Variant { field: Type }, Nullary }`:
  allowed only as a direct top-level statement of a program or module (and in
  the REPL root module); inside a function or any nested block it is a parse
  error (`enum declarations are only allowed at the top level`). At least one
  variant is required (`enum declaration must declare at least one variant`).
  Variant payload fields require type annotations. Variant names must be
  unique (`duplicate variant 'V' in enum Name`); field names must be unique
  within a variant (`duplicate field 'f' in variant Name.V`); all are parse
  errors. The declaration introduces a nominal type name and qualified variant
  constructors; the name is not an ordinary mutable value. Its checked variant
  signatures are exported with the module (§4.11).
- **Typed binding statement:** `name: Type = expr` declares/assigns a binding
  with an explicit type annotation; `expr` must have that type (after
  widening `T` to `T?` where the annotation is optional). Inside a function
  the name is function-wide local by assignment rules. Without an annotation,
  the local's type is inferred. Top-level exported bindings require the
  annotation (§4.13).
- **`if` statement:** `elif cond { ... }` is exactly equivalent to
  `else if cond { ... }`, and both may be mixed in one chain. Each condition
  must have type `bool` and is evaluated only when all previous conditions were
  false; there is no truthiness conversion. Chained blocks share one closing
  `}` (C/JS style). Flow facts from `x is T`, `x != none`, and `x == none`
  narrow the corresponding local in the guarded branch.
- **`match` statement:** `match value { ... }` used as a statement is the
  match expression (§3.3, §6.6) with its result discarded. Arm bodies may be
  expressions or blocks; a block arm executes statements and evaluates to
  `none`. The checker requires exhaustive coverage or reports a compile
  error (§6.6).
- **`for` statement:** supports `for x in iterable { }` and destructuring
  patterns `for [a, b] in iterable { }`, including arbitrarily nested list
  patterns `for [a, [b, c]] in iterable { }`. The pattern after `for` is
  parsed as a single list literal (or identifier) so the loop's `in` is not
  consumed as the membership operator. The iterable must be a `list<T>`,
  `map<K, V>`, `string`, `bytes`, or `iterator<T>` host value, and the
  loop pattern binds the corresponding element type (§6.1, §10.3, §4.12).
  Invalid pattern syntax produces `invalid loop pattern (expected a name or
  [names])` (line = pattern token line, col 1 in the error object).
- **`break` / `continue`:** allowed syntactically anywhere; outside a loop
  they are compile-time errors (`'break' outside a loop`,
  `'continue' outside a loop`), §6.2.
- **`try` / `catch` / `finally`:** `try` must have at least one `catch` or
  `finally` clause. The `catch` binding is optional: `catch e { ... }` binds
  the caught error value to `e` with static type `error` in the current
  function frame; `catch { ... }` discards it. `finally` always runs on
  every exit path (normal completion, thrown/raised error, `return`, `break`,
  `continue`). Control flow executed inside `finally` overrides any pending
  completion. Errors raised in a `catch` body are not caught by the same
  `catch`; errors raised in `finally` replace any pending error/control flow.
- **`throw`:** `throw expr` raises an error and has static type `never`
  (control does not continue past it). The operand must have static type
  `error` (re-raised unchanged) or `string` (wrapped into an `error` with
  kind `"user"`); anything else is a compile-time error. `throw` is a
  statement, not an expression.
- **Error values:** runtime failures and `throw` produce error values with
  static type `error`: `type(e) == "error"`, `string(e)` is the message, and
  `e.message` (string) and `e.kind` (string category, e.g. `"type"`,
  `"index"`, `"key"`, `"zero_division"`, `"undefined"`, `"arity"`,
  `"immutable"`, `"io"`, `"host"`, `"parse"`, `"value"`, `"user"`,
  `"task"`, `"channel"`, `"cancelled"`) are read-only. Error values are
  immutable and compare structurally by `(kind, message)` (§4.4).
- **Assignment statement:** an expression parsed first; if the following token
  is an assignment operator it becomes an assignment. Allowed targets:
  - a variable (`x`);
  - an index or attribute chain (`a[i]`, `a.b`, `a[0].b[i]`, ...); the
    parser accepts any syntactically Index/Get expression, but the chain must
    be rooted at a variable (see §6.5);
  - a list literal of names/nested list literals, **only with plain `=`**
    (destructuring assignment).
  Otherwise the parser reports `invalid assignment target`.
  Compound assignment operators are `+=`, `-=`, `*=`, `/=`, `%=`, `**=`;
  the target/operand types must satisfy §5.2 exactly as for the binary form.
  Assignment is a statement and does not produce a value. Assigning a value
  incompatible with the binding's established type, assigning to a captured or
  imported binding, or mutating a read-only COW place is a compile-time error.
- **Expression statement:** evaluates an expression and discards its value
  (except in the REPL, where the final expression statement's value is
  displayed; see §12.3).

### 3.3 Expression details

- **Precedence, lowest to highest:**
  1. `or` (left-associative, short-circuiting; `bool` operands and result)
  2. `and` (left-associative, short-circuiting; `bool` operands and result)
  3. `not` (prefix, right-recursive; binds **looser** than comparisons, so
     `not a == b` means `not (a == b)`; operand must be `bool`)
  4. `==`, `!=`, `<`, `<=`, `>`, `>=`, `in`, and `value is Type`
     (**non-associative**: all share one precedence level, and chaining
     requires parentheses)
  5. `|` (left-associative, `int`)
  6. `^` (left-associative, `int`)
  7. `&` (left-associative, `int`)
  8. `<<`, `>>` (left-associative, `int`, shift count must be `int`)
  9. `+`, `-` (left-associative; numeric matching-type or supported
     concatenation, §5.2)
  10. `*`, `/`, `%` (left-associative; `/` produces `float`)
  11. Unary `-`, `~`, and `await` (prefix, right-recursive; `**` binds
      **tighter** than unary on its left, so `-2 ** 2` is `-(2 ** 2) = -4`, while
      unary binds tighter than `**` on its right, so `2 ** -1` is `2 ** (-1)`;
      `--x` is allowed; `~` is bitwise NOT and requires `int`; `await`
      requires `task<T>` and yields `T`, §6.7)
  12. `**` (right-associative: `2 ** 3 ** 2 = 2 ** (3 ** 2) = 512`; its right
      operand is parsed as unary, so `2 ** -1` is valid; result is always
      `float` and operands must have the same numeric type, §5.2)
  13. Postfix: calls, indexing/slicing, `.name` attribute access (left-to-right
      chaining, e.g. `f(x)[0].name.y`)
  14. Primary literals, grouping, lists, maps, functions/lambdas, if-expressions,
      match-expressions

  There is **no unary plus** (`+5` is a parse error) and no ternary `?:`
  operator (use `if`-expression). Comparison operators do not chain:
  `1 < 2 < 3`, `a == b == c`, `a < b == c`, `x in ys in zs`, and
  `x is int is float` are syntax errors; write parenthesized forms.
- **Type-test expression:** `value is Type` evaluates to `bool` at runtime
  and narrows `value` in flow-sensitive branches (`if value is int { ... }`).
  It is permitted on `any` (and on unions with `none`/`T?`); testing a value
  against an unrelated type is a compile-time error when statically known
  impossible. Typed match patterns `v: Type` perform the same test and bind
  the narrowed value.
- **`if` expression:** `if cond { expr } elif cond { expr } else { expr }`
  (`elif` is equivalent to `else if`). Each branch contains exactly **one
  expression** (not a statement block; no semicolons). Every condition must
  have type `bool`. Branch expressions must unify to one type; an omitted
  `else` contributes `none`, so a two-way result with a missing branch has
  type `T?` where `T` is the present branch type. Conditions are evaluated in
  order only until one is true; only the selected branch's expression is
  evaluated.
- **`match` expression:** `match scrutinee { pattern [if guard] => body ... }`
  (§6.6). The scrutinee is evaluated once; arms are tested top to bottom and
  the first matching arm whose guard (if any) is true is selected. An arm body
  is an expression or a `{ ... }` block; a block arm evaluates to `none`
  (blocks never produce values in Levitas — use an expression arm to produce a
  value). At least one arm is required (`match requires at least one arm`).
  The checker requires exhaustiveness (wildcard/binding or all enum/`T?`
  cases); a match on `any` requires a wildcard/binding arm. A reachable
  no-match is a runtime error only at an `any` boundary (§6.6).
- **Function expressions:** `[async] function [name]<...>(params) -> R { body }`.
  The name is optional. A named function expression binds its own name inside
  its call frame (usable for recursion) but does **not** define that name in the
  enclosing scope. An `async` function expression is an async function
  (§6.7). Parameter/return annotations may be omitted where inference succeeds;
  recursive local functions require them.
- **Arrow functions (lambdas):** `[async] x => expr`, `[async] (x: int, y: int = 0) => expr`,
  or `[async] () => expr` (zero or more parameters, optional types and default
  values; `async` marks an async arrow function, §6.7). The body is a single
  expression, desugared to `{ return expr }`; arrows have no block body, so a
  multi-statement callback is written as a function expression
  (`function() { ... }`). An arrow is recognized after `IDENT` immediately
  followed by `=>`, or when a parenthesized parameter list is immediately
  followed by `=>` (matching parentheses are scanned; only the matching `)`
  followed by `=>` triggers arrow parsing); `async` before either form marks
  it async. Parenthesized arrow parameters follow §6.3; unannotated lambda
  parameters infer from the expected function type or from the body, and an
  ambiguous unannotated parameter is a compile error.
- **`await` expressions:** `await expr` evaluates `expr` (which must have type
  `task<T>`) and waits for its completion, yielding `T` (§6.7). `await` is
  permitted in top-level code (script, module, or REPL) and inside async
  functions, including nested blocks and expressions; it is a parse error
  inside a synchronous function or lambda or in any parameter default
  expression.
- **List literals:** `[a, b, c]`, empty `[]`, optional trailing comma. All
  elements must unify to one element type `T`, giving `list<T>`; an empty
  literal gets a fresh element type variable resolved by context/uses, and an
  unresolvable one is a compile error requiring annotation.
- **Map literals:** `{k: v, ...}`, empty `{}`, optional trailing comma. All
  keys unify to a `Key`-constrained type `K` and all values to `V`, giving
  `map<K, V>`; empty/unresolved literals require context or annotation. Keys
  are arbitrary expressions evaluated left-to-right; duplicate equal keys keep
  the first key's position and take the last value.
- **Bytes literals:** `b"..."` / `b'...'` produce `bytes` values (§2.6,
  §4.12).
- **Formatted string literals:** `f"..."` / `f'...'` evaluate to `string`
  (§2.6). Every statically known type has Display, so interpolation accepts
  any statically known operand; `any` must be narrowed before interpolation.
  They are expressions, not literal patterns.
- **Call arguments:** `f(a, b)`, zero or more arguments, optional trailing
  comma. A keyword argument has the form `name = expr` and must follow all
  positional arguments: `f(1, timeout=30, retries=2)`. Keyword arguments may
  be listed in any order relative to each other, each keyword name may appear
  at most once (`duplicate keyword argument 'timeout'`), and no positional
  argument may follow a keyword argument (`positional argument follows keyword
  argument`) — both are parse errors. Arity, keyword names, duplicate/missing
  arguments, and argument types are checked statically against the callee's
  type; errors at the value level use the callee's declared parameter names
  and types.
- **Slicing:** `obj[start:stop]`, `obj[start:stop:step]`; any part may be
  omitted: `obj[:]`, `obj[start:]`, `obj[:stop]`, `obj[::step]`,
  `obj[start::step]`, `obj[::]`. `obj[expr]` without a colon is indexing.
  Explicit bounds/step must have type `int`; the result has the same
  container type.
- **Construction literals:** `Head { field: value, ... }` constructs a record
  (§4.10) or an enum variant (§4.11). Examples: `Point { x: 1, y: 2 }`,
  `shapes.Point { x: 1, y: 2 }`, `Shape.Circle { radius: 2.0 }`,
  `shapes.Shape.Circle { radius: 2.0 }`. The dotted head is resolved as a
  nominal type/variant path (not evaluated as an ordinary value) at compile
  time; generic arguments are inferred from field expressions. Initializer
  expressions are evaluated left-to-right in source order; every required
  field must appear exactly once, in any order, with an optional trailing
  comma; the result stores fields in declaration order. Compile-time errors
  cover unknown type/variant/field, duplicate or missing field, wrong field
  type, and unresolved generic parameters. A construction literal is not
  recognized directly in block-header expression positions (§3.1); parenthesize
  it there: `if (Point { x: 1 }).x > 0 { ... }`,
  `match (Shape.Circle { radius: 1.0 }) { ... }`.
- **Attribute access:** `obj.name` requires `name` to be an identifier.
  `obj.name` as the direct callee of a call (`obj.name(args)`) is dispatched
  as a method call; otherwise it reads a map key (for `map<string, V>`),
  a record field, or a nullary enum variant on an enum type path (§5.5).
  Existence and result types are checked statically.

---

## 4. Values and Types

Levitas is statically typed. Every expression has a compile-time type checked
over the whole reachable module graph before execution; types are erased before
bytecode runs, so runtime values keep the compact handle representation and
value semantics described below. §4.13 defines the static type system.

### 4.1 Type summary

| Type | `type()` result | Literal / construction | Notes |
|---|---|---|---|
| `none` | `"none"` | `none` | Also inhabits every `T?` |
| `bool` | `"bool"` | `true`, `false` | Conditions/boolean operators require `bool` |
| `int` | `"int"` | integer literals, `integer(x)` | Exact signed 64-bit integer (§4.6) |
| `float` | `"float"` | float literals, `float(x)` | IEEE-754 double (§4.6) |
| `string` | `"string"` | `"…"`, `'…'` | Immutable Unicode scalar sequence |
| `bytes` | `"bytes"` | `b"…"`, `b'…'`, `bytes(x)` | COW octet buffer, mutable through places |
| `list<T>` | `"list"` | `[...]` | COW sequence, mutable through places |
| `map<K, V>` | `"map"` | `{k: v, ...}` | COW ordered dictionary; `K: Key` |
| `(x: T, ...) -> R` | `"function"` | `function…`, `… => …` | Named parameters keep keyword-call checks |
| `async (x: T, ...) -> R` | `"function"` | async function/lambda | Calling returns `task<R>` |
| `error` | `"error"` | runtime failures, `catch` binding | Immutable `.message`/`.kind` |
| `cell<T>` | `"cell"` | `std.cell.cell` | Explicit shared mutable box |
| `task<T>` | `"task"` | async call, `std.task.*` | One-shot shared-handle task |
| `channel<T>` | `"channel"` | `std.channel.channel` | Shared thread-safe bounded queue |
| `iterator<T>` | `"host"` | host iterator | Typed lazy iteration step |
| `host` / named host types | `"host"` or declared name | host values | Opaque; nominal type per host type |
| `Name` record/enum | declared name, e.g. `"Point"` | `Name { ... }`, `Enum.Variant` | Nominal, optional generic parameters |
| `T?` | underlying runtime value | `none` or a `T` | Built-in optional; `T` widens to `T?` |
| `never` | — | `throw`, `exit()` | Bottom type; no values |
| `any` | any | boundary values only | Boundary-only dynamic type; explicit narrowing |
| module namespace | `"module"` | `import` | Compile-time checked export interface |

Builtin functions are values with function types (§8); `type()` reports
`"function"` for both user functions and builtins. Integers and floats are
distinct static and runtime types: `1` is `int`, `1.0` is `float`, and they
never coerce implicitly or compare equal. Type names are compile-time
constructs; records/enums do not create first-class runtime type values.
Built-in prelude generic records (fields are public and typed):
`Pair<A, B> { first: A, second: B }`,
`IteratorStep<T> { done: bool, value: T? }`, and
`RecvResult<T> { done: bool, value: T? }` (§7.4, §8, §10.3, §10.7).

### 4.2 Truthiness

At runtime, only two values are falsy: `false` and `none`. Everything else
is truthy. The static language uses truthiness only through the explicit
builtin `boolean(x)`:

- `if`/`elif`/`while` conditions, `if`-expression conditions, `match`
  guards, and operands of `and`, `or`, `not` must have static type `bool`;
  non-boolean conditions are compile-time errors.
- `boolean(x)` accepts any statically known type and returns `bool`
  according to the runtime truthiness rule (only `false` and `none` false).
- `a and b` / `a or b` require `bool` operands, short-circuit, and always
  return `bool`.

### 4.3 Value semantics / copy-on-write

- Every value behaves as a cheaply copied handle with copy-on-write mutation:
  a list, map, record, or bytes is cloned only when its current storage is
  shared.
- Assigning a variable, passing an argument, returning a value, storing into a
  container, and capturing a variable all copy the handle. Therefore:
  ```levitas
  a = [1, 2]
  b = a
  b.append(3)      // b is [1, 2, 3]; a is still [1, 2]
  b[0] = 99        // a is still [1, 2]
  ```
- Nested structures behave the same way through **places**: mutating
  `a[0].append(x)` or `a[0][1] = v` first path-copies every shared ancestor on
  the path from the root variable, so no other alias observes the change.
- `x.copy()` returns a handle clone (same value; later mutation through either
  variable copies due to sharing). There is no structural deep-copy operation
  needed or exposed; equality is structural.
- Strings, error values, and enum values are completely immutable; there is no
  in-place string/error/enum mutation.
- **Explicit shared handles:** `cell`, `task`, and `channel` values and
  `host` values are shared handles, not copy-on-write containers. Assigning,
  passing, capturing, or calling `copy()` on a cell/task/channel copies the
  handle to the same shared object; `c.set(v)` mutates the cell's interior and
  is visible through every alias (§10.5), a task's state is shared by all
  handles to it (§6.7), and a channel's queue is shared by all handles to it
  (§10.7). Host values follow §10.4. Copying a list or map that contains a
  cell/task/channel/host handle copies only the container; the handle still
  points to the same shared object.

### 4.4 Equality (`==`, `!=`)

`==` and `!=` compare values structurally at runtime. Statically, both
operands must have the same type; comparing values of different static types is
a compile-time error. Generic type parameters used with `==`/`!=` require the
`Eq` constraint (§4.13). Values of different runtime types are never equal at
the `any` boundary once narrowed to a common type:

- `none == none` is true.
- `bool`: by value.
- `int`: exact `i64` equality. `float`: IEEE equality (`-0.0 == 0.0` true,
  `NaN != NaN`). `int` and `float` never compare equal.
- `string`: by content.
- `bytes`: by content — same byte sequence. Bytes are never equal to
  strings, lists, or other types.
- `list<T>`: same length and element-wise equal (recursively).
- `map<K, V>`: same number of pairs and every key of the left map has an
  equal key in the right map with an equal value (**order-insensitive**). Keys
  that are or contain NaN are rejected (§4.8).
- `record`: structurally — same nominal record declaration and field-wise
  equal values (recursively). A record is never equal to a map, list, enum, or
  a record of another declaration. Records satisfy `Eq` when all fields do.
- `enum`: structurally — same nominal enum declaration, same variant, and
  field-wise equal values (recursively). It satisfies `Eq` when all payload
  field types do.
- `T?`: `none == none` true; when both are present `T` values, compare the
  payload with `T`'s equality; `none` never equals a present `T`.
- `task`, `channel`, `cell`, `host`: handle identity (host types may opt
  into value equality consistently with map keys, §10.3).
- `error`: structurally by `(kind, message)` (§3.2).
- `function`: **reference identity**. Only aliases/copies of the exact same
  function value are equal; two separately evaluated function expressions are
  not equal even with identical bodies. `copy()` returns the same reference.
- builtin function values: equal when the builtin names are equal.
- `module`: namespace identity (§9.4).
- `!= ` is the negation of `==`.
- Map keys may be any `Key` value except a value that is or contains NaN, and
  are compared using this same equality.

### 4.5 Ordering (`<`, `<=`, `>`, `>=`, `min`, `max`, `sort`)

- Ordering requires both operands to have the same type. Concrete orderable
  types are `int`, `float`, `string` (lexicographic by Unicode scalar order),
  and `bytes` (lexicographic by byte value 0–255). Comparing any NaN raises
  `cannot compare NaN`.
- `int` and `float` never mix in ordering; converting requires an explicit
  `float(i)`.
- Generic type parameters used with ordering require the `Ord` constraint
  (§4.13). `float` satisfies `Ord` with NaN raising the runtime error above.
- Records, enums, containers, and all other types are not orderable; misuse is
  a compile-time error.
- Comparison, equality, membership, and `is` operators are
  **non-associative** (§3.3): `1 < 2 < 3`, `a == b == c`, `a < b == c`,
  `x in ys in zs`, and `x is int is float` are syntax errors requiring
  parentheses. There is no chained-comparison semantics.

### 4.6 Number formatting

`format_number`:

- `int` values format as decimal integers with no decimal point.
- Float `0.0` (including `-0.0`) formats as `"0"`.
- Finite floats with an integral value format without a trailing `.0`
  (`4 / 2` is float `2.0` and prints `2`; `string(1.0) == "1"`).
- Other floats format with Rust's `Display` for `f64` (shortest round-trip
  decimal representation; `inf`, `-inf`, `NaN` as printed by Rust).

### 4.7 Display vs repr

**Display** (used by `print`, `string()`, formatted-string interpolation
`f"{x}"`, `join()`, and top-level elements):

| Value | Display |
|---|---|
| `none` | `none` |
| `true` / `false` | `true` / `false` |
| `int` / `float` | `format_number(n)` |
| `string` | raw contents, no quotes |
| `bytes` | repr form: `b"hi\n"`, `b"\x00\xff"` |
| `list` | repr form: `[elem, elem]` |
| `map` | repr form: `{key: value}` |
| named function | `<fn name>` |
| anonymous function | `<function>` |
| builtin | `<builtin name>` |
| record | repr form: `Point { x: 1, y: 2 }` |
| enum value | repr form: `Shape.Circle { radius: 2.0 }`, `Color.Red` |
| task | `<task>` |
| channel | `<channel>` |

**Repr** (used inside containers and for REPL results):

- string: Rust debug quoting, e.g. `"hi"`, with escapes (`\"`, `\\`, `\n`,
  `\r`, `\t`, `\0`, `\u{...}` for other control characters as Rust
  `{:?}` produces);
- bytes: `b"` followed by each byte in order, then closing `"`: newline
  (0x0A), carriage return (0x0D), and tab (0x09) as `\n`, `\r`, `\t`;
  backslash (0x5C) as `\\`; double quote (0x22) as `\"`; other bytes in
  0x20–0x7E as the ASCII character; every other byte (0x00–0x1F, 0x7F,
  0x80–0xFF) as lowercase `\xNN`. Examples: `b"hi"`, `b"hi\n"`,
  `b"\x00\xff"`, `b""`. Display uses the same text;
- list: `[` + elements' repr joined by `", "` + `]`;
- map: `{` + `key_repr: value_repr` joined by `", "` + `}` (insertion order);
- record: `Name {` + `field: field_repr` pairs joined by `", "` in
  declaration order + `}` (with a single space after `{` and before `}`); a
  zero-field record renders as `Name {}`. Field values use repr, so strings
  are quoted, e.g. `Point { x: 1, y: 2 }`, `User { name: "ada" }`. Display
  uses the same text;
- enum value: `Name.Variant {` + `field: field_repr` pairs joined by `", "` in
  declaration order + `}` (with a single space after `{` and before `}`); a
  zero-field variant renders as `Name.Variant` with no braces. Field values
  use repr, so strings are quoted, e.g. `Shape.Circle { radius: 2.0 }`,
  `Color.Red`. Display uses the same text;
- all other types use Display.
- Examples: `[1, 2, 3]`, `{"k": [1, 2]}`, `[]`, `{}`.
- `error`: Display is the message; Repr is a readable `error("KIND", "MESSAGE")`.
- `cell`: Display and Repr are always the atomic `<cell>`; they never descend
  into the cell's contents, so cycles such as `c.set([c]); print(c)` are safe.
- `host`: Display is declared by the host type (default `<host TYPE>`); Repr
  follows Display unless the type declares otherwise.
- `task`: Display and Repr are always `<task>` and never descend into task
  state or results.
- `channel`: Display and Repr are always `<channel>` and never descend into
  queued values.
- `module`: `<module DOTTED_NAME>` (§9.4).

### 4.8 Maps: insertion order

A `map<K, V>` is an ordered collection of `(K, V)` pairs; `K` must satisfy
the compiler-known `Key` constraint (§4.13).

- Iteration (`for k in map`), `keys()`, `values()`, `items()`, repr, and
  equality-agnostic storage all expose private **first-insertion order**.
- Replacing the value of an existing equal key **keeps that key's original
  position**.
- Adding a new key appends it at the end.
- Duplicate keys in a map literal are folded left-to-right: the first
  occurrence fixes position, later values replace the value. All keys must
  unify to `K`.
- **NaN keys are rejected.** A key that is NaN, or is a list, map, record, or
  enum value containing NaN recursively (in any field), raises
  `cannot use NaN as a map key`. The check applies to map literals, index
  lookup/assignment, place mutation, membership (`in`), and every map method
  taking a key (`get`, `set`, `has`/`contains`, `pop`/`remove`). It is a
  deep scan performed only on key operations. Records and enum values satisfy
  `Key` when their field types satisfy `Key`; runtime NaN rejection remains
  for `float`-containing keys.
- **Bytes keys:** `bytes` satisfies `Key`; key equality and hashing use byte
  content (§4.4, §4.12).
- **No mixed numeric keys:** `int` and `float` are distinct types. A
  `map<int, V>` is looked up with `int` keys and `map<float, V>` with
  `float` keys; `1` and `1.0` never compare equal (§4.4).

### 4.9 Strings: Unicode

- String length, indexing, slicing, `find()`, and iteration operate on
  **Unicode scalar values (`char`)**, not bytes.
- A string index or iteration step yields a one-character string.
- `upper()`/`lower()` use Rust's full Unicode case mapping.

### 4.10 Records

Records are named, fixed-field data values with copy-on-write value semantics.
They are declared at the top level with typed fields and optional generic
parameters, and constructed with a record literal (§3.2, §3.3):

```levitas
record Point {
    x: int,
    y: int,
}

record Box<T> { value: T }

p = Point { x: 1, y: 2 }
q: Point = p
q.x = 3            // p is still Point { x: 1, y: 2 }
b = Box { value: "hi" }      // b: Box<string>
```

**Declaration and nominal typing**

- `record Name<T: Constraint> { a: A, b: B }` declares a nominal record
  type. Fields are comma-separated `name: Type` entries with an optional
  trailing comma; declaration order is field order. Field names must be unique
  within a declaration (`duplicate field 'a' in record Name`). A record may
  have zero fields (`record Empty {}`).
- Two record values have the same type only when constructed from the same
  declaration with the same type arguments. Generic records are instantiated
  by inference at construction or explicitly in type annotations
  (`Box<string>`).
- Record declarations are allowed only at the top level of a program or
  module (§3.2). The declaration name is exported under the §9.3 visibility
  rules and its field types form part of the checked module interface. It is
  not reassignable and is not a first-class runtime value; `type()` is not
  applied to type names.
- A record type satisfies `Eq`/`Ord`/`Key` structurally when its field
  types satisfy the corresponding constraints (records are never `Ord`).

**Construction**

- `Name { field: value, ... }` or a dotted module path
  (`shapes.Point { ... }`) creates a record value. The head is resolved
  nominally at compile time; field initializers are evaluated left-to-right in
  source order.
- Every declared field must be given exactly once. Missing, unknown, and
  duplicate fields are compile errors; field value types must match the
  declared field types (with `T` widening to `T?` when applicable). Fields
  may be listed in any order; the value stores them in declaration order.
- A record literal is not recognized directly at the start of a block-header
  expression; parenthesize it there:
  `if (Point { x: 1 }).x > 0 { ... }` (§3.1).

**Access, mutation, and value semantics**

- `p.x` reads the declared field `x` with its declared type; reading an
  undeclared field is a compile error.
- `p.x = v` and compound forms (`p.x += v`) are ordinary place assignments
  (§6.5): they path-copy shared records and ancestors so aliases stay isolated,
  descend through nested containers and records (`p.pos.x = v`), and obey the
  read-only captured/imported binding rules. Assignment must preserve the
  field's static type.
- Records are COW values like lists and maps: assignment, argument passing,
  returns, storage, and closure capture copy the handle; mutation through a
  place clones the shared record (and any shared ancestors) first. Records
  hold no interior mutability and cannot create reference cycles by
  themselves; as ordinary values they add no collector cost. A record that
  contains a shared handle can lie on a shared-handle cycle, so the scoped
  collector traces record fields when reachable from a shared handle (§10.4,
  §10.5).
- Records are pure data. They are not iterable, indexable, or sliceable, have
  no length, and are not orderable; such uses are compile errors. `p.copy()`
  returns a handle clone and is the only method record values accept.
  A function stored in a field is called as `(p.callback)(args)` or through a
  variable, never as `p.callback(args)`.
- `==` compares records structurally within the same nominal type and
  requires `Eq`; records are valid map keys when all field types are `Key`
  and no value contains NaN (§4.4, §4.8).
- Display and Repr are `Name { field: value, ... }` in declaration order with
  field values in repr form, e.g. `Point { x: 1, y: 2 }`; a zero-field
  record renders as `Name {}`. `type(p)` returns the declared record name.

### 4.11 Enums

Enums (sum types) are named, tagged data values with copy-on-write value
semantics. Like records they are declared at the top level with typed fields
and optional generic parameters, and are pure data:

```levitas
enum Shape {
    Circle { radius: float },
    Rect { width: float, height: float },
    Empty,
}

enum Tree<T> {
    Leaf { value: T },
    Node { left: Tree<T>, right: Tree<T> },
}

s = Shape.Circle { radius: 2.0 }
t = Tree.Leaf { value: 1 }
```

**Declaration and nominal typing**

- `enum Name<T> { ... }` declares a nominal enum type. Variants are
  comma-separated identifiers with an optional trailing comma, and at least one
  variant is required (`enum declaration must declare at least one variant`).
  A variant is either nullary (`Empty`) or carries typed fields
  (`Circle { radius: float }`). Variant names must be unique within the
  declaration and field names unique within a variant. Declaration order is
  variant order and field order.
- Enum declarations are allowed only at the top level of a program or module
  (§3.2). The declaration name is exported under §9.3 and its variant
  signatures form part of the checked module interface. It is not reassignable
  and is not a first-class runtime value.
- Types are nominal and may be recursive (`Tree<T>` above); recursive
  payload types are resolved through the declaration's nominal identity and
  need no forward declarations.
- An enum type satisfies `Eq`/`Key` when every payload field type does; enums
  are not `Ord`.

**Variants and construction**

- Variants are reached through the enum type path: `Color.Red`,
  `Shape.Circle { radius: 2.0 }`, `shapes.Shape.Circle { ... }`. No variant
  name is added to module scope. Generic arguments are inferred from the
  construction fields or taken from the expected type.
- A **nullary variant** is an ordinary enum value; a zero-field variant may
  also be written with empty braces (`Color.Red {}`), which constructs the
  same value.
- A **payload variant** is constructed with `Type.Variant { field: value, ... }`.
  Every declared field must be given exactly once, in any order; field
  expressions are evaluated left-to-right and checked against field types.
  Missing, unknown, duplicate fields, wrong types, or unknown
  variants/type arguments are compile errors. Fields are never defaulted.
- Reading a payload variant path without a construction literal
  (`f = Shape.Circle`) is a compile error: payload variants are not
  first-class constructor values. A nullary variant read yields its enum
  value.

**Immutability, access, and pattern matching**

- Enum values are immutable pure data. Direct field reads on an enum value are
  compile errors even when the value's variant declares that field
  (`cannot access '.radius' on enum Shape (match the value to extract its
  fields)`); place assignment through an enum value is rejected as well.
  Payload fields are extracted only by `match` (§6.6).
- `match` is checked statically: listed variant patterns must belong to the
  scrutinee's enum type, pattern fields must exist with compatible types, and
  exhaustiveness over all variants (accounting for guards conservatively) is
  required unless a wildcard/binding arm covers the rest (§6.6). A nonexhaustive
  enum match is a compile error.
- Records and enums hold no interior mutability; when reachable from a shared
  handle the scoped collector traces their fields like other containers
  (§10.4, §10.5).

**Equality, map keys, and display**

- `==` compares enum values structurally within the same nominal type and
  variant, requiring `Eq` for payloads. An enum value is never equal to a
  value of another variant, declaration, record, map, or list.
- Enum values satisfy `Key` when all payload field types do and no payload
  contains NaN; key equality and hashing use declaration identity, variant, and
  field values (§4.8).
- Display and Repr are `Name.Variant { field: value, ... }` in declaration
  order, or `Name.Variant` for a nullary variant, e.g.
  `Shape.Circle { radius: 2.0 }`, `Color.Red`. `type(v)` returns the
  declared enum name.

### 4.12 Bytes

`bytes` is a sequence of octets (0–255) with copy-on-write value semantics,
mutable through places like `list`. It is distinct from the immutable Unicode
`string` (§4.9):

```levitas
data = b"\x89PNG\r\n\x1a\n"
print(data[0])                 // 137
print(data[1:4])               // b"PNG"
print(data.hex())              // 89504e470d0a1a0a
print(bytes("héllo").hex())    // 68c3a96c6c6f
print(b"hi".decode())          // hi
print(b"\xff".decode())        // error: invalid UTF-8 at byte 0
```

**Type and value semantics**

- `type(b) == "bytes"`. `data[0]` has static type `int`. Bytes are a leaf
  value (they contain no nested Levitas values), so they cannot participate in
  reference cycles and add no collector cost (§10.4, §10.5).
- Bytes are COW values like lists: assigning, passing, returning, storing,
  and capturing copy the handle; mutating a bytes value through a place
  (`b[0] = v`, `b.append(x)`, ...) path-copies it first so aliases never
  observe the change (§4.3, §6.5, §7.1). Mutating through a captured/imported
  binding is a compile-time read-only error.
- Equality is by content (`b1 == b2` iff both are bytes with identical byte
  sequences). Bytes are never equal to strings, lists, or other types.
  Ordering between bytes is lexicographic by byte value 0–255 (§4.5). Bytes
  satisfy `Key` with content-based equality and hashing (§4.8) and may be
  used with `min`/`max`/`sort` (§7.2).
- Bytes have no Unicode operations and never convert implicitly to or from
  strings or lists.

**Literals and construction**

- `b"..."` and `b'...'` bytes literals (§2.6) produce bytes values.
- The builtin `bytes(x)` constructs a bytes value (§8):
  - `bytes(string)` encodes the string as UTF-8 (always succeeds);
  - `bytes(list<int>)` converts each element to a byte, requiring every
    element to be in `0..=255` at runtime (an empty list yields empty bytes);
  - `bytes(bytes)` returns a bytes value with the same content;
  - any other static argument type is a compile error; no other runtime type
    conversions are accepted. Integers are not accepted (there is no
    zero-filled allocation shorthand).

**Byte values and the byte rule**

- Where a byte value is required — bytes index assignment, `append`/`push`,
  `bytes(list<int>)` elements, and integer operands of `in`/`contains`/`find`
  — the static type must be `int`, and the runtime value must lie in
  `0..=255` inclusive. Out-of-range values raise `byte value must be in
  0..255`. Byte values are never silently truncated or wrapped.

**Indexing, slicing, iteration, and length**

- `length(b)` / `b.length()` returns `int`: the number of bytes.
- `b[i]` requires `i: int` and returns the byte as `int` in 0–255; negative
  indices count from the end; out of range raises
  `index out of bounds: {i} (length {len})` (§5.4). `b.get(i)` is the same as
  indexing.
- `b[start:stop:step]` returns a **new bytes value** containing the selected
  bytes in order (Python-style bounds and step rules exactly as lists/strings,
  §5.6); explicit bounds/step must be `int`. Slicing copies selected bytes.
- `for x in b { ... }` iterates a snapshot handle of the bytes, binding
  `x: int` in order (§6.1). `enumerate(b)` returns typed `[index, byte]` pairs
  of `int` and byte `int`.
- `x in b` (§5.3): `x` may have static type `int` (tests whether that byte
  value occurs) or `bytes` (tests contiguous subsequence; `b"" in b` is
  always true). Other left types are compile errors.
- `b.contains(x)` and `b.find(x)` accept an `int` or `bytes` argument; `find`
  returns `int`: the 0-based byte index of the first occurrence, or `-1` if
  not found (an empty bytes needle is found at index 0).

**Operators**

- `b1 + b2` concatenates two bytes values into a new bytes value.
- `b * n` / `n * b` requires `n: int` and repeats bytes under §5.2 (the
  repeat-count limit applies).
- Bytes never concatenate or repeat with strings or lists; ordering or
  equality comparisons between bytes and other types are compile errors.

**Mutation**

- `b[i] = v` and compound forms (`b[i] += v`) are place assignments like list
  index assignment (§6.5): types must match (`i: int`, `v: int`), the RHS is
  evaluated first, index sub-expressions follow, the root binding's COW rules
  apply, and the final byte must lie in 0..=255 at runtime. `b[i] += 1` reads
  the byte, applies the numeric operator, and stores the result (checked again
  for 0..=255).
- Mutating methods are `append(x)`/`push(x)`, `extend(other_bytes)`,
  `pop([index])`, `clear()`, and `reverse()` (§7.7). Mutating methods follow
  the same place/COW and static read-only-binding rules as lists (§7.1):
  captured or imported bytes bindings reject them at compile time, and
  mutation of a temporary receiver is discarded.
- There is no place descent through a bytes element: `b[0][0] = v` is a
  compile error (bytes elements are `int`).
- Bytes are a single flat buffer; there is no byte-view or shared-slice type.

**Text conversion**

- `bytes(s)` encodes a string to UTF-8 bytes; this is the only string-to-bytes
  conversion and it cannot fail because Levitas strings are sequences of
  Unicode scalar values.
- `b.decode()` strictly validates `b` as UTF-8 and returns a string; a byte
  sequence that is not valid UTF-8 raises a catchable error of kind `"value"`:
  `invalid UTF-8 at byte N`, where `N` is the 0-based byte offset of the first
  invalid byte. No BOM stripping or normalization is performed. No other
  encodings (UTF-16, Latin-1, ...) are supported in core, and `decode()` has no
  lossy mode.

**Display and methods**

- Display and Repr are both `b"..."` with the escaping rules of §4.7.
  `string(b)` returns that text; `print(b)` never writes raw binary.
- Read-only methods: `length() -> int`, `get(int) -> int`,
  `contains(int) -> bool` / `contains(bytes) -> bool`,
  `find(int) -> int` / `find(bytes) -> int`,
  `hex() -> string`, `decode() -> string`, `to_list() -> list<int>`, and
  `copy() -> bytes`; mutating methods: `append(int)`/`push(int)`,
  `extend(bytes)`, `pop([int]) -> int`, `clear()`, `reverse()` (§7.7). Any
  other method is a compile error.
- `b.to_list()` returns a new `list<int>` with values 0–255; `b.hex()`
  returns a lowercase hexadecimal string with two characters per byte
  (`b""` → `""`).

### 4.13 Static type system

Levitas is strictly statically typed. Types are checked for the entire
reachable module graph before any code executes, then erased before bytecode
execution. There is no implicit dynamic fallback; `any` is restricted to
declared boundaries (§4.13.6).

#### 4.13.1 Annotations and contracts

Type syntax (grammar in §3):

```text
int  float  bool  string  bytes  none  error
list<T>  map<K, V>  cell<T>  task<T>  channel<T>  iterator<T>
T?                                  // built-in optional
(x: A, y: B = ...) -> R             // function; = ... marks optional/defaultable param
async (x: A) -> R                   // async function; call gives task<R>
record Name<T: Eq + Key> { ... }    // nominal declarations
enum Name<T> { Variant { ... }, ... }
any  never                          // boundary / bottom
```

- Exported function parameters and return types, exported top-level variable
  bindings, record fields, and enum payload fields are **contracts** and must
  be explicitly annotated.
- Local variables, lambdas, and private/local helper functions infer when
  unambiguous; recursive or mutually recursive inferred helpers require
  annotations. Local annotations (`x: int = 1`) are optional and checked where
  present.
- Record/enum payload generic parameters are explicit on the declaration
  (`<T: Ord>`); generic arguments at calls/constructions are inferred from
  arguments or expected type. V1 has no explicit call-site type arguments.
- Function types retain parameter names and optional markers so calls through
  function-typed values still check keyword arguments and arity.

#### 4.13.2 Inference

- Checking is bidirectional with local constraint solving: expressions push
  an expected type inward, literals/containers/lambdas get fresh type variables
  where needed, and unification solves them.
- `T?` unifies with `T?`; a `T` argument/value widens implicitly to `T?`,
  and `none` adapts to any `T?`. Narrowing converts a `T?` back to `T` only
  inside a proven non-`none` branch/pattern.
- Empty list/map literals and unannotated lambdas take their types from
  expected context or later uses; unresolved type variables at the end of
  checking are compile errors asking for an annotation.
- Mutable bindings are monomorphic in their scope (no let-polymorphism). All
  assignments to a function-wide local share one type.
- Generic functions are explicitly parameterized on the declaration, not
  implicitly generalized.

#### 4.13.3 Compiler-known constraints

Generics may attach built-in constraints: `Eq`, `Ord`, and `Key`. These are
compiler-known; v1 has no user-defined traits or interfaces.

- `Eq` permits `==` and `!=`.
- `Ord` permits `<`, `<=`, `>`, `>=`, `min`/`max`, and sorting keys.
- `Key` permits a type as a `map` key and map key-taking operations.
- Primitives: `int`, `float`, `string`, `bytes`, `bool`, `none`,
  `error` satisfy `Eq` (where equality is defined above); orderable types are
  `int`, `float`, `string`, `bytes` for `Ord`; `Key` is satisfied by
  hashable/storable key types including `float` with the existing NaN runtime
  rejection. Records/enums satisfy a constraint structurally when all field
  types do. `float` satisfies all three; NaN behavior remains a catchable
  runtime error where specified.
- A generic operation on a bare `T` without the needed constraint is a
  compile error; constraints are checked when a generic declaration is
  instantiated and propagated through generic bodies.

#### 4.13.4 Narrowing and flow

- `value is T` evaluates a runtime type test and narrows `value` in the true
  branch; `value != none` / `value == none` narrow `T?` in the corresponding
  branch. Typed match patterns `v: T` narrow in the arm. Narrowing is
  flow-sensitive through `if`/`elif`/`else`, short-circuit boolean operators,
  and `match`; it is invalidated by reassignment.
- Types against which a test is statically impossible (unrelated concrete
  types) are compile errors. Tests against `any` at boundaries are allowed;
  the narrowed type is the tested type.
- Runtime type tests whose descriptor cannot verify erased generic arguments
  or function signatures at runtime are compile errors when the scrutinee is
  dynamic (`any`, an unresolved type variable, or a generic parameter):
  generic record/enum instantiations with type arguments, function signatures
  (only asyncness is observable), every `cell<T>` / `channel<T>` test
  (writable shared handles: a write through an `any`-parameterized alias
  mutates the concrete handle visible through another alias, so neither
  concrete nor `any` element tests are safe refinement targets), and
  `iterator<T>` with a concrete inner type. Boundary-shape tests with `any`
  arguments on immutable or copy-on-write values (`list<any>`,
  `map<string, any>`, `iterator<any>`) and runtime-checkable descriptors
  (primitives, recursive containers, non-generic nominal types, host types,
  and `task<T>` checking the result type when known) remain allowed.
  Statically known `cell<T>` / `channel<T>` tests are still checked against
  their concrete static types.
- All conditions/guards are `bool`; there is no implicit truthiness.

#### 4.13.5 Definite assignment and mutation rules

- Reading a local before assignment on any path from function entry to the
  read is a compile error (including loop-carried and branch paths); `T?`
  does not replace definite assignment.
- Reading a module-global binding in top-level code before its initializing
  assignment or top-level function definition, when that initialization does
  not definitely execute on every path to the read, is a compile error; `T?`
  does not replace definite assignment. Module globals and top-level functions
  are initialized in statement order (§6.4, §9.5).
- Assigning a captured or imported binding, or invoking a COW-mutating method
  or place assignment whose root binding is captured/imported, is a compile
  error. `cell`, channel, and host shared-handle operations that do not mutate
  the binding are allowed (e.g. `c.set(v)`).
- Every place assignment/compound assignment must preserve declared place
  types; index/slice/field/method receivers and arguments are checked against
  the receiver's static type.

#### 4.13.6 `any` and dynamic boundaries

`any` is not a general-purpose opt-out. It arises only from declared dynamic
boundaries: untyped host callbacks/host values, JSON parsing, dynamic native
plugins, and the Rust embedding API.

- User source cannot freely annotate values as `any`; `any` is produced by
  boundary signatures and checked declarations may replace it. Boundary
  narrowing tests may name `any` as a container type argument to assert only
  the outer shape (for example `raw is map<string, any>` or
  `raw is list<any>`); the elements remain `any` until individually
  narrowed.
- Operations on `any` are forbidden until narrowed with `is` or a typed
  `match` pattern (or explicit narrowing helper APIs). `any` does not flow
  into a concrete type implicitly.
- Once narrowed, a value is treated as the concrete type; runtime failures
  remain catchable. `std.json.parse` and untyped plugin exports return
  `any` until validated/narrowed.

#### 4.13.7 Compile gate

The compile gate is mandatory and whole-graph: parse all reachable modules,
collect declarations and checked interfaces, typecheck bodies with inference
and constraint solving, then reject on any error before generating or running
bytecode. `lv check` stops after checking; `lv run`/`lv test`/REPL run the
gate before execution; `lv build` runs the gate plus the full IR/bytecode
compile and verification (§12).

---
## 5. Operators and Expressions

Operator typing is checked statically. For concrete operand types, an invalid
combination is a compile-time error; generic operands require the matching
constraint (§4.13.3). Runtime checks remain for overflow, division by zero,
NaN comparison, out-of-range byte values, and `any`-boundary values.

### 5.1 Boolean operators

All three require `bool` operands and produce `bool` (no truthiness of
non-boolean operands; use `boolean(x)` explicitly, §8):

| Expression | Semantics |
|---|---|
| `not x` | `bool`; `x` is `bool` and is always evaluated; result is `!x`. |
| `a and b` | Both operands must be `bool`. Evaluates `a`; if `a` is `false`, returns `false` **without evaluating `b`**. Otherwise evaluates `b` and returns its boolean value. |
| `a or b` | Both operands must be `bool`. Evaluates `a`; if `a` is `true`, returns `true` **without evaluating `b`**. Otherwise evaluates `b` and returns its boolean value. |

`and`/`or` always yield `bool`, **never the operand value**, and short-circuit
left to right. Non-boolean operands are compile errors.

### 5.2 Arithmetic and bitwise operators

`int` is exact signed 64-bit and `float` is IEEE-754 double; they are distinct
types and **never mix implicitly** (§4.1). Numeric binary operators require
same-type operands: `int` with `int` or `float` with `float`. Use explicit
`float(i)` / `integer(f)` to convert.

**Numeric arithmetic**

- `int` `+`, `-`, `*`, `%` use checked `i64` arithmetic and return `int`.
  Overflow raises `integer overflow` (never wraps or promotes to float).
  Unary `-` on `int` returns `int`; `-i64::MIN` raises `integer overflow`.
- `float` `+`, `-`, `*`, `/`, `%` return `float`; `0.0`/`-0.0` divisor raises
  `division by zero` (or `division by zero (in '%')`), and `%` follows `f64`
  remainder.
- `/` always produces `float`, for both `int`/`int` and `float`/`float`.
  Integer operands are computed in float division semantics (exact conversion
  to `f64`); divisor `0` raises `division by zero`. `4 / 2` is `float` `2.0`
  (which prints as `2`, §4.6).
- `**` always produces `float` (`powf`) for both `int`/`int` and
  `float`/`float` operands; there is no value-dependent int/float result.
  Exact integer powering, when needed, is written with explicit `int`
  multiplication or library helpers using `int` operands. No mixed numeric
  operands.
- `%` `int`/`int` returns exact remainder with the sign of the dividend
  (`i64::MIN % -1 == 0`); `int` `%` `float` is a compile error.

| Op | Static operand types | Result / notes |
|---|---|---|
| `-` (binary) | `int, int` | `int`, exact checked |
| `-` (binary) | `float, float` | `float` |
| `-` (unary) | `int` / `float` | same type; `i64::MIN` negation raises `integer overflow` |
| `+` | `int, int` | `int`, exact checked |
| `+` | `float, float` | `float` |
| `+` | `string, string` | new `string` concatenation |
| `+` | `list<T>, list<T>` | new `list<T>` concatenation (shallow handles) |
| `+` | `bytes, bytes` | new `bytes` concatenation |
| `*` | `int, int` / `float, float` | same numeric type; checked for `int` |
| `*` | `string, int` / `int, string` | repetition by `int` count |
| `*` | `list<T>, int` / `int, list<T>` | repetition by `int` count |
| `*` | `bytes, int` / `int, bytes` | repetition by `int` count |
| `/` | `int, int` / `float, float` | always `float` (`f64` division) |
| `%` | `int, int` / `float, float` | same type; divisor zero raises |
| `**` | `int, int` / `float, float` | always `float` (`powf`) |
| `&`, `\|`, `^` | `int, int` | 64-bit two's-complement bitwise, `int` result |
| `~` (unary) | `int` | bitwise NOT (`~x == -x - 1`), `int` |
| `<<`, `>>` | `int, int` | left/arithmetic-right shift; shift count must be `0 <= n < 64` at runtime else `shift count out of range` |

Any other operand combination is a compile error. At runtime on values that
pass static checking, numeric overflow/zero-divisor checks raise catchable
errors as described.

**Repetition rules (`repeat`):**

- The count has static type `int`; runtime errors for out-of-range byte style
  integer conversions are not needed for typed operands.
- `count <= 0` returns empty string / empty list / empty bytes.
- `count > 1_000_000` raises `repeat count is too large`.
- Non-string/list/bytes repeats are compile-time type errors.

### 5.3 Membership (`in`)

`x in right` is statically checked from the type of `right`:

- `right: list<T>` — `x` must have type `T` (requiring `T: Eq` for generic
  `T`); returns `bool` checking any element `== x`.
- `right: map<K, V>` — `x` must have type `K`; returns `bool` checking key
  presence under map key equality; a key that is or contains NaN raises
  `cannot use NaN as a map key` (§4.8).
- `right: string` — `x` must be `string`; returns `bool` substring test.
- `right: bytes` — `x` must have static type `int` (tested against the byte
  range 0–255 at runtime, `byte value must be in 0..255`) or `bytes`
  (contiguous subsequence; `b"" in b` is always true). Other left types are
  compile errors.
- Any other `right` type is a compile error.

### 5.4 Indexing

`base[key]` is checked from the static type of `base`:

- **`list<T>`:** key must be `int`; returns `T`. Negative indices count from
  the end (`idx = i + len`); out of range raises
  `index out of bounds: {i} (length {len})` (showing the original possibly
  negative `i`).
- **`string`:** key `int`; returns one-character `string` by Unicode scalar;
  negative indices count from the end; out of range raises index error.
- **`bytes`:** key `int`; returns `int` byte value 0–255; negative indices
  count from the end; out of range raises index error.
- **`map<K, V>`:** key must be `K`; returns `V`. A key that is or contains NaN
  raises `cannot use NaN as a map key` (§4.8); missing key raises
  `key not found: REPR`.
- Any other indexable combination is a compile error, except `any` which must
  be narrowed first.

### 5.5 Attribute access (`.name`)

- On `map<string, V>`: `m.name` is field-like key access equivalent to
  `m["name"]`, with result `V`; missing key raises `key not found: "name"`.
  Maps with non-string key types reject `.name`.
- On a **record**: reads the declared field `name` with its field type
  (§4.10); unknown fields are compile errors.
- On an **enum type path**: nullary variants are enum values (§4.11); payload
  variants must be constructed with `{ ... }`; unknown variants are compile
  errors. Enum paths are resolved statically (not ordinary runtime values).
- On an **enum value**: direct attribute reads are compile errors, even when
  the current variant declares the field; extract payloads with `match`.
- On any **other type**: attribute reads are compile errors, even for types
  with methods; invoke methods with `x.name(...)`. Host types may declare
  statically typed properties (§10.3).
- **Maps stay pure dictionaries:** `m.name(args)` is always a method call,
  never a lookup of a function stored under key `"name"`. Call function-valued
  map entries with `m["name"](args)` (or assign to a variable first). Records
  (§4.10) are the named, fixed-field data abstraction: `p.name` reads a
  declared field, and `p.name(args)` is still a method call, so a function
  stored in a field is called as `(p.name)(args)` or through a variable.

### 5.6 Slicing

`base[start:stop:step]` supports `list<T>`, `string`, and `bytes` only; other
receiver types are compile errors.

- Explicit `start`, `stop`, and `step` expressions must have static type
  `int`, are evaluated left-to-right when present, and produce the same
  container type (`list<T>`, `string`, or `bytes`).
- `step` defaults to `1`; `step == 0` raises `slice step cannot be zero`.
- Python-style bounds: explicit negative bounds add `len` (once).
- Positive step: `start` defaults 0 and `stop` defaults `len`; both are
  clamped to `[0, len]`; yields elements at `i = start, start+step, …` while
  `i < stop`.
- Negative step: `start` defaults `len - 1` and `stop` defaults `-1`
  (meaning "before index 0"); both explicit/derived bounds are clamped to
  `[-1, len - 1]`; yields elements while `i > stop`.
  Thus `a[::-1]` reverses, `a[-2::-1]` walks from the second-to-last element
  to the first.
- Result is a new list (elements cloned as handles), new string, or new bytes
  (selected bytes copied).

### 5.7 Integer operands

Operations requiring integer counts/bounds/indices — indexing, slicing bounds
and steps, repetition counts, range bounds, `exit` codes, bitwise operands,
byte values, and shift counts — statically require `int`. Because `int` and
`float` never mix implicitly, there is no runtime float-to-integer coercion
rule at these sites; use `integer(f)` explicitly when converting a `float`
(§8). A byte value additionally requires the runtime value to lie in `0..255`;
values outside that range raise `byte value must be in 0..255`. Runtime shift
counts must satisfy `0 <= n < 64` else `shift count out of range`.

---
## 6. Statements and Evaluation Semantics

### 6.1 Program and block execution

- Statements execute sequentially. The value of an expression statement is
  evaluated and discarded (except the REPL trailing result).
- `if` executes its condition (statically required `bool`), then exactly one
  branch.
- `while` evaluates its condition (`bool`) before each iteration. Body control
  flow: `break` exits the innermost loop, `continue` starts the next condition
  check, `return` propagates out of the enclosing function (and through the
  loop).
- `for` evaluates the iterable expression once and iterates according to its
  static type:
  - **`list<T>`:** elements of a snapshot of the list, in order, binding the
    loop pattern to `T`;
  - **`map<K, V>`:** keys of a snapshot of the map, in insertion order, binding
    `K`;
  - **`string`:** one-character `string` values for each Unicode scalar;
  - **`bytes`:** `int` byte values 0–255 in order from a snapshot of the bytes;
  - **`iterator<T>` host value (§10.3):** `T` elements consumed lazily, one per
    iteration. No snapshot is taken and nothing is prefetched: each iteration
    performs exactly one native next step on the iterator, and the loop ends as
    soon as that step reports done. Advancing an alias of the same iterator
    inside the loop body consumes elements from the same shared position;
  - any other type is a compile-time error (`cannot iterate over TYPE` at the
    `any` boundary after narrowing failure).
  Mutating a source container inside the loop does not change the already
  captured snapshot items. Each iteration binds the loop pattern via
  assignment into the current binding scope, then executes the body. `break`
  exits, `continue` proceeds to the next item, `return` propagates. The loop
  variable remains bound after the loop (or retains its last value) because
  there is no block scope; its static type is fixed across the loop and after
  it.
- **Iterator lifetime in `for`:** the iterator value is held for the duration
  of the loop and released when the loop exits by any path (completion,
  `break`, `return`, or an error). If the iterable expression produced the
  only handle (for example `for line in std.fs.lines(path) { ... }`), that
  release drops the last handle and the host resource is freed (closed)
  deterministically (§10.4). If another alias still refers to the iterator,
  the resource stays alive until the last handle drops or the host type's
  `close()` is called.
- **Iterator failures in `for`:** if a next step raises a runtime error (for
  example an I/O failure), the error propagates out of the loop like any
  other runtime error: an enclosing `try`/`catch` can catch it, `finally`
  blocks run, and the loop's iterator reference is released as above. A
  raised error is never treated as done and never silently ends the loop.
- **Loop pattern binding** (`bind_pattern`): a variable binds directly; a list
  pattern over a value of static type `list<T>` binds each name to `T` and
  requires a list of the **exact same length** at runtime (a list type does not
  encode length), recursively; mismatches raise catchable
  `cannot destructure REPR (type TYPE) as a list` /
  `cannot destructure list of length {n} into {m} names`. Non-list element
  types are compile errors. Any other pattern is `invalid destructuring
  pattern`.

### 6.2 Flow control, errors, and exceptions

**Flow control outside valid contexts**

- `return` outside a function (top-level script): compile-time error
  `'return' outside a function` (except top-level `await`/expressions are
  allowed per §6.7; bare `return` is not).
- `break` / `continue` outside a loop: compile-time errors
  `'break' outside a loop` / `'continue' outside a loop`.
- A `break`/`continue` cannot cross a function boundary; the checker rejects
  it lexically inside the function that does not enclose it.

**Error model**

- Failures are **error values** (§3.2): `type(e) == "error"`, `string(e)` is the
  message, `e.message` and `e.kind` are read-only string properties. Error
  kinds are stable categories (for example `"type"`, `"index"`, `"key"`,
  `"zero_division"`, `"undefined"`, `"arity"`, `"immutable"`, `"io"`, `"host"`,
  `"parse"`, `"value"`, `"user"`, `"task"`, `"channel"`, `"cancelled"`,
  `"process"`); new kinds may be added, but existing kind meanings do not
  change.
- **Compile errors are not catchable.** Lex, parse, type, definite-assignment,
  exhaustiveness, import/export, and compile-gate errors reject the program
  before any module body executes; `try`/`catch` cannot intercept them.
- **Catchable runtime failures** are failures that remain after static
  checking, such as integer overflow, division by zero, missing map keys,
  out-of-range indices, slice step zero, out-of-range byte values, invalid
  numeric conversions (`integer(float)`), invalid UTF-8 decode, JSON parse
  errors, host/native errors, task/channel errors, narrowed `any` boundary
  failures, and explicit `throw` (§3.2).
- **Not catchable:** lex/parse/type/load errors (they occur before any module
  body executes), import-resolution and native-module initialization errors
  (raised during module initialization before the importing module's body
  runs, so no user `try` is active), and `exit()` (terminates the process
  immediately). `return`, `break`, and `continue` are control flow, not
  errors; they propagate through `try`/`catch` normally, running intervening
  `finally` blocks.
- **`try` / `catch` / `finally`:**
  - `catch` catches any catchable error raised in its `try` block; the
    optional binding receives the error value with static type `error` and is
    local under the function-wide rule (§6.4). A `catch` body does not catch
    its own errors.
  - `finally` runs exactly once on every exit from the `try`/`catch` construct:
    normal completion, caught or uncaught error, `return`, `break`, or
    `continue`. If `finally` itself completes normally, the pending completion
    continues; if it executes `return`/`break`/`continue` or raises an error,
    that completion overrides the pending one.
  - Leaving a frame by error, return, break, or continue unwinds it
    deterministically: local values and host handles held by the frame are
    dropped in reverse scope order (Rust RAII), closing/releasing resources even
    without `finally`.
- **Uncaught errors:** in file mode an uncaught runtime error prints
  `Error: line N: MESSAGE` (or `Error: MESSAGE` when line is 0) to stderr and
  exits with code 1; in the REPL it prints `Error: MESSAGE` to stderr and
  continues. Compile errors are reported with their own diagnostic format
  (§11.6) and exit code 1 before execution.
- **`throw`:** `throw expr` is statically checked: `expr` must have type
  `error` or `string`. Throwing an `error` re-raises it unchanged; throwing a
  `string` raises a new error with kind `"user"` and that message. `throw` has
  type `never` and outlives the statement; throwing any other static type is a
  compile error.

### 6.3 Functions and calls

**Parameters and defaults**

- A parameter is `name: Type` (required) or `name: Type = expr` / `name = expr`
  (optional, with a default value); parameter types may be inferred in private/
  local functions/lambdas where unambiguous, and must be annotated in exported
  contracts and recursive declarations (§4.13). Required parameters must
  precede parameters with defaults; the parser reports `required parameter
  'NAME' cannot follow parameter 'PREV' with a default value`. Parameter names
  must be unique (`duplicate parameter 'NAME'` is a parse error). These rules
  apply to `function` definitions, function expressions, and parenthesized
  arrow lambdas `(x: int, y = 1) => expr`; the single-identifier arrow
  `x => expr` has no default and may rely on inference.
- **Defaults are typed and evaluated at call time, not definition time.** A
  default expression must be assignable to the parameter's type (with the
  usual `T` widening to `T?`). When a call omits an optional parameter (and no
  keyword argument supplies it), its default expression is evaluated once for
  that call, left to right in parameter declaration order, in the new call
  frame after earlier parameters are already bound. Supplying an argument
  (positionally or by keyword) skips evaluating that parameter's default.
  Defaults are never cached or shared between calls:
  `function f(xs: list<int>? = none) -> ...` and `function f(xs: list<int> = [])` create
  fresh values when applicable. For an `async function`, call-time evaluation
  of defaults is deferred with the body until the returned task starts (§6.7);
  `await` is never allowed in a parameter default expression.
- Default expressions may read earlier parameters
  (`function f(a: int, b: int = a + 1) -> int`), the function's own name (bound
  at frame entry), captured outer bindings, module globals/imports, and
  builtins, all with their static types. Reading a later parameter, or a
  function-wide local assigned only in the body, before it is initialized is a
  compile-time definite-assignment error (§6.4). Default expressions are part
  of the function for scoping: referenced outer locals are captured by value
  at definition time exactly like body references (§6.4), and names assigned
  anywhere in the function body are function-wide locals there too.
- A default expression may be any expression (literals, calls, lambdas,
  `match`, `if`, container construction, ...) of the parameter type and may
  raise catchable runtime errors, which propagate from the call site.

**Binding arguments**

- User-defined functions and lambdas (including functions exported from
  modules) accept **positional arguments** followed by optional **keyword
  arguments** matched by parameter name. Calls are checked statically: arity,
  duplicate/missing arguments, unknown keyword names, argument types, and
  generic inference are resolved against the callee's function type. At
  runtime, violations that can only arise across an `any`/host/embedding
  boundary raise the catchable errors below.
- Built-in functions, built-in methods, and host-value methods are
  positional-only: passing any keyword argument is a compile error (and, at the
  `any`/embedding boundary, raises `NAME() does not accept keyword arguments`,
  kind `"arity"`), where `NAME` is the built-in function or method name.
- Native module functions accept keyword arguments when their typed signature
  declares parameter names (§10.6, §10.8), and are positional-only otherwise:
  passing any keyword argument to an unnamed native module function is a
  compile error (boundary runtime error `native function MODULE.NAME() does not
  accept keyword arguments`, kind `"arity"`). A named native function's
  parameter list gives its positional slots in declaration order and must be
  compatible with its bounded arity. Calls bind positional arguments first,
  then keyword arguments in source order matched by name; unknown names,
  duplicate bindings, and missing required arguments are compile errors when
  the signature is statically known, and retain the corresponding
  `native function ...` runtime errors at untyped boundaries (all kind
  `"arity"`). The bound values pass to the native function as one positional
  slice in declaration order; native functions have no default expressions.
- For a call to a synchronous user-defined function or lambda, a new frame is
  pushed with the function's own name bound to the function value (if named)
  and its `captured` map cloned from the function's captured snapshot.
  Arguments are then bound as follows (argument expressions were already
  evaluated by the caller, under evaluation order below). For an async function
  call, steps 1–3 are performed at the call site to validate and bind the
  returned unstarted task's arguments; no frame executes, and step 4 plus the
  body run only when the task starts (§6.7). For statically typed direct calls
  the checker has already validated these conditions; the runtime checks remain
  for values called through `any`/host/embedding boundaries:
  1. Positional arguments bind parameters in declaration order. If there are
     more positional arguments than parameters:
     `function 'NAME' expects at most N argument(s), got M` (anonymous shown
     as `<function>`; N is the number of declared parameters).
  2. Keyword arguments are processed in source order. A keyword naming no
     parameter raises `function 'NAME' got an unexpected keyword argument 'K'`.
     A keyword targeting a parameter already bound by a positional argument or
     an earlier keyword raises
     `function 'NAME' got multiple values for argument 'K'`.
  3. Any required parameter still unbound raises
     `function 'NAME' missing required argument(s): 'a', 'b'` (names in
     declaration order, each single-quoted and comma-separated).
  4. Remaining unbound optional parameters are initialized left to right by
     evaluating their default expressions in the frame (earlier parameters,
     including earlier defaults, are visible).
  Steps 1–3 complete before any default expression is evaluated or the body
  runs. Caller-side argument expressions are still evaluated before the
  callee's binding checks, as for any call.
- Keyword arguments may be written in any order relative to each other, and
  positional arguments cover the leading parameters only: with
  `function f(a: int, b: int = 2, c: int = 3) -> int`, valid calls include
  `f(1)`, `f(1, 5)`, `f(1, c=9)`, `f(a=1, c=9)`, and `f(c=9, a=1)`;
  `f(1, b=5, 6)` is a parse error (positional after keyword), and wrong names/
  types are compile errors.
- Calling a non-callable value is a compile error when the callee's static type
  is known (`cannot call value of type TYPE`); at an `any` boundary it raises
  `cannot call value of type TYPE (SHORT)`, where `SHORT` is the value's repr
  truncated to the first 40 characters with `...` appended when longer.
- The body runs as a block. Its return type is checked from all `return`
  statements; falling off the end returns `none` and is an error if the
  declared/inferred return type does not admit `none` (i.e. is not `none` or
  `T?`-like where `none` is allowed). `return expr` returns the value; bare
  `return` returns `none`. `return` inside nested blocks/loops returns from
  the function.
- **Evaluation order for calls:** for non-method calls, the callee expression
  is evaluated first, then all argument expressions (positional arguments and
  keyword argument values) left to right in source order, before argument
  binding begins. For **method calls** (`recv.method(args)`), **arguments are
  evaluated first (left-to-right, including keyword argument values), then the
  receiver** (if it must be evaluated). For `sort`, arguments are evaluated
  first and the receiver after. This ordering is deterministic language
  semantics, mirroring place assignment where the RHS is evaluated before
  target index sub-expressions (§6.5).
- Calls from native code through `HostContext::call(callee, args)` and the
  embedding `call_function(value, args)` cross an untyped `any` boundary: the
  callee is dynamically checked for callability, arity, and runtime argument
  types; positional arguments only; omitted optional user-function parameters
  take their defaults normally (§10.6). Calling an `async` function through
  these APIs returns an unstarted task value and does not execute its body.
- **Async function calls are lazy.** An async function declared
  `async function f(...) -> T` has call expression type `task<T>`. Calling it
  evaluates the callee/arguments, performs the call-site binding checks, and
  returns a new unstarted task value; defaults and the body run only when the
  task is started. See §6.7.
### 6.4 Scoping and closures

There is **no block scope**: `if`, `while`, `for`, `try`/`catch`, `match`
bodies/arms, and nested blocks do not create lexical scopes. Each function
call has one function-level environment holding its locals and its by-value
captures; top-level code uses the defining module's top-level bindings.

- **Function-wide local bindings.** A name is a **local** of a function if it is:
  - a parameter (including a parameter with a default value);
  - the function's own name (for named functions);
  - any name bound anywhere in the function body by a bare assignment
    (`x = ...`), typed binding (`x: T = ...`), compound assignment
    (`x += ...`), destructuring assignment, `for` loop pattern, `catch`
    binding, `match` pattern binding (§6.6), or nested `function name(...)`
    definition (including inside nested blocks/loops/try bodies).
  Names bound inside a nested function body belong to the nested function, not
  the enclosing one; the nested function's own name belongs to the enclosing
  function. Local status is determined statically for the whole function,
  independent of runtime order (Python-like). Parameter default expressions
  (§6.3) are part of the function for lookup and locals classification: they
  are evaluated in the function's frame, so a name assigned anywhere in the
  body is a function-wide local when read from a default expression, while
  free names not local to the function follow ordinary capture/global/builtin
  lookup.
- **One static type per local.** Every local has one static type in the
  function, unified across all assignments and pattern bindings. Assigning a
  different type is a compile error. A local annotated at declaration
  (`x: T = ...`) has type `T`; inferred locals take the unified type of their
  assignments. `T?` is a distinct type, not a wildcard.
- **Definite assignment.** A local binding exists from function entry but must
  be initialized on every path before a read. Parameters and the function's own
  name are initialized at entry. Reading a possibly-uninitialized local is a
  **compile-time error** (including loop-carried reads and reads in parameter
  defaults of later parameters); runtime never falls back to a captured
  variable, module global, or builtin. `T?` does not replace definite
  assignment. Top-level module bindings follow the same rule within top-level
  code: a read of an own global (variable or top-level function) before its
  initializing statement on every path is a compile error.
- **Lookup order (static):** current call's local binding (with type and
  initialization checking), then the call's captured bindings (read-only,
  typed), then the defining module's top-level bindings (own globals and
  read-only typed imports, §9.6), finally builtins (typed). At top level there
  is no function call: lookup checks module globals/imports, then builtins.
  Caller scopes are never consulted; scoping is lexical and resolved before
  execution.
- **Bare assignment:** inside a function, writes the current function's local
  binding (function-wide rule) and never updates a captured binding or module
  global. At top level, writes the module's own top-level binding; assigning or
  pattern-binding to a read-only imported binding is a compile-time error
  (§9.3).
- **Capture is a by-value typed snapshot at definition time.** When a function
  value is created (function definition statement, function expression, or
  arrow desugaring), it captures by value the enclosing call's captured
  bindings plus its initialized local values, with locals taking precedence:
  any name that is a local of the current function — initialized or not —
  shadows a same-named captured binding, and only initialized local values are
  added to the snapshot. The closure's function type records the captured
  environment implicitly; its parameter/return types are checked at definition.
  Top-level functions capture no locals; module globals and imports are not
  copied into the snapshot (they are resolved through the defining module
  environment). Later reassignments in the defining scope do not affect a
  closure's snapshot: the closure sees values as of definition time. Snapshot
  values are handles: containers share copy-on-write handles, cells/host values
  share identity. An outer local that is still uninitialized when the closure
  is created is not captured; reading that name in the closure is a
  compile-time definite-assignment error. Free variables referenced in
  parameter default expressions (§6.3) are captured in the same snapshot as
  free variables referenced in the body.
- **Captured bindings are read-only.** A closure's captured bindings are a
  read-only snapshot. Bare assignment to a captured name, place assignment
  (`x[0] = v`, `x.a = v`), and mutating methods of copy-on-write containers
  (`x.append(1)`, `x.pop()`, `m.set(k, v)`, `sort()`, ...) on a captured
  binding are **compile-time errors** (`cannot mutate captured binding 'NAME'
  (captured by value; use a cell)`). Read-only methods (`length()`, `get()`,
  `keys()`, `copy()`, string methods, ...) evaluate the receiver by value and
  remain allowed (§7.1). Shared mutable state is explicit through `std.cell`
  and host values: a cell or host value is a shared handle, so `c.set(v)` and
  mutating host-value methods act on the shared interior or resource and work
  even when the binding is captured, imported, or otherwise read-only (§7.1,
  §10.3, §10.5).
- **Module globals.** A name that is neither local nor captured resolves to the
  defining module's top-level binding (with its checked static type). In-place
  place mutation of a module-global container from inside a function
  (`g.append(1)`, `g["k"] = v`) is allowed and persists via copy-on-write; bare
  assignment to `g` in that function would instead make `g` local for the whole
  function. Imported top-level bindings are read-only typed values.
- **Imported bindings and module namespaces are read-only.** Bare assignment,
  destructuring, place assignment, and mutating methods of copy-on-write
  containers through an imported binding or namespace are compile-time errors
  (§9.3, §9.4). Read-only methods evaluate the receiver by value and work;
  `copy()` yields a local copy that can be modified locally. Mutating methods
  of a captured/imported `cell` or host handle act through the shared handle
  and remain allowed (§7.1, §10.3, §10.5).
- **Compound assignment (`x += v`).** The target is a bare assignment, so `x`
  is local to the function by the function-wide rule. It reads the current
  local binding (must be definitely initialized), applies the statically typed
  binary operator (§5.2), and stores the result back into the same local
  binding. At top level it updates the module binding; imported bindings reject
  it as read-only. The result type must unify with the target's type.
- **Recursion.** Named function values bind their own name in the call frame, so
  nested functions can recurse without self-referential cycles. Top-level
  functions recurse and are mutually recursive through module-global lookup.
  Recursive/mutually recursive declarations must have explicit signatures
  (annotated parameters and return type) so checking has a contract before
  bodies.
- **Builtins.** Builtin names are resolved last in lookup with their typed
  signatures (§8). They can be shadowed by locals/parameters/captured variables/
  imports/globals and are first-class function values. Builtin names alone are
  not mutable places.
- **Static-resolution note.** Function-wide locals, captured bindings, their
  types, and read-only flags are determined statically across the body and
  parameter default expressions; capture covers only the free names the
  function actually references.

### 6.5 Assignment and mutation places

An assignment target is either a destructuring list pattern or a **place**.
Every assignment is statically typechecked: the value (or compound operator
result) must match the target's place type, and read-only roots are rejected at
compile time.

**Destructuring assignment** (`[a, [b, c]] = expr`):

- Only plain `=` is allowed on list-literal targets (compound operators are
  parse errors `invalid assignment target`).
- The RHS must have a `list<T>` static type; every destructured name receives
  type `T` (nested list patterns require the nested element type be `list<U>`,
  recursively). Other RHS static types are compile errors. Runtime length
  mismatches remain catchable errors (`cannot destructure ...`, §6.1).
- The RHS is evaluated first, then pattern binding assigns names recursively
  into the current function's local bindings (function-wide local rule, §6.4)
  or, at top level, module globals; read-only imported bindings are rejected at
  compile time. Match pattern bindings (§6.6) follow the same assignment rules.

**Place assignment** (`x = v`, `x[i] = v`, `x.a.b[k] = v`, and compound
forms):

1. The checker resolves the static types of root, path, RHS, and (for compound
   assignment) the operator before accepting the statement. Runtime steps:
2. Evaluate the RHS expression **first**.
3. If the target is a simple variable:
   - `=`: store the value in that variable's binding.
   - compound: look up the old value, apply the binary operator, and store the
     result in that variable's binding.
4. Otherwise, decompose the target into a root variable name plus path segments
   of `Index(expr)` / `Key(name)` from the outermost `Var` down. If the chain is
   not rooted at a variable, error `invalid assignment target`.
   All index sub-expressions along the path are evaluated **left-to-right**
   after the RHS. (For compound assignment, the old place value is then read
   before mutation.)
5. For compound assignment, read the old value through the place and apply the
   binary operator with the new value under §5.2; the result type must match
   the place type.
6. Resolve the root binding (static resolution classifies the root before
   execution):
   - **local binding** (function-wide local rule, §6.4): must be definitely
     initialized (else compile-time definite-assignment error); mutable place
     allowed;
   - else **captured binding**: compile-time read-only error
     (`cannot mutate captured binding 'ROOT' (captured by value; use a cell)`);
   - else **defining-module global**: mutable place allowed; mutation persists
     in the module environment via copy-on-write;
   - else **imported binding or module namespace**: compile-time read-only error
     (§9.3, §9.4);
   - else undefined-name compile error.
   A `cell` root is never a mutable place as a binding: `c.set(v)` mutates the
   cell interior through its handle and does not require a mutable place
   (§10.5). Shared-handle exceptions (`cell.set`, channel/host mutating methods)
   do not count as binding mutation.
7. Descend intermediate segments, path-copying each modified container on the
   way so aliases never observe the mutation. Static types guarantee the
   container kind and index/key types:
   - **Index into list:** `int` index (negative allowed); in-bounds at runtime
     else `index out of bounds`; descends into the element.
   - **Index into map:** key must match `K`; key must already exist at runtime
     and must not be or contain NaN (`cannot use NaN as a map key`, §4.8);
     missing: `key not found: REPR`. Descends into the value.
   - **Key on `map<string, V>`** (`.name` intermediate): key string `"name"`
     must already exist; missing: `key not found: "name"`. Descends into the
     value.
   - **Key on record** (`.name` intermediate): field `name` must exist on the
     record type (checked statically); path-copies the record and descends
     into the field value.
   - **Key on enum** (`.name` intermediate): compile-time error; enum values are
     immutable and fields are extracted by `match`.
   - **Index into string:** compile-time error (strings are immutable).
   - **Index into bytes:** compile-time error for intermediate traversal
     (`cannot mutate through a bytes index (bytes elements are numbers)`).
   - Any other static receiver/path is a compile error.
8. Write the final segment with `set_final`; the static checker guarantees the
   target place type matches the assigned value:
   - **Index on list:** `int` index (negative allowed), runtime bounds check,
     replaces element.
   - **Index on map:** key type `K`, runtime NaN check (`cannot use NaN as a map
     key`); replaces the value if an equal key exists (keeping position),
     otherwise **inserts a new key at the end**.
   - **Key on `map<string, V>`:** inserts/replaces key string as above.
   - **Key on record:** field exists (checked statically); replaces the field
     value. Unknown fields are compile errors and are never inserted.
   - **Key on enum:** compile-time error (enum values are immutable).
   - **Index on bytes:** `int` index and `int` value statically; runtime bounds
     and `0..=255` byte-range check; replaces the byte.
   - **Index on string:** compile-time error (`strings are immutable`).

Notes:

- Place assignment creates a container mutation only along the path; if the
  root value is shared with another variable, the root is copied first
  (copy-on-write), so the other variable is unaffected. Paths may pass through
  record fields (`p.pos.x = 1`, `p.items.append(x)`), which path-copy each
  shared record like any other container. Paths cannot pass through or assign
  into enum values (enum values are immutable, §4.11). Bytes may be mutated at
  a final index (`b[0] = 65`) but cannot be traversed as an intermediate place
  target (§4.12).
- Place assignment to a local or module-global container is allowed and
  persistent (module global mutations persist in the defining module). Place
  assignment rooted at a captured binding, imported binding, or module
  namespace is a compile-time read-only error.
- A root that is only a builtin name (not bound) is not mutable: it is an
  undefined-name compile error.
- Assignment itself has no value and cannot be used inside expressions.

### 6.6 Pattern matching (`match`)

`match` is a typed expression (§3.3). It evaluates its scrutinee once, then
tests its arms top to bottom and evaluates the body of the first arm whose
pattern matches and whose optional guard is true. Pattern shapes, field types,
bindings, and exhaustiveness are checked statically before execution.

```levitas
enum Expr {
    Num { value: int },
    Add { left: Expr, right: Expr },
    Neg { operand: Expr },
}

function eval(e: Expr) -> int {
    return match e {
        Expr.Num { value } => value
        Expr.Add { left, right } => eval(left) + eval(right)
        Expr.Neg { operand } => -eval(operand)
    }
}
```

**Static typing and evaluation**

- The scrutinee has a static type `S`. Pattern tests must be compatible with
  `S`; statically impossible patterns are compile errors. All arm bodies must
  unify to one result type; an expression arm's type is its expression type,
  and a block arm body (`{ ... }`) executes statements and has type `none`.
- All variant pattern paths are resolved statically through the module/import
  namespace to a nominal enum declaration. Unknown names, wrong variant names,
  wrong field names, and field type mismatches are compile errors. Pattern
  resolution never depends on runtime values.
- Guards must have static type `bool`; a guard is evaluated after its pattern
  matches, with pattern bindings assigned. A failed guard falls through to the
  next arm. Truthiness is not applied to guards.
- Arms are tested in source order. An arm is selected when its pattern matches
  and its guard (if present) is `true`. Only the selected arm's body executes.
- **Exhaustiveness:** the checker requires a `match` to be exhaustive.
  - For an enum scrutinee, every variant must be covered by an unguarded arm,
    or by a wildcard/binding/typed-binding arm that covers it; guarded arms do
    not count toward coverage (conservatively, a guard may be false).
  - For `T?`/optional or union-with-`none` scrutinees, `none` and present-value
    cases must both be covered (for example a `none` arm plus a binding/typed
    pattern that accepts present values).
  - A wildcard `_` or binding arm covers all remaining values.
  - An `any` scrutinee requires a wildcard/binding arm or typed patterns that
    are exhaustive over the declared type tests; type tests on `any` narrow in
    the corresponding arm.
  A non-exhaustive match is a compile error listing missing
  variants/cases; unreachable arms after a total unguarded wildcard/binding are
  reported as warnings (or errors for definitely impossible arms) (§11.6).
- **No runtime no-match for exhaustive typed matches:** a statically exhaustive
  match over a fully-known scrutinee type cannot fall through. If a match is
  reached through an untyped `any` path and no arm matches (or every matching
  arm's guard is false), it raises a catchable runtime error of kind
  `"value"`: `no match for value REPR` (for example
  `no match for value Shape.Circle { radius: -1.0 }`). It never silently falls
  through or evaluates to `none`.
- **Narrowing:** in an arm, a variant pattern narrows the scrutinee to that
  variant's payload field types; a `none` pattern narrows away `none`; a typed
  binding pattern `v: T` performs a runtime type test and binds `v: T` in that
  arm; a guard sees the narrowed bindings. Flow narrowing is invalidated by
  reassignment.
- `return`, `break`, and `continue` inside a block arm act on the enclosing
  function or loop; the block arm's static type remains `none`.

**Patterns**

- `_` — wildcard: matches any value and binds nothing. A bare `_` is a
  wildcard only in patterns; elsewhere it remains an ordinary identifier.
  `_name` is an ordinary variable binding.
- `name` — variable binding: matches any value and assigns it to the binding
  under the same rules as destructuring assignment (§6.5): inside a function to
  the function-wide local binding (§6.4); at top level to the module's top-level
  binding; assigning to a read-only imported binding is a compile-time error.
  The binding receives the narrowed scrutinee type; a binding pattern is
  irrefutable.
- `name: Type` — typed binding pattern: matches only when the runtime value
  passes the type test for `Type`, then binds `name: Type` in that arm. It may
  be used on `any` and `T?` (narrowing away `none` or dynamic values); testing
  an unrelated concrete type is a compile error.
- **Literal patterns:** `none`, `true`, `false`, integer literals, float
  literals (including a leading `-`, e.g. `-1`, `-2.5`), string literals, and
  bytes literals (`b"..."`). A literal pattern's type must be compatible with
  the scrutinee type; the literal matches only a value of that same static
  type equal under `==` (§4.4). `1` (int) does not match `1.0` (float);
  `true` never matches `1`; `b"a"` matches only bytes equal to `b"a"`. Literal
  patterns are constants only: no expressions, variables, or dotted constants
  (use a guard for those).
- **Variant patterns:** `Type.Variant { field: pattern, ... }` matches only an
  enum value whose enum type is the resolved declaration and whose variant is
  `Variant`, with each listed field matching its subpattern. Nullary variants
  are written `Type.Variant`. Braces are optional: `Shape.Circle` or
  `Shape.Circle {}` tests the variant without constraining any field, and
  `Shape.Circle { radius }` constrains only the listed fields (unlisted fields
  are ignored). Fields may be listed in any order and at most once; a
  duplicate is a parse error (`duplicate field 'f' in pattern`). Shorthand
  `{ radius }` is equivalent to `{ radius: radius }` (binds a local named
  `radius`); `{ radius: r }` binds `r`; `{ radius: _ }` ignores the field;
  subpatterns nest arbitrarily, e.g. `Expr.Add { left: Expr.Num { value: 0 },
  right }`. Pattern field types are checked against the variant's declared
  field types, and nested variant patterns must name the corresponding field
  type's enum declaration.
- **Guards:** `pattern if expr => body`. The guard expression must be `bool`;
  it is evaluated after the pattern matches, with the pattern's bindings
  assigned, and selects the arm only when the guard is `true`. A guarded arm
  never counts as covering its patterns for exhaustiveness.
- **Bindings and scope:** every name bound by any arm pattern is an ordinary
  function-wide local of the enclosing function (§6.4), or a module top-level
  binding at top level — there is no per-arm block scope. Duplicate bindings
  within one pattern are a parse error (`duplicate binding 'x' in pattern`);
  the same name bound in different arms refers to the same local binding.
  Bindings are assigned when their pattern matches, before the guard and body
  run, and may be reassigned like any local. Because bindings are function-wide
  locals, a value bound in an arm remains bound after the `match`: if a later
  arm is selected, names bound only by earlier tested arms keep the values from
  those tests (including an arm whose guard failed); names no arm assigned keep
  their previous value or stay uninitialized. All assignments to a binding
  across arms must agree on the binding's static type.
- Patterns never mutate or consume the scrutinee; matching reads a handle to
  the value. Containers match by value semantics (no partial moves, no
  references).
### 6.7 Async functions, tasks, and structured concurrency

**Async functions and lazy calls**

- An async function is declared with `async function` (statement, named or
  anonymous expression) or an `async` arrow lambda (`async x => expr`,
  `async () => expr`, `async (a: int, b: int = 1) => expr`). Its declaration
  `async function f(x: int) -> T` has body result type `T` and function type
  `async (x: int) -> T`; calling it has expression type `task<T>`. It is an
  ordinary function value (`type(f) == "function"`) with the same scoping,
  capture, parameter, and display rules as a synchronous function, except that
  its body is evaluated as a resumable task.
- Calling an async function **does not execute its body immediately**. The
  call evaluates the callee and argument expressions in the ordinary order
  (§6.3), performs argument binding checks 1–3 (arity, keyword names,
  duplicates, missing required parameters), and returns a new **unstarted
  `task<T>` value** bound to the callable and arguments. Statically typed
  calls check arity/keyword/argument types at compile time; binding errors
  reachable only from `any`/embedding calls are raised at the call site.
  Parameter default expressions and the body execute only when the task
  starts.
- `await` is permitted in the body of an async function (including nested
  blocks, loops, `try`/`catch`/`finally`, and expressions) and in top-level
  code of a script, module, or REPL input. It is a parse error inside a
  synchronous function or lambda (including one nested inside an async
  function or top-level code) and in any parameter default expression.
- `await expr` evaluates `expr` once; `expr` must have static type
  `task<T>` and `await` yields `T`. (An untyped `any` operand that is not
  a task raises `await expects a task, got TYPE`, kind `"type"`.) If the task
  is already completed, `await` returns its cached result or re-raises its
  cached error immediately without suspending and without acting as a
  cancellation point. Otherwise `await` suspends the current task until the
  target completes (see ownership, cancellation, and scheduling below) and
  resumes with the result or error.
- A task is **one-shot**: it starts at most once and caches its completed
  outcome (value or error). Multiple tasks may await the same task handle;
  all receive the same result or error. Awaiting the currently running task
  from itself raises `task cannot await itself` (kind `"task"`) instead of
  deadlocking. Completed task results/errors are retained only as long as a
  task handle is reachable (completed children are not retained by their
  owner's scope record; §6.7 scope closing below).
- Calling a synchronous function from an async function, or an async function
  from a synchronous function, is allowed; the latter simply returns the task
  value.

**Task values and structure**

- `type(t) == "task"`; a task value has static type `task<T>` and the
  task's successful result has type `T`. Tasks display/repr as `<task>`,
  compare by handle identity, and `copy()` returns the same task handle
  (§4.1, §4.4, §4.7); boolean conditions require `bool`, not task truthiness.
  Task state is shared across aliases. Task handles are local to their isolate
  and are not transferable across isolate or channel boundaries (§10.7).
- A task has state **unstarted**, **running** (including suspended), or
  **completed** (with a value or an error value). It is either started by
  `await` (if unstarted) or explicitly started with `std.task.spawn(task)`.
  Every task also has a sticky **pending cancellation request** state
  (initially false) and a **shielded** state (initially false; true for tasks
  created by `std.task.shield`; §6.7 Cancellation).
- `std.task.spawn<T>(task: task<T>) -> task<T>` is a synchronous bundled
  function (§10.7):
  - its argument must be a `task<T>` (a statically typed mismatch is a
    compile error; at the `any` boundary a non-task raises
    `std.task.spawn() argument must be a task, got TYPE`, kind `"type"`);
  - it requires an unstarted task; spawning a running task raises
    `task has already started`, and spawning a completed task raises
    `task has already completed` (kind `"task"`);
  - it attaches the task as a child of the currently executing task, appends
    it to the current isolate's ready queue, and returns the same task handle.
    The current task continues running; spawning does not suspend it. If the
    current task has a pending cancellation request, the newly attached child
    records the pending request too and, unless it is shielded, completes
    with the cancellation error when started without running defaults or body.
- `std.task.scope` and `std.task.shield` are synchronous bundled functions
  with compiler-known generic signatures: given a typed callable
  `(A1, ..., An) -> R` (or async `(A1, ..., An) -> R` giving `task<R>`),
  they accept the callable followed by positional arguments `A1, ..., An` and
  return `task<R>`. They create explicit nested structured-scope tasks:
  - `callable` must be a function value (user function, closure, builtin, or
    native function); a statically known non-callable or wrong argument tuple
    is a compile error (at the `any` boundary: `std.task.scope() first
    argument must be callable, got TYPE` or `std.task.shield() first argument
    must be callable, got TYPE`, kind `"type"`). Extra arguments are passed
    positionally (keyword parameters of `callable` are not accepted; wrap the
    call in a closure to fix keywords).
  - Both return a new unstarted task bound to `callable` and `args`. When
    the task starts, it invokes `callable(args...)` as its body. If the
    invocation returns a `task` value (an async callable, or a synchronous
    wrapper that returns a task), the invoking task awaits and adopts that
    task as its result (starting it as an owned child if unstarted);
    otherwise the invocation value is the task's result. The task runs as a
    fresh structured scope and drains its own owned children before reporting
    completion.
  - `std.task.scope` has no special cancellation behavior. `std.task.shield`
    creates a `task<R>` that is shielded for its entire lifetime, and its owned
    descendants inherit that shielded state (§6.7 Cancellation).
  - Async functions and async lambdas also act as structured scopes: their
    execution is a task with the same implicit ownership scope. Use a helper
    async function/async lambda or `std.task.scope` for an explicit nested
    scope inside a long-lived task; use `std.task.shield` for cancellation-
    masked cleanup.
- Every isolate has a **root task** that executes module initialization and
  the entry module (or REPL input). Every task has at most one owner (the task
  that spawned it, or the task whose `await` started an unstarted task) and an
  ordered list of live owned children in the order they were attached. A task
  cannot outlive its owner's completion.

**Structured scope closing and unobserved errors**

When a task's body finishes, any pending `finally` blocks have run as part of
normal unwinding. Scope closing then runs before the task reports completion:

- **Owner bookkeeping:** an owner tracks only its live owned children plus the
  unobserved non-cancellation error outcomes (kind and message, in attachment
  order) needed for scope close. Successful child results that were never
  awaited are released when the child completes; completed child frames,
  results, and error bookkeeping are released as soon as the child completes
  and is no longer needed, even while the owner stays alive. A child's cached
  outcome remains available through any task handle that is still reachable.
- **Observation:** an owned child's non-cancellation error becomes observed
  for scope propagation when the **owner's own `await`** of that child
  delivers it (whether caught or not). An `await` by any other task receives
  the same cached result/error for that waiter but does not clear the owner's
  unobserved-error obligation. Multiple awaiters see the same cached error;
  once the owner has observed it, it does not fail the owner at scope close.
- **Normal completion (value):** at scope close the task waits for all live
  owned children to complete under these rules:
  - if an unobserved non-cancellation child error already exists, the task
    requests cancellation of all live owned children (and their descendants)
    immediately, waits for them to finish, and completes with the first such
    error in child-ownership order; errors or cancellation outcomes produced
    during this teardown do not replace it;
  - otherwise the task waits for live children normally; if a child completes
    with an unobserved non-cancellation error while the task is closing, the
    task requests cancellation of the remaining live children, waits for them,
    and completes with the earliest unobserved non-cancellation error in
    child-ownership order (teardown errors do not replace it);
  - if a live child itself completes with a cancellation outcome without being
    awaited, that cancellation does not fail the owner; successful child
    results that were never awaited are discarded. If no unobserved
    non-cancellation error remains, the task completes with its own value.
- **Abnormal completion (uncaught error or cancellation):** the task requests
  cancellation of all live owned children (and their descendants), waits for
  every child to finish, and then completes with its original error. Errors or
  cancellation outcomes produced by children during this teardown do not
  replace the original completion.
- **Cancellation during scope waiting:** if cancellation is requested while a
  normally-completing task is waiting for children, it switches to the
  abnormal path: it cancels and waits for children and completes with the
  cancellation error.
- The root task's uncaught error is reported by the runner as an ordinary
  uncaught runtime error. When the root task completes, its scope has drained:
  no task owned by the isolate remains running.
- Because every task body is itself a scope, a long-lived owner (for example a
  REPL or server loop) bounds child lifetimes and unobserved-error bookkeeping
  by running each unit of work through a nested async function/lambda,
  `std.task.scope`, or awaiting the child handles it starts.

**Cancellation**

Cancellation is **cooperative, persistent (sticky), and delivered as a
catchable error value** of kind `"cancelled"` with message
`task cancelled`. A task that has a pending cancellation request remains
pending until it completes; delivering or catching the error does not clear
the request.

- `std.task.cancel(task)` is a synchronous bundled function (§10.7):
  - its argument must be a task (`std.task.cancel() argument must be a task,
    got TYPE`, kind `"type"`);
  - if the task is unstarted and not shielded, it transitions directly to
    completed with the cancellation error and never runs its defaults or body
    (an unstarted shielded task records the masked request and runs normally
    when started, per **Shielding** below);
  - if the task is running or suspended, it records a sticky pending
    cancellation request on that task and all owned descendants (recursively);
    requesting cancellation of a task that already has a pending request is an
    idempotent no-op, and a call on an already completed task (or a shielded
    task that completed normally) is an idempotent no-op returning `none`;
  - the request propagates to descendants and is inherited by any child
    attached while the owner's request remains pending (§6.7 Task values); a
    child attached to a pending-cancellation owner is marked pending at
    attachment and, unless shielded, completes cancelled when started without
    running its defaults or body.
- **Cancellation points and delivery:** while a task has a pending request, is
  not shielded, and executes script code:
  - a task is never preempted arbitrarily by the scheduler; cancellation is
    delivered at its next **cancellation point**, which is any operation that
    would suspend the task, an async channel operation (send/receive) before
    it commits or registers a waiter, an async host operation before it starts
    or while it is pending, `std.task.yield_now`, or a **synchronous cancellation
    check** (loop back-edge or function call boundary);
  - awaiting an unstarted or running incomplete task delivers the cancellation
    error before attaching/starting the target or waiting (the target is not
    started or awaited), unless that target is shielded (see shield rule
    below);
  - awaiting an already-completed task is not a cancellation point;
  - a task already suspended at an `await`, async channel operation, or
    async host operation whose pending request is unmasked has its pending
    operation cancelled without consuming a channel message or corrupting a
    task result, and resumes to raise the cancellation error at that
    await/operation;
  - the synchronous cancellation check exists so that a CPU-bound script loop
    can observe cancellation promptly even without an `await`; it is
    cancellation delivery only, never scheduling preemption, automatic
    yielding, or reordering of the ready queue;
  - after a cancellation error is caught, the request remains pending and each
    subsequent unmasked cancellation point raises a fresh cancellation error.
    A task whose body reaches normal completion after catching cancellation
    without encountering another unmasked cancellation point completes
    normally (cooperative cancellation loses the race), and code that wants
    to continue after cancellation must leave the task/shield scope rather
    than rely on swallowing the error;
  - `try`/`catch`/`finally` work normally: caught cancellation is an error
    value; `finally` runs on cancellation; errors in `finally` override the
    pending cancellation as usual, and `return`/`break`/`continue` inside
    `finally` override pending cancellation too. Async cleanup inside
    `finally` or a `catch` handler uses `await std.task.shield(cleanup)`.
- **Shielding:** a shield task and its owned descendants have a sticky
  shielded state for their lifetime. Pending cancellation requests are still
  recorded and propagated to a shielded task/descendant, but delivery is
  masked: its cancellation points do not raise the cancellation error, its
  pending channel/host operations are not cancelled by the request, and
  `HostContext::check_cancelled()` returns `Ok(())` while shielded. A
  shielded task finishes its work (and drains its scope) and reports its
  normal result or ordinary error; pending cancellation is discarded when it
  completes.
  - Awaiting a shielded task is not an interrupting cancellation point for
    the waiter: if the waiter has a pending cancellation request, it still
    starts/awaits the shielded task and resumes normally with its result or
    error; the waiter's own pending cancellation applies again at its next
    cancellation point after that await. `std.task.spawn` of a shielded task
    attaches it normally; cancellation requests on the owner are recorded on
    the shielded child but not delivered.
- A synchronous native call is never interrupted mid-call: cancellation is
  observed after the call returns at the next cancellation point, unless the
  native function calls `HostContext::check_cancelled()`
  (§10.6) and returns the resulting error. Long-running synchronous native
  calls therefore delay cancellation and block the whole isolate; waiting
  operations are provided as async host operations (§10.6).
- A task suspended on an unmasked async host operation whose cancellation is
  delivered cancels the operation: the runtime invokes the operation's
  cancellation hook, drops the operation, and resumes the task with the
  cancellation error once cancellation cleanup has acknowledged; host
  operations must be cancel-safe and release resources deterministically
  (§10.6). A request that arrives while the task is shielded does not cancel
  the in-flight operation while the shield remains active.
- A native call that never returns, or an infinite loop inside a shielded
  task, can delay its own cancellation and its owner's completion
  indefinitely; structured concurrency guarantees ordering and ownership, not
  forcible preemption. Script loops that are not shielded are interrupted at
  cancellation points.

**Scheduling, yielding, and determinism**

- Each isolate has one cooperative, single-threaded executor. It never runs
  two tasks in the isolate at the same time and never preempts a running task
  at an arbitrary instruction to schedule another task. A task runs until it
  completes, suspends at an `await`/async host operation/channel wait, calls
  an operation that yields, or receives an unmasked cancellation error at a
  cancellation point.
- The ready queue is **FIFO**. Starting a task (spawn or starting an unstarted
  task by `await`), waking a task after an awaited task completes, completing
  a channel operation that readies a waiter, and a host completion delivery
  each append the task to the tail of the ready queue. A task is enqueued at
  most once; stale or duplicate wakes are ignored.
- When several awaiters wait for the same task, they are awakened in the order
  they began waiting. When several senders/receivers wait on a channel, they
  are serviced in FIFO waiting order, with cancelled waiters removed without
  consuming or reordering messages (§10.7).
- `await` of a completed task does not suspend. `await` of an unstarted task
  attaches it as a child, starts it at the tail of the ready queue, and
  suspends the current task; when the target completes, the waiter resumes at
  the tail after other ready tasks. If the current task has a pending
  unmasked cancellation request and the target is not shielded, `await` raises
  the cancellation error before attaching or starting the target.
  `std.task.yield_now()` is an async bundled operation that completes with
  `none`; `await std.task.yield_now()` moves the current task to the tail
  and lets already-ready tasks run first, unless the caller has a pending
  unmasked cancellation request, in which case it raises the cancellation
  error instead (a shielded caller yields and completes with `none`).
- There is no time slicing and no automatic yield in loops. A synchronous loop
  that never awaits or yields monopolizes its isolate's executor until it
  finishes or observes cancellation at a cancellation point (a loop boundary or
  function call); use `await std.task.yield_now()` to cooperate or move
  CPU-bound work to another isolate. Determinism is guaranteed for a single isolate given the same
  external completion order: synchronous execution, ready-queue order, task
  ownership, and channel waiter order are specified, while completion order of
  external host operations is observed in delivery order and cross-isolate
  execution is inherently concurrent.
- Module top-level and entry top-level code execute in the isolate's root task;
  top-level `await` is allowed and suspends the root task while other ready
  tasks in that isolate may run. Module initialization remains dependency-first
  and sequential (§9.5); top-level code never detaches a task from the root
  scope.

---

## 7. Methods

Method call syntax is `receiver.method(args...)` (a Call whose callee AST node
is `Get`). There is no way to partially apply or retrieve a bound method as a
value. Method names, receiver types, argument types, arity, return types, and
mutation permissions are checked statically against the receiver's static type.
A statically known method call never accepts keyword arguments (a compile
error); at an untyped boundary the runtime error is
`METHOD() does not accept keyword arguments` (kind `"arity"`).

### 7.1 Dispatch and mutation semantics

Method call syntax is `receiver.method(args...)`. Arguments are evaluated
first, left-to-right, then the receiver is handled according to whether the
method is **read-only** or **mutating**.

**Read-only methods** evaluate their receiver by value and never require a
mutable place. They work on locals, module globals, captured bindings,
imported bindings, module namespaces, and temporary values alike:

- any value: `copy()`
- record: only `copy()` (no other methods); enum value: only `copy()`
- task: only `copy()` (use `std.task` and `await`, §6.7)
- list<T>: `length`, `index`, `count`, `get`
- bytes: `length`, `get`, `contains`, `find`, `hex`, `decode`, `to_list`, `copy`
- map<K,V>: `length`, `keys`, `values`, `items`, `get`, `contains`, `has`
- string: every string method (strings are immutable)
- cell<T>: `get` (and `copy`); host values: methods the host type marks
  read-only and declares in its host signature (§10.3)
- channel<T>: `send(value)` and `receive()` are **async methods** (calling them
  returns `task<none>` / `task<T>`); the operation runs when the task is awaited
  or spawned (§10.7); they act through the shared channel handle and never
  require a mutable place

**Mutating methods** either change a copy-on-write container binding in place
or act through a shared handle:

- `list<T>`: `append`, `push`, `extend`, `pop`, `insert`, `remove`, `clear`,
  `sort`
- `bytes`: `append`, `push`, `extend`, `pop`, `clear`, `reverse`
- `map<K,V>`: `pop`, `remove`, `set`, `clear`
- `cell<T>`: `set` — **shared-handle exception:** a cell is a shared handle,
  so `set` mutates the cell's interior through the handle, not the variable
  binding. It never requires a mutable place and works on captured, imported,
  or otherwise read-only bindings and on temporaries (§10.5).
- `channel<T>`: `close` — **shared-handle exception:** closes the channel
  through the shared handle, never requires a mutable place, and is idempotent;
  works on captured/imported bindings and temporaries (§10.7).
- host values: methods the host type marks mutating — **shared-handle
  exception:** like a cell, a host value is a shared handle, so a mutating host
  method mutates the underlying resource through the handle, never requires a
  mutable place, and works on captured/imported bindings and temporaries
  (§10.3, §10.6).

For a mutating method of a copy-on-write container (list, map, or bytes) whose
receiver is a place rooted at a variable (`Var`, `Index`, or `Get` rooted at
`Var`), the root binding is resolved statically:

- **local binding** or **module global**: allowed (the local must be definitely
  initialized); each container level on the path is path-copied on write, so
  the mutation affects that binding's path only and persists while preserving
  copy-on-write isolation from aliases.
- **captured binding**: compile-time error `cannot mutate captured binding
  'NAME' (captured by value; use a cell)`.
- **imported binding or module namespace**: compile-time read-only error
  (§9.3, §9.4); read-only methods remain available by value.
- **unbound builtin-only name**: compile-time undefined-name error (e.g.
  `print.append(1)` unless `print` was assigned first).

If a copy-on-write container mutating method's receiver is not a place (a
literal, call result, parenthesized expression, etc.), it is evaluated to an
owned temporary and the method is applied to that temporary; any mutation is
discarded. The method's return value is still returned (useful for `pop()`,
etc.).

Additional rules:

- `copy()` is accepted with **0 arguments on any value** and has the same static
  type as its receiver (for `cell<T>` returns `cell<T>`, etc.). For ordinary
  values it returns a handle clone; for cells, tasks, channels, and host values
  it returns the same shared handle; for module namespaces it returns the same
  namespace.
- Methods are positional-only. A statically checked keyword argument in a
  method call is a compile error; at an `any` boundary it raises
  `METHOD() does not accept keyword arguments` (kind `"arity"`).
- Calling a method on a value whose static type is `none`, `bool`, `int`,
  `float`, `error`, or a function type (other than `copy`) is a compile error;
  a record/enum value accepts only `copy()`; an `any` boundary receiver raises
  the corresponding runtime `TYPE has no method 'NAME'` error until narrowed.
- Method signatures for generic types are checked after generic instantiation:
  list element operations require `T: Eq` where equality is used and `Ord`
  where ordering is used; map keys require `K: Key`; map key arguments must
  have type `K`.
- All method arity/type mismatches at known types are compile errors. At an
  `any` boundary, runtime arity errors use
  `NAME() expects ARITY argument(s), got N`.

### 7.2 `sort()` (lists)

`list<T>.sort()` / `list<T>.sort(key)`:

- Arity 0 or 1. With no argument, `T` must satisfy `Ord`; with a key function
  `key: (T) -> K`, `K` must satisfy `Ord`.
- The receiver (after evaluating arguments) must be a `list<T>`; at an `any`
  boundary otherwise `sort() must be called on a list, got TYPE`.
- A snapshot of the receiver's items is taken, then keys are computed:
  - no argument: keys are the items themselves (in `T` order);
  - with argument: keys are produced by calling `key` with each item as its
    single argument, in item order. Any call error propagates.
- Keys must all be the same statically comparable key type `K` (`int`, `float`,
  `string`, or `bytes`); at the `any` boundary mixed/incomparable keys raise
  `sort() keys must be all numbers, all strings, or all bytes`. NaN number keys
  raise `cannot compare NaN` during key validation. Sorting is **stable
  ascending**.
- `sort` is a mutating method (§7.1). The sorted result is written back into
  the receiver if the receiver is a mutable place rooted at a local binding or
  module global; captured/imported bindings and namespaces are rejected at
  compile time. If the receiver is a temporary, the sorted temporary is
  discarded. Always returns `none`.

### 7.3 List methods

`list<T>` — read-only methods: `length`, `index`, `count`, `get`, `copy`;
mutating methods: `append`/`push`, `extend`, `pop`, `insert`, `remove`,
`clear`, `sort`.

| Method | Static signature | Semantics / errors |
|---|---|---|
| `length()` | `() -> int` | Number of elements. |
| `append(x)` / `push(x)` | `(x: T) -> none` | Appends `x`. Mutating. |
| `extend(other)` | `(other: list<T>) -> none` | Appends all elements of `other`. Mutating. |
| `pop([index])` | `() -> T` / `(index: int) -> T` | Removes/returns last element, or element at `int` index (negative allowed). Runtime errors: `pop from empty list`, index out of bounds. Mutating. |
| `insert(index, value)` | `(index: int, value: T) -> none` | Inserts before `index`; negative adds length, clamped to 0; non-negative clamped to at most length. Mutating. |
| `remove(value)` | `(value: T) -> none` (generic `T: Eq`) | Removes first equal element; missing: `remove: value not in list: REPR`. Mutating. |
| `clear()` | `() -> none` | Removes all elements. Mutating. |
| `index(value)` | `(value: T) -> int` (generic `T: Eq`) | First equal index; absent: `index: value not in list: REPR`. |
| `count(value)` | `(value: T) -> int` (generic `T: Eq`) | Number of equal elements. |
| `get(index)` | `(index: int) -> T` | Same as indexing (negative allowed, bounds error). |
| `sort([key])` | `() -> none` (`T: Ord`) / `(key: (T) -> K) -> none` (`K: Ord`) | See §7.2. Mutating. |
| `copy()` | `() -> list<T>` | Handle clone. |

### 7.4 Map methods

`map<K, V>` (`K: Key`) — read-only methods: `length`, `keys`, `values`,
`items`, `get`, `contains`/`has`, `copy`; mutating methods: `pop`/`remove`,
`set`, `clear`. All key arguments must have static type `K`; all methods taking
a key retain the runtime NaN-key rejection (§4.8).

`items()` returns `list<Pair<K, V>>`, where `Pair<A, B>` is the built-in
prelude record `{ first: A, second: B }`; `enumerate` likewise returns typed
`Pair` entries (§8).

| Method | Static signature | Semantics / errors |
|---|---|---|
| `length()` | `() -> int` | Number of key-value pairs. |
| `keys()` | `() -> list<K>` | Keys in insertion order. |
| `values()` | `() -> list<V>` | Values in insertion order. |
| `items()` | `() -> list<Pair<K, V>>` | `Pair { first: key, second: value }` entries in insertion order. |
| `get(key)` | `(key: K) -> V?` | Value for key, or `none` if absent. NaN-containing key raises `cannot use NaN as a map key`. |
| `get(key, default)` | `(key: K, default: V) -> V` | Value for key, or `default` if absent. |
| `pop(key)` / `remove(key)` | `(key: K) -> V` | Removes/returns value; missing key: `key not found: REPR`. Mutating. |
| `pop(key, default)` / `remove(key, default)` | `(key: K, default: V) -> V` | Removes/returns value, or returns `default` if missing (no error). Mutating. |
| `set(key, value)` | `(key: K, value: V) -> none` | Inserts/replaces, keeping existing key position. Mutating. |
| `contains(key)` / `has(key)` | `(key: K) -> bool` | Whether key exists; NaN key error. |
| `clear()` | `() -> none` | Removes all pairs. Mutating. |
| `copy()` | `() -> map<K, V>` | Handle clone. |

### 7.5 String methods

Strings are immutable; all string methods are read-only and return new values:

| Method | Static signature | Semantics / errors |
|---|---|---|
| `upper()` / `lower()` | `() -> string` | Unicode case mapping. |
| `strip()` / `trim()` / `lstrip()` / `rstrip()` | `() -> string` | Unicode whitespace trimming. |
| `length()` | `() -> int` | Unicode scalar count. |
| `split()` | `() -> list<string>` | Split on whitespace runs, omitting empty parts. |
| `split(sep)` | `(sep: string) -> list<string>` | Split on non-empty separator (runtime error if empty). |
| `join(list)` | `<T>(list: list<T>) -> string` | Joins elements with Display formatting (`T` must be a statically known type; `any` must be narrowed). |
| `replace(from, to)` | `(from: string, to: string) -> string` | Replaces all occurrences. |
| `contains(s)` | `(s: string) -> bool` | Substring test. |
| `starts_with(s)` / `ends_with(s)` | `(s: string) -> bool` | Prefix/suffix tests. |
| `find(s)` | `(s: string) -> int` | Character index of first occurrence, or `-1`. |
| `copy()` | `() -> string` | Handle clone (identity of immutable string). |

### 7.6 Any-value method

| Method | Static signature | Semantics |
|---|---|---|
| `copy()` | `<T>(self: T) -> T` | Returns a clone of the receiver handle with the same static type. For COW values this is a shared snapshot (later mutation copies); for cells/host/tasks/channels it returns the same shared handle; for immutable values it returns the same handle. Read-only; works on captured/imported receivers. |

### 7.7 Bytes methods

`bytes` — read-only methods: `length`, `get`, `contains`, `find`, `hex`,
`decode`, `to_list`, `copy`; mutating methods: `append`/`push`, `extend`,
`pop`, `clear`, `reverse`. Byte-value arguments have static type `int` and are
range-checked at runtime to `0..255` (`byte value must be in 0..255`).

| Method | Static signature | Semantics / errors |
|---|---|---|
| `length()` | `() -> int` | Number of bytes. |
| `get(index)` | `(index: int) -> int` | Byte value `0..255`; same as indexing (negative allowed, bounds error). |
| `contains(x)` | `(x: int) -> bool` / `(x: bytes) -> bool` | Byte presence or contiguous substring. |
| `find(x)` | `(x: int) -> int` / `(x: bytes) -> int` | 0-based byte index or `-1`. |
| `hex()` | `() -> string` | Lowercase hex, two chars per byte. |
| `decode()` | `() -> string` | Strict UTF-8; invalid raises `invalid UTF-8 at byte N`. |
| `to_list()` | `() -> list<int>` | New list of byte values `0..255`. |
| `append(x)` / `push(x)` | `(x: int) -> none` | Appends one byte; runtime range error if outside `0..255`. Mutating. |
| `extend(other)` | `(other: bytes) -> none` | Appends all bytes of `other`. Mutating. |
| `pop([index])` | `() -> int` / `(index: int) -> int` | Removes/returns byte; empty/bounds errors. Mutating. |
| `clear()` | `() -> none` | Removes all bytes. Mutating. |
| `reverse()` | `() -> none` | Reverses bytes in place. Mutating. |
| `copy()` | `() -> bytes` | Handle clone. |

---
## 8. Builtin Functions

Builtin names (resolved when no local/captured/global shadows them):

```text
print  length  type  string  bytes   integer  float  boolean  enumerate
range  input   args  now   abs     min      max      exit
```

Builtins are first-class values with compiler-known typed signatures (overloaded
or generic where shown). Their calls are checked statically; builtins are
positional-only, so any keyword argument is a compile error (at an `any`
boundary: `NAME() does not accept keyword arguments`, kind `"arity"`). Runtime
conversion/range errors remain catchable for values that pass static typing
but fail at runtime (for example invalid numeric strings, out-of-range bytes,
or `any`-boundary values).

| Builtin | Static signature | Semantics / errors |
|---|---|---|
| `print(...)` | `(any statically known types...) -> none` | Formats each argument with Display (§4.7), joins with one space, writes newline. 0+ args; `any` must be narrowed? Display is universal, so statically known values including narrowed `any` are accepted. |
| `length(x)` | `(string) -> int`, `(bytes) -> int`, `(list<T>) -> int`, `(map<K,V>) -> int` | Character count, byte count, list length, or map pair count. Other static types are compile errors. |
| `type(x)` | `<T>(T) -> string` | Runtime type-name string: `none`, `bool`, `int`, `float`, `string`, `bytes`, `list`, `map`, `function` (user functions and builtins), `error`, `cell`, `task`, `channel`, `host`, `module`; record/enum values return their declared name (e.g. `"Point"`, `"Shape"`). Type names are not first-class runtime values. |
| `string(x)` | `<T>(T) -> string` | Display formatting of any statically known value (§4.7). |
| `bytes(x)` | `(string) -> bytes`, `(bytes) -> bytes`, `(list<int>) -> bytes` | UTF-8 encode a string; copy bytes; convert `list<int>` elements range-checked at runtime to `0..255` (otherwise `byte value must be in 0..255`). Other static types are compile errors. |
| `boolean(x)` | `<T>(T) -> bool` | Explicit truthiness conversion: only `false` and `none` are false; everything else true (§4.2). |
| `integer(x)` | `(int) -> int`, `(float) -> int`, `(bool) -> int`, `(string) -> int` | Convert to exact `int`: float truncates toward zero (non-finite/out-of-range raises `cannot convert number to integer`); bool maps to 0/1; string parses as integer/decimal float per §4.6 old rule and truncates, with `invalid integer: "TEXT"` on failure. |
| `float(x)` | `(int) -> float`, `(float) -> float`, `(bool) -> float`, `(string) -> float` | Convert to `float`: int rounds to `f64`; bool maps to 0.0/1.0; string parses with Rust f64 syntax (failure `invalid float: "TEXT"`). No implicit conversion at other sites. |
| `abs(x)` | `(int) -> int`, `(float) -> float` | Absolute value preserving numeric type; `abs(i64::MIN)` raises `integer overflow`. Other static types are compile errors. |
| `min(a, ...)` / `max(a, ...)` | `<T: Ord>(a: T, b: T, ...) -> T` (1+ args) | Returns the smallest/largest argument of same static type `T` using §4.5 ordering (NaN or incomparable raises runtime error). Ties keep the earlier argument. Zero args is a compile error (runtime `min() expects at least 1 argument, got 0` at an `any` boundary). |
| `enumerate(x)` | `(list<T>) -> list<Pair<int, T>>`, `(string) -> list<Pair<int, string>>`, `(bytes) -> list<Pair<int, int>>`, `(map<K,V>) -> list<Pair<int, K>>` | List of typed `Pair { first: index, second: value }` entries (0-based `int` index; map yields keys in insertion order). Other static types are compile errors. |
| `range(...)` | `(stop: int) -> list<int>`, `(start: int, stop: int) -> list<int>`, `(start: int, stop: int, step: int) -> list<int>` | Half-open arithmetic sequence of `int`; `step == 0` raises `range() step must not be zero`; overflow/size limit raises catchable errors. All arguments must be `int`. |
| `input([prompt])` | `([prompt: string]) -> string` | Optionally prints prompt via Display without newline and flushes; reads one line stripping trailing `\n`/`\r`; EOF yields `""`; I/O error raises. 0 or 1 arg. |
| `now()` | `() -> float` | Monotonic milliseconds from a process-local epoch (f64). |
| `args()` | `() -> list<string>` | Script arguments after the source path; empty in REPL. |
| `exit([code])` | `([code: int]) -> never` | Terminates process with exit code (converted to i32); not catchable. 0 or 1 arg; non-int compile error. |

Builtins that are passed as first-class function values use their overloaded/
generic signature: a use site must determine a unique instantiation (for
example `f = length; f("hi")` uses the `string` overload; an ambiguous
reference without context is a compile error asking for an annotated wrapper
or lambda). Arguments through `any`/host/embedding boundaries are checked at
runtime with the catchable error wording defined for these builtins.

---
## 9. Modules and Imports

This section specifies the module, import, and checked module-interface system.
Imports are resolved and typechecked in a static phase before any module body
executes; exported declarations form typed module interfaces consumed by
importers.

`import`, `from`, and `as` are **reserved keywords** (§2.3).

### 9.1 Syntax

`import`, `from`, `as`, and `export` are **reserved keywords** (§2.3).

```ebnf
import_decl    := 'import' dotted_name ( 'as' IDENT )? ;
from_decl      := 'from' dotted_name 'import' import_item ( ',' import_item )* ','? ;
export_decl    := 'export' from_decl ;
import_item    := IDENT ( 'as' IDENT )? ;
dotted_name    := IDENT ( '.' IDENT )* ;
```

Forms:

| Form | Binds in the importing module |
|---|---|
| `import a.b.c` | `c` → read-only typed namespace of module `a.b.c` |
| `import a.b.c as x` | `x` → read-only typed namespace of module `a.b.c` |
| `from a.b.c import foo` | `foo` → exported typed value (or type/constructor) `foo` |
| `from a.b.c import foo as bar, baz` | `bar` and `baz` → exported typed values/types |
| `export from a.b.c import foo` | `foo` → read-only `from` import binding that is also added to this module's exports |
| `export from a.b.c import foo as bar` | `bar` → read-only import binding re-exported under the name `bar` |

Rules:

- Import, `from`, and `export from` declarations are allowed **only at the
  top level** of a program or module (as direct statements of the module's
  top-level block). They are not allowed inside functions, `if`/`while`/`for`
  bodies, expressions, or nested blocks.
- Import declarations are **static and hoisted**: the entire file is scanned
  before any module body executes, and all imported bindings are installed and
  visible throughout the importing module regardless of where the declaration
  appears textually. Their static types are known before checking any body.
- One module per `import` declaration: `import a, b` is **not** supported (use
  two declarations). One or more items are allowed in a `from ... import` and
  `export from ... import` item list; an optional trailing comma is allowed.
- `from mod import Name` imports both the value and, for `record Name` /
  `enum Name` declarations, the nominal type/constructor name in the type
  namespace; a dotted namespace lets `mod.Name` appear in type positions and
  construction forms (`mod.Point { ... }`, `mod.Shape.Circle { ... }`) as well
  as checked value paths. The same holds for names introduced by
  `export from`.
- `export from mod import foo` (optionally `foo as bar`) introduces an
  ordinary read-only `from`-import binding and additionally places that name
  in the module's frozen export snapshot (§9.3) under its exported name. Only
  explicit items are re-exported: there is no wildcard and no namespace
  re-export. A re-exported name must be public in the source module (an
  underscore-private name cannot be re-exported), its type is the source
  module's checked interface type (no new annotation is required), and it
  obeys the same duplicate/collision rules as `from` imports (§9.5).
  Re-exporting is the only way an imported name becomes part of a module's
  exports; a plain `from`/`import` binding stays private to the module.
- **No** wildcard import (`from x import *`), parenthesized item lists,
  relative dot imports (`.foo`, `..foo`), dynamic import expressions
  (`import(expr)`), default exports, or other export forms besides
  `export from ... import ...`.
- Import resolution is per plugin and may reach a dependency plugin's module
  tree through its declared alias (§9.2, §14); the import syntax itself has no
  filesystem search or version syntax.
- Malformed declarations or declarations in a non-top-level position are parse
  errors (with the usual `file: line:col: message` reporting).
### 9.2 Module Resolution and Identity

- **Per-plugin resolution.** Every module belongs to a plugin boundary: the
  root project (its own boundary) or a declared dependency plugin (§14). An
  import in a module is resolved against that module's own plugin only, in
  this order:
  1. the runtime's native module registry — bundled `std.*` modules and
     embedder-registered native modules (§10.2); these root names are reserved
     and are never shadowed;
  2. the importing plugin's own modules — its source module tree and the
     native modules declared by its own compiled native part (§10.8);
  3. the dependency plugins declared by the importing plugin's manifest, by
     their local aliases (§14.2).
  Transitive dependencies are not visible: a plugin may import only its own
  modules and the plugins it declares directly. A dependency alias whose name
  collides with the importing plugin's own top-level module name (`x.lv` or
  `x/...`) is a load-time error (`dependency alias 'x' conflicts with project
  module 'x'`), never a silent shadow; the alias can be renamed (§14.2).
- **Project root (root project).** Imports in the root project's modules are
  resolved relative to the project root — never relative to the importing file
  and never to the current working directory (unless that is the root).
  - A directory containing `levitas.toml` is a project manifest/root marker.
    When the entry file (or a checked project) contains at least one top-level
    `import`/`from` declaration, the loader searches upward from the entry
    file's directory (including that directory) for the nearest ancestor
    containing `levitas.toml`; if found, that directory is the project root.
    Manifest discovery is **lazy**: a single-file program with no imports
    performs no `levitas.toml` filesystem probes, keeping cold start free of
    extra stat calls (§13.3).
  - If no manifest is found, `lv run` uses the directory containing the entry
    file as the project root.
  - Tool commands (`check`, `test`, `lint`, `fmt`) use the nearest ancestor
    manifest from the current working directory (or the nearest manifest for an
    explicit file path); without a manifest the project root is the current
    working directory (§12.1).
  - `--root <dir>` (or the embedder's project-root setting) overrides the
    project root for any command. For the REPL the project root is the process's
    current working directory at startup unless overridden.
  - The manifest's `[plugin]` table selects the plugin project kind (§14.1);
    its absence means a runnable project. A manifest may declare dependencies
    (§14.2); the compile gate then reads `levitas.lock` and the global plugin
    store (§14.3) and never resolves versions or accesses the network.
- **Name → file mapping.** For the root project, a dotted module name `a.b.c`
  maps to exactly one source path:

  ```
  <project-root>/a/b/c.lv
  ```

  Each dotted segment is an identifier; the `.lv` extension is implicit and
  fixed. Source modules have no search path, no `LEVITAS_PATH`/environment
  lookup, no extension alternatives, and no plugin `__init__`/index file
  convention. The same rule applies inside every plugin: a plugin's own
  modules are addressed without an alias prefix (its directory is its module
  root), with `<plugin-root>/a/b/c.lv` for module `a.b.c`.
- **Dependency plugin namespaces.** A dependency declared with local alias
  `j` for canonical plugin `json` contributes a namespace under that alias:
  - a single-segment import `j` resolves to the dependency plugin's **root
    module** — the source file named by `[plugin] root` (default
    `<name>.lv`), or a native module declared under that name;
  - `j.a.b` resolves to module `a.b` of the plugin — `<plugin-root>/a/b.lv`
    for source modules, or the native module `a.b` declared by the plugin's
    compiled native part (§10.8).
  Dependencies are only reachable through declared aliases; the canonical
  plugin name is used in diagnostics and identity, not as an implicit import
  root. Importing a plugin's root module when the plugin declares no root
  module is a module-not-found error.
- **Module visibility across plugins.** A module path segment beginning with
  `_` marks a module as private to its plugin boundary (source file or
  directory segment, or native module name). Private modules are importable
  from modules of the same plugin but from no other plugin or the root project
  (`module 'json._sys' is private to plugin 'json'`). Non-underscore modules
  are public and may be imported by any plugin that declares the plugin as a
  dependency. Binding-level underscore privacy remains separate (§9.3). The
  root project is its own plugin boundary.
- **Native modules.** The top-level segment `std` is reserved for bundled
  native modules supplied by the runtime (§10.2) with checked type signatures;
  an embedder may register additional native modules by explicit registration
  with typed or `any`-boundary descriptors. Native modules resolve against the
  runtime's native module registry before any other resolution. Native modules
  delivered by a plugin are part of that plugin's module tree (§10.8, §14.1)
  and are reachable only through declared plugin aliases; there are no
  filesystem plugin search directories, no filename probing, and no implicit
  library loading. A path plugin is declared with a `path` dependency (§14.2).
- **Identity.** A file module's identity is its canonical file path. The same
  file imported via multiple paths/aliases is the **same module**, initialized
  once and typechecked once. The entry file itself is the root module and
  participates in identity resolution: an import that resolves to the entry
  file's path is a circular import. Native modules are identified by
  `(plugin identity, module name)` — bundled `std` modules by their registered
  module name, plugin native modules by their plugin's identity plus module
  name.
- **Display name.** A root-project module's display name is its dotted name
  relative to the project root (e.g. `utils.math`); the entry file displays by
  its file stem (e.g. `main`). A plugin module's display name is its canonical
  plugin-qualified name `<plugin-name>.<module>` (the root module displays as
  `<plugin-name>`), regardless of the local alias used by an importer.
  Diagnostics, cycle reports, and namespace display names use these names.
- Missing or unreadable module files, missing dependencies, and unsatisfied
  lock/store state are **compile/load-time errors**, reported before any code
  runs (§11.5, §14.3).
### 9.3 Visibility, Exports, and Contracts

- **Enforced underscore privacy:** a top-level binding whose name begins with
  `_` is private to its module. Private names cannot be imported with
  `from ... import`, do not appear in the module namespace, and accessing them
  through a namespace is a compile-time error. At the module level, any path
  segment beginning with `_` marks a module private to its plugin (§9.2).
- **Exports** of a module are a frozen snapshot taken when the module finishes
  initialization, containing every **own** (non-imported) top-level binding
  whose name does not start with `_`, plus every name explicitly re-exported
  with `export from` (§9.1). This includes top-level function
  definitions and top-level variable bindings created during module
  initialization (typed bindings, assignments, destructuring, `for` loop
  variables at module top level, `record` and `enum` declarations, `match`
  pattern bindings at top level, etc.). Builtins are never exported.
- **Exported contracts are annotated.** Exported functions must annotate every
  parameter and return type; exported top-level variable bindings must use an
  explicit type (`x: T = ...`) or have an annotated declaration; record/enum
  field types are always annotated. Private top-level helpers and bindings
  (leading `_`) may infer their types. Types of top-level bindings created by
  destructuring/loop patterns in module initializers are inferred and recorded
  in the checked interface. The entire exported interface is fixed before
  importers are checked, so bodies cannot leak inferred implementation types
  into the interface. Re-exported names carry the checked interface type of
  their source module and need no new annotation.
- **Imported names are re-exported only explicitly.** If module `a` does
  `from b import foo`, then `foo` is private to `a` and is not part of `a`'s
  exports; another module must import `foo` from `b` directly. An explicit
  `export from b import foo` (§9.1) imports `foo` read-only and adds it to
  `a`'s exports under that name (or the `as` alias). Importing never
  re-exports implicitly, and wildcard re-exports do not exist.
- **Imported bindings are strictly read-only.** In the importing module's
  top-level scope, assigning to, redefining, or pattern-binding an imported
  name is a **compile-time error** (`cannot assign to imported binding
  'NAME'`). Place assignment and mutating methods of copy-on-write containers
  (lists, maps, bytes) through an imported binding are compile-time read-only
  errors (`cannot mutate imported binding 'NAME' (read-only)`): e.g.
  `from utils.data import items; items.append(1)` and `items[0] = v` are
  rejected. Shared-handle mutation is the explicit exception: `c.set(v)` on an
  imported `cell` and mutating host-value methods on an imported host handle
  act through the handle and remain allowed (§10.3, §10.5). Read-only methods
  (`items.length()`, `items.copy()`, `items.get(0)`, string methods, ...)
  evaluate the receiver by value and remain allowed (§7.1). `copy()` produces a
  local value that may be modified locally. Inside a function, a bare
  assignment to an imported name is a bare assignment and is therefore local to
  the whole function under §6.4, shadowing the import within that function; it
  never rebinds the import and starts uninitialized until assigned.
- **No in-place mutation of copy-on-write values through imports or
  namespaces** (see also §9.4). Export snapshots and imported handles are
  frozen views for ordinary COW values; the exporter and other importers are
  never affected by container mutation through an importer. Shared-handle
  state (`cell`/host value interiors) is the deliberate exception: handles
  copied into snapshots keep their identity, so interior/resource mutation
  through one alias is visible through every alias (§10.4, §10.5).
- **Snapshot bindings, no live bindings:** `from` imports copy the exported
  value handle at initialization time; `import` namespaces reference the
  frozen export table. If a module's own functions later mutate a module-level
  container in place, copy-on-write means the frozen namespace snapshot and
  other importers keep the COW value as of module completion; internal module
  state and imported namespaces do not stay live-linked. Cells, tasks,
  channels, and host values embedded in an export are shared handles; their
  interior/state/resource state remains visible through all aliases (§10.4,
  §10.5).

### 9.4 Namespace Value

A module namespace is a read-only first-class value with a nominal module type
listing its exported names and their checked static types:

- **Type:** each module has a distinct namespace type reported by `type(ns)` as
  `"module"`. The type carries the exported members; unknown/private member
  accesses are compile-time errors.
- **Display / repr:** `<module DOTTED_NAME>` (e.g. `<module utils.math>`).
- **Equality:** two namespace values are equal (`==`) iff they refer to the
  same module identity (same canonical module). A namespace is never equal to
  a value of another type. `copy()` is accepted (any-value method) and returns
  the same namespace handle (so `ns == ns.copy()` is true). Module namespaces
  satisfy `Eq` and `Key` by identity.
- **Attribute read:** `ns.name` returns the exported value bound to `name` with
  its declared static type. Missing/private names are compile-time errors
  (`module 'a.b' has no exported name 'name'` /
  `name '_name' in module 'a.b' is private`). Exported record/enum type names
  are available in type positions and construction forms:
  `ns.Point { x: 1 }` constructs a record (§4.10), `ns.Shape.Circle { radius: 1.0 }`
  constructs a variant, and `ns.Color.Red` reads a nullary variant (§4.11).
- **Attribute call:** `ns.name(args...)` **calls the exported function value**
  with no receiver/`self` binding — a module namespace is not a method
  receiver. The call is checked against the exported function's static
  signature (arity, keyword names, argument types, generic inference). If the
  export is not callable, it is a compile-time error (or the normal boundary
  non-callable error on `any`). Reading `ns.name` without calling yields the
  typed function value. `from`-imported functions are called as ordinary
  variable callees. Keyword arguments follow §6.3: an exported user-defined
  function accepts them according to its parameters, a native export accepts
  them when its typed signature declares parameter names, and built-in exports
  are positional-only.
- **No mutation of the namespace or COW exports:** assigning or
  compound-assigning an attribute (`ns.name = v`, `ns.name += v`) is a
  compile-time error (`module 'a.b' is read-only: cannot assign '.name'`).
  Place-chained mutation of copy-on-write containers through a namespace is
  also a compile-time read-only error: `ns.items[0] = v`,
  `ns.items.append(1)`, `ns.items.set(...)`, `ns.items.sort()` are rejected
  (`module 'a.b' is read-only: cannot mutate '.name'`). Shared-handle
  interior/resource mutation is the explicit exception: calling `ns.c.set(v)`
  on an exported `cell` or a mutating method on an exported host handle works
  through the handle without rebinding or mutating the namespace (§7.1, §10.3,
  §10.5). Read-only access remains allowed: `ns.items[0]`,
  `ns.items.length()`, `ns.items.copy()`, and calling exported functions
  `ns.fn()`. Indexing, slicing, iteration, membership, and container methods on
  the namespace value itself are unsupported and rejected statically.

### 9.5 Static Loading, Validation, Typechecking, and Initialization

Loading and checking are a separate **static phase** that completes before any
module body executes. The order is:

1. **Parse entry:** lex/parse the entry file and collect its top-level import
   and `export from` declarations.
2. **Resolve project and plugin graph:** when imports are present, discover the
   root project manifest (§9.2) and its kind (§14.1). If the manifest declares
   dependencies, read `levitas.lock`, map registry dependencies to their
   directory in the global plugin store (§14.3), and map path dependencies to
   their filesystem directories; the compile gate never resolves versions and
   never accesses the network — a missing or outdated lockfile, a missing
   store entry for a registry dependency, or a checksum mismatch is a
   load-time error with a
   `lv install`/`lv add` hint. When compiled-plugin loading is disabled by
   policy (`--no-native`), importing a native plugin module is a load-time
   error (`native plugin modules are disabled`); source modules still resolve.
   Imports are then resolved by the per-plugin
   rules of §9.2: within the root project, inside each dependency plugin's own
   module tree (source files plus its native module declarations), and through
   declared dependency aliases, with underscore-private modules checked at this
   stage. Source modules are read as UTF-8, lexed, and parsed; each canonical
   file is parsed once. For a dependency plugin's native modules, the
   host-target prebuilt library is opened during graph resolution to validate
   its ABI version, module list, and export metadata (including declared typed
   signatures); no plugin export, init hook, or other plugin code runs during
   checking. A missing native library for the host target is a load-time error
   only when a native module of that plugin is actually imported. Library-open,
   ABI-mismatch, or descriptor-validation failures are load-time errors, like
   a missing or unreadable source file, and abort loading before any user code
   runs. Recursively collect each module's imports. Any missing module, read
   error, plugin/lock/store error, or lex/parse error aborts loading before
   any user code runs. Manifest discovery for the project root happens here,
   only for files that have import/from declarations (§9.2).
3. **Static validation:** check for:
   - circular imports across the whole module graph, including across plugin
     boundaries (§ below);
   - duplicate imported binding names within a module
     (`duplicate import binding 'x'`), including names introduced by
     `export from`;
   - imported/re-exported binding names colliding with the module's own
     syntactically visible top-level declarations
     (`cannot bind import name 'x': already defined in this module`);
   - re-exported names not exported by the source module, or private
     (`_`-prefixed) names re-exported;
   - dependency aliases colliding with the importing plugin's own top-level
     module names (§9.2);
   - modules made private by an underscore segment imported from outside
     their plugin.
4. **Interface collection and typechecking:** collect each source module's
   declared contracts (exported function signatures, top-level variable
   annotations, record/enum declarations, generic parameters/constraints,
   exported names) and build its checked module interface in dependency-first
   order across the whole plugin graph. `export from` names contribute the
   source interface's checked type to the re-exporting module's interface.
   Typecheck every module body against its interface and its imports' checked
   interfaces, including generics, exhaustiveness, definite assignment,
   read-only mutation, and `any` narrowing (§4.13). Any type error rejects the
   program before any module body runs. Missing/private `from` names and
   duplicate/conflicting imports are compile-time errors reported at this stage
   (or earlier when statically detectable). Native module signatures come from
   the compiler's signature catalog for bundled `std` modules and from the
   compiled plugin's declared signatures for plugin native modules; a public
   native export of a plugin must declare a checked signature at plugin build
   time (§14.5), while omitted declarations in a private native module surface
   as `any` boundary values that must be narrowed (§4.13.6).
5. **Topological initialization:** execute module bodies once each in
   deterministic dependency-first order across the whole plugin graph. For each
   module, visit its import declarations in source order (depth-first);
   initialize each not-yet-initialized dependency recursively, then execute
   the module's own top-level statements in order. Native modules — bundled,
   embedder-registered, or declared by a plugin (§10.2, §10.8) — initialize
   once per interpreter through their init hook (if any) when first reached,
   before the importing module's body runs. All of a module's imports are
   bound before its body starts. Already-initialized dependencies are skipped.
   The entry module executes last.
6. **Freeze exports:** after a module's body completes, freeze its export
   snapshot (§9.3) and mark the module initialized. Types are already erased
   from the compiled bytecode; the runtime snapshot contains values only.

- **Imported modules may contain arbitrary top-level statements** (in addition
  to function/variable definitions). Those statements run exactly once, in the
  deterministic dependency-first order above. They cannot contain import
  declarations inside nested blocks/functions; all import declarations are
  top-level and are processed during the static phase.
- **Top-level `await`:** module top-level code executes in the isolate's root
  task (§6.7), so `await` is allowed at module top level; its operand/result
  types are checked like any expression. It suspends the root task while
  already-ready tasks in the isolate may run; it never causes another module's
  body to initialize early. Module initialization remains sequential in
  dependency-first order, and an uncaught error from a top-level await aborts
  initialization/execution like any other runtime error in the module body.
- **Circular imports are rejected.** If resolution encounters a module that is
  currently being loaded (an in-progress ancestor in the DFS), loading fails
  with `circular import: a -> b -> a` showing the cycle using module display
  names (§9.2). There is no partial initialization and no circular-import
  support. Cycles across plugin boundaries are rejected the same way.
- **Failure ordering:** graph construction, static validation, and
  typechecking (missing files, manifest/lock/store errors, dependency-alias
  conflicts, private-module imports, plugin load/ABI/descriptor errors, bad
  import placement, duplicate/conflicting import bindings, re-export errors,
  cycles, type/interface errors) all complete before initialization, so those
  errors never leave half-initialized modules behind and never execute any
  Levitas code.
### 9.6 Module Environments and Scoping

- Every module (including the entry module) has its **own environment**: its
  own top-level bindings plus its read-only imported bindings and frozen
  exports. The entry module's globals are never visible to imported modules.
- **Lookup** for code executing in a module follows the lexical rules plus
  module isolation and is fully resolved statically for types:

  1. the current call's local bindings (function-wide locals; uninitialized
     reads are compile-time definite-assignment errors), then its captured
     bindings (by-value typed snapshots, §6.4); caller scopes are never
     consulted;
  2. the **defining module's** top-level bindings with their checked static
     types (own globals and read-only imported bindings of the module where
     the currently executing function was defined);
  3. the builtin names (§8) with their typed signatures, resolved last.

  Code never sees the importer's or caller's module globals; cross-module
  access happens only through explicit imports.
- **Assignment:**
  - inside a function call, bare/compound/destructuring assignment, loop
    patterns, catch bindings, match pattern bindings (§6.6), and nested
    function definitions bind function-wide locals (§6.4); they never write a
    module global or import;
  - at module top level, bare assignment writes the module's own top-level
    binding table (checking the assigned type against its annotated/established
    type); attempting to assign/rebind an imported binding is a compile-time
    error as described in §9.3;
  - place assignment and mutating methods of copy-on-write containers resolve
    the root against the current call first: a local binding (definitely
    initialized) or the defining module's own global is mutable (path-copied
    per §6.5); captured bindings, imported bindings, and namespaces are
    compile-time read-only errors for these mutations. Place mutation never
    crosses into another module's environment. Shared-handle mutation
    (`cell.set()`, mutating host-value methods) acts through the handle and
    remains allowed wherever the handle is reachable (§7.1, §10.3, §10.5).
- **Function values carry their defining module identity.** When a function is
  defined in module `m`, its value is bound to `m`. Calling it from any other
  module still resolves globals/captures relative to `m`, with types checked
  against `m`'s interface. This allows module functions to recurse, call other
  functions in their module, and use module-level bindings and imports
  regardless of who calls them, without copying the module environment into
  each function value or creating ownership cycles.
- **Builtins** are resolved last in every module; each module may shadow them
  independently through its own bindings/imports.
- **Capture semantics are unchanged:** function definitions/expressions take a
  by-value typed snapshot of the current call's captured bindings and
  initialized locals at definition time (§6.4). Module top-level bindings are
  not copied into that snapshot; they are resolved through the defining
  module's environment.

### 9.7 REPL Behavior

- The REPL runs inside one persistent root module whose project root is the
  process working directory at startup. It keeps a persistent typed global
  environment.
- Each REPL input is parsed and typechecked against the accumulated environment
  before evaluation; type errors are reported and the input is rejected without
  changing the environment. Successful bindings extend the typed environment
  for later inputs.
- Top-level `import`/`from` declarations entered in the REPL use the same
  static resolution, validation, typechecking, and initialization rules; a
  loaded module is cached for the REPL session and initialized at most once.
- Modules are not hot-reloaded: editing an imported file on disk and importing
  it again reuses the already-initialized module. (Restart the REPL to reload.)
- Import bindings created in the REPL root are read-only like any other
  module's imported bindings; REPL globals/functions persist as root-module
  top-level bindings across inputs and may be redeclared/reassigned in new
  inputs with type compatibility checks.
- Multi-line input joining (`... ` prompt / `is_eof`) is unchanged; an import
  declaration is a complete statement once its dotted/import list is complete.
- **Async input:** each REPL input executes as the isolate root task (§6.7), so
  top-level `await` is allowed and typed. Before the next prompt, the root
  task's scope has closed and drained: every task started by the input has
  completed or was cancelled, so tasks never leak across inputs. The root
  module and its globals persist as before.

### 9.8 Interaction with Existing Semantics

- The static types, value semantics, equality, ordering, operators, slicing,
  and methods of §§4–7 apply unchanged; module namespaces are typed values
  described in §9.4.
- `print(ns)` prints `<module NAME>`; `string(ns)` produces the same Display
  text; `type(ns)` returns `"module"`; `ns == ns2` follows identity rules;
  boolean conditions require `bool` (use `boolean(ns)` for the explicit
  truthiness conversion, which is `true`); namespaces satisfy `Eq`/`Key` by
  identity and may be container elements/map keys.
- `length(ns)` is a compile-time type error (`length() of <module ...> (type
  module)` at an `any` boundary).
- The `copy()` method works on namespaces; no other methods do.
- When a program contains no import declarations, the entry file is simply the
  only module and no manifest discovery or module machinery runs; the compile
  gate still typechecks the entry file before execution. The specified static
  and runtime semantics still apply to single-file programs. Import-free
  programs never read `levitas.lock`, the global plugin store, or compiled
  plugin libraries (§14).

---
## 10. Standard Library and Native Modules

This section specifies the Rust-backed standard library, native modules, host
values, cells, the concurrency runtime and modules, and the embedding API. All
standard-library and native-module exports have checked static type signatures
collected in the compiler's signature catalog (§10.5); untyped embedder/plugin
boundaries surface as `any` and require explicit narrowing (§4.13.6). The
concurrency runtime includes its async host-operation ABI (§10.7). `std.test`
and the remaining planned modules at the end of §10.5 are specified design not
yet implemented (§15.4).

### 10.1 Principles

- **Batteries included, no install step.** Core functionality ships in the
  single `lv` binary. Scripts do not need a package manager for the
  standard library.
- **Statically typed interfaces.** Every bundled module, builtin, and method
  has a compiler-known signature; `import` consumes checked module interfaces
  exactly like source modules (§9.5).
- **Native is an implementation detail.** Scripts import native and
  Levitas-written modules through the same `import` syntax and consume them
  through the same typed namespace values (§9.4).
- **Rust-backed, narrowly exposed.** Native functionality is written in Rust
  and exposed through a small host interface rather than ad-hoc hidden
  builtins.
- **Plugins unify source and native code.** A distributable plugin (§14)
  provides a module namespace that may contain Levitas source modules,
  compiled native modules, or both under one name, version, and lockfile
  entry.
- **Lazy.** Unused standard-library, native, and plugin modules cost no
  startup time or memory; plugin libraries are not opened without an import
  (§10.8, §13.3).
- **Capability-scoped.** Scripts can reach only the host functionality that the
  runtime or embedder actually registers or explicitly enables (for example
  compiled plugin loading, §10.8, §14).

### 10.2 Native modules and resolution

- Bundled native modules live under the reserved top-level module segment
  `std`, for example `import std.fs` or `from std.json import parse`. The `std`
  segment resolves against the runtime's native module registry and never
  against a file or directory named `std`.
- Embedders may register additional native modules on an interpreter instance
  by dotted module name. Registration fails if the name is `std`, begins with
  `std.`, or collides with an already registered native module. The native
  registry is checked before filesystem mapping, so a registered native module
  takes precedence over a project file of the same name; embedders should
  namespace host modules (for example `myapp.fs`) to avoid shadowing project
  files. Host-registered modules never resolve by filesystem probing.
- Native modules participate in the static loading model of §9: resolved and
  validated as part of the module graph, assigned checked interfaces (built-in
  catalog signatures for bundled modules; declared signatures or `any` exports
  for embedder modules), initialized once, exported through a frozen namespace,
  with `_` privacy and read-only imports. They are not live bindings; shared
  state is carried by host values and `std.cell` handles.
- Native modules are declared in Rust through the native-module definitions
  of §10.6. Bundled and embedder-registered modules are compiled into the
  interpreter binary or embedding application; plugin native modules are
  loaded from a plugin's compiled shared library through the versioned ABI of
  §10.8. Both forms expose the same native-module contract.
- Native modules delivered by plugins (§10.8, §14) are not registered ahead of
  time. When compiled plugin loading is enabled by policy (§10.8), they are
  resolved only through the module namespace of a declared plugin dependency
  (§9.2): a plugin's compiled library declares one or more native modules
  alongside the plugin's source modules. Exports without declared type
  signatures surface as `any` boundary values and must be narrowed before
  typed use; public native exports of a plugin declare checked signatures
  (§14.5). The native registry (`std.*` and embedder modules) always takes
  precedence, and there are no search directories or filesystem probing for
  plugin libraries.
- Only modules actually imported by the program are initialized, and only
  imported plugin libraries are loaded.

### 10.3 Host values (opaque handles)

A distinct value category represents Rust-owned resources and objects that are
not plain Levitas data: file handles, sockets, regex objects, iterators,
database connections, or embedder-defined objects. Its runtime type name is
`"host"` as specified:

- `type(x) == "host"`. Each host type is a **nominal static type** declared by
  its host signature (`MyHostType` or a module-qualified name); operations on
  it are checked statically. Values from untyped host APIs surface as `any`
  and must be narrowed (for example with `is`) before use.
- **Truthiness:** static conditions require `bool`; `boolean(x)` is
  `true` for host values.
- **Equality:** identity by default; immutable value-like host
  types may opt into value equality, which must stay consistent with map-key
  lookup (§4.4). NaN rejection applies only to numeric keys, not host handles.
  Host types declare whether they satisfy `Eq`/`Key`; mutating handles do not
  satisfy value-key constraints unless declared safe.
- **Display:** declared by the host type (default `<host TYPE>`), available to
  formatting for all statically known host types.
- **First-class:** can be stored in variables/containers, passed, returned,
  captured by closures, and used as map keys according to their declared
  equality policy.

A host value type declares a typed signature:

- **Display** — how the value prints and converts with `string()`.
- **Methods** — callable as `receiver.method(args...)` through the same method
  syntax as built-in types, each with a statically checked parameter/return
  signature. Each method is classified read-only (evaluates the receiver by
  value, works on captured/imported bindings) or mutating (mutates the
  resource through the shared handle, like `cell.set`, without requiring a
  mutable place; §7.1). Property-style reads (`x.name` without a call) are
  available only if the host type declares typed properties.
- **Explicit conversions** — the native API converts between Levitas values
  and Rust types explicitly, with errors reported as ordinary catchable Levitas
  errors (kind `"host"`/`"io"`, §6.2) rather than implicit coercions. Untyped
  conversions produce `any` and require narrowing on the script side.
- **Safety at the boundary** — host handles are validated on every native
  call. Operations on a closed or invalid resource return an ordinary Levitas
  error rather than causing undefined behavior. Native code must uphold the
  same memory-safety standard as the runtime; any `unsafe` FFI glue is
  encapsulated and audited.

The Rust-side descriptor surface that declares these capabilities (methods,
property reads, equality policy, iterator opt-in, optional close, and static
type signatures) and the reentrancy rule are specified in §10.6.

**Iterator protocol (opt-in).** A host value type may declare itself an
*iterator* over element type `T`, with static type `iterator<T>`: a stateful
handle over a sequence of `T` values. An iterator host value has
`type(it) == "host"`, compares by identity, and `copy()` returns the handle to
the same iterator; every alias shares the same iteration position (§10.4). It
may be used as the iterable of `for` (§6.1) and exposes the protocol method:

- `it.next()` — 0 arguments. It is a mutating host method through the shared
  handle (like `cell.set`), so it works on captured, imported, or otherwise
  read-only bindings and on temporaries without requiring a mutable place
  (§7.1). Each call advances the iterator by one step and returns a typed step
  record `IteratorStep<T> { done: bool, value: T? }` (or an equivalent typed
  step value): `done == false` with a present `value: T` when an element is
  produced, or `done == true` with `value == none` when exhausted. `none` is
  never overloaded as a done marker. `value` may itself be `none` when
  `T = none` or an optional type.
  - **exhausted:** returns `done: true, value: none`. Exhaustion is sticky:
    every later call reports done (unless the iterator is closed).
  - **failure:** raises an ordinary catchable error (for example kind `"io"`
    or `"host"`, §6.2). A failure is never reported as a done step.
  - **closed or invalid handle:** raises an ordinary catchable error (§10.4);
    in particular `next()` on an iterator after an explicit `close()` (for
    host types that provide one) is an error, not done.
  - Arity errors follow the method convention of §7.1; wrong argument types
    are compile-time errors.

For `for x in it { ... }` over `iterator<T>`, `x` binds with type `T`; the
native iterator step returns an optional value plus a possible error
(`Option<Value>` / `Result<...>` in Rust), and `for` drives the native step
directly without allocating a step per element. Script-level typed steps use
the `IteratorStep<T>` shape above rather than a homogeneous list.

Iterators are single-pass and stateful: there is no restart, rewind, length,
or membership operation. `length(it)` is a compile-time type error and
`enumerate(it)` rejects `iterator<T>` like any other non-list/string/map/bytes
argument. Language-level generators (`yield`) are not part of the language yet
(§15.2); if added, a generator value implements this same protocol with a
statically known element type, so `for` and iterator consumers accept it
without new rules. The exact standard-library helpers built on top of this
protocol (for example collecting an iterator to a list, or lazy
`map`/`filter`/`take` adapters) are part of the standard-library API, not of
this protocol.
### 10.4 Identity, copy, mutation, and cycles

- **Handles, not deep copies.** Assigning, passing, capturing, storing, or
  calling `copy()` on a host value copies the handle, not the underlying
  resource. Native methods mutate the resource and the effect is visible
  through every handle to it. Copy-on-write applies to Levitas containers only:
  copying a list that contains a host handle copies the list, not the open
  resource.
- **Documented exception, alongside shared runtime handles.** Cells, tasks,
  channels, and host values are explicit shared handles in the language:
  aliases never observe mutations of Levitas containers, but they do observe
  interior/state/resource-level effects performed through shared handles.
  Copying a container holding a shared handle copies only the container.
- **Resource lifecycle.** Native objects follow Rust ownership and
  deterministic drop where possible; dropping the last handle runs the Rust
  destructor and releases the resource. Host types that manage external
  resources may expose an explicit `close()` method; operations on a closed or
  invalid handle return an ordinary catchable error. No general tracing GC is
  introduced; the scoped shared-handle collector (§10.5, §10.7) treats host
  values as opaque leaves.
- **Leak-free ownership.** Script callbacks or closures stored inside host
  objects must not create reference-count cycles that leak. The host API
  (§10.6) stores script callbacks only through weak, scope-owned `Callback`
  handles created by `HostContext::callback`. Dropping the last handle to a
  host value runs the type's Rust destructor and releases the resource;
  explicit `close()` releases it earlier. Weak/scope-owned callback handles
  also guarantee host objects cannot keep closures or cells alive in
  uncollectable reference cycles. Task state/results, channel queues, and
  shared handles that can form cycles are covered by the scoped collector
  described in §10.5 and §10.7.
- **Stress-tested.** Long-running collection cycles, repeated host-handle
  creation and destruction, callback registration, and module initialization
  are covered by leak-regression tests (§13.5).

### 10.5 Standard library modules

Bundled modules under `std` are committed parts of the standard library. Each
module is a separate capability: an embedder enables the modules it wants
(§10.6), and all are implemented in Rust, lazily initialized on first import,
and cost nothing when unused.

**Bundled modules**

Static signatures for bundled modules live in the compiler's signature catalog;
calls are checked like source-module calls. Generic type arguments are inferred
from expected types and arguments.

- **`std.cell`** — explicit shared mutable boxes:
  - Construction: `from std.cell import cell`; `cell<T>(initial: T) -> cell<T>`
    returns a new cell handle containing `initial`.
  - Methods: `c.get() -> T` (read-only) returns the current value;
    `c.set(v: T) -> none` stores `v` in the cell's interior. `set` mutates
    through the shared handle, not through the variable binding, so `c.set(v)`
    works on captured, imported, or otherwise read-only bindings and on
    temporaries without requiring a mutable place (§7.1).
  - Type/display: `type(c) == "cell"`; Display and Repr are always the atomic
    `<cell>` and never descend into the contents, so `c.set([c]); print(c)` is
    cycle-safe. Conditions require `bool` (use `boolean(c)` for truthiness;
    cells are true).
  - Identity and copy: cells compare by handle identity: `c == c.copy()` is
    true, two separately created cells are never equal even with equal
    contents. Assignment, parameter passing, returning, closure capture, and
    `copy()` copy the handle to the same cell; all aliases observe `set()`
    changes.
  - Cycles and collection: every possible reference cycle in Levitas passes
    through at least one shared handle — a `cell`, a `task` (state, result, or
    awaiters), or a `channel` (queue, queued messages, or waiters). COW lists,
    maps, records, enums, bytes, strings, errors, and by-value closures form a
    strict DAG without shared handles. Scripts that never create a cell, task,
    or channel pay **zero** collection cost and normal values carry **zero**
    collector metadata overhead. The isolate-local scoped collector reclaims
    cycles rooted at cells and local tasks (including through containers,
    records, enums, closures, or task results); cross-isolate channel cycles
    are reclaimed by the thread-safe channel-graph collector (§10.7). Host
    values remain opaque leaves: neither collector traces through their
    internal state, and host objects keep script callbacks via weak/scope-owned
    handles (§10.4) so they cannot form hidden cycles.
- **`std.task`** — cooperative async task control within the current isolate
  (§6.7, §10.7):
  - `spawn<T>(task: task<T>) -> task<T>` starts an unstarted task as an owned
    child of the current task and queues it on the current isolate's FIFO
    ready queue.
  - `scope` / `shield` have compiler-known generic signatures: for a typed
    callable `(A1, ..., An) -> R` (or async callable returning `task<R>`), they
    accept the callable followed by positional arguments `A1..An` and return
    `task<R>`. `scope` runs it as an explicit nested structured scope, adopting
    a returned task value as its result; `shield` is the same but the task and
    its owned descendants are shielded from cancellation delivery for their
    lifetime (requests recorded but masked; awaiting a shielded task is not an
    interrupting cancellation point).
  - `cancel<T>(task: task<T>) -> none` records persistent cooperative
    cancellation on a task and its owned descendants; unstarted tasks become
    cancelled without running, and repeated requests are idempotent. Each later
    unmasked cancellation point raises a fresh `"cancelled"` error.
  - `yield_now() -> task<none>` is an async operation; awaiting it lets
    already-ready tasks in the isolate run first, unless the caller has a
    pending unmasked cancellation request, which raises cancellation instead.
- **`std.channel`** — bounded thread-safe communication channels (§10.7):
  - `channel<T>([capacity: int]) -> channel<T>` creates a typed channel;
    omitted/zero capacity is rendezvous and positive capacity is a bounded FIFO
    buffer. `T` is inferred from context/use (the buffer element type). There
    are no unbounded channels.
  - Channel methods: `send(value: T) -> task<none>` (async),
    `receive() -> task<RecvResult<T>>` (async; `RecvResult<T>` is a built-in
    generic result record with `done: bool` and `value: T?` — `done == false`
    with a present `value` when a message is received, `done == true` with
    `value == none` once closed and drained), and `close() -> none`
    (synchronous, idempotent).
  - Channel handles are shared handles usable within an isolate and across
    isolates; every send is a value-transfer boundary whose message is copied
    into an isolate-neutral snapshot according to §10.7, even within one
    isolate (cells in a message become independent copies).
  - Send/receive operations are lazy tasks like other async methods, and are
    the single-endpoint form of the runtime's atomic multi-wait registration
    capability; future select/race/timeout combinators use that capability
    rather than racing separate operation tasks (§15.2).
- **`std.isolate`** — parallel isolate capability (§10.7):
  - `spawn` has a compiler-known generic signature: for a typed callable
    `(A1, ..., An) -> R` (or async callable returning `task<R>`), it accepts
    the callable followed by positional arguments of types `A1..An` and returns
    `task<R>` in the caller's isolate. It creates a new isolate (fresh heap and
    module/native state) on a lazily created OS thread, transfers the callable
    and arguments by value (runtime transferability checks apply), starts
    `callable(args...)` as the child isolate's root task, and returns a typed
    task handle representing its result or error. The returned task is owned by
    the caller's current task and obeys structured scope, `await`, and
    cancellation rules. Non-transferable values are rejected at runtime at the
    transfer boundary; static types do not guarantee transferability.
- **`std.time`** — wall-clock access (`unix() -> float`, `unix_ms() -> int`)
  and `sleep` with overloaded signatures `sleep(ms: int) -> task<none>` and
  `sleep(ms: float) -> task<none>` (negative durations are a catchable
  `"value"` error; sleep delegates to the std timer host async operation;
  awaiting it is a cancellation point and cancellation cancels the timer). The
  builtin `now()` remains monotonic timing only. Date formatting/parsing may
  be added later.
- **`std.test`** — test registration and assertions used by `lv test`
  (§12.5): `test(name: string, body: () -> none) -> none`, `assert(condition:
  bool) -> none`, `assert_eq<T: Eq>(actual: T, expected: T) -> none` (failure
  details are rendered with Display). `from std.test import test, assert,
  assert_eq`; available only in test runs and never loaded or paid for during
  normal script startup. Not yet implemented in the reference tree (§15.4).
- **`std.env`** — process-environment access with typed exports:
  `get(name: string) -> string?`, `get(name: string, default: string) -> string`,
  `has(name: string) -> bool`, `set(name: string, value: string) -> none`,
  `remove(name: string) -> bool`, `vars() -> map<string, string>`; see the
  detailed section below.
- **`std.process`** — running other programs as separate OS processes:
  `run(program: string, ...)` / `shell(command: string, ...)` capture
  stdout/stderr as `bytes` and return a typed `ProcessResult` record;
  `spawn(...)` returns a local streaming `process` host handle; `which(program:
  string) -> string?` locates executables and `pid() -> int` returns the
  current process id; see the detailed section below.

**`std.fs`**

Filesystem capability. Paths have static type `string` and are
interpreted with the platform's native path rules; relative paths resolve
against the process working directory. Typed signatures: `join(first: string,
rest...: string) -> string`; `basename/dirname/extension(path: string) ->
string`; `read_text(path: string) -> string`;
`write_text(path: string, text: string) -> none`;
`append_text(path: string, text: string) -> none`;
`read_bytes(path: string) -> bytes`;
`write_bytes(path: string, data: bytes) -> none`;
`append_bytes(path: string, data: bytes) -> none`;
`exists(path: string) -> bool`; `remove(path: string) -> none`;
`rename(from: string, to: string) -> none`;
`list_dir(path: string) -> list<string>` (alias `read_dir`);
`mkdir(path: string) -> none`; `mkdir_all(path: string) -> none`;
`cwd() -> string`; `stderr(args...) -> none`;
`open(path: string, [mode: string]) -> file`;
`lines(path: string) -> iterator<string>`;
`chunks(path: string, size: int) -> iterator<bytes>`. All filesystem failures are catchable errors of kind `"io"`;
argument validation uses kinds `"type"`, `"value"`, and `"arity"`. Host
values created by this module use the local transfer policy: they are not
transferable across isolates or channels (§10.6, §10.7).

- **Path helpers:** `join(first: string, rest...: string) -> string` joins one or more path
  components with native separators; `basename(path) -> string` returns the
  final component (`""` for a root or empty path); `dirname(path) -> string`
  returns the parent path (`""` for a bare filename); `extension(path) ->
  string` returns the extension without the leading dot (`""` when absent).
- **Whole-file text and binary operations:** `read_text(path) -> string`,
  `write_text(path, text) -> none` (create/truncate),
  `append_text(path, text) -> none` (create/append),
  `read_bytes(path) -> bytes`, `write_bytes(path, data) -> none`, and
  `append_bytes(path, data) -> none`. Text operations require valid UTF-8;
  binary operations use `bytes` and never coerce strings. Argument types are
  checked explicitly (for example writing text requires a string and writing
  bytes requires `bytes`).
- **Paths and directories:** `exists(path) -> bool`; `remove(path) -> none`
  removes a file, symlink, or empty directory; `rename(from, to) -> none`;
  `list_dir(path: string) -> list<string>` (also exported as `read_dir`) returns the
  directory entry names sorted lexicographically; `mkdir(path) -> none`
  creates one directory and `mkdir_all(path) -> none` creates missing
  parents; `cwd() -> string` returns the process current directory.
- **Standard error:** `stderr(args...) -> none` formats its arguments like
  `print` (Display form joined by spaces, trailing newline, flushed) and
  writes them to the interpreter's standard error instead of standard output.
  Console stdout/stdin remain the builtins `print` and `input`.
- **File handles:** `open(path: string, [mode: string]) -> file` opens a local
host value with nominal static type `file`, runtime `type(f) == "host"`,
identity equality, display `<file PATH>`, and typed property `path: string`. The optional mode is `"r"` (default, read-only),
  `"w"` (write-only, create/truncate), `"a"` (write-only, create/append),
  `"r+"`, `"w+"`, or `"a+"` (read/write); any other mode is a
  `"value"` error. Typed methods: `read([count: int]) -> bytes` reads at most
  `count` bytes (all remaining bytes when omitted; `count` must be
  non-negative `int`); `read_text() -> string`;
  `read_bytes() -> bytes`; `read_line() -> string?` returns one line
  without its `\n` or `\r\n` terminator, or `none` at EOF;
  `write_text(text: string) -> none`; `write_bytes(data: bytes) -> none`;
  `flush() -> none`; `lines() -> iterator<string>` and
  `chunks(size: int) -> iterator<bytes>` return streaming iterators sharing
  the handle's current position; and `close() -> none`
  is idempotent and releases the OS file. After `close()` every method or
  property read through any alias raises a `"host"` error; reading a
  write-only handle or writing a read-only handle raises an `"io"` error.
  Text reads and `read_line()` reject invalid UTF-8 with `"io"`.
- **Streaming reads:** `lines(path: string) -> iterator<string>` and
  `chunks(path: string, size: int) -> iterator<bytes>` return typed iterator
  host values (§10.3) that own their read file. `lines` yields each line as a string with the trailing
  `\n` or `\r\n` removed (an empty file yields nothing; a final line
  without a newline is yielded). `chunks` requires a positive integer
  `size: int` (positive) and yields `bytes` chunks of at most
  `size` bytes, with a shorter final chunk at EOF and no empty trailing
  chunk. Both iterators expose `next()` and `close()`; exhaustion is
  sticky, a read or UTF-8 failure raises `"io"` from the next step rather
  than reporting done, and releasing the last handle (including leaving a
  `for` loop, §6.1) closes the file deterministically.

**`std.math`**

Exact integer helpers and rounding functions that the core operators and
builtins do not provide. Pure value functions; no host values. The static
signatures below are checked at compile time; integer helpers require `int`
operands (no implicit float conversion — use `integer(f)` explicitly).

| Export | Static signature | Semantics / errors |
|---|---|---|
| `pi` | `float` | Constant π as a float (exported constant). |
| `e` | `float` | Constant e as a float (exported constant). |
| `idiv(a, b)` | `(a: int, b: int) -> int` | Exact floor division: `floor(a / b)` rounded toward negative infinity, exact `int`. Zero divisor raises `division by zero` (kind `"zero_division"`); `idiv(i64::MIN, -1)` raises `integer overflow` (kind `"value"`). |
| `divmod(a, b)` | `(a: int, b: int) -> Pair<int, int>` | Floor-division `Pair { first: q, second: r }` with `q = idiv(a, b)` and `r = a - q * b` (sign of `b` or 0). Zero-divisor/overflow rules as `idiv`. |
| `floor(x)` | `(x: int) -> int`, `(x: float) -> int` | Greatest integer ≤ `x`; `int` is returned unchanged. For `float`: NaN, infinite, or out-of-range results raise `cannot convert number to integer` (kind `"value"`). |
| `ceil(x)` | `(x: int) -> int`, `(x: float) -> int` | Least integer ≥ `x`; same rules/errors as `floor`, with `ceil()` in messages. |
| `round(x)` | `(x: int) -> int`, `(x: float) -> int` | Nearest integer, ties away from zero (`round(2.5) == 3`, `round(-2.5) == -3`); same rules/errors as `floor`, with `round()` in messages. |

- Examples: `idiv(7, 2) == 3`, `idiv(-7, 2) == -4`,
  `d = divmod(-7, 2); d.first == -4; d.second == 1` (a `Pair<int,int>`, not a
  heterogeneous list), `divmod(7, -2) == Pair { first: -4, second: -1 }`.
- Floats are not accepted by integer helpers; write `idiv(integer(7.0), 2)`.
  Static type mismatches are compile errors; runtime failures are the
  catchable errors above (also reachable via `any`-boundary values).
- Further float functions (trigonometry, logarithms, `is_nan`, ...) are not
  part of the v1 surface; exact integer powering can be provided by
  library helpers using explicit `int` multiplication.
**`std.json`**

JSON parsing and serialization over core values. Exports have boundary
signatures: `parse(text: string) -> any` returns a dynamic JSON value that
must be narrowed before typed use (or passed to `stringify`), and
`stringify(value: any) -> string` accepts any statically known value or
boundary value and validates its shape at runtime.

**`parse(text)`** — static signature `(text: string) -> any`; a non-string
argument is a compile error (runtime `parse() argument must be a string, got
TYPE`, kind `"type"`, at the `any` boundary). Accepts any RFC 8259 JSON value
as the top-level value, with optional surrounding JSON whitespace (space, tab,
LF, CR); trailing non-whitespace is an error.

- JSON → Levitas mapping:
  - `null` → `none`; `true`/`false` → bool;
  - array → list; object → map with string keys in source order;
  - string → string, with escapes `\"`, `\\`, `\/`, `\b`, `\f`, `\n`, `\r`,
    `\t`, `\uXXXX` decoded. A `\u` escape pair that forms a UTF-16 surrogate
    pair decodes to the one Unicode scalar value it encodes; a lone high or
    low surrogate is an error (Levitas strings hold scalar values). Unescaped
    control characters U+0000–U+001F are errors; non-ASCII characters pass
    through as-is;
  - number: a token with no fraction and no exponent (`0`, `-12`, `42`) that
    fits the `i64` range becomes runtime `int`; any other number becomes
    runtime `float` parsed to the nearest `f64`. An integer token outside the
    `i64` range, or a float that overflows to infinity, is an error (no silent
    precision loss). Because the result is `any`, tests such as `x is int` /
    `x is float` distinguish them after narrowing.
- Duplicate object keys follow the map-literal folding rule (§4.8): the key
  keeps its first position and the last value wins.
- `parse` returns core runtime values (lists, maps, strings, `int`, `float`,
  bools, and `none`) with static type `any`. It never creates records or
  other types. Narrow the result (outer type tests such as `raw is map<string,
  any>` are permitted at boundary narrowing sites, §4.13.6) before typed use.
- **Errors:** every failure to produce a value raises a catchable error of
  kind `"parse"` (a non-string argument is kind `"type"`): syntax errors, bad
  escapes, lone surrogates, unescaped control characters, out-of-range
  numbers, trailing data, and nesting deeper than the limit. Messages report
  the position (line and column) where the problem was found; wording is
  non-contractual.
- **Nesting limit:** `parse` rejects input nested deeper than **256** levels
  (arrays/objects) with `JSON nesting is too deep (limit 256)` (kind
  `"parse"`) instead of risking stack exhaustion; it is always a catchable
  error, never a crash.

**`stringify(value)`** — static signature `(value: any) -> string`, where the
compiler passes any statically known value or narrowed/boundary value and
runtime shape validation applies. Produces compact JSON text with no
insignificant whitespace (no spaces after `,` or `:`); object keys keep their
insertion or declaration order.

- Levitas → JSON mapping:
  - `none` → `null`; bool → `true`/`false`;
  - exact integer → decimal integer token;
  - float → a JSON number token that parses back to the same `f64`: the
    shortest round-trip decimal form, always containing a `.` or an exponent
    so it re-parses as a float (`2.0`), with `-0.0` preserved; NaN and
    ±infinity cannot be represented and are errors;
  - string → JSON string: `"` and `\` escaped, `\b`, `\f`, `\n`, `\r`, `\t`
    as short escapes, other control characters U+0000–U+001F as `\u00XX`
    (lowercase hex), all other characters emitted as UTF-8 (`/` is not
    escaped);
  - list → JSON array; map → JSON object in insertion order, and **keys must
    be strings** (any other key type is an error); record → JSON object with
    its field names as keys in declaration order, recursively serializing
    field values;
  - values with no JSON form — errors, functions/builtins, enum values, bytes,
    cells, tasks, channels, host values, module namespaces — are errors; cells,
    tasks, channels, and host handles are never traversed. Enums have no JSON form because JSON has no
    sum type: pattern-match and build a map or record explicitly to serialize
    one. Bytes have no JSON form: convert them explicitly (for example with
    `b.hex()` or `b.decode()`) before serializing.
- **Errors:** unrepresentable values raise a catchable error of kind
  `"value"` (for example `cannot serialize NaN as JSON`, `cannot serialize
  map with non-string key as JSON`, `cannot serialize enum as JSON`,
  `cannot serialize bytes as JSON`, `cannot serialize task as JSON`,
  `cannot serialize channel as JSON`, `cannot serialize host as JSON`); wording
  is non-contractual. Arity errors follow the uniform message of §8.
- **Nesting limit:** values nested deeper than **256** levels are rejected
  with `JSON nesting is too deep (limit 256)` (kind `"value"`), never a stack
  overflow.
- **Round-trip:** `parse(stringify(v)) == v` for JSON-representable values
  built from `none`, bools, strings, exact integers, finite floats, lists,
  and string-keyed maps. Records serialize as objects and therefore parse
  back as maps (JSON has no record type): `stringify(Point { x: 1, y: 2 })`
  is `{"x":1,"y":2}`, and parsing it yields a map, never a `Point`. `parse`
  never produces enum values or bytes values.

Example:

```levitas
from std.json import parse, stringify

raw = parse('"ada"')                      // raw: any (JSON boundary)
if raw is string {
    print(raw.upper())                    // ADA
}
print(stringify(Point { x: 1, y: 2 }))    // {"x":1,"y":2}
```

Nested JSON containers are narrowed outer-shape first
(`raw is map<string, any>` / `raw is list<any>`) and then inspected element
by element with further `is`/typed-match tests (§4.13.6).

**`std.env`**

Process-environment capability. Environment variables are Unicode strings
owned by the process: all interpreters and isolates in the same process see
the same environment, and mutations made through this module are visible to
later calls and to child processes started afterwards. Name matching follows
platform rules (case-sensitive on Unix-like systems, case-insensitive on
Windows). All functions are synchronous and create no host values. Argument
validation uses kinds `"type"`, `"value"`, and `"arity"`; environment data
that is not valid Unicode raises kind `"io"`; an operating-system failure to
update the environment raises kind `"host"`.

- **Names and values:** a variable name is a string that is non-empty and
  contains neither `=` nor NUL (`\0`); every function that takes a name
  enforces this rule (`"value"` error when violated). Values are strings;
  they may be empty but must not contain NUL. There is no implicit coercion
  to or from strings.
- **`get(name: string) -> string?` and `get(name: string, default: string) -> string`:**
  returns the value of `name` as a string. With no default, an absent variable
  returns `none` (result type `string?`); with a string default, an absent
  variable returns that default (result type `string`). An existing empty
  variable returns `""`, not the default. Non-string defaults are compile-time
  type errors (use an explicit `match`/`is` if another fallback type is
  desired). If the stored value is not valid Unicode, raises kind `"io"`.
- **`has(name) -> bool`:** returns `true` when `name` exists in the
  environment (including a variable with an empty or non-Unicode value), and
  `false` otherwise.
- **`set(name, value) -> none`:** creates or replaces `name` with string
  `value` (which may be empty). `value` must be a string (`"type"` error
  otherwise) and must not contain NUL (`"value"` error). The update is
  process-global and visible to subsequent `get`/`has`/`vars` calls and to
  child processes started later.
- **`remove(name) -> bool`:** removes `name` if present and returns `true`;
  returns `false` without error when `name` is absent. Removal is
  idempotent.
- **`vars() -> map<string, string>`:** returns a fresh snapshot map from
  variable names to their string values, with keys sorted in ascending Unicode
  code-point order
  (the same order as sorted UTF-8 strings). Later environment changes do not
  affect the snapshot, and mutating the returned map does not affect the
  environment. Entries whose names violate the name rule (for example
  Windows' hidden `=C:` drive entries) are omitted. If any variable name or
  value is not valid Unicode, raises kind `"io"`.
- **Concurrency:** environment mutation is process-global; isolates in the
  same process observe each other's changes (this module creates no values
  subject to transfer snapshots). Access made through `std.env` is
  serialized internally so concurrent script calls do not race; that same
  process-wide lock also serializes `std.process` environment reads
  (`which`, `shell` selection) and child-process startup with `std.env`
  mutations across isolates. Embedders that access the process environment
  from other native threads while scripts mutate it must synchronize with
  script execution (on non-Windows platforms C `setenv` is not thread-safe).
- **Errors:** wrong argument types raise `"type"` (`NAME() ARG must be a
  string, got TYPE`); invalid names and values raise `"value"`; wrong arity
  and keyword arguments follow the uniform rules of §8.

Example:

```levitas
from std.env import get, has, set, remove, vars

home = get("HOME", "")          // string; "" when unset (default must be string)
set("APP_MODE", "debug")        // string value only; process-global
print(has("APP_MODE"))          // true
print(get("APP_MODE"))          // debug
print(remove("APP_MODE"))       // true
print(remove("APP_MODE"))       // false (idempotent)
print(vars().has("HOME") == has("HOME")) // snapshot map; sorted keys
```

**`std.process`**

Process-spawning capability. Programs are started with a **direct argv and no
shell by default**; shell interpretation happens only through the explicit
`shell` function. All functions are synchronous and block the calling isolate
thread (there are no async process operations). Process and stream handles are
local host values (local transfer policy; not transferable across isolates or
channels, §10.6, §10.7). Argument validation uses kinds `"type"`, `"value"`,
and `"arity"`; operating-system failures raise `"io"`; using a closed stream
handle raises `"host"`; a failed `check` option raises `"process"`.

**Invocation and options.** `run(program[, args][, options])` and
`spawn(program[, args][, options])` take a non-empty `program` string without
NUL and an optional list of string arguments (each without NUL). When the
second argument is a map it is the options map instead of positional `args`
(and the map may contain an `args` key); otherwise the second argument is the
argument list and the optional third is the options map. Supplying `args`
both positionally and in options is a `"value"` error. `shell(command[,
options])` takes a non-empty command string without NUL and an optional options
map (no `args` option). Options are a map with string keys; unknown options are
`"value"` errors. Supported options:

| Option | Functions | Meaning |
|---|---|---|
| `args` | `run`, `spawn` | List of string arguments (alternative to the positional list). |
| `cwd` | all | Working-directory string (non-empty, no NUL). Relative paths resolve against the process current directory. |
| `env` | all | Map of string names to string values overlaid on the inherited environment. Names are non-empty and contain neither `=` nor NUL; values must not contain NUL. |
| `clear_env` | all | Bool (default `false`). When true, the child starts with an empty environment before `env` is applied. |
| `stdin` | `run`, `shell` | String or `bytes` data written to the child's stdin, which is then closed; `none` or omission gives the child a closed (null) stdin. Child output capture is always concurrent with stdin writing. |
| `stdin`, `stdout`, `stderr` | `spawn` | Stream mode: `"pipe"` (default), `"inherit"` (the parent OS process's standard stream), or `"null"`. Any other string is a `"value"` error. |
| `timeout_ms` | `run`, `shell` | Non-negative `int` in milliseconds. If it expires, the child process tree is killed and reaped and the result has `timed_out: true`, `exit_code: none`, and `success: false`; already-captured output is retained. |
| `check` | `run`, `shell` | Bool (default `false`). When true and the result is not successful (non-zero exit, signal termination, or timeout), raises a catchable error of kind `"process"` describing the failure. |

Without `clear_env`, the child inherits the current process environment,
including mutations made through `std.env` before the call. Side-effect-free
option validation precedes spawning; a pending unmasked cancellation request
at the call prevents spawning and raises `"cancelled"`.

**`shell(command[, options]) -> ProcessResult`.** Runs the command string
through the system shell: `/bin/sh -c COMMAND` on Unix-like systems, and
`%COMSPEC% /C COMMAND` (falling back to `cmd.exe`) on Windows. It accepts the
same options as `run` except `args`, and has the same capture, stdin,
timeout, and `check` behavior. No other function ever uses a shell.

**`ProcessResult` record.** `run` and `shell` (and `wait_with_output`) return
a record whose type name is `ProcessResult` with fields, in order:

- `exit_code`: `int?` — the exit code for a normal exit, or `none` when
  terminated by a signal or when `timed_out` is true.
- `signal`: `int?` — the terminating Unix signal number, or `none`
  otherwise (always `none` on Windows).
- `success`: bool, true only for a normal exit with code 0 and not timed out.
- `timed_out`: bool, true when a timeout expired and killed the child.
- `stdout`: `bytes` captured from the child's standard output.
- `stderr`: `bytes` captured from the child's standard error.

Output is always captured as `bytes`, never implicitly decoded or required to
be UTF-8; scripts call `.decode()` when it is text. Capturing uses concurrent
readers for both output streams and an optional stdin writer, so a child that
writes more than an OS pipe buffer to either stream (or reads stdin) does not
deadlock `run`. A broken pipe when writing stdin (for example because the
child exited without reading all input) is ignored. Non-zero exits and
signals are ordinary result values unless `check: true` is set.

**`spawn(program[, args][, options]) -> process`.** Starts the program and
returns a local host value of type name `"process"` (display
`<process PROGRAM>`). It accepts `args`, `cwd`, `env`, `clear_env`, and the
three stream-mode options. Aliases of a process handle compare equal and share
the same child state. Properties:

- `pid`: exact integer child process id.
- `stdin`: a `process_input` host stream when stdin mode is `"pipe"`, else
  `none`. Display `<process stdin>`.
- `stdout` / `stderr`: a `process_output` host stream when the mode is
  `"pipe"`, else `none`. Display `<process stdout>` / `<process stderr>`.

Methods:

- `wait([timeout_ms]) -> ProcessStatus`: waits for the child and returns a
  `ProcessStatus` record with fields `exit_code`, `signal`, `success`, and
  `timed_out` (same meanings as in `ProcessResult`). The first wait stores
  the status; later calls return the cached status immediately. If an optional
  non-negative integer `timeout_ms` expires first, the child's process tree is
  killed and reaped and the status has `timed_out: true`, `exit_code: none`,
  `success: false`. Waiting does not close or drain the stream handles.
- `kill() -> none`: kills the child's process tree and reaps the child if it
  is still running; idempotent. A subsequent `wait()` returns the resulting
  status. On Unix the child is killed by signal (typically `signal: 9`,
  `exit_code: none`); on Windows the OS termination exit code is reported.
- `wait_with_output([timeout_ms]) -> ProcessResult`: closes stdin, drains any
  remaining piped stdout and stderr concurrently (streams not configured as
  pipes or already closed contribute `b""`), waits with the optional timeout,
  and returns a `ProcessResult`. Bytes already consumed through stream
  methods are not included again; unread buffered bytes are included.

**Stream handles.** A process's stdin/stdout/stderr pipes are shared handles
(aliases compare equal and observe the same position and closed state). Closing
a stream through any alias closes it for all aliases; close is idempotent.
After close, stream operations raise kind `"host"`.

- `process_input`: `write_text(text: string) -> none`,
  `write_bytes(data: bytes) -> none`, `flush() -> none`, and `close() -> none`. Writing after
  the child closes its end is a catchable `"io"` error.
- `process_output`: `read([count: int]) -> bytes` reads at most `count` bytes
  (omitted reads all remaining bytes; `count` must be non-negative `int`), `read_bytes() -> bytes` reads to EOF,
  `read_text() -> string` reads to EOF and rejects invalid UTF-8 with
  `"io"`, `read_line() -> string?` returns one line without its `\n`
  or `\r\n` terminator (or `none` at EOF; invalid UTF-8 is `"io"`),
  `lines() -> iterator<string>` yields string lines and
  `chunks(size: int) -> iterator<bytes>` yields `bytes` chunks of at most
  `size` bytes (`size` is a positive `int`), and `close() -> none`.
  `lines()` and `chunks(size)` return local host iterators with the `next()`
  / `close()` protocol of §10.3, like `std.fs` iterators; they share the
  output handle's position, closing them closes the underlying output stream,
  and exhaustion is sticky. For large captured output prefer `run` or
  `wait_with_output` (which drain both pipes concurrently) over sequentially
  reading two spawn pipes.

**Lifecycle and cancellation.** Dropping the last `process` handle kills and
reaps a still-running child and its process tree, so a forgotten `spawn` does
not leak a running process or a zombie; dropping stream handles closes their
pipe ends. On Unix a spawned child starts in its own process group and on
Windows the descendant tree is terminated, so `kill`, `timeout_ms`,
cancellation, and drop also stop grandchildren that could otherwise keep the
captured pipes open. Waits poll the child, so a pending unmasked cooperative
cancellation request kills/reaps the process tree and raises the standard
`"cancelled"` error (`task cancelled`). Process calls create OS reader/writer
threads only when invoked; module registration starts no threads or children.

**`which(program: string) -> string?`.** Locates an executable without running
it. `program` must be a non-empty string without NUL. A program containing a
path separator (or a Windows drive/root) is checked directly; otherwise each
`PATH` directory is searched in order. On Windows a name without an extension
is tried with the extensions in `PATHEXT` (default `.COM;.EXE;.BAT;.CMD`); on
Unix-like systems the candidate must be a regular file with an execute bit.
Returns the first matching path string, or `none`. A matching non-Unicode path
raises `"io"`.

**`pid() -> int`.** Returns the current process id as an exact integer.

Examples:

```levitas
from std.process import run, shell, spawn, which, pid

r = run("git", ["status", "--short"], {"cwd": "/repo"})
if r.success {
  print(r.stdout.decode())
} else {
  print(r.exit_code, r.stderr.decode())
}

binary = run("cat", ["image.bin"])
data = binary.stdout                 // bytes; child output need not be UTF-8

count = shell("printf 'a\\nb\\n' | wc -l")
r = run("worker", ["--once"], {
  "stdin": "request text\n",
  "env": {"APP_MODE": "fast"},
  "timeout_ms": 5000,
  "check": true,
})

p = spawn("filter")
p.stdin.write_text("hello\n")
p.stdin.close()
lines = []
for line in p.stdout.lines() { lines.append(line) }
status = p.wait()
print(lines, status.exit_code, status.success)
```

**Planned bundled modules (not yet implemented; scope decided, APIs designed when implemented)**

Each module is one capability, so embedders can enable or disable it
independently (§10.6). All are bundled into the `lv` binary and lazily
materialized on first import (§10.6); their exact exports are decided module
by module in later passes and added here as normative sections.

- `std.random` — random numbers from a per-interpreter RNG created by the
  module init hook (§10.6) (for example `random()`, `integer(lo, hi)`,
  `choice(list)`, `shuffle`).
- `std.regex` — phase 2, after the v1 modules: compiled regular expressions
  as host values, with match iterators, captures, and replacement.

**Dropped or deferred module ideas**

- `std.os` — rejected: an umbrella module mixes unrelated capabilities
  (environment, process spawning, filesystem, platform details) and defeats
  per-module capability scoping.
- `std.io` — not a v1 module: console output/input is covered by `print` and
  `input`, files/streams by `std.fs` and the iterator protocol, and standard
  error output by `std.fs.stderr`.
- `std.collections` — dropped: no speculative container API before concrete
  needs or a `set` type exist.
- `std.net` — not in v1; if added later it is its own capability module,
  never part of an `os` module.

### 10.6 Rust host API and embedding

The Rust-facing API has two consumers: native modules (bundled `std.*` modules
and modules registered by an embedder) and applications embedding the
interpreter. Both use one shared contract, defined next to `Value`
in `levitas-core` (a `host` module). It requires no external dependencies and
no `unsafe` code (§1.3). Native modules depend only on `levitas-core`, never on
execution-engine internals, keeping native modules decoupled from
implementation details. The engine supplies the implementation of the
contract; native code never constructs or touches engine state directly.

**Static typing at the embedding boundary.** The compile gate (§4.13.7) runs
before any embedded program executes. The embedding API adds explicit
check/compile entry points (for example `check_source`/`check_file` returning
type/syntax diagnostics and `compile_source`/`compile_file` returning a
verified compiled program) in addition to `run_source`/`run_file`, which
typecheck the full reachable module graph before executing. Native callables and
host types may declare static signatures (parameter/return types, host nominal
type names, property/method signatures) consumed by the checker; untyped native
exports and dynamic host values surface as `any` and must be narrowed by
script code. Calls from Rust through `HostContext::call` and the embedding
`call_function`/`await_task` cross an untyped `any` boundary: the runtime
validates callability, arity, and argument runtime types and reports failures
as catchable errors. The Rust-side `Value` enum remains the dynamic runtime
representation; static types exist only in the front end and are erased before
compiled bytecode.

**Call contract**

- **One ABI for native callables.** Every synchronous native function has the
  shape `fn(&mut dyn HostContext, &[Value]) -> NativeResult`, where
  `NativeResult = Result<Value, HostError>`. Exported module functions and
  host-value methods use this shape; arguments and results are ordinary `Value`
  handles, passed without deep copies (COW handles, §10.4). An async native
  callable is declared separately in the module/host-type descriptor (§10.7):
  calling it behaves like calling an `async function` (returns an unstarted
  lazy `task`); arity and keyword binding are validated at the call site, and
  when the task starts the bridge invokes the native producer to create a host
  operation (`HostOp`) implementing
  `poll(context) -> Poll<NativeResult>` and `cancel()`. The operation runs
  on the calling isolate's thread; its waker is `Send + Sync` and may be
  triggered from any thread to append the owning task to the ready queue.
  `poll` receives a live `HostOpContext` carrying an active `HostContext`,
  so a pending operation may call back into the engine (`call`,
  `callback`/`invoke`, and the task/channel/stdio host APIs) under the same
  reentrancy rule as synchronous native calls: it must not hold host-state
  borrow or lock guards across a call into the engine or across returning
  `Pending`. The operation may retain strong `Value` handles in its
  isolate-thread-owned state across polls; they are released
  deterministically when the operation completes, is cancelled, or is
  dropped, and only `Send + Sync` wakers and converted external data may
  cross threads. `cancel` runs without a host context as a cleanup hook and
  must not call back into the engine. When a pending cancellation is
  delivered to a task whose operation is being started or is pending (the
  task is not shielded), the runtime calls `cancel`, drops the operation,
  and resumes the task with the `"cancelled"` error; a cancellation request
  that arrives while the task is shielded is recorded but does not cancel
  the in-flight operation while shielding remains active. `cancel` and
  `Drop` must release all host resources deterministically and leave no
  callbacks or background work referencing isolate state.
  Synchronous native calls execute to completion without suspending; they
  should be short and must not block waiting for other tasks or long-running
  work (expose waiting work as an async host operation instead).
- **Errors are values.** `HostError` carries a `kind` (a stable Levitas error
  kind such as `"io"`, `"host"`, `"type"`, or `"parse"`, §6.2) and a
  human-readable `message`. Returning `Err` raises a catchable `error` value
  at the script call site with that kind and message; `Ok` allocates no error.
  Rust panics are not an error mechanism: native code returns `HostError`
  instead of panicking.
- **Arity is declared, checked by the bridge.** Every callable carries
  `Arity` metadata — `Exact(n)`, `Range(min, max)` with optional `max`, or
  `Any`. Before invoking the native function, the bridge checks the argument
  count and emits the uniform messages of §7.1 and §8
  (`NAME() expects ARITY argument(s), got N`). Native code can assume the
  declared count. Module function descriptors may also declare parameter
  names (§6.3); the bridge then binds positional arguments first, matches
  keyword arguments by name, checks required parameters from the arity
  minimum, and passes the bound values in declaration order to the same
  `fn(&mut dyn HostContext, &[Value])` shape. Native functions without
  declared parameter names, host-value methods, and built-in callables are
  positional-only.
- **`HostContext`** is the only window from native code back into the engine:
  - `call(callee, args)` invokes a Levitas callable with positional arguments
    only. If the callee is a user-defined function or lambda, omitted optional
    parameters receive their call-time defaults (§6.3); keyword arguments are
    not part of the Rust call contract, so named native functions are invoked
    positionally through `call`, and host-value methods and built-in callables
    are positional-only. A runtime error
    raised by the callee crosses back as `HostError` with the same kind and
    message; returning it unchanged re-raises an equal error value in the
    script. Calling an async function through `call` returns an unstarted task
    value and does not execute its defaults or body.
  - `check_cancelled()` reports whether cancellation is currently deliverable
    to the executing task: it returns `Ok(())` when no request is pending or
    the task is shielded, and `Err(HostError)` with kind `"cancelled"` and
    message `task cancelled` when an unmasked cancellation request is pending.
    Long-running synchronous native functions should call it at safe points;
    returning that error propagates it as the cancellation delivery. A native
    call that never checks or returns cannot be interrupted mid-call (§6.7).
  - `callback(callee)` returns a `Callback`: a **weak, scope-owned handle**
    that may be stored inside host objects. It keeps no strong reference to
    the callee or the interpreter, so storing it cannot create an ownership
    cycle or leak (§10.4). `invoke(&callback, args)` calls it while its
    interpreting scope is alive; after that scope or interpreter is gone it
    returns a catchable
    `"host"` error. A callback is bound to the isolate/scope that created it:
    invocation from another isolate or another thread returns a catchable
    `"host"` error. Storing a strong closure `Value` inside a host object is
    not possible through the API.
- **Explicit, checked conversions.** Converting between `Value` and Rust types
  is explicit and never coerces: `i64` accepts `int` values only, `f64`
  accepts `float` values, `bool` accepts booleans, `String`/`&str` strings,
  `Vec<u8>`/`&[u8]` bytes (strings and bytes never convert into each other
  implicitly); lists and maps go through validating helpers. A failed
  conversion returns `HostError` of kind `"type"` following the wording
  conventions of builtins. Construction uses runtime-checked constructors so
  value invariants hold (NaN-containing map keys are rejected, §4.8; `int`
  and `float` keys never identify, §4.4). Conversions never panic.

**Host type descriptors**

A host value type is declared by a descriptor built for a concrete Rust type
`T` (for example `HostType::new::<FileHandle>("file")`) and stored behind the
shared handle of §10.3. Each isolate is single-threaded; for a **local** host
type (the default transfer policy) `T` keeps mutable state in
`RefCell`/`Cell` fields and host values are neither `Send` nor transferable
across isolates. A descriptor declares:

- **Type name** — used as the default display `<host NAME>` and in diagnostics.
- **Display** — a function `fn(&T) -> String`; defaults to `<host NAME>`.
- **Methods** — name, `Arity`, classification as read-only, mutating, or
  async (§7.1, §10.7), and the native function or async host-operation
  producer. Methods are looked up in the type's static descriptor; mutating
  host methods act through the shared handle and never require a mutable
  place (§10.3).
- **Property reads** — opt-in `x.name` reads (§10.3), each declared with a
  native read function.
- **Equality policy** — identity (same handle) by default. A value-equality
  type must supply both an equality function and a hash function consistent
  with §4.4 and §4.8, so its values behave correctly as map keys; a
  value-equality type without a hash function is rejected at registration.
- **Iterator opt-in** — a step function
  `fn(&T) -> Result<Option<Value>, HostError>` declares the host type an
  iterator and implements the protocol of §10.3. The bridge supplies the
  script-visible `next()` pair shape (`[true, value]` / `[false, none]`,
  sticky exhaustion, failures raised as errors) and lets `for` call the step
  directly without allocating a pair (§6.1).
- **Optional close** — a close function `fn(&T) -> Result<(), HostError>`
  makes handles closable. Closed state is tracked on the shared handle: once
  `close()` has returned (whether `Ok` or `Err`), every later method call,
  property read, and iterator step through any alias raises a catchable
  `"host"` error, while a repeated `close()` is an allowed no-op returning
  `none`. A type without a close function has no explicit close; dropping the
  last handle releases it (§10.4).
- **Transfer policy** — `Local` (default): the handle belongs to one isolate
  and is rejected by isolate spawn, isolate results, and channel sends.
  `Transfer`: the descriptor supplies host-provided copy/transfer logic
  producing an independent local handle in the destination isolate (source and
  destination do not share mutable state; transfer errors are catchable
  `HostError`s and abort the transfer atomically). `Shared`: the resource is
  thread-safe and accessible from multiple isolates through a shared handle;
  the descriptor requires `Send + Sync` state with internal synchronization,
  and script callbacks stored by the type remain bound to their originating
  isolate (§10.7).

**Reentrancy rule (required for safety).** Native code must not hold a
`RefCell` borrow guard, a `Mutex`/`RwLock` guard on a shared host object, or
comparable exclusive borrow of host-object state across a call into the
engine (`HostContext::call`, `invoke`, or anything that may run script code
or re-enter the same object), nor return while still holding such a guard
across a `Pending` host-operation poll. A script callback may legally call
back into the same handle, and a held borrow would panic on double borrow or
deadlock a shared handle. The required pattern is: borrow → copy out what is
needed → release the borrow → perform I/O or the engine call → re-borrow →
store the result. The rule is part of the host API contract and is covered by
reentrancy tests in the standard library and conformance suite (§13.5).

**Native module definitions**

Native modules are compiled into the interpreter binary or the embedding
application (§10.2), or delivered by plugins (§10.8, §14); all use the same
contract. A module is declared through a `NativeModule`
descriptor/builder that lists, without executing anything:

- its dotted module name (for example `std.math` or `myapp.fs`);
- exported functions (name, `Arity`, synchronous or asynchronous native
  callable) and exported constant values;
- the host types it declares (their descriptors).

Registration and loading rules:

- **Validated at registration.** `std` and `std.*` names are reserved for
  bundled modules and rejected for embedder-registered modules (§10.2);
  duplicate module names, duplicate export names within a module, and export
  names that are not valid Levitas identifiers (§2.4) are rejected. Exports
  whose name begins with `_` are private: they do not appear in the module
  namespace, and `from ... import` reports the §11.5 privacy error.
- **Lazy materialization.** Registration only records descriptors: it
  allocates no namespace and runs no module code, so an unimported module costs
  nothing at startup (§13.3). The first import of a module (during the static
  loading phase of §9.5) initializes it once per interpreter. A module that
  needs per-interpreter state supplies an init hook that runs once and returns
  its exports; otherwise the declared exports are materialized directly.
  Initialization failure aborts loading before the importing module's body
  runs. The exports are then frozen in a namespace exactly like a file module
  (§9.3). One function value is created per export per interpreter, so
  namespace access and `from` imports yield the same function handle and
  identity equality holds across them.
- **No hidden global state.** Native modules keep state only in host values,
  `std.cell` handles, or Rust state owned by their exported function values
  for that isolate's lifetime. Module descriptors are immutable and shareable
  across isolates; per-isolate state is created by the module init hook when
  the module is materialized in each isolate. Module initialization spawns no
  threads and starts no background work (§13.3); OS threads are created only
  by an explicit isolate spawn.
- **Native function values** have `type() == "function"` and display as
  `<native MODULE.NAME>` (for example `<native std.math.idiv>`).
- **Capability scoping** follows from registration and policy: an interpreter
  exposes exactly the bundled modules it was built with, the native modules
  the embedder registered, and — only when the embedder (or the official CLI)
  enables compiled plugin loading — the native modules of the plugins its
  project declares (§9.2, §10.2, §10.8, §14); importing anything else is a
  module-not-found load error (§9.5).

**Embedding API**

The public `levitas` crate exposes the embedding API as a thin layer over the
same contract:

- An interpreter is created through a builder that selects which bundled
  standard-library modules are enabled (none, a subset, or all; the CLI binary
  enables all), registers additional native modules, optionally enables
  loading compiled plugin libraries for declared plugin dependencies (disabled
  by default; §10.8), sets script arguments (`args()`, §8), provides standard
  I/O (used by `input`, `print`, and standard-library I/O), sets the project
  root for imports (§9.2), and supplies the host async-operation driver/reactor
  used to drive pending host operations and wake tasks. Capability-based
  sandboxing means a script can reach only what the embedder provided: with no
  bundled modules enabled, no native modules registered, and compiled plugin
  loading disabled, only builtins and the project's own source modules exist.
- Entry points run a source string or a file as an entry module in the
  project-root environment, or load modules by name. Running drives the
  isolate's root task and executor to completion (including module top-level
  `await` and all owned child tasks) and produces either success or an
  uncaught-error report carrying the error kind, message, and source location
  (rendered as in §11.1). A script with no async/isolate work still runs on the
  calling thread with no executor thread or background service.
- `call_function(value, args)` calls a Levitas function value from Rust with
  positional arguments only (omitted optional parameters take their defaults,
  §6.3) and returns `NativeResult`; script errors cross the boundary as
  `HostError` with their original kind and message. Calling an async function
  returns its unstarted task value without running it; embedders that need to
  await/drive tasks use the isolate/executor entry points supplied by the
  runtime.
- Isolate spawning (§10.7) uses the same interpreter configuration for child
  isolates: enabled bundled modules, registered native module descriptors,
  compiled plugin-loading enablement, script arguments/standard I/O/project
  root, and host async driver. Embedders may intercept isolate
  creation to enforce resource limits or choose the OS thread policy while
  preserving isolate semantics.
- Function values remember the interpreter that defined them. Calling a
  function value through any other interpreter — including after its defining
  interpreter has been dropped — returns a catchable `"host"` error and never
  touches freed state, so retaining values past interpreter teardown cannot
  cause use-after-free.
- The semantics in this section are the settled design. Exact public Rust
  type, method, and module-path names may still be refined before 1.0 (§16.4).

### 10.7 Concurrency runtime, isolates, channels, and transfers

The runtime provides isolates, async tasks, channels, and the script-facing
`std.task`, `std.channel`, and `std.isolate` modules. Async/await, task
semantics, structured ownership, cancellation, and scheduling are specified in
§6.7; this section specifies the runtime boundary, values crossing it, the
module APIs, and shared-handle collection. The concurrency design requires no
external async-runtime dependency and no `unsafe` code in the core runtime.

**Execution model and isolates**

- An **isolate** is an independent interpreter state: private value heap,
  module top-level environments, cells, host values, collector state, root
  task, cooperative task executor, and FIFO ready queue. At most one OS thread
  executes an isolate at any time. Multiple isolates run in parallel on
  different threads with no global interpreter lock.
- Ordinary values never cross isolate boundaries by reference and no atomics
  are added to ordinary values. Values crossing a boundary are transferred by
  the rules below; channels and `Shared` host values are explicit shared
  handles.
- Immutable program code and diagnostics/source-map data are shared read-only
  across isolates of the same program. Each isolate has its own value heap,
  module bindings, task executor, and other mutable runtime state.
- **Isolates are coarse-grained parallel workers, not lightweight actor
  processes.** The reference thread policy is: `std.isolate.spawn` lazily
  creates one dedicated OS thread for the new live isolate; the thread is
  joined and exits when the isolate's root task and owned descendants have
  drained. There is no global thread pool, background scheduler, or thread
  started at startup. Implementations may later reuse OS threads across
  completed isolates while preserving at-most-one-thread-per-isolate, startup,
  and observable semantics. Programs that need many concurrent waiting
  operations use tasks within one isolate; isolate count is expected to track
  CPU-bound parallel work, not request count. Embedders may intercept isolate
  creation to enforce resource limits or choose the OS thread policy (§10.6).
  If the OS thread cannot be created, `std.isolate.spawn` fails atomically
  with a catchable error of kind `"host"` and message
  `failed to create isolate thread`; no isolate is created and no task handle
  is returned or attached.
- Each isolate's executor drains only when its root task completes (including
  structured scope closing, §6.7). Host async completions and cross-thread
  wakeups use a thread-safe insertion queue into the owning isolate's ready
  queue; a waker never touches ordinary values or running task state. Stale or
  duplicate wakes are ignored.

**Channels (`std.channel`)**

- `channel<T>([capacity: int]) -> channel<T>` creates a new typed channel;
  `T` is inferred from context/use. The optional capacity must be a
  non-negative `int` (a non-`int` static argument is a compile error; at the
  `any` boundary: `channel() capacity must be a number, got TYPE` and
  `channel() capacity must be an integer`, kind `"type"`). Omitted or `0`
  creates a **rendezvous** channel (a send completes only when matched by a
  receive); positive `n` creates a **bounded** channel holding at most `n`
  messages (send waits while the buffer is full). Negative capacity raises
  `channel() capacity must not be negative` (kind `"value"`). There are no
  unbounded channels; backpressure is explicit and bounded.
- A channel is a shared handle of static type `channel<T>`:
  `type(ch) == "channel"`, Display/Repr `<channel>`, equality by handle
  identity (satisfies `Eq`/`Key` by identity), and `copy()` returns the
  same handle (`channel<T>`). Conditions require `bool` (use `boolean(ch)`;
  channels are true). Channel handles may be copied freely within an isolate
  and across isolate boundaries (including in transfer graphs and channel
  messages): every alias refers to the same thread-safe channel. Closing does
  not invalidate the handle; operations on a closed channel follow the rules
  below.
- Multiple tasks and isolates may send and receive on the same channel.
  Messages are delivered in FIFO order of committed sends; waiting senders and
  waiting receivers are queued FIFO and serviced in waiting order. Each send
  value is transferred by value according to the transfer rules below into an
  independent **isolate-neutral transfer snapshot** owned by the
  channel/operation; sender and receiver never share ordinary mutable state or
  cells through a channel. A receiver obtains an independent value in its own
  isolate's heap (or an equivalent value-semantics copy in the same isolate),
  so even a send and receive within one isolate copy cells in the message.
- **`ch.send(value: T) -> task<none>`** is an async method. Calling it checks
  the argument type statically against `T`, performs ordinary method-call
  evaluation (arguments then receiver), and returns a lazy `task<none>`
  holding the receiver handle and argument; the send operation executes when
  the task starts. When executed:
  - if the task has an unmasked pending cancellation request, it raises the
    cancellation error before committing or enqueueing anything;
  - if capacity is available, or a receiver is waiting for a rendezvous, the
    send commits and the task completes with `none`; a waiting receiver
    becomes ready at the tail of its isolate's ready queue;
  - otherwise the task suspends in the channel's FIFO sender queue while
    holding its transferred snapshot; when a receive frees capacity or matches
    it, the send commits and the task resumes with `none`;
  - if the channel is closed before commit, the task completes with a
    catchable error of kind `"channel"` and message `send on closed channel`;
  - if cancellation is delivered before the send commits, its waiting entry
    is removed, the transferred snapshot is dropped, and no message is
    enqueued; if the send already committed, completion is success and
    cancellation is not retroactively applied. Persistent cancellation
    continues to apply at later cancellation points after the task resumes.
- **`ch.receive() -> task<RecvResult<T>>`** is an async method, where
  `RecvResult<T>` is the built-in generic result record `{ done: bool,
  value: T? }`. Calling it returns a lazy task; when executed it waits for a
  message or closure:
  - if the task has an unmasked pending cancellation request, it raises the
    cancellation error before consuming anything;
  - if a message is available (including a value from a waiting rendezvous
    sender or buffered message), it yields `RecvResult { done: false, value:
    present }` (a `T` value; the result type remains `T?` with a statically
    present value narrowed via the `done` flag/matching) and the receive task
    completes;
  - if the channel is closed and no buffered message remains, it yields
    `RecvResult { done: true, value: none }`. Buffered messages are still
    delivered in FIFO order after `close()` before the closed-and-empty
    result;
  - if cancellation is delivered while waiting, the waiter is removed; no
    message is consumed or lost, and the task resumes with the cancellation
    error. Persistent cancellation continues to apply at later cancellation
    points after the task resumes.
- **`ch.close() -> none`** is a synchronous mutating shared-handle method; it
  marks the channel closed so no further send can commit, wakes all waiting
  receivers with `done: true, value: none` if no buffered message can be
  delivered (after draining buffered messages in order), and wakes waiting
  senders with `send on closed channel`. Repeated `close()` is an idempotent
  no-op returning `none`.
  Channel methods follow the arity/keyword rules of §7.1; unknown methods
  yield `channel has no method 'NAME'`. Messages queued in a channel are
  bounded by its capacity and bounded waiting senders; dropping the last
  external handle and any pending operations, or channel-graph collection,
  drops queued messages and releases their values deterministically.
- **Multi-wait capability:** channel waiter registration is the runtime's
  atomic multi-endpoint wait primitive. A task can register interest in one
  or more channel endpoints in one atomic operation; the single-endpoint
  `send`/`receive` methods use that primitive through their lazy operation
  tasks. A future select/race/timeout combinator must be built on this
  registration primitive (not by spawning and racing separate send/receive
  tasks, because commit/cancel races could lose or reorder messages), must
  remove losing waiters without consuming messages, and must preserve
  deterministic FIFO waiter ordering (§15.2).

**Isolates (`std.isolate`)**

- `std.isolate.spawn` has a compiler-known generic signature: for a typed
  callable `(A1, ..., An) -> R` (or async callable returning `task<R>`), it
  accepts the callable followed by positional arguments `A1..An` and returns
  `task<R>` in the caller's isolate. A statically known non-callable or wrong
  argument tuple is a compile error; at the `any` boundary a non-callable
  raises `std.isolate.spawn() first argument must be callable, got TYPE`
  (kind `"type"`). Extra arguments are transferred by value and passed
  positionally; keyword parameters of `callable` are not accepted by this
  native entry point (wrap a call with an ordinary function or closure to fix
  keywords).
- `std.isolate.spawn` validates and performs the whole transfer of callable,
  arguments, and the reachable module environments (see **Module environment
  transfer** below) **before** creating the isolate. If any value in the
  reachable copy is not transferable, or any included user module environment
  contains a non-transferable value (such as an open `Local` host handle),
  the call fails atomically with a catchable error (kind `"value"` or the
  failing host transfer's `HostError`) and no isolate is created.
- On success the child isolate is created and started immediately; the call
  returns an already-running `task` handle in the caller's isolate. That task
  is attached as an owned child of the caller's current task and follows all
  §6.7 scope, `await`, unobserved-error, cancellation, and shielding rules.
  Its result is the child root task's result, transferred back by value; its
  error is the child failure (or a transfer failure) as a catchable error
  value in the caller's isolate. `std.task.cancel` on the returned handle
  records persistent cancellation on the child isolate's root task and all
  its descendants; cancellation is cooperative across the isolate boundary,
  and child shielding masks delivery as specified in §6.7.
- The child isolate invokes `callable(args...)` in its root task. If the
  invocation returns a `task` value — whether `callable` is an async
  function/async arrow or a synchronous wrapper that returns a task — the
  child root awaits and adopts that task as its result (starting it as an
  owned child if unstarted). A normal return value is transferred as the
  result; an uncaught error becomes the task error. Task handles remain
  non-transferable as data (§ Value transfer); adoption happens inside the
  child isolate before the result transfer, so a returned task handle is
  never itself transferred back.
- **Child isolate initial state:** the child has a fresh heap and fresh native
  module instances. Immutable program code is shared read-only. The
  included user module environments are copied by value from the spawning
  isolate using the module environment transfer rules below (module top-level
  statements are not re-executed); native module imports are rebound to the
  child's freshly initialized native module instances; cells in module
  bindings are copied as independent local cells; user function values,
  closure captures, and module globals are copied by value. The callable and
  arguments are then transferred, and the callable executes in the child root
  task.
- The child isolate runs its own executor and root task on its own OS thread;
  its tasks, channels, and host values are isolated according to these rules.
  It terminates after its root scope drains; the parent's task completion wakes
  the parent through the thread-safe ready queue. Stopping a child isolate
  always waits for its root task scope to drain; no isolate outlives its task
  owner.

**Module environment transfer**

The transfer graph for `std.isolate.spawn` consists of the callable, its
arguments, their reachable user function/closure values, and the user module
environments transitively required by those functions:

- **Reachable modules only.** Start with the callable and arguments. Whenever
  a user function or closure in the reachable graph is encountered, include
  its defining module's environment, and then recursively include every user
  module imported by an included module (the module import closure). Unrelated
  loaded modules are not copied, not inspected for transferability, and do not
  add cost or block spawning (a `Local` host value held only in an unrelated
  module does not fail the spawn).
- **Module environments copied by value.** For each included user module, its
  top-level environment is copied without re-executing top-level statements.
  Module globals (including cells and closures) follow the value transfer
  rules below with memoized identity across the whole spawn graph; included
  module namespace objects are fresh frozen namespace aliases over the
  child's copied environments, and identity/aliasing of exported values and
  function handles is preserved within the child.
- **Symbolic import/export rebinding.** Import bindings and module namespace
  references inside included module environments are not transferred as
  namespace values. They are rebuilt by module/export identity: a user-module
  import refers to the child's corresponding copied module environment and
  binding/export; imports of native modules or native function values are
  rebound to the child's freshly initialized native module instances and
  exports; builtins and immutable program code remain shared read-only.
  Module namespace values encountered explicitly as callable arguments,
  values, closure captures, or message data remain non-transferable
  (`cannot transfer module namespace across isolate boundary`).
- **Failure is atomic.** Any non-transferable value reachable through the
  callable, arguments, closure captures, or any value stored in an included
  module environment (including module globals that are `Local` host
  values, task handles, or namespace values used as data) aborts the whole
  spawn before any isolate is created or any top-level state runs.

**Value transfer across isolate and channel boundaries**

The same transfer semantics apply to `std.isolate.spawn`
callable/arguments/module environments/results/errors and to channel send
values, whether sender and receiver are in the same or different isolates.
Transfer is atomic and complete before the isolate starts or the send commits;
failure leaves no partial isolate or queued message.

- **Transfer snapshots.** Every transfer builds an isolate-neutral,
  self-contained copy graph. It holds no references into any isolate's heap
  and no isolate-local handles; identity and cycles inside one transfer
  (through copied cells or capturing closures) are preserved internally, and
  channel handles and `Shared` host handles remain references to the same
  thread-safe shared handles. Materializing the transfer in the destination
  isolate reconstructs an independent local heap graph (fresh cells with
  preserved cycles and internal identity), converts shared handles into
  additional destination aliases, and atomically installs the result; source
  and destination heaps never alias. Channel messages in queues or waiting
  sender entries are transferred this way; isolate results and errors cross
  back as transfers as well.
- **Ordinary values** — `none`, `bool`, `int`, `float`, `string`, `bytes`,
  `list`, `map`, record, enum, error — are copied by value into the destination isolate's
  heap. Copy-on-write data keeps its value semantics; no reference-counted
  handle for ordinary values is shared between heaps. Structural equality and
  content identity remain unchanged.
- **Cells** — a `cell` is copied as a fresh, independent cell in the
  destination isolate. Internal identity is preserved within one transferred
  graph: if the same source cell is reachable through multiple paths, all
  corresponding destination paths refer to the same new cell; cycles through
  cells are preserved as cycles within the destination heap and are handled by
  that isolate's scoped collector. The source cell is never aliased by the
  destination. A transfer that is never materialized simply drops its copied
  values without leaking cycles.
- **Functions and closures** — function values are transferred as code identity
  in the shared program plus copied closure captures using these rules. Named
  module functions resolve through the destination's copied module environment
  obtained by Module environment transfer; builtins and native module
  functions are rebound to the destination isolate's equivalents by
  module/export identity, preserving internal aliasing. A closure whose
  captures include non-transferable host values or task/module-namespace
  handles fails the transfer atomically.
- **Channels** — channel handles transfer as **shared handles**: the
  destination receives another handle to the same thread-safe channel, not a
  copy of its queue. Channels may appear in arguments, results, module
  environments, and messages. A channel handle stored in a transfer snapshot
  is an internal strong edge in the global channel graph; a channel handle
  materialized into an isolate heap (or otherwise held by an isolate) is an
  external reference (§10.7 Memory reclamation and leak-freedom).
- **Tasks and module namespaces** — `task` handles are isolate-local and are
  **not transferable**: encountering one raises a catchable error of kind
  `"value"` with message `cannot transfer task across isolate boundary`.
  Module namespace values used as data are likewise not transferable:
  `cannot transfer module namespace across isolate boundary`. (This does not
  prevent functions from resolving their defining module through the
  destination's copied module environment or import wiring from being rebuilt
  symbolically by Module environment transfer.)
- **Host values** — obey the descriptor's transfer policy (§10.6):
  - `Local` (default): rejected with `cannot transfer host value across
    isolate boundary` (kind `"value"`);
  - `Transfer`: the host's transfer function produces an independent local
    handle in the destination isolate; a host error aborts transfer with that
    `HostError`'s kind and message;
  - `Shared`: the destination receives another handle to the same thread-safe
    shared resource; resource identity/equality follows the type's declared
    equality policy, and the shared handle is an external/opaque leaf that never
    creates outgoing script-value edges. Callbacks stored by shared host
    values remain bound to their originating isolate and fail with `"host"`
    if invoked from another isolate (§10.6).
- **Errors** — error values copy by value (`kind` and `message`); source-line
  metadata is not part of an error value (§3.2). An error crossing an isolate
  boundary is a normal error value in the destination and can be caught or
  re-thrown.

**Memory reclamation and leak-freedom**

- **Isolate-local cycles.** Each isolate reclaims cycles rooted at local
  `cell` and `task` shared handles as specified in §10.5. Values reachable
  from live or suspended tasks, in-progress operations, and isolate-local
  bindings stay live; channel handles held by an isolate keep the shared
  channel alive. Completed task results and error bookkeeping are released
  when no handle or live task retains them, so a long-lived owner does not
  retain completed child state (§6.7).
- **Cross-isolate cycles.** Tasks are isolate-local, cells are copied at every
  isolate/channel boundary, `Local` host values are rejected, and `Shared` host
  values are opaque leaves with weak script callbacks. Any cycle spanning
  isolates therefore passes through shared channels (a queued or waiting
  message transfer may hold channel handles referencing other channels).
  These cycles are reclaimed automatically: a channel stays alive while
  reachable from a live isolate handle, a waiting task, or a transfer held by
  a live channel, and unreachable channel cycles together with their queued or
  waiting transferred values are reclaimed. Closed channels with buffered
  messages remain alive while referenced. Reclamation never races a mutating
  channel operation and never delivers, loses, or reorders a live message.
- **Deterministic cleanup.** Cancellation and error unwinding release task
  state and cancel or drop unshielded host operations as specified in §6.7;
  dropped channel queues and cancelled transfers release their values without
  leaking. Ordinary values carry no collector metadata, and scripts that
  create no cell, task, or channel never initialize either collector.
  Long-running tests cover repeated task/channel/isolate lifecycles,
  cancellation and shielding paths, module-transfer isolation, and
  isolate-local and cross-isolate channel cycle collection (§13.5).

### 10.8 Native modules in plugins

Native modules may be delivered as separately compiled shared libraries
(`.dll`, `.so`, or `.dylib`) by a plugin (§14). The compiled part of a plugin
implements the same host contract as compiled-in native modules (§10.6: host
values, synchronous and asynchronous callables, `Arity` metadata, error and
`HostContext` rules, frozen exports, and per-interpreter identity) across a
stable, versioned C ABI boundary, wrapped for plugin authors by the safe Rust
SDK (`levitas::plugin`, enabled by the `plugin` feature of the `levitas`
facade). One plugin library may declare one or more native modules in the plugin's
namespace (§9.2). Checked type signatures are carried in the native module
descriptors; public (non-underscore) native exports of a plugin must declare
typed signatures (§14.5), while exports of a private (`_`-prefixed) native
module without declared signatures surface as `any` boundary values that must
be narrowed (§4.13.6). The compile gate validates plugin descriptors and type
metadata during the static phase (§9.5) before any plugin function is called.

**Enabled by policy, not by the script.**

- The official CLI enables loading compiled plugin libraries by default for
  commands that check, compile, or execute scripts (`check`, `build`, `run`,
  `repl`, and `test`) and accepts `--no-native` to disable it for an
  invocation (§12.1). When disabled, no compiled plugin library is opened;
  source modules of the same plugins still resolve and typecheck, and an
  import of a native module fails as unavailable.
- An embedded host disables loading compiled plugin libraries by default. An
  embedder opting in enables it on the interpreter configuration (§10.6).
- There are no implicit plugin search directories and no script-level loader
  API: native modules are imported with the ordinary `import`/`from` syntax
  through a declared plugin's namespace (§9.2, §14). A path plugin is declared
  as a `path` dependency (§14.2). Plugins are trusted native code with the same
  trust as the host process; native loading is not a sandbox.

**Module naming, loading, and lifecycle.**

- A plugin's native library declares its native module names (valid
  identifiers, `std` reserved; a name beginning with `_` marks the module
  private to the plugin per §9.2). Native modules share the plugin's namespace
  with its `.lv` source modules; a native module name colliding with a source
  module path, a duplicate native module name, an invalid module or export
  name, or duplicate export names is a load-time error.
- Libraries are located and opened lazily during the static loading phase of
  §9.5, only for native modules actually imported. A program that imports no
  native plugin module opens no plugin library; scripts without plugins pay no
  startup cost and allocate no plugin state (§13.3).
- During graph resolution the loader opens the library for the host target and
  validates its ABI version and shape, module list, and export metadata before
  any module body runs. Library-open, ABI-mismatch, or descriptor-validation
  failures are load-time errors, like a missing or unreadable source file, and
  abort loading before any user code executes. Validation reads descriptors
  only; it does not call plugin exports or init hooks.
- A plugin native module is materialized once per interpreter by the same
  rules as a native module (§10.6): its init hook (if any) runs before the
  importing module's body, initializes exports that are frozen into a
  read-only namespace, creates one function value per export per interpreter,
  and reports initialization failure as a load-time error. Isolate children
  receive fresh per-isolate instances under the same interpreter
  configuration; a plugin module holds no hidden global state and carries
  per-interpreter state only through host values, `std.cell` handles, or
  state owned by its exported function values.
- A loaded plugin library is never unloaded while any host value, callback,
  exported function value, task, or interpreter that can refer to it remains
  alive; the loader may keep libraries resident for the process lifetime.
  Callbacks and host values owned by plugin code therefore remain valid for
  as long as the §10.4 ownership rules permit them to exist.
- **ABI boundary.** The plugin boundary is a versioned C ABI with a host API
  function table passed to the plugin at load time (function pointers plus ABI
  version and table-size metadata), one fixed plugin entry point exporting a
  plugin descriptor that lists its native modules and their exports, and
  explicit compatibility checks in both directions (§1.3). The exact
  `repr(C)` layouts, symbol names, status codes, table entries, and version
  constants live in a separate versioned interface reference (`levitas-abi`
  crate documentation and generated C header), not in this document. `unsafe`
  code for library loading, ABI marshalling, and entry glue is confined to an
  audited boundary (§1.3); the authoring SDK exposes safe Rust wrappers over
  the same native-module concepts as §10.6.
- The ABI preserves §10.6 semantics across the boundary: conversions are
  explicit and checked on both sides, handle use is validated, arity is
  declared and enforced, declared parameter names travel in export descriptors
  for keyword argument binding, errors carry their kind and message as
  catchable errors, and panics never unwind across the boundary (they are
  caught and converted to `"host"` errors). Plugin code remains compiled native code;
  dynamic loading adds boundary conversion overhead per call, not interpreted
  execution.
- Static inspection never loads plugin libraries. `lint` and `fmt` do not open
  plugin libraries; an import that resolves to a plugin native module is opaque
  to `lint`'s export-name validation because exports are known only by loading
  the library.
---

## 11. Errors and Diagnostics

> **Reference detail (non-contractual wording).** This section specifies error
> formats and lists reference diagnostics. Error formats, source positions, exit
> codes, and the fact that each condition is an error are part of the contract;
> exact message wording may be improved without a spec change (§16.2).

### 11.1 Error formats

- **Lex error display:** `line:col: msg` (`LexError::fmt`).
- **Parse error display:** `line:col: msg` (`ParseError::fmt`).
- **Compile/type error display:** `PATH: line:col: error: MESSAGE`, optionally
  followed by notes/labels with secondary source locations (expected/found
  types, declaration site, missing match cases). Multiple independent type
  errors are reported in source order in one compile pass. Exit code 1 in file
  mode; the REPL prints `Error: MESSAGE` and rejects that input.
- **Runtime error display:** `line N: msg` if `line > 0`, else `msg`
  (`RuntimeError::fmt`).
- **File wrapper output:**
  - read failure: `Error: cannot read 'PATH': ...`
  - lex/parse: `PATH: line:col: msg`
  - compile/type errors: one or more `PATH: line:col: error: MESSAGE`
    diagnostics (notes may follow); no program code runs
  - runtime: `Error: line N: msg` (or `Error: msg` for line 0)
- **REPL errors:** compile errors report `Error: MESSAGE` without evaluating
  the input; runtime errors report `Error: MESSAGE` on stderr and continue.
- All runtime expression errors carry the expression/statement line where
  raised. Compile errors carry spans/lines from the checker.

### 11.2 Lexical errors

- `unexpected character 'CH' (use 'not' for negation, '!=' still works)` for lone `!`
- `unexpected character 'CH'` for any other unknown char (`&`, `|`, `^`, `~`,
  `<<`, and `>>` are valid bitwise operators, §2.7)
- `unknown escape sequence '\X'`
- `unterminated string (newline in string)`
- `unterminated string` (EOF; `is_eof = true`)
- `unterminated bytes literal (newline in bytes literal)`
- `unterminated bytes literal` (EOF; `is_eof = true`)
- `non-ASCII character in bytes literal (use \xNN escapes)`
- `control character in bytes literal (use an escape)`
- `invalid hex escape in bytes literal (expected two hex digits)`
- `unterminated formatted string (newline in formatted string)`
- `unterminated formatted string` (EOF; `is_eof = true`)
- `unterminated block comment` (EOF; `is_eof = true`, reported at opening position)

### 11.3 Parse errors

- `expected '{', found ...` / `expected '}', found ...` / `expected '(', found ...`
  / `expected ')', found ...` / `expected ']', found ...` / `expected ':', found ...`
  / `expected 'in', found ...` / `expected '=>', found ...`
- `expected end of input, found ...` (extra tokens after a complete program
  context — e.g. unmatched closing brace at top level causes block parsing to
  stop at EOF? Top-level parse expects Eof, so a stray `}` yields
  `expected end of input, found ...`).
- `expected function name after 'function', found ...` (only in fn-def path;
  in practice the statement-level check distinguishes by lookahead)
- `expected parameter name, found ...` / `expected type` /
  `expected '->', found ...` / `expected '>', found ...` (type syntax and
  generic parameter lists)
- `expected field name, found ...`
- `duplicate field 'NAME' in record NAME`
- `record declarations are only allowed at the top level`
- `duplicate variant 'NAME' in enum ENUM`
- `duplicate field 'NAME' in variant ENUM.VARIANT`
- `enum declarations are only allowed at the top level`
- `enum declaration must declare at least one variant`
- `expected variant name, found ...`
- `expected pattern, found ...`
- `duplicate binding 'NAME' in pattern`
- `duplicate field 'NAME' in pattern`
- `match requires at least one arm`
- `empty interpolation in formatted string`
- `unmatched '}' in formatted string (use '}}' for a literal brace)`
- `unterminated interpolation in formatted string`
- `duplicate parameter 'NAME'`
- `required parameter 'NAME' cannot follow parameter 'PREV' with a default value`
- `expected 'function' or a lambda after 'async', found ...`
- `'await' is only allowed inside an async function or at the top level`
- `'await' is not allowed in parameter default expressions`
- `duplicate keyword argument 'NAME'`
- `positional argument follows keyword argument`
- `expected loop variable after 'for', found ...`
- `invalid loop pattern (expected a name or [names])`
- `invalid assignment target` (target not Var/Index/Get, or list literal with
  non-`=` operator, or list literal containing non-pattern items; parse error
  line = assignment operator line, col 1 in error object)
- `expected name after '.', found ...`
- `expected expression, found ...`
- Parse errors are flagged `is_eof` when the offending/found token is `Eof`.

### 11.4 Runtime and boundary error catalogue

Entries that are statically decidable (undefined names, wrong static types,
bad field/method names, arity/keyword mismatches at known signatures, invalid
read-only mutations, non-exhaustive matches) are **compile errors** reported
before execution (§11.6). The catalogue below remains normative for runtime
failures that survive static checking and for errors reachable when values
cross an `any`/host/embedding boundary:

Entries below that mention runtime dynamic type names, record/enum type
values, or truthiness describe boundary-only checks; their statically
decidable equivalents are compile errors under §11.6, and runtime `type()`
names use `int`/`float` rather than `number`.

**Variables / calls / flow**

- `undefined variable 'NAME'`
- `cannot call value of type TYPE (SHORT)`
- `function 'NAME' expects at most N argument(s), got M` (too many positional arguments; N is the declared parameter count)
- `function 'NAME' missing required argument(s): 'a', 'b'` (kind `"arity"`)
- `function 'NAME' got an unexpected keyword argument 'K'` (kind `"arity"`)
- `function 'NAME' got multiple values for argument 'K'` (kind `"arity"`)
- `NAME() does not accept keyword arguments` (kind `"arity"`; built-in functions and built-in/host methods)
- `native function MODULE.NAME() does not accept keyword arguments` (kind `"arity"`; native module functions without declared parameter names)
- `native function MODULE.NAME() got an unexpected keyword argument 'K'` (kind `"arity"`; named native module functions)
- `native function MODULE.NAME() got multiple values for argument 'K'` (kind `"arity"`; named native module functions)
- `native function MODULE.NAME() missing required argument(s): 'a', 'b'` (kind `"arity"`; named native module functions)
- `cannot call value of type ...` (builtin unknown builtin internal:
  `unknown builtin 'NAME'` — unreachable via normal lookup)
- `'return' outside a function`
- `'break' outside a loop`
- `'continue' outside a loop`
- `invalid assignment target`
- `invalid destructuring pattern`
- `cannot destructure REPR (type TYPE) as a list`
- `cannot destructure list of length N into M names`

**Operators / indexing / slicing**

- `operand of '-' must be a number, got TYPE`
- `cannot add TYPE and TYPE`
- `cannot multiply TYPE and TYPE`
- `left operand must be a number, got TYPE` / `right operand must be a number, got TYPE`
  (for `-`, `/`, `%`, `**`)
- `division by zero`
- `division by zero (in '%')`
- `cannot compare NaN`
- `cannot compare TYPE and TYPE`
- `cannot repeat REPR (type TYPE)` (internal unreachable via `*`, which
  pre-checks types)
- `repeat count must be an integer`
- `repeat count must be a number, got TYPE`
- `repeat count is too large`
- `left side of 'in' for a string must be a string, got TYPE`
- `right side of 'in' must be a list, map, string or bytes, got TYPE`
- `index must be an integer` / `index must be a number, got TYPE`
- `index out of bounds: I (length LEN)`
- `key not found: REPR`
- `key not found: "NAME"` (attribute access on map)
- `TYPE has no attribute 'NAME' (methods must be called)`
- `cannot index REPR (type TYPE)`
- `cannot slice REPR (type TYPE)`
- `slice step must be an integer` / `slice step must be a number, got TYPE`
- `slice index must be an integer` / `slice index must be a number, got TYPE`
- `slice step cannot be zero`

**Iteration**

- `cannot iterate over TYPE`

**Mutation / places**

- `invalid assignment target`
- `undefined variable 'NAME'` (root missing, including unbound builtin place)
- `cannot mutate through a string index (strings are immutable)`
- `cannot mutate through a bytes index (bytes elements are numbers)`
- `cannot index REPR (type TYPE)`
- `key not found: REPR` (missing intermediate map key)
- `key not found: "NAME"` (missing intermediate attribute key)
- `cannot access '.NAME' on TYPE`
- `index out of bounds` (intermediate descent)
- `index out of bounds: I (length LEN)` (final list/bytes assignment)
- `strings are immutable: cannot assign to a string index`
- `cannot assign index on REPR (type TYPE)`
- `cannot assign '.NAME' on TYPE`

**Records**

- `cannot construct record from REPR (type TYPE)` (record literal head is not a record type value)
- `missing field 'FIELD' for record NAME`
- `duplicate field 'FIELD' in record NAME`
- `record NAME has no field 'FIELD'` (read, place path, final assignment, or unknown literal field)
- `NAME has no method 'M'` (record value; `NAME` is the declared record name, e.g. `Point has no method 'foo'`) and `type has no method 'M'` (record type value; only `copy()` exists, §7.1)

**Enums and match**

- `record type NAME has no variants` (construction-literal prefix is a record type value)
- `enum type NAME requires a variant name (write NAME.Variant { ... })` (brace literal head is an enum type value)
- `enum NAME has no variant 'V'` (construction, attribute read, or pattern head)
- `missing field 'FIELD' for variant NAME.V`
- `variant NAME.V has no field 'FIELD'` (construction or pattern)
- `duplicate field 'FIELD' in variant NAME.V` (construction)
- `variant NAME.V has fields; construct it with NAME.V { ... }` (payload variant read without braces)
- `variant pattern requires an enum type value, got REPR (type TYPE)` (pattern head prefix is not an enum type value)
- `cannot access '.FIELD' on enum NAME (match the value to extract its fields)` (attribute read or intermediate place path)
- `cannot assign '.FIELD' on NAME (enum values are immutable; construct a new value)` (final place assignment)
- `no match for value REPR` (kind `"value"`; no arm matched the scrutinee)
- `NAME has no method 'M'` (enum value; `NAME` is the declared enum name) and `type has no method 'M'` (enum type value; only `copy()` exists, §7.1)

**Bytes**

- `cannot convert TYPE to bytes` (`bytes()` builtin)
- `byte must be an integer` / `byte must be a number, got TYPE` / `byte value must be in 0..255` (byte rule, §4.12 — index assignment, `bytes(list)` elements, `append`/`push`, and integer operands of `in`/`contains`/`find`)
- `invalid UTF-8 at byte N` (kind `"value"`; `decode()`, `N` is the 0-based byte offset)
- `left side of 'in' for bytes must be a byte integer or bytes, got TYPE`
- `contains() argument must be a byte integer or bytes, got TYPE`
- `find() argument must be a byte integer or bytes, got TYPE`
- `extend() expects bytes, got TYPE`
- `pop from empty bytes`
- `cannot mutate through a bytes index (bytes elements are numbers)` (intermediate place target)
- `bytes has no method 'NAME'`

**Methods**

- `TYPE has no method 'NAME'` (non-container receiver, or function/bool/number/none)
- `list has no method 'NAME'` / `map has no method 'NAME'` / `string has no method 'NAME'` / `bytes has no method 'NAME'` / `task has no method 'NAME'` / `channel has no method 'NAME'`
- `NAME() expects ARITY argument(s), got N`
- sort-specific:
  - `sort() must be called on a list, got TYPE`
  - `sort() keys must be all numbers, all strings, or all bytes`
- list-specific:
  - `extend() expects a list, got TYPE`
  - `pop from empty list`
  - `remove: value not in list: REPR`
  - `index: value not in list: REPR`
  - `insert index must be an integer` / `insert index must be a number, got TYPE`
- map-specific:
  - `key not found: REPR` (pop/remove without default)
- string-specific:
  - `split() separator must be a string, got TYPE`
  - `split() separator must not be empty`
  - `join() expects a list, got TYPE`
  - `replace() first argument must be a string, got TYPE`
  - `replace() second argument must be a string, got TYPE`
  - `contains() argument must be a string, got TYPE`
  - `starts_with() argument must be a string, got TYPE`
  - `ends_with() argument must be a string, got TYPE`
  - `find() argument must be a string, got TYPE`

**Concurrency**

- `await expects a task, got TYPE` (kind `"type"`)
- `task cannot await itself` (kind `"task"`)
- `std.task.spawn() argument must be a task, got TYPE` (kind `"type"`)
- `std.task.cancel() argument must be a task, got TYPE` (kind `"type"`)
- `std.task.scope() first argument must be callable, got TYPE` (kind `"type"`)
- `std.task.shield() first argument must be callable, got TYPE` (kind `"type"`)
- `task has already started` (kind `"task"`; spawning a running task)
- `task has already completed` (kind `"task"`; spawning a completed/unstarted-cancelled task)
- `task cancelled` (kind `"cancelled"`; persistent cooperative cancellation error, §6.7)
- `std.isolate.spawn() first argument must be callable, got TYPE` (kind `"type"`)
- `failed to create isolate thread` (kind `"host"`; OS thread creation failed during isolate spawn)
- `cannot transfer task across isolate boundary` (kind `"value"`)
- `cannot transfer module namespace across isolate boundary` (kind `"value"`)
- `cannot transfer host value across isolate boundary` (kind `"value"`)
- `channel() capacity must be a number, got TYPE` (kind `"type"`)
- `channel() capacity must be an integer` (kind `"type"`)
- `channel() capacity must not be negative` (kind `"value"`)
- `send on closed channel` (kind `"channel"`)

**Builtins**

- `length() of REPR (type TYPE)`
- `cannot convert TYPE to integer` / `invalid integer: "TEXT"`
- `cannot convert TYPE to float` / `invalid float: "TEXT"`
- `abs() argument must be a number, got TYPE`
- `min() expects at least 1 argument, got 0` / `max() expects at least 1 argument, got 0`
- `cannot compare ...` from min/max
- `enumerate() expects a list, string, map or bytes, got TYPE`
- `range() argument must be an integer` / `range() argument must be a number, got TYPE`
- `range() step must not be zero`
- `range() is too large`
- `input() failed: OS_ERROR`
- `exit() argument must be an integer` / `exit() argument must be a number, got TYPE`
- `NAME() expects ARITY argument(s), got N` for all fixed-arity builtins

**Number, map-key, binding, and module errors:**

- `integer overflow` (checked integer arithmetic, unary `-` of `i64::MIN`,
  `abs(i64::MIN)`, checked exponentiation, and `std.math.idiv`/`divmod` of
  `i64::MIN` by `-1`; `/` itself always produces a float)
- `shift count out of range` (shift count not in `0..63`)
- `bitwise operand must be a number, got TYPE` / `bitwise operand must be an
  integer`
- `cannot use NaN as a map key` (keys that are or contain NaN, §4.8)
- `local variable 'NAME' is used before assignment` (§6.4)
- `cannot mutate captured binding 'NAME' (captured by value; use a cell)`
  (§6.4, §7.1)
- `can only throw an error or string` (§3.2, §6.2)
- module/import read-only errors in §11.5

**Additional lex/parse errors:**

- `integer literal out of range` (§2.5)
- non-associative comparison parse errors: a second comparison, equality, or
  `in` operator without parentheses (`a < b < c`, `a == b == c`,
  `a < b == c`, `x in ys in zs`, §3.3)

---

### 11.5 Module error messages

Error conditions below are normative for the module system (§9); the exact
wording is reference text and, like all diagnostic wording, is non-contractual
(§16.2).

**Parse/static-position errors** (reported `PATH: line:col: message`):

- import or `export from` declaration inside a function/block/expression:
  `'import' is only allowed at the top level` (or equivalent wording for
  `from ... import` and `export from ... import`);
- malformed dotted name/alias/import item: standard parse error
  (`expected ... , found ...`).

**Graph/load-time errors** (reported before any module body executes, exit
code 1 in file mode):

- `module 'a.b' not found (expected PATH)`
- `cannot read module 'a.b' (PATH): OS_ERROR`
- `cannot load native module 'json._sys' (PATH): OS_ERROR` (plugin library
  open failure)
- `native module 'json._sys' has incompatible ABI (plugin ABI X, host ABI Y)`
- `native module 'json._sys' has invalid export name 'bar'` (or
  duplicate-export diagnostic `duplicate export 'bar' in native module
  'json._sys'`)
- `dependency alias 'x' conflicts with project module 'x'`
- `module 'json._sys' is private to plugin 'json'`
- `circular import: a -> b -> a`
- `duplicate import binding 'x'`
- `cannot bind import name 'x': already defined in this module`

Plugin native-library load/ABI/descriptor errors are detected while resolving
the module graph (§9.5 step 2, §10.8) before any module body runs. Manifest,
lockfile, store, and version-resolution errors are reported by the dependency
commands and compile gate as described in §14; examples are `plugin 'json'
0.3.1 is not installed (run lv install)`, `levitas.lock is missing or out of
date (run lv install)`, `plugin 'json' 0.3.1 does not support this platform
(host target TARGET)`, and `plugin 'json' requires levitas >=0.4, current lv
is 0.2.0`.

**Import/interface resolution errors** (detected during interface collection
and typechecking in §9.5 step 4, before any module body runs; exit code 1 in
file mode):

- `module 'a.b' has no exported name 'x'`
- `name 'x' in module 'a.b' is private`

**Compile-time read-only/type errors** (statically rejected before execution;
retained as catchable runtime errors only at untyped boundary paths):

- `cannot assign to imported binding 'x'` (bare, compound, or destructuring
  assignment to an imported binding)
- `cannot mutate imported binding 'x' (read-only)` (place assignment or a
  mutating method of a copy-on-write container through a `from`-imported
  binding; shared-handle `cell`/host mutation remains allowed, §7.1)
- `module 'a.b' is read-only: cannot assign '.x'` (simple and compound
  attribute assignment on a namespace)
- `module 'a.b' is read-only: cannot mutate '.x'` (place-chained assignment
  or a mutating method of a copy-on-write container through an exported
  container, e.g. `ns.items.append(1)`; shared-handle calls such as
  `ns.c.set(v)` on an exported cell or mutating host methods are allowed,
  §9.4)
- unsupported operations involving a module namespace at an `any` boundary
  remain catchable runtime errors (`cannot index <module a.b> (type module)`,
  `cannot iterate over module`, `module has no method 'name'`, etc.).

### 11.6 Compile-time type and contract errors

All errors in this section are detected by the compile gate (§4.13.7) before
any module body executes. They are not catchable by `try`/`catch`.

**Typing and inference**

- type mismatch (expected/found types in the diagnostic): assignment,
  argument, return, container element, field, branch unification, operator
  operands;
- `cannot infer type of ...; add a type annotation` for unresolved type
  variables (empty collections, unannotated ambiguous lambdas/helpers);
- non-boolean condition/guard/boolean operand (`condition must be bool` etc.);
- generic constraint violation (`type T does not satisfy Eq/Ord/Key`);
- comparison/ordering/equality on incompatible types; split numeric mixing
  (`cannot mix int and float; use float(...) or integer(...)`);
- immutable/read-only operation: string index assignment, enum place
  assignment, captured/imported binding mutation, namespace mutation;
- call errors at statically known signatures: wrong arity, unknown/missing/
  duplicate keyword argument, non-callable callee, unknown field/method,
  wrong method argument types.

**Flow and declarations**

- definite-assignment error: `local variable 'NAME' is used before
  assignment` (possibly-uninitialized path) or `global variable 'NAME' is
  used before assignment` (top-level module-global read on a
  possibly-uninitialized path);
- `'return' outside a function`, `'break' outside a loop`,
  `'continue' outside a loop`;
- missing return on a path for a non-`none` return type;
- non-exhaustive `match` (lists missing variants/cases); unreachable arm
  warnings/errors as specified in §6.6;
- duplicate/invalid module declarations, missing private/exported module
  names, imported binding conflicts, and module interface mismatches (§9).

**Boundary narrowing**

- use of an `any` value in an operation that requires a concrete type
  (`cannot use value of type any here; narrow it first with 'is' or match`);
- impossible type test between unrelated concrete types;
- runtime type test against a dynamic value whose target descriptor cannot
  verify erased generic arguments/function signatures at runtime, or that
  targets a writable shared handle (`cell`/`channel`) (§4.13.4);
- top-level export missing a required contract annotation (§4.13.1).

---

## 12. CLI and Tooling

The `lv` binary is the single entry point for checking, compiling, running
scripts, the REPL, linting, testing, formatting, managing plugin dependencies,
and building artifacts. All subcommands share the
same lexer, parser, module resolver, static type checker, and diagnostics
engine (§4.13, §9.5); the compile gate is mandatory for checking, building,
running, testing, and REPL input. Tooling subcommands other than `check`/`build`
do not add cost to normal execution beyond the compile gate (§12.7).

### 12.1 Command model

Invocation forms:

```
lv                                     start the REPL
lv check [--root DIR] [--no-native] [paths...]
                                       parse + typecheck without executing
lv build [--root DIR] [--no-native] [entry.lv | paths...]
                                       runnable: compile and emit standalone executable
                                       plugin: check and pack plugin tarball
lv run [--root DIR] [--no-native] [--] <file.lv> [args...]
lv <file.lv> [args...]                 shorthand for 'lv run <file.lv> [args...]'
lv repl [--root DIR] [--no-native]
lv lint [--root DIR] [--deny-warnings] [paths...]
lv test [--root DIR] [--no-native] [paths...] [--filter PATTERN]
lv fmt [--root DIR] [--check] [paths...]
lv disasm [--root DIR] [--stage STAGE] <paths...>
                                       diagnostic IR/bytecode disassembly (non-contractual)
lv add [--root DIR] [--registry NAME] <plugin>[@REQ | --path DIR]
                                       add a dependency, resolve, fetch, update lock
lv remove [--root DIR] <alias>         remove a dependency and update lock
lv install [--root DIR] [--offline] [--locked | --frozen]
                                       fetch locked plugins into the store and write lock
lv update [--root DIR] [plugin...]     re-resolve within manifest requirements
lv publish [--root DIR] [--registry NAME] [--dry-run]
                                       build and upload the plugin tarball
lv yank [--root DIR] [--registry NAME] <name>@<version>
                                       mark a published version yanked
lv --help | -h                         print help
lv help                                same as --help
lv --version | -V                      print lv VERSION
lv version                             same as --version
```

- A first argument matching one of the reserved subcommands (`check`, `build`,
  `run`, `repl`, `lint`, `test`, `fmt`, `disasm`, `add`, `remove`,
  `install`, `update`, `publish`, `yank`, `help`, `version`) selects that
  command. Any other first argument not starting with `-` is treated as a
  script path and runs as shorthand for `lv run` (arguments after it are
  passed to the script). An unknown option or other invalid first argument is
  a usage error and exits 2. A source file whose name collides with a
  subcommand is run explicitly with `lv run ./lint`. The dependency commands
  (`add`, `remove`, `install`, `update`, `publish`, `yank`) follow §14.
- `--no-native` disables loading compiled plugin libraries for that invocation.
  It is accepted by `check`, `build`, `run`, `repl`, and `test` (before source
  paths); when given, no plugin library is opened and imports of native plugin
  modules fail as unavailable, while source modules of the same plugins still
  resolve and typecheck (§10.8). Without it, those commands enable compiled
  plugin loading by default for declared plugin dependencies. `lint` and
  `fmt` never load compiled plugin libraries.
- `lv` with no arguments starts the REPL.
- `--help` / `-h` and `help` print help and exit 0; `--version` / `-V` and
  `version` print `lv VERSION` (for this release, `lv 0.2.0`) and exit 0. Any
  of these combined with extra arguments prints the usage line to stderr and
  exits 2. Help lists the invocation forms; its exact wording is
  non-contractual.
- `--root <dir>` overrides the project root for that invocation (§9.2).
  Without it, project commands (`check`, `build`, `lint`, `test`, `fmt`, and
  the dependency commands of §14) use the nearest ancestor `levitas.toml` from
  the current working directory or the nearest manifest for explicit file
  paths, falling back to the current working directory. `run` and `repl`
  resolve the project root as specified in §9.2 (manifest search is lazy and
  only runs for files that contain top-level `import`/`from` declarations).
- `--offline`, `--locked`, and `--frozen` restrict network access and
  lockfile changes for dependency commands (§14.3).
- `--` ends option parsing before the source file path, allowing files whose
  names start with `-`.
- `paths...` accepts files and directories resolved from the current working
  directory; directories are scanned recursively for `*.lv`, skipping hidden
  directories and `target/`. When no path is given, `check`, `lint`, and
  `fmt` scan the project root, and `test` scans `<project-root>/tests/` if
  that directory exists, otherwise the project root. For `check`, each
  explicit file or each `.lv` file under a directory is checked as an entry
  (its reachable import graph is checked once per unique canonical module).
  For `build`, an optional `entry.lv` argument overrides the runnable entry
  point; a plugin project is always built as a whole (§14.5).
- **`lv check`** runs the compile gate only: lex/parse, module graph
  resolution/validation, interface collection, and whole-program typechecking
  with inference/constraint solving. It executes no code, generates no
  bytecode, and reports all syntax/type/contract diagnostics; exit 0 when
  clean, 1 on errors. It is the fast verification command for editors and CI.
- **`lv build`** runs the full front end and compiler: the compile gate plus
  HIR normalization, SSA construction/optimization, LIR lowering, and core
  bytecode encoding/verification (§13.4), then emits the artifact for the
  project kind (§14.5). For a plugin project it validates the plugin and packs
  the immutable `<name>-<version>.tar.gz` registry tarball under `target/`;
  for a runnable project it emits a single standalone executable containing the
  VM and the verified program embedded (entry from the optional `entry.lv`
  argument, else `[app] entry`, else `main.lv`). Exit 0 when clean, 1 on
  errors.
- **Dependency commands** (`add`, `remove`, `install`, `update`, `publish`,
  `yank`) manage plugin manifests, `levitas.lock`, and the global plugin
  store per §14. `check`, `run`, `build`, and `test` never access the network
  and never modify the lockfile; `--offline`, `--locked`, and `--frozen`
  restrict network and lockfile updates. Dependency-command failures exit 1;
  usage/option errors exit 2.
- **Diagnostics** are printed to stderr as `PATH:LINE:COL: error: MESSAGE`
  (or `warning: MESSAGE` for lint warnings), with optional notes/labels.
  Exit codes are: `0` clean; `1` errors (compile/type/load/runtime errors,
  definite lint errors, lint warnings under `--deny-warnings`, or failing
  tests); `2` usage/internal error. Machine-readable output and stable
  diagnostic identifiers are extensions of this interface.
- `lv disasm [--stage STAGE] <paths...>` is a diagnostic tooling command that
  prints a non-contractual program dump. `STAGE` selects `hir`, `ssa`, `lir`,
  or `bytecode` (the default); its output format is not part of the language
  or CLI compatibility contract. It typechecks the input first.

### 12.2 Running files

1. Reads the file as UTF-8 text. Read failure (missing file, invalid UTF-8,
   permission): prints `Error: cannot read 'PATH': OS_ERROR` to stderr, exit
   code 1.
2. Lexes and parses. Lex/parse error: prints `PATH: line:col: MESSAGE` to
   stderr, exit code 1.
3. Runs the **compile gate** for the whole reachable module graph (§9.5):
   resolves imports/plugins, builds checked interfaces, typechecks all bodies,
   and rejects any compile/type/contract/interface error before any module body
   runs. Compile errors print `PATH: line:col: error: MESSAGE` diagnostics to
   stderr, exit code 1.
4. Creates a fresh interpreter (root module) with compiled plugin
   native-module loading enabled by default unless `--no-native` was given
   (§10.8), sets
   script arguments from the arguments after the file path (`args()`), compiles
   the checked AST through HIR/SSA/LIR/bytecode, and executes the program in
   the project root environment (§9.2). Success exit code is 0. Expression
   statement results are discarded (nothing prints except via `print`).
   Uncaught runtime error: prints `Error: MESSAGE` to stderr (runtime message
   includes `line N: ` when line > 0), exit code 1. `exit(code)` terminates
   immediately with `code` and is not catchable.

### 12.3 REPL

Started by `lv` with no arguments or by `lv repl`.

- Runs inside one persistent root module whose project root is the process's
  current working directory at startup unless `--root` is given (§9.7).
  Globals, function definitions, and their static types persist across inputs.
- Prints banner `lv <version> - type 'exit' to quit, multi-line blocks are
  joined automatically` (for 0.2.0:
  `lv 0.2.0 - type 'exit' to quit, multi-line blocks are joined automatically`).
- Prompts `lv> `; continuation prompt is `... `.
- Reads lines from stdin. EOF exits with code 0 after printing a newline.
- Empty/whitespace-only buffered input is cleared and re-prompted. A line whose
  trimmed buffer is exactly `exit` or `quit` exits with code 0 (checked before
  parsing; case-sensitive).
- The accumulated buffer is parsed as a program:
  - **Incomplete input** (unclosed brace/paren/bracket, trailing continuation
    token expecting an operand, unterminated string or block comment at EOF)
    keeps the buffer and switches to `... ` so the next line is appended.
  - **Complete program:** the input is typechecked against the accumulated
    typed environment before evaluation. A type/compile error clears the
    buffer, prints `Error: MESSAGE` diagnostics to stderr, leaves the
    environment unchanged, and continues.
  - **Checked program:** clears the buffer, compiles and executes the
    statements against the persistent interpreter. The trailing expression
    statement's value is displayed with `repr()` when it is not `none`; any
    non-expression statement resets the trailing result to `none`. Top-level
    strings therefore appear quoted. Successful bindings extend the typed
    environment for later inputs.
  - **Lex/parse error:** clears the buffer and prints `Error: MESSAGE` to
    stderr; the REPL continues.
  - **Runtime error:** prints `Error: MESSAGE` to stderr; the REPL continues.
    Top-level `return`/`break`/`continue` outside their valid contexts are
    compile errors reported without evaluation.
- Imports entered at the REPL follow the static rules of §9.7 (loaded modules
  are cached for the session and not hot-reloaded; imports are typechecked
  before loading/caching initialization state).

### 12.4 `lint` — style and quality warnings

- Lints without executing code: it lexes, parses, resolves imports/names, and
  runs syntax/control-flow/style rules. Nothing with side effects is evaluated,
  and compiled plugin libraries are never opened. Type errors are owned by
  `lv check`/`lv run`/`lv build` (the checker), not lint; lint may reuse
  checked facts for type-aware style rules when available.
- Lint reports warnings by default and does not change the exit code;
  `--deny-warnings` makes warnings exit `1`. Syntax errors are always errors
  (exit `1`).
- Style and quality rules flag likely mistakes and style drift, for example
  unused bindings, shadowed builtins, suspicious float equality, redundant
  conditions, or unnecessary annotations. Each rule has a stable identifier so
  message wording can evolve; rules can be enabled, disabled, or configured in
  `levitas.toml` (for example under a `[lint]` table).
- Lint rules must not contradict the language's deliberate semantics (§1.4)
  or duplicate hard compile errors already enforced by the type checker
  (undefined names, non-exhaustive matches, invalid read-only mutations, etc.).
- When lint is run on a project with type errors, it reports its own style/
  syntax findings and notes that `lv check` is needed for full verification;
  it does not claim the program is type-correct.

### 12.5 `test` — built-in test runner

- Discovers test files by convention (`*_test.lv`; default
  `<project-root>/tests/` when it exists, otherwise the project root or the
  explicit paths given), each typechecked by the compile gate and run in an
  isolated module environment under §9 so top-level state does not leak between
  test files. Imports resolve from the project root (§9.2), so
  `tests/math_test.lv` can `import utils.math`.
- Tests are registered through `std.test` (§10.5):
  `from std.test import test, assert, assert_eq`; a test is
  `test("name", function() { ... })` or an expression-bodied lambda such as
  `test("name", () => assert_eq(1 + 1, 2))` (static types checked against the
  `std.test` signatures). Compile/type errors in a test file fail that file
  before any test body runs; assertion failures and uncaught runtime errors
  inside a test fail that test; each test reports pass/fail, source location,
  and expected vs actual values on failure.
- Output is deterministic, with a summary of passed, failed, and skipped tests
  and a non-zero exit code if any test fails, fails to compile, or no tests are
  found. `--filter` selects tests by name.
- Test-only functionality (`std.test`, test discovery) is never loaded during
  normal script execution; the runner adds no startup cost to `lv run` beyond
  the shared compile gate.

### 12.6 `fmt` — canonical formatter

- Built on a full-fidelity syntax tree that preserves comments, blank-line
  structure, and literal spellings (including quote style of strings and bytes
  literals and number literal spelling). Formatted-string literals are
  preserved verbatim (literal text and embedded expression spelling).
  Formatting is deterministic, idempotent, and semantics-preserving: formatted
  output must parse to the same abstract syntax tree and newline-aware
  statement structure.
- **Canonical style (single style, no option matrix):**
  - 2-space indentation per nesting level; no tabs.
  - K&R braces: block-opening `{` on the same line as its header, closing `}`
    on its own line; `} elif cond {`, `} else {`, `} else if ... {`,
    `} catch e {`, and `} finally {` on one line.
  - One statement per line; optional semicolons are omitted.
  - Target line width 100 columns; overlong expressions break after operators
    or commas with continuation indentation, while string literals and comments
    are never split. When a list/map literal, call argument list, or parameter
    list is forced multiline, it uses one element per line with a trailing
    comma.
  - Single spaces around binary/assignment operators, type arrows `->`, and
    after commas and map colons; no padding inside parentheses/brackets. Unary
    `-` and `~` bind directly to their operand with no space; `not` takes one
    space (`not x`); lambdas use `x => expr`; `is` uses single spaces
    (`value is int`).
  - Type syntax: `name: Type` in parameters, typed bindings, record/enum
    fields, `-> ReturnType` in functions and function types, generic parameter
    lists `<T: Eq + Ord>` without spaces inside `<...>`, type arguments
    `list<T>`/`map<K, V>` without space before `<`, optional suffix directly
    after the type (`Point?`), and function types formatted as
    `(x: int, y: string = ...) -> bool` / `async (x: int) -> int`. Typed match
    patterns format as `name: Type`.
  - `enum` declarations put each variant on its own line with a trailing comma
    when multiline; typed variant field lists use the comma-separated record
    style (`Circle { radius: float }`) and `{ field: value }` construction
    literals keep single spaces inside braces. `record Name<T> { x: int, y:
    int }` follows the same comma-separated record style. `match` puts one arm
    per line as `pattern [if guard] => body`; a block arm's `{` stays on the
    arm line (`pattern => {`), and a zero-field variant is formatted without
    braces (`Color.Red`).
  - `elif` clauses follow the closing-brace style (`} elif cond {`,
    `} else {`). `else if` chains are written canonically with `elif`;
    reformatting the result reproduces the same text.
  - Parameter defaults and keyword arguments use single spaces around `=`:
    `function f(a: int, b: int = 10) -> int {`, `f(1, timeout = 30)`.
  - Runs of blank lines collapse to at most one; comments keep their text and
    are placed on their own line or remain at end of line.
- `lv fmt <paths...>` rewrites files in place; `lv fmt --check <paths...>`
  writes nothing and exits `1` if any file would change, printing the file
  names. Formatting never typechecks or evaluates code (it must accept any
  syntactically valid file, including one with type errors).

### 12.7 Shared front end and zero runtime cost

- All tools share one lexer, parser, module resolver, type checker, and
  diagnostics engine. The parser retains trivia (comments and spacing) for the
  formatter and linter.
- The compiler front end (including the type checker) always runs as the
  compile gate for `check`, `build`, `run`, `test`, and the REPL; its cost is
  part of cold start and is measured in §13. Tooling-only code (lint rules,
  formatter layout, test discovery) is compiled into the same binary but runs
  only when the corresponding subcommand is invoked; runner and REPL startup
  paths must not initialize tooling state beyond the shared compile gate.
- A stable diagnostic code accompanies each diagnostic so scripts, editors,
  and CI can key on codes while human-readable wording remains non-contractual
  (§16.2).

---
## 13. Performance, Footprint, and Execution Model

This section specifies Levitas's performance goals, the 2026-12 reference
benchmark snapshot, footprint rules, and implementation-neutral execution
requirements (§13.4).

### 13.1 Performance goals

Levitas aims at the opposite end of the spectrum from heavyweight runtimes:

1. **Fastest cold start** among mainstream statically typed scripting
   languages in the benchmark class: process launch, parse, whole-graph type
   check/compile gate, and execution to the first printed line after typical
   initial setup (standard-library imports, constants, helper and type
   definitions, and config parsing), measured as time to first print rather
   than process exit—not an empty script and not a bare `print`.
2. **Lowest peak memory** in that class across real workloads.
3. **Competitive compute throughput** through a dedicated execution engine,
   without giving up goals 1 and 2.
4. **No regression without evidence.** Cold start and peak memory are
   regression-gated by `lang-bench` (§13.5).
5. **Memory safety and leak-freedom are non-negotiable.** No optimization,
   runtime feature, or native module may introduce memory unsafety, undefined
   behavior, or leaks. "Lowest peak memory" also means flat memory over
   long-running workloads.

### 13.2 Reference benchmark snapshot (non-contractual)

Measurement: December 2026, `lang-bench` in `lang-bench/`. The same seven
algorithms are implemented in Levitas, Python, and TypeScript (Bun); five timed
repetitions after two warm-up process runs; medians reported. All seven
outputs agreed across runtimes.

Cold start (historical no-op-script baseline, median ms; predates the
realistic startup-script metric in §13.1): **Levitas 23.0**, Python 54.2,
Bun 34.9.

| algorithm | Python total (ms) | Bun total (ms) | Levitas total (ms) | Python peak (MiB) | Bun peak (MiB) | Levitas peak (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| fib_recursive | 64.7 | 40.1 | 158.1 | 13.7 | 23.5 | 7.8 |
| grid_bfs | 105.6 | 50.3 | 555.0 | 14.0 | 31.8 | 7.9 |
| levenshtein | 64.8 | 40.5 | 204.5 | 13.8 | 25.8 | 7.9 |
| matrix_multiply | 65.4 | 41.0 | 143.7 | 14.0 | 25.3 | 7.9 |
| mergesort | 61.2 | 40.2 | 131.5 | 14.2 | 26.3 | 8.5 |
| sieve_primes | 82.0 | 45.4 | 399.2 | 16.0 | 30.2 | 21.1 |
| word_frequency | 64.1 | 42.1 | 45.1 | 15.6 | 27.5 | 10.8 |

Reading of this snapshot:

- **Cold start:** in the historical no-op baseline, Levitas was fastest (23.0 ms
  vs 34.9 ms Bun, 54.2 ms Python).
- **Memory:** Levitas has the lowest peak in six of seven workloads. The
  exception is `sieve_primes` (21.1 MiB vs Python's 16.0 MiB), which is a
  tracked memory target.
- **Throughput:** this snapshot was recorded against an earlier reference
  implementation. That baseline was slower than Bun on total time in every
  workload and slower than Python in six of seven; the exception was
  `word_frequency`, where Levitas (45.1 ms) beat Python (64.1 ms) but was
  still slower than Bun (42.1 ms). Closing that throughput gap remains a
  performance target (§13.1); cold start and memory take priority over
  throughput in every trade-off.

These numbers are a dated baseline for regression tracking, not a contractual
guarantee.

### 13.3 Cold-start and memory design rules

- **Nothing heavy on the startup path.** No prelude scripts, no eagerly
  initialized native modules, no background threads or runtime services, and
  no tooling initialization unless a tooling subcommand is invoked. The compile
  gate (parse + whole-graph type check) is part of the startup path for
  `run`/`test`/REPL, but it allocates no AST/type data at runtime: types are
  erased before bytecode execution, and the builtin/stdlib signature catalog is
  compact and loaded with the binary rather than interpreted. `lv check` and
  `lv build` reuse the same lean front end; there is no external toolchain or
  daemon.
- **Static checking is compile-time work, not runtime reflection.** Runtime
  values carry no type tags beyond the existing value kind needed for exact
  semantics and `any`/host boundaries; type-driven checks are resolved by the
  checker and do not add per-operation dispatch overhead to typed code.
- **Lazy concurrency.** No OS thread, thread pool, task scheduler thread, or
  host async loop is started at startup. The root task executes on the calling
  thread; async executor state is allocated only when async operations/tasks
  are actually used. The first OS thread is created only by
  `std.isolate.spawn` or when an async operation actually needs it (for
  example the CLI's lazy `std.time.sleep` timer driver); never at startup and
  never for synchronous scripts (§6.7, §10.7).
- **Lazy project-root discovery.** The upward `levitas.toml` manifest search
  (§9.2) runs only when a source file actually contains top-level `import` or
  `from` declarations. Single-file scripts perform zero extra filesystem
  probes.
- **Lazy plugins and dependency state.** No plugin directory probing, native
  library open, lockfile read, or store lookup happens at startup. Compiled
  plugin libraries are opened only during static loading when an imported
  module resolves to a plugin's native module; `levitas.lock` and the global
  store are consulted only for projects whose manifest declares dependencies.
  Import-free scripts and dependency-free projects never touch the store or
  lockfile and pay no plugin cost (§10.8, §14).
- **Zero cost without shared handles.** Scripts that never create a `cell`,
  `task`, or `channel` never run or initialize the shared-handle cycle
  collector, and ordinary values carry no collector metadata overhead (§10.5,
  §10.7).
- **Lean defaults.** Keep runtime dependencies small; initialize optional
  subsystems (standard library modules, regex engine, host services) lazily on
  first use. The concurrency runtime and host async operations require no
  external async runtime dependency.
- **Cheap values.** Preserve copy-on-write so copies stay pointer copies;
  avoid eager container copies, per-call captures beyond what semantics
  require, and unnecessary allocations in hot paths.
- **Compile only what is needed.** Tooling features (`fmt`, `lint`, `test`),
  the compile gate, and program preparation must fit inside the cold-start
  budget; the benchmark harness gates this.
- **Measure every change.** Cold start, total time, warm time, and peak memory
  are compared before and after performance-sensitive changes.

### 13.4 Execution model and conformance

Levitas is defined by its observable static and runtime semantics in §§2–11.
Internal execution strategy, program representation, memory layout, and
optimization techniques are implementation details, not part of the language
contract (see §16.4). Any implementation must satisfy these requirements:
- **Compile-gate conformance.** Every implementation must parse, resolve, and
  typecheck the whole reachable module graph before executing any module body;
  programs with compile/type/contract errors are rejected with diagnostics and
  never partially run. Static types are erased before runtime execution and do
  not change runtime value semantics except where specified (split `int`/
  `float`, runtime `type()`, `any` boundary checks, typed module/task/collection
  boundary validation). Runtime checks that remain (overflow, bounds, missing
  keys, byte ranges, NaN, `any` narrowing casts, host/embedding argument
  validation) are observable and must match §§4–11.

- **Observable conformance.** Evaluation order, scoping and capture rules,
  diagnostics, copy-on-write isolation, equality/ordering, error conditions
  and error values, module loading, and concurrency behavior must match the
  semantics specified in §§2–11. Optimization and internal representation may
  not change observable behavior, error timing, or diagnostic meaning.
- **No semantic shortcuts.** Optimizations may not weaken memory safety,
  copy-on-write isolation, deterministic errors, explicit type rules, or
  function-wide lexical semantics. Any proposal that trades cold start,
  memory, or safety for throughput requires an explicit spec revision.
- **Layered optimization with a stable execution core.** Specialization,
  fusion, and other optimization are internal strategies, not language
  operations. Optimization operates over a semantic representation that
  preserves source lines, evaluation order and effects, deterministic cleanup
  points, and suspension boundaries. The executable core remains a compact,
  orthogonal set of general operations rather than an expanding set of
  pattern-specific operations. Runtime adaptation state is per isolate, and
  shared program code is not mutated across isolates.
- **Deterministic cleanup and leak-freedom.** Exiting a call, catching or
  unwinding an error, cancelling a task, dropping the last reference, or
  completing an isolate must deterministically release the values and host
  resources no longer reachable, as specified in §§4.3, 6.7, 10.4, 10.5, and
  10.7. The collector and isolated-transfer guarantees of §§10.5 and 10.7
  apply regardless of execution strategy. Optimization must not delay or
  reorder a release past its defined cleanup point, move a value across a
  suspension or cancellation safepoint, or keep a shared handle reachable past
  its original lifetime.
- **Concurrency semantics.** Cooperative scheduling order, structured task
  scope closing (including scope-close cancellation of siblings and
  per-owner error observation), persistent cancellation and shielding,
  value transfers and module-environment transfer, cross-isolate channel
  ordering, and isolate-local plus cross-isolate channel cycle collection
  must conform to §§6.7 and 10.7.
- **Host boundary stability.** Native modules and host values obey the host
  interface and reentrancy rules of §10.6 and the plugin boundary of §10.8;
  implementation details remain opaque to native code.
- **Performance and footprint gates.** Cold-start, peak-memory,
  leak-regression, and conformance gates of §13.5 apply to every change.
  Implementations must preserve the lazy initialization, zero-cost-without-
  shared-handles, and small-footprint properties of §13.3.

### 13.5 Measurement and regression gate

- `lang-bench` (`lang-bench/`) is the cross-language reference harness: it
  compares the same algorithms across runtimes, verifies identical stdout and
  exit status, and reports medians for cold start (process spawn to first
  printed line of each runtime's realistic `coldstart/startup.*` script, after
  typical initial setup), total time, warm time, and peak memory. The internal
  criterion suite `levitas-bench` (`crates/bench/`) covers front-end, core
  value/operator, execution-engine, standard-library, and host-interop
  microbenchmarks for targeted optimization work.
- A change that regresses cold start or peak memory beyond measurement noise
  is rejected unless it also advances a stated goal and is documented in the
  spec. Leak-regression checks (long-running allocation/collection loops,
  repeated host-handle and callback lifecycles) are part of the same gate.
- New standard-library modules, runtime features, and tooling are expected to
  add benchmark cases covering their startup and memory behavior.
- Concurrency tests cover persistent cancellation and shielding, nested
  `std.task.scope` lifetimes, cross-isolate channel cycles, transfer
  snapshot cycles, reachable module-environment transfer, and repeated
  task/channel/isolate lifecycles (§6.7, §10.7).

## 14. Plugins, Registries, and Builds

A **plugin** is Levitas's single unit of distribution, versioning, and native
extension. It unifies Levitas source modules and compiled Rust modules in one
artifact: a plugin may provide `.lv` modules only, compiled native modules
only, or both under one name, version, and module namespace (§9.2). A project
is either a **runnable** application or a **plugin** (§14.1); the root project
is never downloaded. The standard library remains compiler-bundled (§10.1).

> **Under construction.** The plugin system of this section — plugin
> manifests, dependency resolution, `lv add`/`install`/`update`/`publish`, the
> lockfile and global store, the registry protocol, `export from` re-exports
> (§9.1), and the artifact-producing `lv build` — is specified design not yet
> implemented in the reference tree (§15.4). The native-crate compilation step
> of plugin builds is also under construction.

### 14.1 Projects, kinds, and the plugin manifest

- A project is a directory containing `levitas.toml`. Its kind is determined
  by the manifest alone:
  - a project whose manifest has a `[plugin]` table is a **plugin**;
  - every other project is **runnable** (the default when nothing is
    specified), optionally configuring an `[app]` table.
- A manifest may also contain a `[dependencies]` table (§14.2) for either
  kind. A single-file program without a manifest is not a project: it has no
  dependencies, and `lv build file.lv` builds it as an ad-hoc runnable with
  that entry file.
- Manifest keys in recognized tables are type-checked; malformed TOML, wrong
  value types, unknown keys, and invalid plugin/alias names are manifest
  errors reported before any module executes.

```toml
# runnable (default)
[app]
entry = "main.lv"          # optional; default "main.lv"

[dependencies]
json = "1.2"
```

```toml
# plugin
[plugin]
name = "json"              # required; canonical plugin name
version = "0.3.1"          # required; semver (§14.2)
levitas = ">=0.2, <0.3"    # required; compatible compiler versions
root = "json.lv"           # optional; default "<name>.lv"
description = "JSON parsing and printing"   # optional
license = "MIT"            # optional

[dependencies]
parser = { plugin = "json-parser", version = "1.0" }
```

- **Names.** A plugin name is a lowercase identifier matching
  `[a-z][a-z0-9_]*`; it may not be a keyword (§2.3), may not begin with `_`,
  and `std` is reserved. Dependency aliases follow the ordinary identifier
  rules, may not begin with `_`, may not be keywords or `std`, and are the
  local import roots described in §9.2. Lowercase plugin names avoid
  case-insensitive filesystem collisions.
- **Root module.** A plugin's root module is the source file named by
  `[plugin] root` (default `<name>.lv`, located at the plugin directory root),
  or a native module declared under the plugin's own name when the plugin has
  no source root module. Importing the plugin alias alone resolves this root
  module (§9.2); importing `<alias>.<module>` resolves the module path inside
  the plugin. The root module is optional and must be a public module path (no
  `_` path segment); a plugin without one is imported only through its module
  paths.
- **Plugin layout.** A plugin directory contains `levitas.toml`, its `.lv`
  module tree at the directory root (the same name-to-file rule as the root
  project, §9.2), and optionally a `native/` Rust crate built with the
  `levitas::plugin` SDK (§10.8) that declares one or more native modules. A
  plugin's source modules and native modules share one namespace; a native
  module whose path collides with a source module is a load-time error.
- **Native artifacts.** A plugin's compiled native libraries live under
  `prebuilt/<target-triple>/`: shared libraries for normal compiled-plugin
  loading and, when the plugin supports standalone runnable builds, static
  archives for static linking (§14.5). The `native/` Rust crate is the source
  used to produce these artifacts; it is not needed at load time. A missing
  artifact for the host target is an error only when that plugin's native
  module is imported (§9.5).
- **Plugin boundaries and privacy.** Each plugin — and the root project — is
  a plugin boundary for imports (§9.2). Module path segments beginning with
  `_` are private to their plugin; non-underscore modules are public.
  Binding-level underscore privacy is unchanged (§9.3).
- **Dependencies are strict.** A plugin's source and native modules can import
  only its own modules and the dependency plugins its manifest declares,
  through their local aliases. Transitive plugins are not directly importable.
- Only plugin-kind projects may be dependency sources (registry or `path`) or
  be published; runnable projects cannot be depended on, installed, or
  published.

### 14.2 Dependencies and version resolution

- `[dependencies]` maps a local alias to a dependency source. Forms:
  - `alias = "REQ"` — plugin `alias` from the default registry;
  - `alias = { version = "REQ", plugin = "NAME", registry = "REG" }` —
    canonical plugin `NAME` (default: the alias) from registry `REG` (default:
    the default registry);
  - `alias = { path = "../dir" }` (optionally with `version = "REQ"`) — a
    plugin-kind project directory relative to the manifest directory. Path
    plugins are local; their version comes from their own manifest and must
    satisfy `REQ` if given.
  Git dependencies and feature/optional-dependency mechanisms are not part of
  the current design.
- **Versioning.** Plugin versions are semantic versions
  `MAJOR.MINOR.PATCH` with optional pre-release and build metadata.
  Requirements are comma-separated comparators: `^` (compatible), `~`
  (approximately), `=`, `>`, `>=`, `<`, `<=`; a bare requirement means `^`.
  Comparator versions may be full `MAJOR.MINOR.PATCH` or omit minor/patch
  components, which are treated as zero (`1.0` = `1.0.0`, `<0.3` = `<0.3.0`,
  bare `1.2` means `^1.2.0`). Caret compatibility `^x.y.z` allows
  `>=x.y.z` with the same major (`<(x+1).0.0`) when `x > 0`, treats
  `0.y.z` (`y > 0`) as compatible within `0.y` (`<0.(y+1).0`), and treats
  `0.0.z` as compatible within `0.0.z` (`<0.0.(z+1)`). `~x.y.z` allows
  patch-level changes (`>=x.y.z, <x.(y+1).0`). Pre-release versions are
  selected only when a requirement mentions a pre-release of the same
  `MAJOR.MINOR.PATCH` core. Build metadata is ignored for ordering.
- **Compiler compatibility.** `[plugin] levitas` is a requirement over the
  compiler's own version. The compile gate refuses a plugin (root, path, or
  locked dependency) whose `levitas` requirement excludes the running
  compiler. During resolution, registry versions whose `levitas` requirement
  excludes the running compiler are not selected.
- **One version per plugin name.** The dependency graph contains at most one
  selected version for each canonical plugin name (Cargo/Rust-like): all
  requirements on a plugin name in the graph must be satisfied by the same
  version. This keeps nominal types coherent across plugins — the same plugin
  name always denotes the same declarations. The resolver selects the highest
  version satisfying every constraint; if no version satisfies all of them
  the command fails with a conflict error listing the requirements and the
  plugins that imposed them. Registry index metadata (§14.4) supplies
  candidate versions and their dependencies; resolution is deterministic and
  independent of network response ordering.
- **Aliases and identity.** Aliases are local to the declaring plugin; two
  plugins may use different aliases for the same dependency plugin and share
  its module identity (§9.2). The same canonical plugin name cannot be
  resolved from two different registries in one graph (conflict error). A
  dependency alias colliding with an own top-level module name is a load-time
  error (§9.2).
- **Locked resolution.** `lv check`, `lv run`, `lv build`, and `lv test` never
  resolve versions or access the network: they use `levitas.lock` and the
  store (§14.3). Version resolution happens only in `lv add`, `lv remove`,
  `lv install` (when the lock is missing or stale), and `lv update`.

### 14.3 Lockfile and global plugin store

- **Lockfile.** The root project's resolved exact graph is recorded in
  `levitas.lock` (TOML, committed to version control, sorted, deterministic):

  ```toml
  version = 1

  [[plugin]]
  name = "json"
  version = "0.3.1"
  source = "registry+https://plugins.levitas.dev"
  checksum = "sha256:..."
  dependencies = ["parser"]

  [[plugin]]
  name = "local-helper"
  version = "0.2.0"
  source = "path+../local-helper"
  dependencies = []
  ```

  Each entry records the canonical plugin name, exact version, source
  (`registry+URL` or `path+RELATIVE_PATH`), the tarball checksum for registry
  plugins (SHA-256 over the exact tarball bytes; omitted for path plugins),
  and the canonical names of its direct dependencies. The lockfile records the
  complete graph so no index lookup is needed to install from a warm cache.
  It is written only by `lv add`, `lv remove`, `lv install`, and `lv update`.
- **Compile-gate consumption.** `lv check`/`run`/`build`/`test` read the lock
  and map each declared alias to its plugin directory. If the manifest has
  dependencies but the lock is missing, no longer satisfies the manifest (a
  requirement changed, a dependency was added/removed, or the lock format is
  unknown), or a locked plugin is absent from the store, the command fails
  before any code runs with a diagnostic telling the user to run `lv install`
  (or `lv update`). It never downloads, re-resolves, or modifies the lock.
- **Global store.** Downloaded plugins are unpacked once into a
  content-addressed global store shared by all projects:
  `<LEVITAS_HOME>/store/<sha256>/...` for the plugin tree, keyed by the
  tarball checksum, with cached index entries and tarballs kept alongside in
  the same root. `LEVITAS_HOME` overrides the platform default data/cache
  directory. Store entries are verified against the lock checksum before
  unpacking, extracted with path-traversal and symlink rejection, and written
  atomically (temporary directory plus rename) so concurrent `lv` processes
  are safe. Store entries are immutable and shared; there is **no
  project-local install directory** (no `node_modules`-style folder and no
  link farm) — a project contains only its manifest, its source, and
  `levitas.lock`.
- **Offline and strict modes.** `--offline` forbids network access: resolution
  and installation use only cached index entries, tarballs, and the store.
  `--locked` makes a command fail if the lockfile would be created or changed;
  `--frozen` combines locked and offline behavior. Any command may be run
  offline when the lock and store are already complete.

### 14.4 Registry and publishing

- **Registries.** A registry is a server exposing a sparse static version
  index and immutable tarballs over HTTPS. The default registry URL is a
  configurable build/user setting (reference placeholder:
  `https://plugins.levitas.dev`); named registries are configured in user
  configuration and selected per dependency with `registry = "NAME"` or
  `--registry NAME`. A local directory implementing the same layout serves as
  a registry for tests and air-gapped installation. Registries never receive
  lockfiles or resolve graphs; the client resolves (§14.2).
- **Index.** For each plugin, the index returns a small document listing every
  published version with: canonical name, version, dependency requirements
  (name, requirement, registry), `levitas` requirement, tarball checksum,
  supported native target triples, and a yanked flag. Index entries are
  fetched lazily only for plugins considered during resolution, cached in the
  store, and reused offline. No index entry is needed when installing from a
  complete lock and warm cache.
- **Tarballs.** Each published `name@version` is one immutable deterministic
  `.tar.gz` artifact containing `levitas.toml` at its root, the plugin's
  `.lv` module tree, and prebuilt native artifacts for every declared target
  under `prebuilt/<target-triple>/`: the plugin's shared library and, when
  the plugin supports standalone runnable builds, its static archive (§14.5).
  Native artifacts are prebuilt: consumers never invoke Cargo and the plugin
  tarball contains no Rust build step. Plugin tarballs contain no compiled
  bytecode — consumers typecheck and compile the `.lv` source with their own
  compiler, so `[plugin] levitas` compatibility is enforced against the actual
  compiler. The `native/` Rust crate source stays in the source tree and is
  not shipped in the tarball. A plugin with no native part has no `prebuilt/`
  entries; a pure-native plugin has its manifest and native artifacts but no
  `.lv` modules. At load time the loader uses the host target's directory; a
  missing host-target artifact is an error only if a native module from that
  plugin is imported.
- **Immutability and yanking.** A published version's tarball and metadata are
  immutable. `lv yank name@version` marks a version yanked: it is excluded
  from new resolution, but existing lockfiles may still fetch it. Replacing
  published bytes is never allowed; publishing a new build requires a new
  version.
- **Publishing.** `lv publish` checks the plugin project (compile gate plus
  checks that every public native export of the plugin's compiled part
  declares a typed signature), builds the tarball with `lv build` (§14.5),
  and uploads it to the selected registry using a credential token from user
  configuration/environment. The registry enforces unique lowercase names,
  version uniqueness per plugin, and metadata/checksum consistency. `--dry-run`
  validates and prints the artifact without uploading.
- **Trust.** Registry access uses HTTPS; lockfile checksums pin exact artifact
  bytes; versions are immutable. Native libraries are trusted native code
  with the same trust as the host process (§10.8); `--no-native` prevents
  loading compiled plugin libraries. Signing and transparency services are not
  part of the current design.

### 14.5 Builds and artifacts

`lv build` has one meaning per project kind; the compile gate and full
bytecode pipeline always run first so nothing broken is emitted (exit 0 on
success, 1 on errors):

- **Plugin project:** `lv build` validates the plugin (compile gate, native
  descriptor validation, and the requirement that every export of a public
  native module declares a typed signature) and packs it into the immutable
  registry tarball described in §14.4 (`<name>-<version>.tar.gz` in the
  project's `target/` directory). When the plugin has a `native/` Rust crate,
  the native build compiles it via Cargo for the declared target triples and
  places the resulting shared libraries (and static archives for standalone
  builds) under `prebuilt/<target-triple>/` in the plugin output and tarball;
  publishing/dev machines therefore need a Rust toolchain for native plugins,
  while consumers never do. **This native-crate compilation step is under
  construction**; until it exists native artifacts must be produced externally
  and placed under `prebuilt/<target-triple>/` before packing.
- **Runnable project:** `lv build [entry.lv]` builds a single standalone
  executable containing the VM and the verified compiled program (core
  bytecode and constants of the whole reachable module graph, including source
  modules of plugin dependencies) embedded in the executable; `entry.lv`
  defaults to `[app] entry` and then `main.lv`. Native plugin code reachable
  from the graph is statically linked into the executable from the plugins'
  static archives (§14.4). The mechanisms for embedding the program, emitting
  and linking native static archives, the output path, and cross-target
  behavior are under construction. The output needs no source tree, lockfile,
  store, or compiler at runtime; the compile gate and bytecode verification
  happened at build time and are not re-run on startup. `lv run` and the
  source execution path are unchanged.
- `lv build` on the root project never edits `levitas.lock`; it reads the
  locked graph like every compile-gate command.

---

## 15. Language Status, Non-Goals, and Implementation Status

All design sections (§§2–14) are normative. This section records the stable
commitments, candidates still under consideration, deliberate non-goals, and
the current implementation status and remaining gaps.

### 15.1 Stable core commitments

The following are not expected to change as Levitas grows:

- **Strict static typing with a mandatory compile gate.** Whole reachable
  module graphs are parsed, resolved, and typechecked before any module body
  executes; compile/type errors reject the program before runtime. Exported
  declarations carry explicit contracts; locals, lambdas, and unambiguous
  private helpers infer. Records/enums are nominal with explicit generics and
  compiler-known `Eq`/`Ord`/`Key` constraints; `int` and `float` are distinct
  with no implicit numeric coercion; equality/ordering/conditions require
  matching operator types; `any` is confined to declared dynamic boundaries
  and requires explicit narrowing (§4.13).
- **Compile gate, not a heavy build system.** `lv check` runs the front end,
  `lv build` runs the front end plus verified IR/bytecode compilation and
  emits the project's artifact (§14.5), and `lv run`/`lv test`/REPL typecheck
  before execution; no external compiler toolchain or daemon is required for
  source execution. There is no mandatory on-disk artifact to run a script
  (§12, §13).
- Copy-on-write value semantics by default for containers and bytes,
  structural equality for containers, bytes, and errors, and explicit shared
  mutation only through `std.cell` handles and native host values.
- **Nominal data types and statically exhaustive pattern matching.**
  `record` product types and closed `enum` sum types with named, typed fields,
  optional generic parameters, and qualified variants; `match` expressions are
  statically checked for variant/field correctness and exhaustiveness, with
  guards accounting conservatively. Runtime no-match errors remain only for
  untyped `any` boundary scrutinees (§4.10, §4.11, §6.6).
- Explicit text/binary separation: `string` is an immutable Unicode scalar
  sequence, `bytes` is a COW byte buffer with integer byte values 0–255;
  conversions are explicit UTF-8 (`bytes(s)`, `b.decode()`), never implicit,
  and byte values are range-checked rather than truncated (§4.12).
- Memory safety without a general tracing garbage collector: Rust-enforced
  safety, validated host boundaries, deterministic reference counting for
  normal values, and a scoped collector only for cycles rooted at shared
  handles (`cell`, `task`, `channel`; zero cost for scripts that never create
  one). Leak-free ownership for host values and callbacks.
- **Lexical scoping, definite assignment, and read-only captures.** Function-
  wide locals have one static type per binding; reads of possibly-uninitialized
  locals are compile errors; closures capture by value with checked types;
  captured/imported bindings are statically read-only; module-global COW place
  mutation remains allowed.
- **Explicit semantics with no coercion.** No implicit numeric/string
  conversion; `int`/`float` never mix; conditions/`and`/`or`/`not` require
  `bool`; equality/ordering require same-type operands; `boolean(x)` is the
  explicit truthiness conversion; exact integer arithmetic with checked
  overflow and distinct `int`/`float` values (§4.1, §4.2, §5).
- Explicit formatting and call ergonomics: opt-in `f"..."` formatted strings
  with `{expr}` Display interpolation; `elif` as `else if` sugar; typed default
  parameter values evaluated at call time and keyword arguments checked
  statically for user-defined functions and named native module exports, with
  positional-only built-in/method callables and unnamed native exports (§2.6,
  §3.2, §6.3).
- **Catchable runtime failures** as structured `error` values with deterministic
  unwinding and `finally` execution on every exit path; compile errors are not
  catchable. Unchecked `try`/`catch`/`finally`/`throw` remains (§6.2).
- Single-binary toolchain with fast cold start and small peak memory; the
  compile gate stays lean and is measured with startup (§12, §13).
- Deterministic execution whose observable static and runtime semantics
  conform to this specification, independent of internal execution strategy.
- Concurrency architecture (settled and validated by the conformance and
  leak-regression suites of §13.5): isolates
  with private heaps execute in parallel, each isolate runs a cooperative
  single-threaded FIFO executor, async calls are lazy and typed as `task<T>`,
  tasks are structured under owners with persistent cooperative cancellation
  and explicit shielding, and values cross isolate boundaries by value transfer
  (cells become independent copies; channels and shared host values are the
  only shared concurrent handles) (§6.7, §10.7).
- Explicit channels are bounded (rendezvous or positive capacity; no unbounded
  channel), typed `channel<T>`, and all cross-boundary transfer is explicit and
  atomic.
- Readable word-form boolean operators and teaching-oriented diagnostics,
  including type diagnostics with expected/found types and source locations.

### 15.2 Under consideration (no commitment)

These are candidate ergonomics and features that may be adopted after
evaluation against §1.2 and §1.3. Appearance here is not a promise:

- User-defined traits/interfaces beyond the compiler-known `Eq`/`Ord`/`Key`
  constraints, and explicit call-site generic type arguments (`f<T>(...)`).
- String literal extensions: raw strings, triple-quoted/multi-line strings,
  `\u{...}` and `\xNN` escapes in string literals, and format specifications
  or conversion flags inside formatted-string interpolations.
- Ternary expressions and `do` blocks.
- Variadic parameters (`*args` / `**kwargs`), keyword-only parameters, a
  positional-only parameter marker for user functions, destructuring
  parameters, and richer destructuring assignment and loop patterns.
- Block-scoped declarations (`let`/`const`) and per-iteration loop variable
  scoping; syntactic sugar over cells.
- Bound method values (`f = obj.method`).
- C-style `for`, labelled `break`/`continue`, `loop`, `for ... else`.
- Compound bitwise assignment operators (`&=`, `|=`, `^=`, `<<=`, `>>=`);
  numeric literal separators, hex/binary/octal literals, and `inf`/`nan`
  literals.
- Richer patterns beyond §6.6: record destructuring patterns, list/map
  patterns, or-patterns, binding patterns with `@`, range patterns, and
  pattern tests in `if`/`while` conditions (`if`-`let`-style).
- Additional enum and record ergonomics: first-class variant constructors,
  positional payloads, default field values, methods on records or enums, and
  open/extensible enums. Typed fields and generic parameters are settled
  (§4.10, §4.11, §6.6).
- Binary ergonomics beyond §4.12: zero-copy byte views/slices, bit-level
  `<<...>>`-style construction and binary pattern matching, split/join/replace
  and other byte-string methods, base64 helpers, additional text encodings
  (for example a `std.encoding` module), and typed numeric views over bytes.
- A `set` type, comprehensions, generators. If language-level generators are
  added, a generator value implements the typed iterator protocol of §10.3 so
  `for` and iterator consumers need no new rules.
- Channel select (waiting on multiple channels), task race/any combinators,
  and async timeout helpers. The v1 concurrency primitives provide explicit
  `spawn`, `scope`, `shield`, `await`, `cancel`, and bounded channel
  operations; channel waiter registration is the runtime's atomic multi-wait
  primitive (§10.7). Any future select/race/timeout combinator must be built
  on that atomic multi-endpoint registration (not by racing separate
  send/receive tasks), must preserve cancellation safety (no lost or consumed
  messages when waiters lose or are cancelled), and must keep deterministic
  FIFO waiter ordering.
- Additional `levitas.toml` tooling configuration keys beyond the project,
  app, plugin, and dependency tables specified in §14.1 and §14.2.

### 15.3 Non-goals

These are deliberately excluded from the core language. Revisiting one
requires an explicit spec revision; they are not merely unimplemented:

- **Implicit dynamic typing, untyped bypasses, or `any` as a general opt-out.**
  Strict static types are mandatory; `any` exists only at declared host/JSON/
  plugin/embedding boundaries and must be narrowed explicitly. No implicit
  truthiness of non-boolean values, no implicit numeric/string coercion, and no
  implicit `int`/`float` mixing.
- **Reference semantics for every value / shared mutable aliasing by default.**
  Shared mutation is opt-in through `std.cell`, channels, and host values;
  ordinary assignment, capture, and imports stay value-semantic or read-only,
  and cells are copied independently across isolate boundaries.
- **A general tracing garbage collector for ordinary values.** Normal COW
  values carry no collector metadata overhead and never enter a tracing
  collector. A scoped cycle collector exists only for cycles rooted at shared
  handles (`cell`, `task`, `channel`; every possible cycle must pass through
  one); scripts that create none pay zero cost (§1.3, §10.5, §10.7).
- **A mandatory on-disk build artifact or external build toolchain to run a
  script**, a daemon, or heavy runtime services on the startup path. The
  compile gate is mandatory and runs in-process; no artifact is required to
  exist before `lv run` and no external compiler/build system is required.
- **Eager loading of the standard library or tooling** on the startup path for
  scripts that do not use them.
- **Macros or metaprogramming in the core**, user-defined operators, and
  operator overloading.
- **Wildcard imports/re-exports, default exports, implicit re-exports,
  relative dot imports, and circular imports** (§9.1).
- **Symbolic short-circuit boolean operators** (`&&`, `||`, `!`); word forms
  `and`, `or`, `not` are the readable spelling (`!=` remains valid; symbolic
  `&`, `|`, `^`, `~`, `<<`, `>>` are separate integer bitwise operators).
- **Class-based inheritance as a core abstraction.** Data modelling uses
  nominal records (§4.10), closed enums (§4.11) with `match` (§6.6), and
  composition; records and enums have no methods, prototypes, or inheritance.
- **Implicit text/binary coercion, implicit encodings, and silent byte
  truncation.** Strings and bytes never convert automatically; UTF-8 is the
  only core text encoding (other encodings are library concerns), and byte
  values outside 0–255 are errors (§4.12).
- **A global interpreter lock or shared-heap threads over ordinary values.**
  Parallelism uses isolates with private heaps and explicit value transfer;
  there is no shared-heap threading mode for ordinary Levitas values and no
  GIL.
- **Automatic preemptive/time-sliced scheduling of async tasks inside one
  isolate.** Tasks are cooperative and yield at explicit suspension points;
  synchronous cancellation checks at loop boundaries and function calls deliver
  cancellation but never schedule another task. CPU-bound work uses isolates or
  explicit `await std.task.yield_now()` (§6.7).

### 15.4 Implementation status

Levitas 0.2.0 provides:

- **Static type system and compile gate:** `levitas-types` supports type
  annotations, generics with `Eq`/`Ord`/`Key` constraints, `T?` and `any`
  narrowing, bidirectional inference and constraint solving, exhaustive
  matching, definite assignment, read-only mutation rules, typed module
  interfaces, prelude records, and a builtin/method/stdlib/native-module/host
  signature catalog. It checks the whole reachable module graph before
  execution.
- **Split `int`/`float` runtime:** `int` and `float` are distinct runtime types
  (`type(1) == "int"`, `type(1.0) == "float"`); arithmetic and comparison
  require matching types with no implicit mixing; `/` and `**` produce `float`;
  int-only sites reject floats; numeric map keys and equality are separated by
  type; `Pair`/`RecvResult`/`IteratorStep` records are returned where specified.
- **Gate integration:** `lv check`, `lv build` (typecheck plus full IR/bytecode
  compile and verification), `lv run`, `lv test`, the typed persistent REPL,
  and the public `levitas` embedding facade
  (`run_source`/`run_file`/`load_module` plus check/compile APIs) enforce the
  compile gate before any module body executes. Native modules, enabled
  bundled-module subsets, and the currently implemented dynamic-plugin search
  directory (`<project-root>/src/`, superseded by the §14 plugin system under
  construction) resolve into typed interfaces; untyped native/plugin exports
  remain `any` boundaries requiring narrowing. `lv lint` is syntax/style-only;
  `lv fmt` formats code and type syntax without typechecking.
- **Corpus:** all 391 checked-in `.lv` fixture/benchmark scripts typecheck via
  the bench checker harness; Rust tests on gated public paths use typed source
  and compile-rejection tests. Internal `levitas-executor` tests cover runtime
  semantics through the low-level engine APIs.
- **Runtime features:** newline-aware parsing, function-wide locals and
  by-value captures, COW value semantics and places, NaN-key rejection, bytes,
  formatted strings, `elif`, defaults and keyword arguments, nominal
  records/enums and pattern matching, catchable errors with
  `try`/`catch`/`finally`/`throw`, modules and imports with project-root
  resolution, host values and native modules (including dynamically loaded
  plugins through the versioned C ABI, §10.8), the embedding API, the scoped
  cycle collector for shared-handle cycles, and the concurrency runtime of
  §§6.7 and 10.7 (async/await, per-isolate FIFO executors, structured scope
  closing, cancellation/shielding, nested `std.task.scope`/`shield`, bounded
  channels with atomic multi-wait, isolates with transfer snapshots and
  reachable module-environment transfer, channel-graph collector, async host
  operations, and `std.time.sleep`). The execution engine satisfies the
  layered optimization and stable-core requirements of §13.4; compiled program
  code is immutable and shared across isolates.

**Remaining library/tooling gaps:** `std.test` and the planned
`std.random`/`std.regex` modules are not implemented; the formatter's full
canonical layout/comment placement and the lint rule registry/configuration
remain to be built. The plugin system of §14 — plugin manifests, `export from`
re-exports, dependency resolution, `levitas.lock`, the global store, registry
commands, and artifact-producing `lv build` (plugin tarballs and standalone
runnable executables) — is specified design under construction; native-crate
compilation during plugin builds is likewise under construction (§15.2,
§16.4).

---
## 16. Compatibility and Change Policy

### 16.1 Versioning

- The version number tracks the language design/release line. Version 0.2.0
  is a breaking release with strict static typing, split `int`/`float`, and a
  mandatory compile gate; remaining library/tooling gaps are tracked in §15.4.
- Pre-1.0 releases may add features and revise behavior, but each change is
  reflected in this document and noted in the changelog. Patch releases fix
  bugs and diagnostics without intentional semantic change. 1.0 is expected to
  freeze the language contract, static type system, standard-library surface,
  embedding API, and CLI command interface.
- The specified language in §§2–11 is the semantic reference that conformance
  tests must match; remaining implementation gaps are tracked in §15.4.

### 16.2 Contract and reference details

- **Contractual:** static types and compile-gate behavior (including exported
  contracts, inference rules, generic constraints, narrowing, and rejection of
  type/contract errors before execution), values and their semantics,
  evaluation rules, error conditions and exit codes, error value `kind`
  categories (new kinds may be added; existing meanings stay stable), supported
  syntax (including `export from`), module resolution and checked interfaces
  (including plugin namespaces, underscore-private modules, and native
  plugin-loading policy, §9.2, §10.8, §14), `levitas.toml` project/plugin
  manifest and root discovery behavior, `levitas.lock` and store behavior
  (§14), and tool subcommand exit codes. The exact C ABI layouts, symbol
  names, and version constants for plugin native libraries are defined by the
  separate versioned `levitas-abi` interface reference (§10.8, §14).
- **Non-contractual:** exact diagnostic message wording (including exact
  wording of type errors beyond the expected/found types and source spans),
  incidental implementation ordering not stated as a guarantee (for example the
  order in which independent diagnostics are emitted), benchmark numbers, and
  API names explicitly listed as remaining implementation choices (§16.4).
- When in doubt, a behavior is part of the contract only if this document
  states it as such or tests depend on it as language semantics.

### 16.3 Changing the specification

This is a living specification: all design sections (§§2–14) are normative and
kept ahead of the implementation. Designs may be revised by editing this
document before or during implementation; implementation work must follow the
current specification. Once behavior is implemented and covered by conformance
tests it joins the compatibility contract. Breaking changes after 1.0 follow a
deprecation period where feasible.

### 16.4 Remaining implementation choices

All tracked language-design questions (the static type system and inference,
generics/constraints, optional `T?`, split `int`/`float`, compile gate,
binding/mutation rules, cells and cycle collection, newline termination,
operator chaining, NaN keys, map dot-calls, error handling, host values, the
typed iterator protocol, records, enums and pattern matching, bytes, formatted
strings, `elif`, default and keyword parameters, the Rust host API, module root
and imports, namespace/import mutation, async/await semantics, task
isolation/structured scopes/cancellation, channel capacity/ordering, isolate
transfer rules, scheduler ordering, the concurrency module APIs, test API, and
formatter style, and the plugin system of §14) are settled and integrated
into the relevant sections.
Concurrency semantics in §§6.7, 10.6, and 10.7 are settled and implemented in
the baseline, covered by the conformance and leak-regression tests (§13.5);
refinements follow §16.3. The remaining choices are implementation details that
do not change the language contract:

- **Execution strategy and representation:** the execution engine,
  compilation/interpretation strategy, program representation, value layout,
  type-checker algorithm internals, and optimization thresholds are internal
  implementation details; they may evolve as long as the observable static and
  runtime semantics and guarantees of §§2–14 hold.
- **Build artifact mechanics:** plugin tarball contents, lockfile schema, and
  registry index/tarball protocol are specified in §14. The embedding
  mechanism and output path of standalone runnable executables, the static
  linking of native plugin libraries into them, and compiling plugin
  `native/` Rust crates during `lv build` are under construction (§14.5).
- **Remaining standard-library APIs:** exact exports and signatures of the
  planned modules `std.random` and `std.regex`, and the remaining assertion
  helper set in `std.test` (§10.5). `std.fs`, `std.math`, `std.json`,
  `std.time`, `std.env`, `std.process`, and the concurrency module APIs
  `std.task`, `std.channel`, and `std.isolate` (including their settled typed
  functions/methods of §§6.7, 10.5, 10.7) are settled; exact Rust trait/type
  names for host async operations and isolate factory hooks remain
  implementation details of §10.6.
- **Formatter edge cases:** layout details within the fixed canonical style
  (2-space indentation, K&R braces, 100-column target, semicolon-free
  statements, and type-annotation formatting rules of §12.6) that preserve the
  same syntax tree and comments.
- **Lint rule catalogue:** exact rule identifiers and default severities,
  configurable through `levitas.toml` (§12.4).
- **Rust host API names and signature-catalog representation:** exact public
  type, method, and module-path names of the host/embedding API (§10.6) and
  how the compiler stores builtin/stdlib/host signatures internally may be
  refined before 1.0; their language semantics are settled.