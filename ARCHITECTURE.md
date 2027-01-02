# Levitas Architecture

This document records the implementation architecture behind the language
specification (`SPEC.md`). The spec defines language behavior and compatibility
contracts; this document defines crate boundaries and data flow so runtime and
tooling share one front end without adding startup cost to scripts.

Levitas has a single checked compiler and execution path:

```text
source text (.lv)
  -> lex/parse (AST with type annotations)
  -> module graph + declaration/interface collection
  -> static type check/inference + constraint solving (compile gate)
  -> HIR -> HIR normalization
  -> block-parameter SSA CFG -> SSA optimization
  -> LIR -> 73-op immutable core bytecode (CoreProto)
  -> erased-type core VM runtime (split int/float values)
```

The compile gate is mandatory: `lv check`, `lv build`, `lv run`, `lv test`,
and REPL inputs all typecheck the reachable module graph before any module body
executes (SPEC §4.13, §9.5, §12). Types are erased before HIR/bytecode; the
runtime keeps exact `int` and `float` representations and only the dynamic
checks that remain observable (overflow, bounds, missing keys, NaN, `any`
narrowing, host boundaries). See "Static type-checking front end" below.

## Layers

```text
                               source text (.lv)
                                      │
                                      ▼
              ┌──────────────────────────────────────────┐
              │ levitas-syntax                           │
              │  lexer: Token { kind, Span } + trivia    │
              │  parser: AST with type annotations,      │
              │          generics, typed patterns,       │
              │          ParseError { Span }             │
              │  runtime mode: lex() -> tokens -> AST    │
              │  tool mode:  lex_with_trivia()/parse_tool│
              └───────┬────────────────┬─────────────┬───┘
                      │ AST + imports  │ tool AST +  │ tool AST
                      ▼                │ trivia     ▼
        ┌───────────────────────┐      │  ┌───────────────────────────┐
        │ levitas-types         │      │  │ levitas-fmt               │
        │ (compile gate)        │      │  │ syntax-only formatter     │
        │  module graph +       │      │  │ (parse_tool validation;   │
        │   nominal interfaces  │      │  │  formats type syntax;     │
        │  signatures/contracts │      │  │  no typecheck/evaluation) │
        │  generics/constraints │      │  └───────────────────────────┘
        │  bidirectional infer  │      │
        │  exhaustiveness/      │      │
        │   definite assignment │      │
        │  any narrowing        │      │
        └───────┬───────────────┘      │
                │ checked AST +        │
                │ module interfaces    │
                ▼                      ▼
        ┌───────────────────────┐  ┌────────────────────────────┐
        │ levitas-core          │  │ levitas-analysis           │
        │ values · COW · ops    │  │ bindings / pattern facts   │
        │ int/float · errors    │  │ shared with IR + runtime   │
        │ channels/transfers    │  └────────────────────────────┘
        │ host/native contract  │
        └───────────┬───────────┘
                    │ runtime values
                    │
                    │
                    │                ┌────────────────────────────┐
                    │                │ levitas-lint               │
                    │                │ parse_tool + syntax/style  │
                    │                │ diagnostics (not typecheck)│
                    │                └────────────────────────────┘
                    ▼
        ┌─────────────────────────────────┐
        │ levitas-ir -> levitas-lir ->    │
        │ levitas-bytecode                │
        │  HIR -> SSA -> LIR -> CoreProto │
        │  (types erased before HIR)      │
        └───────────────┬─────────────────┘
                        │ immutable 73-op CoreProto
                        ▼
        ┌─────────────────────────────────┐
        │ levitas-executor                │
        │  VM runtime: frames·scheduler   │
        │   loader·host·isolates·transfer │
        │   collectors (scoped·channel)   │
        └──────┬─────────────┬────────────┘
               │             │
   std modules │             │ host contract + plugin ABI
               ▼             ▼
   ┌───────────────────┐  ┌──────────────────────────────────────────┐
   │ levitas-stdlib    │  │ levitas-plugin-loader (host loader)       │
   │ builtins·methods  │  │   ▲ levitas-abi (versioned C ABI)         │
   │ crates/levitas-   │  │   └ levitas::plugin (safe SDK, feature)   │
   │ std/* modules     │  │ dynamic plugin cdylibs loaded on import   │
   └───────────────────┘  └──────────────────────────────────────────┘
```

