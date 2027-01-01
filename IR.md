# Levitas IR Design

This document is the detailed design of the Levitas intermediate
representation and its lowering to the bytecode VM. It is subordinate to
`SPEC.md` (language behavior and conformance requirements) and expands on the
VM pipeline in `ARCHITECTURE.md`.

Status: current implementation design.
The compiler and runtime use this layered path as their only path:
checked AST (static type gate in `levitas-types`, types erased) -> HIR -> HIR
normalization -> block-parameter SSA CFG -> verifier-gated SSA optimization ->
LIR -> 73-op immutable `CoreProto` bytecode -> core VM runtime. The historical
legacy opcode disposition is retained near the end of this document for
rationale.

## Goals and non-goals

### Goals

- Keep optimization out of the executable instruction set. Pattern-specific
  operations, expression fusion, constant specialization, and deferred
  operand reads live in the IR or in an optional per-isolate runtime layer.
- Preserve observable semantics *exactly*: evaluation order, error kind/message
  and source line, copy-on-write behavior, deterministic RC drops and host
  resource release, shared-handle collector reachability, cancellation
  safepoints, and async suspension/resume.
- Make the bytecode core compact, orthogonal, immutable, and easy to verify.
- Make future tiers (per-isolate quickening/ICs, baseline JIT) derivable from
  the same semantics without a second language definition.

### Non-goals

- No Sea-of-Nodes or graph IR with implicit effect/control chains.
- No SSA executable bytecode. SSA exists only during optimization.
- No general tracing GC or cycle collector for ordinary values.
- No static types, type inference, or type annotations in HIR/SSA/LIR: the
  mandatory compile gate in `levitas-types` checks and erases types before HIR.
  The IR remains untyped and preserves runtime value semantics (including the
  distinct runtime `int` and `float` value tags).
- No JIT or tiering in the initial implementation; the IR only keeps that path
  open.
- No user-visible macros, operator overloading, or metaprogramming.

## Pipeline

```text
source text (.lv)
      │
      ▼
lex/parse               levitas-syntax (AST with type syntax)
      │
      ▼
static type gate        levitas-types (compile gate; whole module graph)
  module graph, nominal declarations/interfaces, contracts, generics/constraints,
  bidirectional inference, exhaustiveness, definite assignment, any narrowing
      │  checked AST; static types erased
      ▼
HIR                     structured, line/effect/ownership aware
      │  HIR normalization
      ▼
SSA CFG                 explicit blocks, block parameters, effect/drop verification
      │  SSA optimization
      ▼
LIR / lowering          block-param elimination, frame slots, exceptions, await
      │
      ▼
CoreProto               immutable 73-op core bytecode + descriptor tables
      │
      ▼
VM runtime              frames, core dispatch, scheduler, collector
```

There is one semantic definition of every operation. Decode/encode,
disassembly, verification, and fast-path metadata are generated or checked
from a single operation schema; they do not redefine semantics.

### Static typing boundary

Static typing is a front-end property, not an IR feature. Every source program
passes the compile gate (SPEC §4.13, §9.5) before HIR lowering; that gate
resolves modules/interfaces, typechecks/infer generic constraints, checks
exhaustiveness/definite assignment/read-only mutation, and validates `any`
narrowing. Static type annotations and inferred types are erased before HIR;
HIR/SSA/LIR/bytecode contain no static type metadata and do not perform type
inference. Source-derived runtime type-test descriptors are retained for the
runtime checks (`is` patterns and an explicit function result annotation used
to verify dynamic `task<T>` tests); they are descriptors for runtime checks,
not a static type system in the IR.

The split `int`/`float` semantics are represented by the existing
runtime numeric value tags (`Int` vs `Float`) and updated operator/constant
semantics, not by IR type annotations: static checking guarantees source
operators receive same-type operands, while remaining runtime checks
(overflow, division by zero, NaN comparison, byte ranges, etc.) stay
observable and catchable. Nullable `T?` is checked as a built-in optional in
the type front end; runtime representation is simply `none` or the payload
value. Generic/boundary parameterization is erased; `any` boundary checks and
explicit type tests (`is`, typed patterns) lower to source-line operations
just like other runtime checks.

## Shared representation rules

### Identifiers and storage

All IR objects are arena-indexed, not pointer graphs:

- `ValueId(u32)` — a value defined once in SSA CFG (HIR uses unique value ids
  as well; mutable locals are environment operations until promoted).
- `BlockId(u32)` — basic block in a function.
- `InstId` / instruction index within a block for local editing.
- `LocalId(u16)`, `CaptureIdx(u16)`, `ConstId(u32)`, `NameId(u32)`,
  `CleanupId(u32)`.
- Module slot IDs are 32-bit dense indices: `GlobalSlot(u32)`,
  `ImportSlot(u32)`, and `ExportSlot(u32)`. `ImportSlot(u32::MAX)` is the
  `IMPORT_SLOT_NONE` sentinel used when no compile-time slot map is
  available; module contexts and the loader reject modules that would exceed
  the 32-bit slot space instead of truncating.
