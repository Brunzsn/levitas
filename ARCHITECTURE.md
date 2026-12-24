# Levitas Architecture

This document records the implementation architecture behind the language
specification (`SPEC.md`). The spec defines language behavior and compatibility
contracts; this document defines crate boundaries and data flow so runtime and
tooling share one front end without adding startup cost to scripts.

The execution architecture below is the target layout for the VM IR/ISA
refactor. The 0.1.0 tree currently lowers the AST directly to a specialized
bytecode set; the HIR/SSA/core-ISA pipeline and the removal of the legacy
fused opcodes are the active architectural direction (§13.4, §14.4).

## Layers

```
                               source text (.lv)
                                      │
                                      ▼
              ┌──────────────────────────────────────────┐
              │ levitas-syntax                           │
              │  lexer: Token { kind, Span } + trivia    │
              │  parser: AST, ParseError { Span }        │
              │  runtime mode: lex() -> tokens -> AST    │
              │  tool mode:  lex_with_trivia()/parse_tool│
              │               (comments + whitespace)    │
              └───────┬────────────────┬─────────────┬───┘
                      │ AST/literals   │ tool AST +  │ tool AST
                      ▼                │ trivia     ▼
        ┌───────────────────────┐      │  ┌───────────────────────────┐
        │ levitas-core          │      │  │ levitas-fmt               │
        │ values · COW · ops    │      │  │ syntax-only formatter     │
        │ errors · channels     │      │  │ (parse_tool validation;   │
        │ host/native contract  │      │  │  no resolver/evaluation)  │
        └───────────┬───────────┘      │  └───────────────────────────┘
                    │ runtime values     │
                    │                    ▼
                    │          ┌───────────────────────────┐
                    │          │ levitas-analysis          │
                    │          │ bindings: function-wide   │
                    │          │ locals / pattern bindings │
                    │          │ analyze() facts +         │
                    │          │ definite undefined refs   │
                    │          └──────┬──────────────┬─────┘
                    │                 │ facts        │ facts
                    ▼                 ▼              ▼
        ┌─────────────────────────────────┐  ┌────────────────────────────┐
        │ levitas-executor                │  │ levitas-lint               │
        │  VM: HIR -> SSA CFG -> core ISA │  │ parse_tool + analysis facts│
        │   Proto (immutable, shared)     │  │ span-based diagnostics     │
        │   runtime: frames·scheduler     │  └────────────────────────────┘
        │   loader·host·isolates·transfer │
        │   collectors (scoped·channel)   │
        └──────┬─────────────┬────────────┘
               │             │
   std modules │             │ host contract + plugin ABI
               ▼             ▼
   ┌───────────────────┐  ┌──────────────────────────────────────────┐
   │ levitas-stdlib    │  │ levitas-plugin-loader (host loader)       │
   │ builtins·methods  │  │   ▲ levitas-abi (versioned C ABI)         │
   │ crates/levitas-   │  │   └ levitas-plugin (safe Rust SDK)        │
   │ std/* modules     │  │ dynamic plugin cdylibs loaded on import   │
   └───────────────────┘  └──────────────────────────────────────────┘
```

Embedding and tooling sit above the executor:

```
  levitas-cli (lv) ──┬─► levitas (public embedding facade)
                     ├─► levitas-repl
                     ├─► levitas-test
                     ├─► levitas-lint / levitas-fmt (feature-gated)
                     └─► disasm (bytecode dump, non-contractual)
```

## Bytecode VM pipeline

The VM separates optimization from execution: a structured, line- and
effect-aware HIR is normalized, converted to a block-parameter SSA CFG for
optimization, then lowered to a compact orthogonal register bytecode ISA.
Compiled program code (`Proto`) is immutable and shared across isolates;
runtime adaptation state, if added later, is per isolate.

1. **Frontend lowering and HIR** (`executor/src/interpreter/vm/ir/`,
   `compiler/`).
   - HIR is structured (`If`, `While`, `For`, `Match`,
     `Try`/`Catch`/`Finally`, `Await`, `Return`) and uses explicit value/temp
     identities rather than stack discipline.
   - Every HIR operation carries its source line, an effect classification
     (`Pure`, `CanError`, `Writes`, `Calls`, `Safepoint`, `Suspends`,
     `Allocates`), an ownership class (`Scalar`, `Owned`, `SharedHandle`), and
     explicit drop/clear regions derived from statement boundaries.
   - HIR normalization passes perform exact constant folding/evaluation
     (preserving error kinds, message meaning, and lines); desugar
     `for`-range and enumerate loops, compound assignments, destructuring and
     bind-locals assignments, match decision trees, and default-parameter
     prologues; inline small/known callees with guard nodes for mutable global
     callees; and resolve modules, imports, exports, and static callee/builtin
     descriptors.
   - `ModuleContext` supplies module-global slots, dense import slots, namespace
     imports, frozen module export slots, and REPL/mutable-global flags. The
     scope pass continues to build function-wide local slots, capture sources
     (`ParentLocal`/`ParentCapture`), and self-slot usage.
   - Compiled closures remain `Value::VmFunction` (`VmFunctionVal`), retaining
     the defining module and interpreter identity but no AST. Captures remain
     the compact `Captures` enum (`Empty`, `One(Option<Value>)`, or
     `Many(Rc<[Option<Value>]>)`); `None` is the uninitialized-capture marker.