Embedding and tooling sit above the executor:

```
  levitas-cli (lv) ──┬─► levitas (public embedding facade; check/compile/run APIs)
                     ├─► levitas-types (check/build/run compile gate)
                     ├─► levitas-repl (typed persistent environment)
                     ├─► levitas-test (typechecked test files)
                     ├─► levitas-lint / levitas-fmt (feature-gated)
                     └─► lv disasm (HIR/SSA/LIR/core-bytecode dump, non-contractual)
```

## Static type-checking front end (0.2.0)

The new `levitas-types` crate owns the mandatory compile gate between syntax
and IR lowering. It has no bytecode/executor dependency and shares syntax
spans and `levitas-diagnostics` formatting. Its phases mirror SPEC §4.13 and
§9.5:

1. **Module graph and declaration collection.** Resolve imports, plugins, and
   native modules; parse each canonical source once; detect cycles; collect
   record/enum declarations (nominal declaration IDs + generic parameters),
   exported function/top-level variable contracts, and imported binding names.
2. **Interface construction.** Resolve type annotations and generic constraints
   (`Eq`, `Ord`, `Key`) into typed module interfaces in dependency-first
   order. Exported functions/records/enums/top-level variables carry explicit
   contracts; private helpers may infer. Bundled/standard-library declarations
   come from the compiler's signature catalog; typed native module and plugin
   declarations supply checked metadata through their descriptors, and untyped
   plugin/host exports resolve to the boundary type `any`.
3. **Body checking and inference.** Bidirectional checking with local type
   variables and unification: local annotations/inference, lambda parameter
   inference from expected types, generic call/construction instantiation and
   constraint solving, definite assignment, function-wide local type
   unification, read-only mutation checks, method/field/builtin resolution,
   exhaustive `match`, and flow narrowing for `T?`, `is`, and typed match
   patterns. `any` is checked as boundary-only: operations require an explicit
   narrowing test.
4. **Checked output.** Produce checked module interfaces plus a checked AST
   (type annotations erased or retained as non-semantic debug metadata) for
   HIR lowering. Any compile error rejects the program before execution.

The type checker is a front-end pass, not an IR requirement: HIR/SSA/LIR keep
their existing untyped, line/effect/ownership-aware shapes. Split `int`/`float`
semantics are a runtime value/operator change in `levitas-core`, stdlib, and
bytecode fast paths, not a new runtime type system: types are erased and
runtime checks remaining after static checking (overflow, bounds, missing keys,
NaN, byte ranges, `any` narrowing) stay observable and catchable.

Command integration:

- `lv check` runs phases 1–4 only (no IR generation or execution).
- `lv build` runs phases 1–4 plus the full HIR/SSA/LIR/CoreProto pipeline and
  verifiers; it currently writes no on-disk artifact (SPEC §12.1, §15.4).
- `lv run`/`lv test`/REPL run the compile gate before executing any module
  body; `lv fmt` remains syntax-only and formats type syntax; `lv lint` keeps
  style/quality rules and does not own type errors.

## Bytecode VM pipeline

The VM separates optimization from execution: a structured, line- and
effect-aware HIR is normalized, converted to a block-parameter SSA CFG for
optimization, then lowered to a compact orthogonal register bytecode ISA.
Compiled program code (`CoreProto`) is immutable and shared across isolates;
runtime adaptation state, if added later, is per isolate.