- Slots are resolved to dense module/import/export slot maps by the existing
  `ModuleContext`; unresolved dynamic lookups use explicit name-based ops.

CFG storage is a `Vec<Block>` / `Vec<Inst>` per function (flat memory, no
per-node heap allocation).

### Source lines

Every real operation carries a `line: u32`. The line belongs to the operation
that would produce the runtime diagnostic or effect in source order. Synthetic
operations created by lowering (copies, jump relaxation, slot allocation
spills, handler plumbing) either inherit the line of the operation they lower
from or carry an explicit internal marker, never a fabricated user line.

Line preservation rules:

- Error-producing operations keep the line of their source expression/operator
  (including the lines of sub-operands where the existing language semantics
  use the operand line).
- Constant folding may replace an operation only when runtime evaluation would
  succeed with identical value and no diagnostic; failing or potentially
  failing expressions remain runtime operations so their error kind, message,
  and line are unchanged.
- Reordering two operations is illegal if it can change which error is
  reported first or which line an error reports.

### Effect classification

Every operation variant declares a fixed effect set:

| Effect | Meaning |
|---|---|
| `Pure` | No observable effect, cannot error, does not allocate or touch environment state. May be eliminated/reordered/CSE'd if ownership rules allow. |
| `CanError` | May raise a catchable Levitas error at its instruction line. Order relative to other `CanError` operations and observable effects is source order. |
| `ReadsEnv` | Reads module globals, imports, captures, or mutable places. Must be ordered against writes/calls unless proven disjoint. |
| `WritesEnv` | Writes module globals, places, or mutable shared handles. |
| `Calls` | Invokes user/host code; may re-enter the VM, mutate environments/handles, throw, safepoint, or suspend. Acts as an ordering barrier. |
| `Allocates` | May allocate a heap value visible to allocation-sensitive tests/limits. Do not reorder across drops/cleanup points unless proven harmless. |
| `Safepoint` | Cancellation check and/or scoped shared-handle collector point. Owned values cannot be moved across it in a way that changes reachability or cancellation behavior. |
| `Suspends` | `await` boundary; terminates a block in SSA. Live values must survive frame suspension. |

`Pure` is intentionally narrow. Arithmetic is `CanError` because integer
overflow rules, division by zero, and operand type errors are observable;
indexing and attribute access are `CanError`; truthiness of an already-defined
value is `Pure`.

### Ownership classes

Every value has one ownership class, annotated at HIR construction and checked
through SSA and lowering:

| Class | Values | Optimization rules |
|---|---|---|
| `Scalar` | `Number`, `Bool`, `None`, builtin references/interned scalar descriptors | Freely copyable, propagatable, CSE-able, foldable when effects allow. |
| `Owned` | `Str`, `Bytes`, `List`, `Map`, records/enums with owning payloads, closures, errors containing owned data | Linear SSA-style ownership with explicit `Clone` when a value is duplicated and explicit drop/cleanup points. Lifetimes and drop order are observable; no pass may extend, sink, or hoist across a cleanup point or effecting operation. |
| `SharedHandle` | `cell`, `task`, `channel`, host values | Same ownership rules as `Owned`, plus safepoint/reachability rules: a live handle slot is a root for the scoped shared-handle collector; it must not be kept reachable past its defined cleanup point, nor may it be moved across a `Safepoint`/`Suspends` boundary. |

There is no general tracing GC. Ordinary values are released deterministically
by reference counting. A `Clone` of an owned value corresponds to a new owning
reference; a `Move` transfers ownership without cloning.

The optimizer and verifier enforce:

- Every `Owned`/`SharedHandle` value has exactly one owning occurrence
  (`Move`, transfer into a call/return/store/capture/container, or drop at its
  cleanup point) on every reachable path.
- Multiple value-producing uses require an explicit `Clone(v)`; borrowing
  reads (field/index/format inspection) are marked as borrows and must not
  let the value escape.
- Drop/cleanup points are derived from source statement boundaries and scope
  exits. `ClearRange`/`CleanupPoint` markers carry those boundaries; passes
  preserve them and may not move an owned definition/use across them.
- Error paths unwind with the same drop/cleanup order as direct exits.
  Landing pads select the proper cleanup waterline.

## HIR

HIR is a structured, semantics-near representation. It has explicit values for
computed results, but mutable variables remain environment operations until
the SSA promotion pass.

### Function shape

```text
HirFunction {
  name, is_function, is_async, flow_line_zero, repl_result,
  params, self_slot, local_decls, capture_sources,
  body: Region,
  children,
}

Region { stmts: Vec<HirStmt> }
```

`HirStmt` is structured:

- `Inst(InstKind)` — an operation that may define values and/or have effects.
- `Bind { target, value_insts }` — local/global/import/pattern binding.
- `If { cond, then_region, else_region }`
- `While { cond, body }`
- `For { pattern, iter, body }` — primitive iteration form
- `ForRange { target, start, stop, step, body }` — high-level, normalized away
- `ForEnumerate { target, iter, index_target, body }` — high-level, normalized
  away
- `Match { scrutinee, arms }` — high-level, normalized to decision flow
- `Try { try_region, catch_binding, catch_region, finally_region }`
- `Return`, `Break`, `Continue`, `Throw`
- `Cleanup(CleanupId)` — a source-derived cleanup/drop boundary
- `InlineRegion { callee, body, cleanup }` — inlined body bookkeeping

### HIR operations

HIR operations are the orthogonal semantic set; they have no bytecode encoding
dependencies:

- Values: `Const`, `List(operands)`, `Map(pairs)`, `MakeClosure`
- Environment: `LoadLocal`, `StoreLocal`, `LoadCapture`, `LoadGlobal`,
  `StoreGlobal`, `LoadImport`, `LoadName`, `LoadUndefined`
- Expressions: `Unary(op)`, `Binary(op, lhs, rhs)`, `Truthy`, `Index`,
  `GetAttr`, `Slice`, `Format`, `Construct(head, fields)`
- Calls: `Call(callee, args, kwargs)`, `MethodCall(receiver, method, args,
  kwargs)`, `Await(task)`
- Assignment/places: `AssignPlace`, `ReadPlace`
- Patterns: `TestPattern`, `BindPattern`, `ResolveVariantHead`, `NoMatch`
- Errors/flow: `Raise`, `Throw`

`Binary`/`Unary` operands are `Operand` values or constants; there is no
special opcode family per constant shape. `GetAttr` carries an optional
resolved module-export descriptor; `Index` carries an operand descriptor,
not a separate computed/index-path operation. Pattern operations are
structural; `Match` normalizes them into tests, binds, and control flow.

### Faithful lowering extensions

The implementation extends the minimal HIR shape above where exact language
semantics require it:

- Structured statements carry source lines; `Bind`, `If`, `While`, `For`,
  `ForRange`, `ForEnumerate`, `Match`, `Try`, `Return`, `Break`,
  `Continue`, and `Throw` preserve the originating statement line for
  synthetic/cleanup operations and diagnostics.
- `ParamDecl` carries an optional default evaluation `Region` + result
  operand. HIR normalization lowers defaults in parameter order to explicit
  `ParamBound(index)` tests and `StoreLocal` prologue branches, so default
  slots colliding with `self` work correctly.
- `MethodCall` carries a `MethodReceiver` (`Value` or mutable `Place`),
  interned `MethodId`/flags, and optional module-export slot. `Construct`
  uses `ConstructHead::Value` or `ConstructHead::Dotted` with
  `CheckConstructHead`/`PrepareConstructHead` operations that preserve
  head-before-fields validation order for dotted/variant heads.
- `HirMatchGuard` owns a guard evaluation `Region` + resulting operand;
  `HirStmt::Match` carries an optional result continuation target used by
  expression arms. Pattern variant heads carry a scope-resolved root
  (`PatternHeadRoot`) and the head operand resolved before arm tests.
- `ForRange`/`ForEnumerate` carry statement and iterator-call lines.
  `ForEnumerate` binds either a materialized pair or direct index/value
  targets. Symbolic or statically invalid ranges use `RangePrepare`/
  `RangeNext` (exact validation errors at the `range(...)` line) instead of
  being skipped; `ValidateEnumerate` preserves enumerate's type diagnostic;
  `ValidateMapKey` preserves per-pair dynamic map-key validation timing.
- `HirFunction`/`CFunction` carry `capture_names` parallel to captures.
  `ValueClass::Unknown` denotes statically unknown values and conservatively
  follows linear ownership/drop discipline.
- `Raise`/`LoadUndefined` lower to SSA instructions, and primitive `For`
  lowers to `IterPrepare`/`IterNext` CFG loops with an internal loop-state
  slot cleared on loop exit. All extended operations retain the committed
  effect/result/ownership verifier invariants; the SSA builder inserts
  explicit `Clone`/`Drop` repair only where linear ownership requires it.

### HIR normalization passes

AST lowering resolves function-wide locals, captures, module globals,
imports, builtin references, static module-export slots, and REPL/dynamic
flags using `ModuleContext` and the shared binding facts; unresolved names
become `LoadName` in dynamic modules or `LoadUndefined` otherwise.

After AST lowering and before CFG construction, the committed normalization
passes run in `ir/passes/`:

1. **Constant folding/evaluation** (`fold`) — recursive pure scalar/container
   literal evaluation using exact Levitas int/float/equality/map-key semantics.
   Folding is applied only when runtime evaluation would succeed and produce
   the same value; all error cases remain runtime operations with original
   lines.
