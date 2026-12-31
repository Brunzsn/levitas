# levitas-bench

Internal criterion-driven microbenchmark suite for the Levitas language
runtime. It complements the cross-language `lang-bench` harness with
fine-grained measurements of front-end, core value/operator, bytecode VM, and
standard-library behavior so performance work can target specific hot paths.

_0.2.0 static-typing migration note:_ the fixture scripts and generated
benchmark sources are being migrated to the statically typed language, split
`int`/`float` semantics, and compile-gated pipeline described in `SPEC.md`
(§4.13, §14.4). Current benchmark numbers reflect the 0.1.0 dynamic baseline.

## Checking fixtures with the 0.2.0 static checker

All checked-in `.lv` scripts under `fixtures/` and `lang-bench/` are valid
statically typed Levitas. The bench-only `bench.host` native signature
(typed `add`, `apply`, `fail`, `counter`, `seq` exports plus the nominal
`counter` host type with `get()`/`add(int)`/`inc()` and property `value`)
lives in `crates/bench/src/host.rs` and is registered through
`CheckOptions::native_module` by the benchmark-side `check_fixtures` harness.
It is deliberately not part of the compiler catalog, so ordinary `lv` runs do
not accept `bench.host` imports.

The dynamic `lvtestplugin` fixture is staged in the documented checker root
`target/lv-check-root/src/` before checking `lang_plugin` scripts:

```powershell
cargo build -p levitas-bench --bin check_fixtures
cargo build -p levitas-plugin-fixture
python crates/bench/scripts/check_fixtures.py
```

`check_fixtures.py` copies the built plugin library from `target/debug/`
into `target/lv-check-root/src/`, then runs `target/debug/check_fixtures`
with `--plugin-root target/lv-check-root`. The harness checks every fixture
script with `--root target/lv-check-root` for `lang_plugin`, the fixture
project root for project/module/isolate fixtures, and the repository root for
standalone scripts, registering the bench host native signature on every
`CheckOptions`. The equivalent manual command is:

```powershell
target\debug\check_fixtures.exe --plugin-root target\lv-check-root
```

```
cargo bench -p levitas-bench                  # full suite
cargo bench -p levitas-bench -- lang_lists    # filter by group/name
cargo bench -p levitas-bench -- --list        # list all benchmarks
cargo bench -p levitas-bench -- --test        # quick correctness pass
```

Suite layout:

- `frontend_*`: lexer (`lex/*`, `lex_with_trivia/*`), parser
  (`parse_tokens/*`, `parse_source/*`, `parse_tool/*`), static analysis, and
  bytecode compilation over generated small/medium/large sources, including
  async functions, async arrows, and top-level `await`.
- `core_*`: direct `levitas-core` value clone/equality/repr, operator,
  comparison, indexing/slicing, linear-map lookup/insert, transfer snapshot
  build/materialize, number formatting, JSON, and direct builtin/method
  dispatch costs.
- `lang_*`: end-to-end Levitas scripts covering literals, arithmetic,
  bitwise, comparisons, logic, variables/scoping, control flow, calls,
  closures, lists, maps, strings, bytes, records, enums, pattern matching,
  exceptions, builtins, `std.math`, `std.json`, `std.cell`, `std.task`
  and async/await, `std.channel`, `std.isolate`, `std.time`, `std.fs`,
  `std.env`, `std.process`, modules, and host interop. Each script loops
  internally so parsing/compilation and interpreter setup stay small relative to the
  measured op. Script bodies live in `fixtures/scripts/<group>/<name>.lv` and
  are embedded with `include_str!` by the case list in `src/cases/`; module
  and isolate module-transfer cases use the fixture project under
  `fixtures/project/`, and filesystem cases read fixtures under `fixtures/fs/`.
- `lang_plugin`: dynamic native plugin interop (SPEC 10.8), mirroring the
  `lang_host` cases through the built `crates/plugin-fixture` cdylib
  (`import lvtestplugin`): namespace/import/local export calls, host-value
  method/property, iterator, callback, error, and list-transfer crossings.
  The fixture library is checked with an incremental
  `cargo build -p levitas-plugin-fixture` on first use per process for the
  active bench profile; run with `cargo bench -p levitas-bench -- lang_plugin`.
- `startup`: interpreter construction, bundled-module descriptor creation,
  and empty-source run paths.
- `allocations`: counting-allocator report over direct core operations and
  deterministic language scripts (allocations, bytes, reallocations,
  deallocations per iteration), written to `target/criterion/allocations.md`
  and `allocations.json` (or `$CRITERION_HOME`). The same global allocator
  tracks live bytes, adding two per-region columns: `peak_bytes` (high-water
  mark of live bytes above the measurement baseline) and `retained_bytes`
  (net live-byte change across the measured region — nonzero signals
  state/leak retained past the measured work). Async/channel suspension
  scripts whose exact allocation counts vary with cycle-collector traversal
  order and the environment-sized `std.env.vars()` snapshot case are
  timing-only in `language` and excluded here.