1. **AST lowering and HIR** (`crates/ir/src/context.rs`,
   `crates/ir/src/hir/`). The input is the checked AST produced by the compile
   gate; static types are erased before lowering and never appear in HIR/SSA/LIR
   as static types. Source-derived runtime type-test descriptors (including an
   explicit function result annotation used by dynamic `task<T>` checks) are
   carried only as runtime check metadata.
   - `ModuleContext` supplies module-global slots, dense import slots,
     namespace imports, frozen module export slots, and REPL/mutable-global
     flags. AST lowering (`ir/hir/from_ast.rs`) resolves function-wide locals,
     capture sources (`ParentLocal`/`ParentCapture`), and self-slot usage
     using `ModuleContext` and the shared binding facts from
     `levitas-analysis`.
   - HIR is structured (`If`, `While`, `For`, `Match`,
     `Try`/`Catch`/`Finally`, `Await`, `Return`) and uses explicit
     value/temp identities rather than stack discipline.
   - Every HIR operation carries its source line, an effect classification
     (`Pure`, `CanError`, `ReadsEnv`, `WritesEnv`, `Calls`, `Allocates`,
     `Safepoint`, `Suspends`), an ownership class (`Scalar`, `Owned`,
     `Unknown`, `SharedHandle`), and source-derived cleanup/clear markers.
   - HIR normalization (`ir/passes/`) runs exact constant folding/evaluation
     (preserving error kinds, message meaning, and lines), then desugars
     compound assignments, bindings/destructuring, default-parameter
     prologues, `Match` decision flow, `ForRange`, and `ForEnumerate` into
     primitive HIR operations and explicit runtime-validation operations.
   - Compiled closures remain `Value::VmFunction` (`VmFunctionVal`), retaining
     the defining module and interpreter identity but no AST. Captures remain
     the compact `Captures` enum (`Empty`, `One(Option<Value>)`, or
     `Many(Rc<[Option<Value>]>)`); `None` is the uninitialized-capture marker.
2. **SSA CFG construction and optimization**
   (`crates/ir/src/ssa/`, `crates/ir/src/ssa/opt/`).
   - Functions are explicit SSA CFG blocks with **block parameters** (not phi
     nodes, not Sea-of-Nodes). Terminators include `Jump`, `Branch`,
     `Switch`, `Return`, `Throw`, `Await`, and `Unreachable`.
   - `ir/ssa/build.rs` lowers normalized HIR to the CFG: joins use block
     parameters, operations inside try regions get explicit exceptional edges
     and landing blocks, `finally` is expanded into explicit
     normal/return/break/continue/error completion paths, `Await` has a resume
     block whose block parameter is the result, primitive `For` loops use a
     cleared loop-state slot, and linear ownership repair inserts explicit
     `Clone`/`Drop` where required.
   - Locals, globals, captures, and imports remain explicit environment/slot
     operations in HIR/SSA (no hidden mutable-local promotion is required for
     correctness); uninitialized reads, closure captures, REPL globals, and
     mutable module globals keep their exact semantics.
   - The SSA verifier checks definitions/dominance, block-parameter arities,
     effect/ownership/drop and cleanup discipline, loop safepoint placement,
     and table ranges.
   - The verifier-gated optimizer (`ir/ssa/opt/`) runs to a bounded fixed
     point: `simplify` (scalar constant propagation/folding with exact
     number/error/line semantics, scalar copy propagation, truthiness/branch
     simplification, dead pure scalar elimination, unreachable pruning),
     `cse` (intra-block CSE for pure scalar operations, with effecting and
     erroring operations as ordering barriers), and `cfg` (unreachable block
     cleanup and single-edge scalar block-parameter forwarding). Every changed
     pass is re-verified.