2. **Desugaring** (`desugar`)
   - `ForRange` → counted loop over primitive iteration/arith operations.
   - `ForEnumerate` → primitive indexed-enumeration loop.
   - Compound assignment → ordered read/rhs/binary/write sequence preserving
     rhs-first vs lhs-first evaluation rules.
   - Destructuring / `bind_locals` → pattern binds/stores with exact source
     order and error points.
   - `Match` → decision tests, guards, binds, and arms; exhaustiveness
     behavior and no-match error site preserved.
   - Default parameters → explicit prologue bound checks/binds; no dedicated
     default-constant opcode is required.
   - Map keys and enumerate sources → explicit runtime validation operations
     preserving source order and diagnostic lines.

Value ownership classes, source-derived cleanup points, and shared-handle
safepoint markers are attached during lowering/SSA construction. Inlining is
not enabled in the current pipeline; `InlineRegion` and inline cleanup ranges
remain modeled for an optional future pass without adding semantic opcodes.

## SSA CFG

### Form

```text
CFunction {
  blocks: Vec<Block>,
  entry: BlockId,
  params: Vec<ValueId>,          // entry block parameters
  locals, captures, constants, names, ...
}

Block {
  params: Vec<ValueId>,          // block parameters, not phi nodes
  insts: Vec<Inst>,
  term: Terminator,
}

Inst {
  kind: InstKind,
  results: SmallVec<ValueId, 2>,
  line: u32,
  error_edge: Option<BlockId>,   // present only for throwing ops inside a try region
}

Terminator =
  | Jump(BlockId, Vec<Operand>)
  | Branch { cond, then: (BlockId, args), else_: (BlockId, args) }
  | Switch { scrutinee, cases, default }
  | Return(Option<Operand>)
  | Throw(Operand)
  | Await { task: Operand, resume: (BlockId, param: ValueId) }
  | Unreachable
```

Joins use block parameters (the ZJIT/Cranelift/Maglev style), not separate
phi instructions: a `Jump`/`Branch` passes one operand per target block
parameter. This composes naturally with exceptional landing pads, `await`
resume blocks, and multi-entry parameter prologues.

### Core SSA operations

- `Const`, `Clone(value)`, `Drop(value)`.
- Environment: `LoadSlot(SlotRef)`, `StoreSlot(SlotRef, value)`. `SlotRef` is
  `Local(LocalId)`, `Capture(CaptureIdx)`, `Global(GlobalSlot)`,
  `Import { slot, name }`, or `Name(NameId)`.
- `Unary(op, value)`, `Binary(op, lhs, rhs)`, `Truthy(value)`.
- `Index(base, key)`, `GetAttr(base, attr)`, `Slice(base, bounds)`,
  `Format(parts)`.
- `MakeList(elems)`, `MakeMap(pairs)`, `Construct(head, fields)`,
  `MakeClosure(child)`.
- `Call(callee, args, kwargs)`, `MethodCall(receiver, method, args, kwargs)`.
- `AssignPlace(place, value, op?)`, `TestPattern`, `BindPattern`,
  `ResolveVariantHead`, `NoMatch`.
- `Guard(condition)` — runtime guard for inlined/static assumptions; failure
  branches to a fallback path, not a new semantic operation.
- `Safepoint`, `CleanupPoint(CleanupId)`, `ClearRange { base, end }` markers.
- `Drop(value)` — explicit owned-value release at its cleanup point/transfer.

High-level HIR-only forms (`Match`, `Try`, `ForRange`, pattern decision trees,
compound assignment) do not survive into final SSA form; they are lowered by
the passes below.

### Variables and promotion

Locals, globals, captures, and imports start as slot loads/stores. A
conservative **promotion (mem2reg) pass** lifts a local binding to SSA values
only when all of the following hold:

- definite assignment before every use (preserving uninitialized-local error
  semantics),
- no capture/alias/closure escape that can mutate the slot,
- no place assignment that can observe the old slot,
- drop-equivalence: replacing slot loads/stores with SSA values and explicit
  `Clone`/`Drop` points preserves RC drop order and timing,
- ownership class permits it (plain scalar locals are easiest; owned locals
  must have a single defining region and matching cleanup point).

Promoted locals become block parameters at joins and loop headers. Everything
else stays environment operations, so mutable module globals, imports, REPL
globals, captured variables, and uninitialized-read behavior remain correct
without special IR hacks.

### Exceptions and structured control

HIR `Try/Catch/Finally` is lowered to CFG by a dedicated pass:

- **Try/catch:** An operation with `CanError` inside a protected region has an
  explicit `error_edge` to that region's landing block. The landing block has
  a block parameter for the error value. Catch binding is a store/bind from
  that parameter. Outside any try region `error_edge` is `None`; the runtime
  still has an exception table for unwinding frames, but the optimizer's CFG
  stays small.
- **Finally:** finally expansion produces explicit normal/return/break/
  continue/error completion paths with the pending completion carried in
  block parameters (for returns/breaks/continues). Finally bodies are cloned
  per distinct exit continuation, or share a cloned tail where that keeps
  code size bounded. No completion-dispatch opcode appears as general IR
  control flow.
