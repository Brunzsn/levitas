# Levitas Architecture

This document records the implementation architecture behind the language
specification (`SPEC.md`). The spec defines language behavior and compatibility
contracts; this document defines crate boundaries and data flow so runtime and
tooling share one front end without adding startup cost to scripts.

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
        ┌────────────────────────────────┐  ┌────────────────────────────┐
        │ levitas-executor               │  │ levitas-lint               │
        │  bytecode VM                   │  │ parse_tool + analysis facts│
        │   compiler (scope·inline·fuse) │  │ span-based diagnostics     │
        │   bytecode · protos            │  └────────────────────────────┘
        │   runtime: frames·scheduler    │
        │   loader·host·isolates·transfer│
        │   collectors (scoped·channel)  │
        └──────┬─────────────┬───────────┘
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

1. **Scope/capture and inline analysis**
   (`executor/src/interpreter/vm/compiler/mod.rs`, `scope.rs`,
   `inline.rs`, `fuse.rs`, `lower/`).
   - The scope pass builds function-wide local slots, free-variable capture
     sources (`ParentLocal` or `ParentCapture`), self-slot usage, and
     `ScopeDecls` side tables (function declarations and scope bodies) so
     inline analysis does not require a second full AST walk.
   - `ModuleContext` supplies module-global slots, dense import slots,
     namespace imports, frozen module export slots, and REPL/mutable-global
     flags.
   - Inline analysis finds tiny single-assignment, non-recursive user functions
     and emits runtime guards for mutable global callees; the fusion pass
     combines instruction patterns before lowering.
   - `compiler/lower/` is a linear AST lowering pass emitting fixed-width
     bytecode words with stack-disciplined expression temporaries and
     function-wide local slots.
   - Compiled closures are `Value::VmFunction` (`VmFunctionVal`), retaining
     the defining module and interpreter identity but no AST. Captures are the
     compact `Captures` enum (`Empty`, `One(Option<Value>)`, or
     `Many(Rc<[Option<Value>]>)`); `None` is the uninitialized-capture
     marker.
2. **Bytecode objects and encoding**
   (`executor/src/interpreter/vm/bytecode/mod.rs`, `meta.rs`, `proto.rs`).
   Emits fixed-width 32-bit words with an 8-bit opcode, compact register and
   constant fields, and a `WIDE` escape prefix (plus extra words) for larger
   operands; relative jump forms use 24-bit/16-bit offsets and larger branches
   use absolute-target instruction pairs.
   - Each `Proto` carries constants, names, local/capture names, capture
     sources, parameter metadata (self slot, required bound, default-presence),
     code words, a **direct** per-word instruction-to-line table
     (`lines: Vec<u32>`; there is no compressed line map), try count,
     exception handlers, child proto ids, and side tables for calls, methods,
     assigns/places, patterns, constructs, slices, formats, for/finally
     metadata, comparison/branch chains, value branches, index paths, compound
     globals, destructuring bind locals, list/map sources, attribute
     paths/exports, computed indices, binary sources, raises, variant heads,
     and inline ranges/guards.
   - `SharedProto` / `SharedConstant` form the Send mirror used to share
     immutable program code across child isolates; each isolate rebuilds local
     `Rc`-based constants.
3. **VM runtime**
   (`executor/src/interpreter/vm/runtime/mod.rs`, `exec.rs`,
   `fast_path.rs`, `frames.rs`, `calls.rs`, `places.rs`,
   `construct.rs`, `enum_plans.rs`, `values.rs`, `modules.rs`,
   `scheduler.rs`, `waits.rs`, `channels.rs`, `host_bridge.rs`).
   - Reusable, pool-bounded heap frames hold a register array (locals +
     stack-disciplined temporaries), capture snapshot, loop state, bound
     parameters, try state, and completion state. A safe Rust dispatch loop
     executes instructions; calls between VM functions run on the frame stack.
   - Exception tables map instruction ranges to handlers; finally completion
     records live in frame-side try state and run on every exit path,
     including cancellation. Statement boundaries clear dead temporaries and
     run the lazy scoped shared-handle collector check.
   - Async functions compile to resumable frames. Suspended tasks retain frame
     state; each isolate runs a cooperative FIFO task scheduler with channel
     wait registration and a host async-operation bridge that polls
     `HostOp`s on the owning isolate thread.
   - Native/host callbacks may re-enter the VM synchronously. VM frame
     registers, suspended task state, closure captures, module globals, and
     imports are roots for the scoped collector; completed child state is
     pruned when unreachable.
4. **Shared runtime services** (`executor/src/interpreter.rs` and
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
  executor's compiler, runtime loader, and disassembler use its binding
  collection; lint uses its analysis facts.
- `levitas-fmt` depends on syntax + diagnostics only and must not depend on
  analysis, lint, or executor.
- `levitas-lint` depends on syntax + analysis + diagnostics + core
  (+ stdlib for builtin names). It uses tool-mode parsing so comment/trivia
  data is available for future directives, and builds diagnostics against
  source spans.
- `levitas-executor` depends on core, syntax, analysis, stdlib
  (feature-gated bundled modules), and `levitas-plugin-loader`; it never
  depends on tooling crates. `levitas-repl`, `levitas-test`, and the public
  `levitas` embedding crate use syntax directly; tooling crates are only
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
- the lint rule registry, configuration, suppression directives, and fixes
  (the `Diagnostic` label/fix fields exist and are reserved for them).
