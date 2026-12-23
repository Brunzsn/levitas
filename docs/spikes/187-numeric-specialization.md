# Spike report: guarded/static numeric specialization (#187)

**Decision: NO-GO (close the spike; do not add guarded/static numeric type
specialization, per-site numeric feedback, or unboxed/typed VM state).**

Measured base: `origin/dev` at `80ba530` (fast-forwarded from the issue's
`5a4da24` baseline, so it includes #181/#182/#184/#186/#188/#189/#190/#193).
Release binary built with `cargo build --release -p levitas-cli --bin lv`.
The issue lists `spectral_norm.lv`, which does not exist in this tree; the
float-heavy `lang-bench/algorithms/mandelbrot_f64.lv` was measured in its
place, alongside the required `levenshtein.lv`, `matrix_multiply.lv`, and
`sieve_primes.lv`.

## Method

- **Deterministic counts:** `cargo bench -p levitas-bench --bench steps
  --features vm-counters` for the embedded script fixtures, plus a temporary
  example (not committed) reading `Interpreter::vm_counters()` for the
  `lang-bench` algorithms.
- **Static counts:** `lv disasm` per file, summed over the scopes in the
  tables below.
- **Per-site / type feedback probe:** temporary, uncommitted instrumentation
  (deleted before finalizing) wrapping `try_fast_step` to record sites keyed by
  `(proto pointer, start_ip)` as attempts / fast success / fallback, and
  instrumenting `fast_binary_value`, `fast_unary_value`,
  `fast_index_const_value`, and `fast_compare_truthy` to record operand
  Value/Number kinds and fallback reasons. This is a measurement probe only:
  no production cache, site table, or feedback state was added. It covered 41
  scripts: 13 `lang_arith`, 6 `lang_bitwise`, 6 `lang_cmp`, 4
  `lang_control`, 5 `lang_lists`/`lang_vars`, and 7 algorithms
  (15,530,634 dynamic instructions).
- **Timings:** scaled scripts use the same in-process `bench(run_once)` style
  as the shipped `lang-bench` scripts (`--warm`, internal median of at least
  30 iterations and 300 ms; 3-5 fresh-process runs reported). `lang-bench`
  algorithm medians are 5 fresh-process `--warm` runs. Fixture medians come
  from the Criterion `language` bench (20 samples, `run_parsed_source`
  includes compilation and execution; a few noisy rows were re-run
  individually after an external host-load spike). The Windows host showed
  occasional external CPU load, so spread is reported where relevant; the
  scaled warm-loop measurements were stable across repetitions.

## 1. Opcode shares (static and dynamic)

Numeric/compare includes grouped arithmetic/comparison opcodes, their
`*_CONST` forms, fused metadata arithmetic/compare instructions
(`BINARY_SRC`, `JUMP_IF_CMP`, `JUMP_IF_CMP_CHAIN`, `BINARY_PAIR_BRANCH`,
`COMPOUND_GLOBAL`), and `UNARY_NEG`/`UNARY_BITNOT`. Index includes
`GET_INDEX*`. The counted loop arm `FOR_RANGE_NEXT` is listed separately
because it is the other half of almost every fixture loop.

| Static scope | Files | Instructions | Numeric/compare | Index |
| --- | ---: | ---: | ---: | ---: |
| `lang_arith/*` | 13 | 217 | 22 (10.1%) | 0 |
| `lang_bitwise/*` | 6 | 95 | 6 (6.3%) | 0 |
| `lang_cmp/*` | 6 | 100 | 11 (11.0%) | 0 |
| `lang_control/for_range.lv` | 1 | 15 | 1 (6.7%) | 0 |
| `lang-bench/algorithms/*.lv` | 30 | 4519 | 984 (21.8%) | 171 (3.8%) |

| Dynamic scope | Steps | Numeric/compare | Index | Loop arm share |
| --- | ---: | ---: | ---: | ---: |
| `lang_arith/*` (13 scripts) | 543,504 | 300,003 (55.2%) | 0 | 44.2% `FOR_RANGE_NEXT` |
| `lang_bitwise/*` (6) | 240,077 | 120,000 (50.0%) | 0 | 50.0% |
| `lang_cmp/*` (6) | 330,077 | 210,000 (63.6%) | 0 | 36.4% |
| `lang_control/for_range.lv` | 40,012 | 20,000 (50.0%) | 0 | 50.0% |
| `lang_lists/index.lv` | 60,013 | 20,000 (33.3%) | 20,000 (33.3%) | 33.3% |
| `levenshtein.lv` | 1,040,939 | 272,301 (26.2%) | 268,952 (25.8%) | 7.0% |
| `matrix_multiply.lv` | 554,817 | 197,289 (35.6%) | 3,138 (0.6%) | 31.1% |
| `sieve_primes.lv` | 3,060,264 | 1,243,492 (40.6%) | 0 | 30.0% |
| `mandelbrot_f64.lv` | 3,043,350 | 2,197,948 (72.2%) | 0 | 9.6% |

Numeric/compare opcodes are a large share of dynamic steps, confirming the
historical observation, but so is the already-raw `FOR_RANGE_NEXT` arm. The
remaining question is whether the numeric work itself still has overhead beyond
the current fast arms.

## 2. Fast-path and feedback counts

Aggregate over all 41 probed scripts (15,530,634 instructions):

| Instruction class | Attempts | Fast success | Fallback |
| --- | ---: | ---: | ---: |
| Grouped arithmetic/comparison (incl. `*_CONST`) | 5,083,809 | 5,083,756 (99.999%) | 53 |
| Fused metadata numeric/compare | 3,340,433 | 3,143,994 (94.12%) | 196,439 |
| Index (`GET_INDEX*`) | 426,655 | 426,655 (100%) | 0 |
| Unary numeric/not | 40,000 | 40,000 (100%) | 0 |

- Overall fast-path hit rate: 8,694,405 / 8,890,897 = **97.79%**.
- Excluding the one missing float-ordering arm discussed below, the remaining
  fallback rate is 260 / 8,694,665 = **0.003%** (99.997% fast success). The
  remaining fallbacks are non-number shapes: string + string concatenation,
  list * int repeat, and `in` membership.
- Fallback breakdown: 196,232 `float_or_mixed_compare_slow` (all
  `JUMP_IF_CMP GT float/float` in `mandelbrot_f64`), 253 `non_number`
  (string/list ops at startup/edge cases), 7 `in_slow`.
- Observed binary-evaluation operand pairs: int/int 6,457,445 (76.3%),
  float/float 1,854,138 (21.9%), int/float 40,001, float/int 25,150, str/str
  87,552, str/list 7, list/int 1. Numeric pairs dominate.
- **Site monomorphism:** 200 sites had binary operand-pair observations; 199
  were monomorphic (single operand-kind pair), covering 8,454,294 / 8,464,294 =
  **99.88%** of pair evaluations. All 150 sites across the 7 algorithms were
  monomorphic (70/70 in the four required algorithms). 159 sites overall were
  strictly int/int-only (6,457,444 evaluations). The only polymorphic site was
  `lang_arith/compound_assign.lv` `DIV_CONST`: `int/int` on the first
  iteration (`d = 100000`), then `float/int` for the remaining 9,999
  iterations after `d /= 2`.

So sites are overwhelmingly monomorphic, but the existing
`fast_binary_value` / metadata fast arms already inspect runtime Value/Number
tags directly and hit the direct path without any site feedback. A guarded
specialized opcode variant would repeat those same tag checks; a runtime
site-feedback table would add state, invalidation, and memory bounds for no
reduction in per-op work.

## 3. Timing baseline and what is left to save

Scaled warm loops (`--warm` internal median, 1M iterations unless noted):

| Script body | Median | Per iteration |
| --- | ---: | ---: |
| empty `for i in range(1_000_000) {}` | 12.10 ms | 12.1 ns |
| `s = 1` (single `LOAD_CONST` body instruction) | 22.17 ms | 22.2 ns |
| `s = i` (`LOAD_LOCAL` body) | 24.17 ms | 24.2 ns |
| `s = not s` (`UNARY_NOT` body) | 22.20 ms | 22.2 ns |
| `s = s + 1` (`ADD_CONST`) | 23.70 ms | 23.7 ns |
| `s = s + i` (`ADD`) | 23.78 ms | 23.8 ns |
| `s = s + 1.25` (float `ADD_CONST`) | 24.17 ms | 24.2 ns |
| `s = x * 3` (`MUL_CONST`) | 24.31 ms | 24.3 ns |
| `s = s % 997` (`REM_CONST`) | 24.50 ms | 24.5 ns |
| `if i > 5_000_000 { s += 1 }` (int `JUMP_IF_CMP`) | 26.80 ms | 26.8 ns |
| `if x > 1.5 { s += 1 }` (float `JUMP_IF_CMP`, fallback) | 52.35 ms | 52.3 ns |
| `if i == 5_000_000 { s += 1 }` (int eq) | 28.77 ms | 28.8 ns |
| `if x == 1.5 { s += 1 }` (float eq, fast via `l == r`) | 28.24 ms | 28.2 ns |
| `s += xs[i % 64]` (list index + modulo) | 47.08 ms | 47.1 ns |
| empty 2M loop | 24.53 ms | 12.3 ns |
| `s = s + 1` 2M loop | 48.03 ms | 24.0 ns |

The 2M numbers re-baseline the issue's stale `d49a892` figures: empty 2M loop
is 24.5 ms vs 54.3 ms historically (~2.2x faster), and 2M `s = s + 1` is
48.0 ms vs 79.5 ms historically (~1.66x faster). The current fast paths have
already absorbed most of the old generic-dispatch cost.

**Why guarded/static specialization does not clear the gate:**

- Adding one body instruction to an empty counted loop raises 1M-iteration time
  from 12.1 ms to 22.2-24.2 ms regardless of whether that instruction is a
  `LOAD_CONST`, `UNARY_NOT`, int add, float add, bitwise op, or modulo. Most
  of the ~10-12 ns per iteration is instruction dispatch, register-slot
  Option<Value> handling, and loop-store work, not numeric tag checks.
- The arithmetic-specific premium over the non-arithmetic `LOAD_CONST` body is
  only **~1.5 ns/iteration** (22.17 ms vs 23.70 ms; ~6% of the tight loop).
  Guarded typed opcode variants still pay instruction dispatch and register
  slots, so they can recover at most a small slice of that 1.5 ns; eliminating
  the Value boxing/discriminant entirely would require unboxed/typed register
  or frame state (step 3), a large architecture change touching async frame
  snapshots, cycle collection, transfers, and COW semantics.
- Broad workloads mix in method calls, allocations, indexing, and loop control.
  `lang_lists/index.lv` (index + modulo) costs 47.1 ms/1M, and the algorithm
  counts are dominated by calls, index paths, assignments, and clears around
  the numeric sites. A ~1.5 ns/iteration tight-loop ceiling does not translate
  into a meaningful broad improvement.

### One concrete gap found (not guarded specialization)

Float/float ordering comparisons (`LT`, `LT_EQ`, `GT`, `GT_EQ`) are not
handled by the current `fast_binary_value` non-int branch, so each falls back
to `apply_binary` -> `compare_values` -> `numbers_cmp`. On identical 1M
loops, `if x > 1.5` costs 52.35 ms vs 26.80 ms for `if i > 5_000_000`
(~25.4 ns/iteration extra), while `==` is already fast via `l == r`
(28.24 ms vs 28.77 ms). In `mandelbrot_f64`, this is 196,232 of 591,962 meta
attempts (33.1%), roughly 4.9 ms of its ~42.7 ms warm median (~11%).

This is a plain missing arm in the existing `fast_binary_value` (add exact
float/float ordering success with NaN delegated for the exact
`"cannot compare NaN"` error), not static/guarded numeric specialization or
feedback caching. It should be tracked as a small standalone fast-path
follow-up rather than keeping #187 open.

### Criterion fixture medians (microseconds, `run_parsed_source`)

| Fixture | Median us | Fixture | Median us |
| --- | ---: | --- | ---: |
| `lang_arith/int_add` | 501 | `lang_bitwise/and` | 503 |
| `lang_arith/int_sub` | 501 | `lang_bitwise/or` | 501 |
| `lang_arith/int_mul` | 499 | `lang_bitwise/xor` | 497 |
| `lang_arith/int_mod` | 511 | `lang_bitwise/shl` | 500 |
| `lang_arith/int_pow` | 286 | `lang_bitwise/shr` | 501 |
| `lang_arith/int_div_float` | 515 | `lang_bitwise/not` | 466 |
| `lang_arith/float_add` | 504 | `lang_cmp/int_eq` | 847 |
| `lang_arith/float_mul` | 503 | `lang_cmp/int_lt` | 681 |
| `lang_arith/float_div` | 510 | `lang_cmp/float_eq` | 840 |
| `lang_arith/float_mod` | 600 | `lang_cmp/mixed_eq` | 892 |
| `lang_arith/mixed_int_float` | 553 | `lang_cmp/string_eq` | 989 |
| `lang_arith/unary_minus` | 462 | `lang_cmp/string_lt` | 504 |
| `lang_arith/compound_assign` | 1142 | `lang_control/for_range` | 498 |

### `lang-bench` algorithm warm medians (ms, 5 process runs)

| Algorithm | Median warm ms | Sample range |
| --- | ---: | --- |
| `levenshtein` | 26.1 | 23.4-35.1 |
| `matrix_multiply` | 42.9 | 41.3-48.7 |
| `sieve_primes` | 63.3 | 61.3-72.7 |
| `mandelbrot_f64` | 42.7 | 41.1-47.4 |

## Go/no-go conclusion

**No-go.** The current direct fast arms already handle essentially all numeric
sites (99.997% excluding the missing float-ordering arm; all sampled algorithm
sites monomorphic), and the remaining arithmetic-specific overhead on a tight
loop is only ~1.5 ns/iteration above the non-arithmetic instruction floor.
Guarded/static opcode variants would duplicate existing runtime tag checks;
site feedback would add state and invalidation cost for no benefit; unboxed
typed state is the only path to further gains and is not justified by the
measured tight-loop ceiling or the mixed algorithm workload costs. Close this
spike; track the float-ordering fast-path gap separately if desired.

No production code, cache, unsafe code, or semantic path is changed by this PR
(report only).

## Acceptance criteria

- [x] Spike report with clean profile/counts on representative fixtures and a
  clear go/no-go conclusion.
- [x] If implemented: guarded/static specialized path ... - N/A (no-go, no
  specialization implemented; no semantics/caches changed).
- [x] Workspace checks/tests pass; no new unsafe. (Verified via
  `forge check --workspace --all-targets` and `forge test --workspace`.)