- `steps`: deterministic VM work counters over the `lang_*` script cases
  (`cargo bench -p levitas-bench --bench steps --features vm-counters`).
  Counts logical instructions executed, VM/method calls, awaits, and a full
  per-opcode histogram; scripts are run twice in fresh interpreters and any
  case whose counts differ is skipped. Written to
  `target/criterion/steps.md` and `steps.json` (or `$CRITERION_HOME`). The
  `vm-counters` feature is off by default so timing benchmarks never include
  the per-instruction instrumentation.

Criterion is configured with a short warm-up/measurement window for the large
suite; override it on the command line (for example `--warm-up-time 3
--measurement-time 10 --sample-size 50`) when tracking a specific
optimization.

The GitHub Actions workflow `.github/workflows/bench.yml` is run manually via
`workflow_dispatch` and is not triggered automatically on pull requests. It
can run the full suite or a selected section (`all`, `frontend`, `core`,
`lang`, `startup`, `allocations`, or `steps`), and can either compare an explicit
`input_ref` against `output_ref` or benchmark a single ref (`output_ref`,
defaulting to the current ref). Results are written to the job summary and
uploaded as an artifact: a delta comparison in compare mode, or a single-ref
timing and allocation report in single mode.

## Persistent/chunked container evaluation

The list/map representation stays a single spare-capacity copy-on-write
`Vec` per container: `Rc<Vec<...>>`. Under the counting-allocator
`allocations` harness, shared-container mutation pays the inherent
full-container copy (`lang_cell/container_state` copies all 502,500
elements across the measured loop; `lang_maps/cow_set` and
`lang_lists/cow_append` copy 64 entries/elements per mutation, with bounded
spare capacity up to 64 slots). Unique-state appends are amortized O(1)
and perform zero allocations while existing spare capacity suffices; appends
that exhaust capacity allocate/reallocate like a normal `Vec` (for example,
growing an empty list in `lang_lists/append`).

The counting test in `crates/stdlib/tests/cow_capacity_allocations.rs`
verifies COW clones do not reallocate (0 reallocs and 2 allocations per
cell-loop iteration). Records are unaffected by any list/map redesign.

Why chunking was rejected:

- Common-case tax (SPEC §13.1 cold start / lowest peak memory,
  §13.3 "cheap values"): every `Value::list(Vec)` producer (range,
  slice, concat, repeat, keys/values/items, JSON parse, transfer
  materialize) would chunk (extra pointer-vector and per-chunk
  allocations, plus copying out of the caller's Vec) or be rewritten
  chunk-direct; appends to a unique chunk still reallocate/re-copy the
  last chunk (≤31 elements) where a unique `Vec` push reallocates only
  when capacity is exhausted (amortized O(1), and zero allocations while
  spare capacity remains; the counting test verifies COW mutation of a
  pre-sized list whose spare capacity covers the follow-up push, not a
  list growing from empty). Small lists go from 2 allocations to ≥3. The
  shared-mutation shapes are not the large-suite realistic workloads
  (SPEC §13.2/§13.5).
- Ripple: production-path files contain 60 `Value::List(` and 38
  `Value::Map(` occurrences (plus 19 in test files), 56
  `list_items(`/`map_pairs(` uses returning contiguous slices, and 33
  `make_list_mut`/`make_map_mut` uses returning `&mut Vec` (stdlib
  pop/insert/remove/extend, `descend_mut`/`set_final`, VM sort's
  `(**items).clone()` + `Rc::new(sorted)`, `map_insert(&mut Vec)`).
  None of the `&Vec`/`&mut Vec` surface survives chunking unchanged;
  the public host API `as_list_slice`/`as_map_slice` cannot return a
  contiguous slice of a chunked container without materializing a copy.
  Sort/slice/concat/repeat would materialize and re-chunk (extra O(n)
  copy + allocations) on every call.
- Transfer/collector/eq/hash/repr/JSON are all feasible over ordered
  chunk iteration (snapshot format `TransferNode::List(Vec<NodeId>)`
  unchanged; dedup by outer `Rc` pointer; collector edges walk chunks),
  but every consumer above must be audited and rewritten; map
  equality/hash duplicate-key logic indexes pairs positionally. An RRB
  trie adds tree + mutable-builder machinery for no asymptotic gain over
  flat chunks at n ≈ 1,000 (both path-copy ~32 nodes/pointers).

Revisit if profiling of realistic workloads shows shared-container
mutation dominating, if shared mutation of ≥10³-element containers
becomes common, or if the host contiguous-slice API can change. Until
then the representation stays a single spare-capacity COW `Vec` per
container (SPEC §4.3, §13.3).