3. **LIR lowering and bytecode encoding**
   (`crates/lir/src/`, `crates/bytecode/src/core/`).
   - `ir/lir/lower.rs` consumes a verified `CFunction`: block parameters are
     eliminated with parallel copies at predecessor edges (`MOVE_REG`),
     frame slots are allocated for locals and temporaries, cleanup/drop
     regions become `CLEAR_TEMPS`/cleanup metadata, exception regions lower
     to exception tables and try-state records, `Await` records spill/resume
     metadata, and symbolic labels become word offsets. After peepholes,
     unreferenced temporary slots are compacted densely above the lexical
     locals (remapping descriptors, loop blocks, and watermarks) so frame
     windows and return cleanup stay proportional to live registers.
   - `encode_lir` encodes fixed-width 32-bit core words with compact operands,
     `WIDE` escape prefixes for widened operands or relaxed jump targets, a
     direct per-word line table, and descriptor side tables on `CoreProto`.
     `bytecode/core/verify.rs` checks operand bounds, canonical `WIDE`
     layout, jump targets, line presence, exception/inline range validity,
     and the core opcode allowlist.
   - The executable ISA is a fixed set of **73 core opcode bytes** (72 semantic
     operations plus the `WIDE` encoding escape): loads/stores/frame,
     unary/binary/comparison/truthiness, control flow, calls/closures/async/
     returns, collections/attributes/format, construction/assignment/patterns,
     exceptions/non-local flow, and generic iteration. Binary operations use
     Lua-style RK operands: each B/C operand slot encodes either a compact
     register or a constant-pool index (high-bit flag in compact bytes or the
     raw `WIDE` word), so `x + 1` needs no separate `LOAD_CONST`. LIR lowering
     also peepholes single-use local loads/stores, dead none-result clears, and
     constant local initializers without changing the 73-op allowlist. `CALL`
     carries a callee descriptor rather than a separate static-call opcode.
   - `CoreProto` carries constants, names, local/capture names and sources,
     parameter metadata, entry/code/lines, descriptors for calls, methods,
     assigns/places, patterns, constructs, slices, formats, loops/finally,
     raises, variant heads, binding targets, and inline cleanup ranges,
     exception handlers, try states, await metadata, and inline cleanup ranges.
     Historical legacy opcode dispositions live in `IR.md`.
   - `SharedCoreProto` / `SharedConstant` are the plain-data `Send` mirror
     used to share immutable core program code across child isolates; each
     isolate rebuilds local `Rc`-based constants on its own thread. Runtime
     adaptation/quickening state, if introduced, lives in per-isolate side
     arrays keyed by function/instruction and never mutates shared proto code.
   - `bytecode/core_isa.rs` is the core operation schema source of truth for
     operands, effects, ownership, encoding/decoding, verification, and
     disassembly; `bytecode/core/disasm.rs` renders the non-contractual core
     bytecode dump, while `ir/dump.rs` renders HIR/SSA/LIR views; `lv disasm
     --stage hir|ssa|lir|bytecode` selects the diagnostic stage (default
     bytecode).
4. **Core runtime**
   (`executor/src/interpreter/vm/runtime/core_runtime/mod.rs`, `exec.rs`,
   `decode.rs`, `frames.rs`, `calls.rs`, `places.rs`, `construct.rs`,
   `compile.rs`; shared runtime helpers in `runtime/`).
   - `runtime/core_runtime/compile.rs` is the compilation driver: in the 0.2.0
     architecture the shared front end has already run the compile gate
     (`levitas-types`) over the reachable module graph; the driver builds
     `ModuleContext` from the module environment, invokes
     `ir::compile::compile_program_at`, appends the verified `CoreProto`s, and
     runs them through module-init/REPL/script entry points. The executor never
     executes unchecked source.
   - Reusable, pool-bounded heap frames (boxed in both the active stack and
     the pool, so push/pop moves only a handle) hold a register array (locals +
     temporaries), capture snapshot, loop state, bound parameters, try state,
     and completion state. The dispatch loop runs a tight non-`WIDE` fast path
     over the active frame registers for loads/stores/moves, numeric/unary and
     RK binary ops, truthiness, jumps, generic iteration, simple index reads,
     and common place methods; compare+branch and loop-back-edge+`FOR_NEXT`
     pairs are fused inside the fast step without adding opcodes. Unsupported,
     erroring, or `WIDE` cases fall back to `vm_core_step` for exact
     diagnostics; calls between VM functions run on the frame stack with a
     fast synchronous-frame builder and direct compact `CALL`/`RETURN` dispatch.
   - Exception tables map instruction ranges to handlers; finally completion
     records live in frame-side try state and run on every exit path,
     including cancellation. Statement boundaries clear dead temporaries and
     run the lazy scoped shared-handle collector check. Drops remain
     deterministic and ordered: optimization and lowering may not delay or
     reorder releases, extend lifetimes, or keep shared handles reachable past
     their original cleanup point.
   - Async functions compile to resumable frames. Suspended tasks retain frame
     state; each isolate runs a cooperative FIFO task scheduler with channel
     wait registration and a host async-operation bridge that polls `HostOp`s
     on the owning isolate thread.
   - Native/host callbacks may re-enter the VM synchronously. VM frame
     registers, suspended task state, closure captures, module globals, and
     imports are roots for the scoped collector; completed child state is
     pruned when unreachable.
   - `VmFunctionVal::proto_id` indexes the interpreter's `vm_core_protos`
     table; core protos are mirrored through `SharedCoreProto` snapshots for
     isolate program sharing and transfer, where `PreparedModuleTransfer`
     records/checks the shared core program length.