2. **SSA CFG optimizer** (`executor/src/interpreter/vm/ir/ssa/`, `passes/`).
   - Functions are explicit SSA CFG blocks with **block parameters** (not phi
     nodes, not Sea-of-Nodes). Terminators are `Jump`, `Branch`, `Switch`,
     `Return`, `Throw`, `Await`, `Suspend`, and `Unreachable`.
   - Locals, globals, captures, and imports begin as environment/slot loads and
     stores. A conservative promotion pass lifts a binding to SSA values only
     when it is proven definite-assigned, non-escaping or value-preserving,
     drop-equivalent, and not mutated across a capture/alias boundary;
     everything else stays a slot operation. This preserves uninitialized-read
     errors, closure captures, REPL globals, and mutable module globals.
   - Exceptions stay structured in HIR. CFG construction adds explicit
     exceptional edges and landing blocks with the error as a block parameter
     only for potentially-throwing operations inside an active
     try/catch/finally region; outside try regions `CanError(line)` remains an
     effect so the CFG stays small. Finally lowering produces explicit
     normal/return/break/continue/error completion paths; no completion-dispatch
     opcode is exposed in SSA.
   - `Await` is a suspension terminator with a resume block whose block
     parameter is the result. Values live across a suspension are marked
     spill-required and assigned stable frame slots by lowering.
   - Ownership is a first-class optimization constraint: `Scalar` values may be
     copied, propagated, and CSE'd freely; `Owned` values are affine, with last
     use defining their drop point, and no pass may extend a lifetime across a
     drop/clear marker or effecting operation; `SharedHandle` values also
     respect safepoint markers. A verifier checks drop/liveness and clear/safepoint
     placement before and after passes.
   - Passes include DCE, constant propagation, scalar copy propagation,
     algebraic simplification, pure CSE/GVN, branch and CFG simplification,
     known-bool/truthiness elimination, index offset/strength reduction, static
     call/builtin/resolved-export specialization, loop simplifications, and
     clear/safepoint placement validation. Inlining operates on SSA functions
     and records inline cleanup ranges.
3. **LIR lowering and bytecode encoding**
   (`executor/src/interpreter/vm/ir/lower.rs`, `bytecode/`).
   - Block parameters/phis are eliminated to parallel copies (`MOVE_REG`).
     Lowering allocates frame slots for locals and temporaries, converts
     clear/drop regions to `CLEAR_TEMPS`, lowers exception regions to exception
     tables plus finally completion blocks and caught-binding descriptors,
     inserts `await` spills/resume points, records inline cleanup ranges, and
     applies jump relaxation and `WIDE` operand encoding.
   - The executable ISA is a fixed set of **73 core opcode bytes** (72
     semantic operations plus the `WIDE` encoding escape):
     loads/stores/frame, unary/binary/comparison/truthiness,
     control flow, calls/closures/async/returns, collections/attributes/format,
     construction/assignment/patterns, exceptions/non-local flow, and generic
     iteration. Binary/unary operations use register operands; constant
     operands are materialized by lowering or selected as an encoding form by
     the backend. `CALL` carries a callee descriptor (register, builtin,
     import, direct local/global) rather than a separate static-call opcode.
   - Legacy pattern-specific opcodes are removed: the constant-operand binary
     family, compare/branch chain and pair-branch fusions, `BINARY_SRC`,
     index/attribute path and computed-index specializations, range/enumerate
     loop specializations, list/map source variants, construct prepare/check,
     default/compound-global/return-const/bind-locals peepholes, inline cleanup
     and guard artifacts, caught-binding variants, absolute jump variants, and
     the dead duplicate pattern-test opcode. Those effects are produced by HIR
     or SSA passes, or later by an optional semantics-preserving backend
     peephole only when benchmarks justify it.
   - `Proto` carries constants, names, local/capture names and sources,
     parameter metadata, fixed-width 32-bit code words with a direct per-word
     line table, try count, exception handlers, child proto ids, and descriptor
     side tables for calls, methods, assigns/places, patterns, constructs,
     slices, formats, loops/finally, raises, variant heads, and inline cleanup
     ranges. Fusion/deferred-source metadata tables are gone.
   - `SharedProto` / `SharedConstant` remain the Send mirror used to share
     immutable program code across child isolates; each isolate rebuilds local
     `Rc`-based constants. Runtime adaptation/quickening state, if introduced,
     lives in per-isolate side arrays keyed by function/instruction and never
     mutates shared proto code.
   - Opcode/IR operation definitions have one schema source of truth for operand
     layout, effects, lines, decode/encode, disassembly, verification, and
     fast-path arms. A proto verifier checks operand bounds, line presence,
     temp/drop discipline, exception targets, and the core opcode allowlist.