- **Runtime mechanism:** Lowering still emits exception-table ranges and the
  try-state/finally-dispatch bytecode operations required for runtime errors,
  cancellation, and cross-frame unwinding. These are implementation records
  derived from the SSA regions, not optimizer-visible control flow.
- **Cleanup on error:** Landing/exit blocks carry the cleanup waterline so
  owned values are dropped in the same callee-before-caller order as direct
  exits; inlined regions drop innermost-first using their cleanup ranges.

### Await and suspension

`Await` is a terminator:

- `task` is evaluated before the suspension edge.
- The resume target is a block whose single parameter is the awaited result.
- Every owned/shared value live across the edge is marked spill-required; LIR
  assigns it a stable frame slot before suspension and reloads it in the
  resume block as needed.
- `Await` carries `Suspends | CanError`. An error/rejection from the awaited
  task follows the normal error-edge rules for the enclosing try region.
- Cancellation safepoints remain explicit `Safepoint` operations; cancellation
  is an error-like completion through the enclosing try/finally paths.

### Safepoints and cleanup points

`CleanupPoint`/`ClearRange` mark source statement boundaries and frame/scope
exit points where dead temporaries must be cleared. Lowering converts them to
`CLEAR_TEMPS` (or the inline-cleanup equivalent). `Safepoint` marks loop
backedges, calls/statement boundaries where cancellation and the lazy scoped
shared-handle collector check may run.

Rules:

- Owned and shared-handle values may not be moved across a cleanup point,
  safepoint, or suspension edge in a way that changes drop timing/order or
  collector reachability.
- A cleanup point's slot range is derived from the source statement's temp
  allocation watermark; SSA lowering preserves the same base/end discipline.
- If no shared handles exist at runtime, the collector check remains zero-cost
  as today; the IR marker still models the contract.

## SSA optimization passes

Passes operate on whole functions; each pass must preserve the verifier
invariants. The committed pipeline in `ir/ssa/opt/` is verifier-gated before
optimization, after every changed pass, and at the end:

1. **Build CFG** — `ir/ssa/build.rs` lowers normalized HIR to blocks with
   block parameters, try landing pads, await resume blocks, and
   finally-expanded exits; assertions arrive as explicit instruction-count
   tables and linear ownership/drop repair adds explicit `Clone`/`Drop`
   where required.
2. **Verify** — operands defined/dominating, block-param arities, ownership
   linearity, cleanup/safepoint barriers, and effect/line metadata.
3. **Scalar locals** (`opt/scalar.rs`) — proves provably-scalar non-captured
   locals using fixed-point ownership-class refinement (including builtin
   scalar-returning calls and known non-host builtin method results), removes
   scalar `Drop`/`Clone` scaffolding, promotes single-store locals and
   acyclic diamond/join locals into SSA values, forwards stored constants
   through remaining scalar slots, and deletes dead scalar stores.
4. **Simplify** — scalar constant propagation/folding with exact numeric/error/
   line semantics, scalar copy propagation, boolean/branch simplification
   (including scalar `Truthy` branch unfolding and `Not` branch rotation),
   clone+drop ownership-transfer folding, redundant construct-head check
   removal, adjacent/branch-temp local copy forwarding, dead pure scalar
   instruction elimination, and unreachable pruning.
5. **CSE/GVN** — dominator-scoped value numbering for deterministic scalar
   operations (`Const`, `ParamBound`, `Truthy`, `TestPattern`, `Unary`,
   `Binary`) within and across dominated blocks; environment, allocation,
   call, ownership, marker, and linear-value operations are never numbered.
6. **CFG cleanup** — unreachable block cleanup, single-edge and
   loop-invariant scalar block-parameter forwarding, unused scalar parameter
   removal, constant-condition branch-parameter threading, empty jump-block
   threading, and trivial jump-block merging.
7. **Iterate to fixed point** — deterministic bounded iteration
   (scalar -> simplify -> CSE/GVN -> CFG cleanup), then final verification and
   LIR lowering.

Captured locals, self slots, iteration/range state, pattern targets/roots,
and locals mutated through places remain explicit slot operations. Optional
future passes (static target specialization, inlining, loop/index strength
reduction, and additional algebraic simplification) must preserve the same
verifier invariants and semantics; every rewrite keeps the owning
instruction's line and effect/ownership behavior.

## Lowering to LIR and bytecode

### Out-of-SSA

- Block parameters are eliminated by parallel copies at predecessor edges;
  critical edges are split first.
- Copies are emitted as `MOVE_REG` for owned values (transferring the slot
  without cloning) or normal copies/lower-level moves as appropriate.
- Each value gets a frame slot (or remains a scalar in a temp slot): locals use
  fixed `0..local_count`, parameters/self use their lexical slots, temps are
  allocated above `local_count` within statement cleanup watermarks.