5. **Runtime adaptation and future tiers (optional, not part of 0.2.0).**
   - If profiling shows a need, per-isolate quickening/inline caches can be
     added on top of the immutable core bytecode; they never become new
     semantic opcodes or mutate shared protos.
   - Any future JIT (for example copy-and-patch or Cranelift-based) lowers the
     same SSA CFG/bytecode semantics through one definition; it is deferred
     until benchmarks justify it.
6. **Shared runtime services** (`executor/src/interpreter.rs` and
   `interpreter/` submodules).
   - `loader/`: project-root/manifest discovery, source/module path
     resolution, import validation, loading/caching, dynamic plugin resolution,
     and registry bookkeeping.
   - `host/`: `EngineHostContext`, host callback registry, dispatch, and
     host-value operations.
   - `collector/`: isolate-local scoped shared-handle collector
     (cell/task/channel registry, nursery/promotion state, sweep pacing) and
     channel-graph integration.
   - `isolates/` and `transfer/`: lazy child isolate spawning/events and
     isolate-neutral transfer snapshots (walk, resolver, materialization).
   - `access.rs` / `invoke.rs`: attribute/place access and callable
     invocation shared by the VM and host callbacks.
   - Module globals live in module-owned slots distinct from local slots;
     imports use dense read-only slots; frozen module exports use dense export
     slots; namespace imports store dependency module ids. The core bytecode VM
     is the sole execution engine.

### Isolates, channels, and plugins

```
 isolate thread A (calling thread = root task)
   VM runtime ── scoped collector (cell/task/channel shared handles)
       │
       ├── transfer snapshot (walk → resolve → materialize)
       │        │
       │        ├─► std.isolate.spawn ─► child isolate thread (own heap/VM)
       │        └─► channel queue / waiting sender
       │
       └── host bridge ── HostOp poll on owning thread
                               │
                               ▼
                       HostContext callbacks / host values

 shared channels form levitas-core ChannelGraph
   ├── thread-safe send/receive/close and atomic multi-wait registration
   └── channel-graph collector reclaims unreachable cross-isolate cycles

 child isolate compiled program = SharedCoreProto snapshot rebuilt locally
```

```
 dynamic plugin import (single non-std identifier, no project source file)
   executor loader/plugins.rs
       └─► levitas-plugin-loader (platform dlopen, ABI validation, marshalling)
               ├─► levitas-abi (LvModuleDesc / LvHostApi, LV_ABI_VERSION)
               └─► plugin cdylib (authored with levitas::plugin safe SDK)
```

## Dependency rules

- `levitas-diagnostics` has no dependencies; everything tool-facing uses its
  byte `Span` and `SourceMap` line/column mapping.
- `levitas-syntax` depends on `levitas-diagnostics` for spans and on
  `levitas-core` for the shared `Number` and operator types. It is the single
  lexer/parser authority. Runtime consumers call `lex` / `parse` /
  `parse_source` and pay no trivia-retention cost; tools call
  `parse_tool` / `lex_with_trivia` to get the same tokens plus comments and
  whitespace with spans.
- `levitas-core` has no dependencies and owns runtime values, the numeric
  representation, copy-on-write behavior, operators, errors, channels/transfer
  snapshots, and the host/native-module contract.
- `levitas-types` depends on `levitas-syntax`, `levitas-diagnostics`, and
  `levitas-core` (shared operator/numeric/error vocabulary) and owns the
  mandatory compile gate: module-interface collection, type representation,
  bidirectional inference/constraint solving, exhaustiveness, definite
  assignment, `any` narrowing, and the builtin/method/stdlib/host signature
  catalog. It is the single authority for static typing; tooling and execution
  consume its checked output/interfaces rather than reimplementing rules.
- `levitas-analysis` depends on `levitas-syntax` and owns shared naming/binding
  facts and binding collection (`collect_bindings`,
  `collect_function_locals`, `collect_block_bindings`, `analyze`). The IR,
  LIR, and bytecode compiler pipeline (`levitas-ir`, `levitas-lir`,
  `levitas-bytecode`), the executor's runtime loader and disassembler
  (`levitas-executor`), and the benchmark harness consume its binding
  collection.