4. **VM runtime**
   (`executor/src/interpreter/vm/runtime/mod.rs`, `exec.rs`,
   `fast_path.rs`, `frames.rs`, `calls.rs`, `places.rs`,
   `construct.rs`, `enum_plans.rs`, `values.rs`, `modules.rs`,
   `scheduler.rs`, `waits.rs`, `channels.rs`, `host_bridge.rs`).
   - Reusable, pool-bounded heap frames hold a register array (locals +
     temporaries), capture snapshot, loop state, bound parameters, try state,
     and completion state. A safe Rust dispatch loop executes core
     instructions; calls between VM functions run on the frame stack.
   - `fast_path.rs` accelerates only core numeric/index/simple-load operations
     and no longer carries per-fusion arms. An optional backend peephole may
     re-form hot core sequences without adding semantic IR operations.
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
5. **Runtime adaptation and future tiers (optional, not part of 0.1.0).**
   - If profiling shows a need, per-isolate quickening/inline caches are added
     on top of the immutable core bytecode; they never become new semantic
     opcodes or mutate shared protos.
   - Any future JIT (for example copy-and-patch or Cranelift-based) lowers the
     same SSA CFG/bytecode semantics through one definition; it is deferred
     until the IR and core ISA are stable.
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
     slots; namespace imports store dependency module ids. The bytecode VM is
     the sole execution engine.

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
```

```
 dynamic plugin import (single non-std identifier, no project source file)
   executor loader/plugins.rs
       └─► levitas-plugin-loader (platform dlopen, ABI validation, marshalling)
               ├─► levitas-abi (LvModuleDesc / LvHostApi, LV_ABI_VERSION)
               └─► plugin cdylib (authored with levitas-plugin safe SDK)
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
- `levitas-analysis` depends on `levitas-syntax` and owns shared semantic
  facts and binding collection (`collect_bindings`,
  `collect_function_locals`, `collect_block_bindings`, `analyze`). The
  executor's compiler/IR, runtime loader, and disassembler use its binding
  collection; lint uses its analysis facts.
- `levitas-fmt` depends on syntax + diagnostics only and must not depend on
  analysis, lint, or executor.
- `levitas-lint` depends on syntax + analysis + diagnostics + core
  (+ stdlib for builtin names). It uses tool-mode parsing so comment/trivia
  data is available for future directives, and builds diagnostics against
  source spans.
- `levitas-executor` depends on core, syntax, analysis, stdlib
  (feature-gated bundled modules), and `levitas-plugin-loader`; it never
  depends on tooling crates. The VM IR, bytecode encoding, and execution
  engine are internal to the executor. `levitas-repl`, `levitas-test`, and the
  public `levitas` embedding crate use syntax directly; tooling crates are only
  invoked by the CLI subcommands.
- `levitas-abi` has no dependencies. `levitas-plugin` depends on
  `levitas-abi`; `levitas-plugin-loader` depends on `levitas-abi` and
  `levitas-core`.
- `levitas-cli` feature-gates the optional `levitas-fmt`, `levitas-lint`,
  `levitas-repl`, and `levitas-test` crates and forwards bundled module
  features; runtime crates never depend on CLI/tooling.

## Current boundaries and next steps

The crate boundaries and core data types above are in place. Deliberately left
for incremental feature work inside these boundaries:

- lossless CST/Doc-IR formatter over the existing trivia/token spans;
- parser error recovery and multiple syntax diagnostics;
- AST node spans and the full slot/capture/def-use model shared in
  `levitas-analysis` (the VM currently performs its own slot/capture graph
  in the executor compiler);
- VM IR/ISA refactor: replace the direct AST-to-specialized-bytecode compiler
  (`vm/compiler/`) with the `vm/ir/` HIR, block-parameter SSA CFG, and 73-op
  core-ISA pipeline above; delete the 48 fused/specialized opcodes and fusion
  metadata tables; migrate opcode-sequence tests to IR/behavior assertions; and
  validate with `lang-bench` and allocation/leak regressions;
- the lint rule registry, configuration, suppression directives, and fixes
  (the `Diagnostic` label/fix fields exist and are reserved for them).