- `Clone` lowers to a reference copy of the value into a new slot; `Drop`
  lowers to clearing the slot at its cleanup point. `ClearRange` lowers to
  `CLEAR_TEMPS(base, end)`; inline cleanup lowers to recorded cleanup ranges.

### Exceptions and finally

- CFG block ordering produces instruction ranges for each protected region.
- Landing blocks lower to handler targets; catch errors are stored into the
  caught-error frame state; `CLEAR_CAUGHT`/`BIND_CAUGHT` (with a target
  descriptor for local/global/import) implement catch binding.
- Try/finally completion uses frame-side try-state records and
  `SET_TRY_NORMAL`/`SET_TRY_RETURN`/`SET_TRY_JUMP`/`DISPATCH_FINALLY` emitted by
  lowering. The optimizer sees only explicit CFG/cleanup effects.
- The committed SSA builder expands `finally` into explicit CFG completion
  paths; lowering still emits exception tables and try-state descriptors for
  unwinding and future finally-dispatch support. Error waterlines and inline
  cleanup ranges are recorded in proto metadata so unwinding drops callee/inner
  values before caller values.
- Lowering runs deterministic LIR peepholes before encoding: single-use local
  load forwarding, producer-to-local folding, loop-item folding into target
  locals, single-use producer/MOVE_REG coalescing, dead-operand register reuse
  for binary/truthiness results, duplicate clear removal, out-of-line else
  edge trampolines for fallthrough branches, and loop-state clears limited to
  the two registers that can hold owned values.

### Await

- All live values across `Await` are already assigned slots; the await
  operation records the resume ip and spills only what purity/liveness
  requires while retaining frame state expected by the scheduler.
- No SSA value is kept in an interpreter register across a suspension edge.

### Encoding and proto

- Code is fixed-width 32-bit words: 8-bit opcode, compact operand fields, and a
  `WIDE` escape prefix followed by one raw word per widened operand. Binary
  B/C operand slots are register-or-constant (RK): a compact high bit (or the
  top bit of a `WIDE` raw word) selects a constant-pool index, otherwise the
  slot is a register. Jumps are relaxed from compact relative offsets to
  wide/absolute encodings; absolute jump opcodes are not separate semantic
  operations.
- Each `CoreProto` keeps a direct per-word instruction-to-line table and
  descriptor side tables only:
  - calls, methods, assigns/places, patterns, constructs, slices, formats,
    loops/finally, raises, variant heads, binding targets, inline cleanup
    ranges, exception handlers, try states, and await metadata.
  - Fusion/deferred-source tables from the superseded legacy compiler
    (`cmp_branches`, `cmp_chains`, `value_branches`, `pair_branches`,
    `index_paths`, `index_computed`, `binary_srcs`, `compound_globals`,
    `bind_locals`, `list_srcs`, `map_srcs`, `attr_paths`, `attr_exports`,
    inline guard state) are not part of the core proto format.
- `SharedCoreProto`/`SharedConstant` are the Send mirror for sharing immutable
  core code across isolates. Runtime adaptation state, if ever introduced, is
  per-isolate and indexed separately; shared code is never mutated.

### Core bytecode ISA (73 opcode bytes)

`WIDE` plus 72 semantic operations:

- **Loads/stores/frame (14):** `LOAD_CONST`, `LOAD_NONE`, `LOAD_TRUE`,
  `LOAD_FALSE`, `LOAD_LOCAL`, `STORE_LOCAL`, `LOAD_CAPTURE`, `LOAD_GLOBAL`,
  `STORE_GLOBAL`, `LOAD_IMPORT`, `LOAD_NAME`, `LOAD_UNDEFINED`,
  `CLEAR_TEMPS`, `MOVE_REG`.
- **Arithmetic/comparison/truthiness (22):** `UNARY_NEG`, `UNARY_NOT`,
  `UNARY_BITNOT`, `ADD`, `SUB`, `MUL`, `DIV`, `REM`, `POW`, `BITAND`,
  `BITOR`, `BITXOR`, `SHL`, `SHR`, `EQ`, `NOT_EQ`, `LT`, `LT_EQ`, `GT`,
  `GT_EQ`, `IN`, `TRUTHY`.
- **Control flow (4):** `JUMP`, `JUMP_IF_FALSE`, `JUMP_IF_BOUND`,
  `LOOP_JUMP`.
- **Calls/closures/async/returns (6):** `CALL`, `METHOD_CALL`,
  `MAKE_CLOSURE`, `AWAIT`, `RETURN`, `RETURN_NONE`.
- **Collections/objects/formatting (7):** `MAKE_LIST`, `MAKE_MAP`,
  `VALIDATE_MAP_KEY`, `GET_ATTR`, `GET_INDEX`, `SLICE`, `FORMAT`.
- **Construction/assignment/patterns (6):** `CONSTRUCT`, `ASSIGN_PLACE`,
  `BIND_PATTERN`, `TEST_PATTERN`, `NO_MATCH`, `RESOLVE_VARIANT_HEAD`.