- `levitas-ir` and downstream compiler/runtime crates depend on
  `levitas-types` where they expose compile/run entry points so the compile
  gate cannot be bypassed; `levitas-ir` itself still consumes only the checked
  AST and performs no type inference.
- `levitas-fmt` depends on syntax + diagnostics only and must not depend on
  analysis, lint, or executor.
- `levitas-lint` depends on syntax + diagnostics + core (+ stdlib for
  builtin names). It does not depend on `levitas-analysis` or
  `levitas-types`: it uses tool-mode parsing so comment/trivia data is
  available for future directives, builds diagnostics against source spans,
  and owns syntax/style findings only (not type errors).
- `levitas-ir` depends on core, syntax, analysis, and stdlib (for static
  builtin facts). It owns the shared IR model, HIR lowering/normalization, and
  the block-parameter SSA CFG builder, verifier, and optimization passes.
- `levitas-lir` depends on core and `levitas-ir`. It owns the lowered LIR
  model, SSA-to-LIR lowering, LIR verifier, deterministic HIR/SSA/LIR dumps,
  and the 73-op core-ISA schema.
- `levitas-bytecode` depends on core, syntax, analysis, `levitas-ir`, and
  `levitas-lir`. It owns `CoreProto`/`SharedCoreProto`, the bytecode
  encoder/decoder/verifier/disassembler, the AST-to-`CoreProto` compile
  driver, and the staged `lv disasm` helper.
- `levitas-executor` depends on core, syntax, analysis, stdlib
  (feature-gated bundled modules), `levitas-ir`, `levitas-lir`,
  `levitas-bytecode`, and `levitas-plugin-loader`; it never depends on
  tooling crates. It owns the core runtime, frame pool, scheduler, loader,
  host bridge, collectors, isolates, and transfer snapshots. The
  `vm::ir`/`vm::bytecode` re-export facades preserve the non-contractual
  compile/disassembly surface used by benchmarks, tests, and the CLI.
  `levitas-repl`, `levitas-test`, and the public `levitas` embedding crate
  depend on `levitas-types` for the compile gate (the repl/test crates gate
  each input/test file; the embedding facade gates all public execution entry
  points); tooling crates are only invoked by the CLI subcommands.
- `levitas-abi` has no dependencies. The `levitas` facade optionally
  depends on `levitas-abi` for its `plugin` feature (the `levitas::plugin`
  authoring SDK); `levitas-plugin-loader` depends on `levitas-abi` and
  `levitas-core`; `levitas-plugin` (plugin manifests, dependency resolution,
  store, registry, and packaging) depends on `levitas-plugin-loader`.
- `levitas-cli` feature-gates the optional `levitas-fmt`, `levitas-lint`,
  `levitas-repl`, and `levitas-test` crates and forwards bundled module
  features; runtime crates never depend on CLI/tooling.

## Current boundaries and next steps

The crate boundaries, the layered IR/core-ISA pipeline, and the core runtime
are in place as the only compiler/execution path. Deliberately left for
incremental feature work inside these boundaries:

- remaining 0.2.0 library/tooling gaps: `std.test`, `std.random`, and
  `std.regex` modules, the full canonical formatter layout/comment rules, and
  lint rule configuration/registry completion (SPEC §14.4);
- lossless CST/Doc-IR formatter over the existing trivia/token spans and type
  annotation syntax;
- parser error recovery and multiple syntax diagnostics;
- AST node spans and the full slot/capture/def-use model shared in
  `levitas-analysis` (the IR pipeline still performs its own function-wide
  local/capture resolution and slot assignment in `ir/hir/from_ast.rs`);
- optional optimization/tiering on top of the core pipeline if benchmarks
  justify it: SSA inlining/static specialization, loop/index strengths, backend
  peepholes, per-isolate quickening/inline caches, or a future JIT over the
  same core semantics — always preserving observable behavior, lines, drops,
  and shared-proto immutability;
- the lint rule registry, configuration, suppression directives, and fixes
  (the `Diagnostic` label/fix fields exist and are reserved for them).
