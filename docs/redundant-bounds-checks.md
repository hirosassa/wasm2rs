# Redundant explicit bounds checks in `--typed-traps` output

Question: how many of the explicit memory checks that `--typed-traps` emits are
redundant, in the sense that an earlier check on the same address root already covers
them? An optimisation could drop those checks (a dominating check's
`[offset, offset+size)` span proves the later access in range) instead of leaving
all of it to LLVM. Only a measurement was done; no analyser or optimisation was
written.

Related: `docs/bounds-check-bench.md` already surveyed this at the Wasm level on a
large real module ("strictly covered": 7.5% of accesses, 5.4% inside loops) and
measured `unsafe_memory` (every check dropped) as the upper bound of any removal.
This note adds the generated-source view on the modules that live in this repository.

## Method

1. Transpile every `benches/memory/*.wat` with `wasm2rs --typed-traps` (the default).
2. Read each generated `funcN` body. Every access is one call of a checked helper
   (`r8u`/`r32`/`w8`/`w32`, ...), so the explicit checks are the helper call sites.
3. An access is *redundant* if an earlier access in the same block, or in a dominating
   block, uses the same address root (same local/value, constant offset added) and its
   span contains the later one. Counted by hand: the modules are small enough.
4. Where the count was at or above 5%, remove the redundant check by hand and measure
   speed, object size and `rustc` memory once (below).

## Count

| module | memory accesses | redundant (span covered by an earlier same-root access) |
|---|---|---|
| hash | 2 | 0 |
| matmul | 5 (two stores of `i<<2` at offsets 0 and 16384: disjoint spans) | 0 |
| random | 2 | **1** (`load a`, then `store a`) |
| atomics | 4 (store, load, rmw.add, cmpxchg, all on `$a`) | **3** (bounds part only; each keeps its own alignment check) |
| atomics_shared | 4 (same shape, shared memory) | **3** (same) |
| divrem, fib | 0 | - |

Over the three plain workloads 1 of 9 accesses is redundant (11%); over all five
modules with accesses, 7 of 17 (41%). Those figures are not a rate for real code:
`atomics` and `atomics_shared` were written to hit one word four times, and `random`
is a load-modify-store of one word, the textbook case. The loop kernels (`hash`,
`matmul`) compute addresses from counters and share no root. (In `atomics`, the
generated source expands `rmw`/`cmpxchg` into a load plus a store of the same
address; those helper pairs are not counted separately, only the Wasm accesses.)

## Upper bound on the real gain (random, the only module with a hit)

Hand-edited `--typed-traps` output of `random` (the plain module with a hit; run once, RSS and size from one build each, time from 9 runs): the `w32` after the `r32` on the same
local replaced by an unchecked write (`get_unchecked_mut(a..a+4)`), everything else
unchanged. Built like `examples/bench_memory.rs` (`rustc -O`, `opt-level=3`, `drive`
not inlined, opaque instance), 9 interleaved runs, median, Apple M4 Max, rustc 1.99.1.

| variant | time (ms) | object `.text` (bytes) | generated source (bytes) | `rustc` max RSS (MB) |
|---|---|---|---|---|
| typed (check on both) | 749.6 | 423 | 2654 | 106.1 |
| second check removed | 749.4 | 423 | 2753 | 106.6 |

Same checksum. The assembly is identical apart from mangled symbol names: LLVM had
already folded the second check, because the helpers are inlined and the first
`get(a..a+4)` makes the second range's bound visible. So the achievable gain on
this module is 0 (0.03%, noise), and the explicit-check version costs nothing extra
over the hand-optimised one. `rustc` memory is unchanged (the +0.5 MB is run-to-run
noise at this size).

## Conclusion

- Inconclusive for the rate: the repository has only 17 accesses in hand-written
  kernels, no pointer-plus-field patterns, and no compiled real module (no wasm32
  target or wasi-sdk is installed here). The one real-module figure remains the
  Wasm-level survey in `docs/bounds-check-bench.md` (7.5% strict, 5.4% in loops,
  googlesql), near the 5% line.
- The gain is bounded from above by dropping every check, from that doc's typed vs
  unsafe table: hash 899.0 vs 899.1 ms, random 797.7 vs 767.2 (1.04x), divrem
  161.3 vs 161.7, and atomics 1129.1 vs 1104.9 (1.02x). matmul (965.5 vs 695.5)
  comes from loop-counter addresses with no repeated root, which this analysis does
  not touch. Removing a subset cannot beat these.
- The only redundant check measured by hand (`random`) was already folded by LLVM
  (same `.text`, same time). Not measured: helpers LLVM does not inline, or a
  store between the two accesses; those are where an analysis could still help.

Decision: not worth implementing on this evidence; revisit only if the next step
below shows a real module above the bar.

## Next step (only if someone wants the rate)

Build a real Rust/C module (`wasm32-unknown-unknown` or wasi-sdk), transpile with
`--typed-traps`, remove the covered checks with a throwaway script and compare
`.text` and run time. Use the same bar as above: skip the analysis unless the
run-time delta on that module is at least 5%.