- **Exceptions/non-local flow (11):** `SET_TRY_NORMAL`, `SET_TRY_RETURN`,
  `SET_TRY_JUMP`, `DISPATCH_FINALLY`, `CLEAR_CAUGHT`, `BIND_CAUGHT`, `THROW`,
  `RAISE`, `FLOW_BREAK`, `FLOW_CONTINUE`, `FLOW_RETURN`.
- **Iteration (2):** `FOR_PREPARE`, `FOR_NEXT`.

Operand conventions:

- Binary/unary operations use register operands. Constant operands are
  materialized by lowering or selected as an encoding form by an optional
  semantics-preserving backend peephole; there are no 18 constant-opcode
  families in the semantic IR.
- `CALL` carries a callee descriptor (register, builtin id, import slot,
  direct local/global, host callable); there is no separate `CALL_STATIC`.
- `GET_ATTR`/`GET_INDEX`/`MAKE_LIST`/`MAKE_MAP`/`CONSTRUCT` carry descriptors
  for resolved operands; there are no path/SRC/computed-index/construct-check
  opcodes.
- `BIND_CAUGHT` carries a binding target descriptor instead of three
  local/global/import opcodes.
- `TEST_PATTERN` is the single pattern-test opcode; branching uses
  `JUMP_IF_FALSE`. The legacy dead duplicate and fused pattern-branch opcodes
  are removed.

### Legacy opcode disposition

The legacy ISA had 121 opcode bytes (`WIDE` plus 120 semantic opcodes). The
core ISA has 73 (`WIDE` plus 72 semantic opcodes): 71 legacy semantic opcodes
survive unchanged, the three legacy caught-binding variants collapse into one
unified `BIND_CAUGHT`, and 49 legacy semantic opcodes disappear in total. The
net reduction is 48 opcodes.

The 72 core semantic opcodes listed above are therefore 71 surviving legacy
opcodes (including `TEST_PATTERN`, which becomes the single pattern-test
operation) plus the new unified `BIND_CAUGHT`.

Removed legacy opcodes (49), with their replacement:

- **Constant-operand binary family (18):** `ADD_CONST`, `SUB_CONST`,
  `MUL_CONST`, `DIV_CONST`, `REM_CONST`, `POW_CONST`, `BITAND_CONST`,
  `BITOR_CONST`, `BITXOR_CONST`, `SHL_CONST`, `SHR_CONST`, `EQ_CONST`,
  `NOT_EQ_CONST`, `LT_CONST`, `LT_EQ_CONST`, `GT_CONST`, `GT_EQ_CONST`,
  `IN_CONST` → constant materialization/encoding selection by lowering or
  optional backend peephole.
- **Branch/fusion superinstructions (5):** `JUMP_IF_CMP`,
  `JUMP_IF_CMP_CHAIN`, `JUMP_IF_VALUE`, `BINARY_PAIR_BRANCH`, `BINARY_SRC` →
  SSA branch/CFG simplification, explicit operands, and plain `JUMP_IF_FALSE`.
- **Index specializations (3):** `GET_INDEX_CONST`, `GET_INDEX_COMPUTED`,
  `GET_INDEX_PATH` → `GET_INDEX` with operand descriptors and strength
  reduction.
- **Attribute specializations (2):** `GET_ATTR_PATH`, `GET_ATTR_EXPORT` →
  `GET_ATTR` with resolved export/step descriptors.
- **Loop lowering specializations (4):** `FOR_RANGE_PREPARE`,
  `FOR_RANGE_NEXT`, `FOR_ENUMERATE_PREPARE`, `FOR_ENUMERATE_NEXT` → HIR
  desugaring onto `FOR_PREPARE`/`FOR_NEXT`.
- **Collection/construct helpers (4):** `MAKE_LIST_SRC`, `MAKE_MAP_SRC`,
  `CONSTRUCT_PREPARE`, `CONSTRUCT_CHECK` → operand descriptors on
  `MAKE_LIST`/`MAKE_MAP`/`CONSTRUCT`.
- **Small peepholes/bindings (4):** `DEFAULT_CONST`, `COMPOUND_GLOBAL`,
  `RETURN_CONST`, `BIND_LOCALS` → HIR/SSA lowering.
- **Inliner artifacts (2):** `CLEAR_INLINE_TEMPS`, `INLINE_GUARD_GLOBAL` →
  SSA inlining/guard paths and recorded cleanup ranges.
- **Pattern-branch fusion (1):** `TEST_PATTERN_JUMP` → `TEST_PATTERN` plus
  `JUMP_IF_FALSE`.
- **Caught-binding variants (3):** `BIND_CAUGHT_LOCAL`, `BIND_CAUGHT_GLOBAL`,
  `BIND_CAUGHT_IMPORTED` → unified `BIND_CAUGHT` with a target descriptor.
- **Long-jump encoding variants (2):** `JUMP_IF_FALSE_ABS`,
  `JUMP_IF_BOUND_ABS` → wide jump relaxation.
- **Static-call specialization (1):** `CALL_STATIC` → `CALL` with a callee
  descriptor.
## Operation schema and verifier

A single schema per HIR/SSA operation and bytecode opcode records:

- name and kind,
- operand layout/encoding and operand source kinds,
- result count and ownership class,
- effect set and whether it can throw/suspend,
- line/error behavior,
- decoder/encoder/disassembler hooks,
- core dispatch support,
- verifier constraints.

The verifier runs in debug builds after every pass and at proto finalization:

- every value has one definition and dominates all uses (block params have
  matching predecessor arguments);
- terminator target/arity consistency and handler target validity;
- owned/shared values have valid single-owner/cleanup discipline, no use past
  cleanup, and explicit clones for duplicated uses;
- no effecting/erroring operation is reordered across incompatible effects;
- safepoint/cleanup markers are present at required boundaries;
- bytecode operand bounds, line table length, WIDE layout, jump targets,
  exception range validity, and core-op allowlist.

## Runtime adaptation and future tiers

- Runtime quickening/inline caching is optional and lives in per-isolate side
  state keyed by function/instruction. It is not an IR or semantic bytecode
  operation and never mutates shared `CoreProto`.
- A future baseline JIT may lower the same SSA CFG/bytecode semantics through a
  single definition (for example copy-and-patch stencils or Cranelift with
  `regalloc2`). It is deferred until the IR and core ISA are stable and
  benchmark-justified.
- Drop/safepoint/line/effect metadata must remain available to any future
  tier; it is the correctness contract shared by interpreter, adaptation, and
  JIT.

## Implementation layout

Compiler crates:

- `levitas-ir` (`crates/ir/src/`):
  - `lib.rs` — arena ids, function/value/block structures, shared helpers.
  - `context.rs` — `ModuleContext` and `RootOptions`.
  - `hir/` — HIR statements/ops and AST lowering with name/capture
    resolution.
  - `passes/` — HIR normalization (`fold`, `desugar`).
  - `ssa/` — CFG/SSA data model, block-parameter builder, verifier; `opt/`
    holds the verifier-gated `simplify`, `cse`, and `cfg` passes.
- `levitas-lir` (`crates/lir/src/`):
  - `lib.rs` — LIR data model.
  - `lower.rs` — out-of-SSA/slot/exception/await lowering.
  - `verify.rs` — LIR verifier.
  - `core_isa.rs` — the 73-op core operation schema and the historical
    legacy disposition table consumed by tests.
  - `dump.rs` — deterministic HIR/SSA/LIR diagnostic dumps.
- `levitas-bytecode` (`crates/bytecode/src/`):
  - `lib.rs` — `SharedConstant`, `IMPORT_SLOT_NONE`, and method id/flag
    exports.
  - `compile.rs` — `compile_program` / `compile_program_at` driver from AST
    to verified core protos.
  - `core/` — `CoreProto`/`SharedCoreProto`, descriptor side tables,
    line/exception tables, encoder, decoder, verifier, and core disassembler.
  - `disasm.rs` — `lv disasm` support: compiles through the core pipeline
    and delegates to `core/disasm.rs`.

Runtime modules inside `crates/executor/src/interpreter/vm/`:

- `ir` / `bytecode` — public re-export facades over the compiler crates.
- `runtime/core_runtime/` — `vm_core_step`, core compile driver, core
  frame/call/place/construct helpers, and runtime decoder.
- `runtime/` — shared frame pooling, scheduler, channels/waits, host bridge,
  module initialization, places/values helpers, and the core dispatch loop.

`ir/dump.rs` prints HIR, SSA, and LIR diagnostic views; `lv disasm --stage
hir|ssa|lir|bytecode` selects the diagnostic view (default bytecode). All
diagnostic dumps are non-contractual.

## Implementation status and validation

The IR/core-ISA implementation is complete: the legacy specialized compiler,
legacy opcode set, fusion/deferred-source metadata tables, legacy proto
format, and legacy runtime dispatch/fast-path are removed. Behavior coverage
lives in the executor's integration and allocation tests, which now exercise
the core pipeline directly.

Validation requirements:

- Every pass has verifier assertions and focused unit tests.
- Behavior tests compare observable results, diagnostics with lines, error
  kinds, allocation/drop behavior across language features, modules,
  isolates, channels, and async/cancellation paths.
- Async/suspension tests force live values across `await`, cancellation in
  try/finally, and nested finally/break/continue/return paths.
- Shared-handle tests verify scoped collector reachability is never extended by
  optimization and zero-cost behavior remains when no handles exist.
- Core codec/verifier tests cover round-trips, `WIDE`/jump relaxation, line
  tables, descriptor side tables, and shared-proto rebuilds.
- Benchmarks gate dispatch/throughput; no IR optimization may regress cold
  start or peak memory beyond noise.
