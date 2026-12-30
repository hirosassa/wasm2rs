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

| module | memory accesses | same-root pairs | redundant (span covered) |
|---|---|---|---|
| hash | 2 | 0 | 0 |
| matmul | 6 | 1 (two stores of `i<<2`, offsets 0 and 16384) | 0 (spans are disjoint) |
| random | 2 | 1 (`load a`, then `store a`) | **1** |
| atomics | 4 wasm ops (6 helper calls) | 0 | 0 (the 2 extra helper calls come from expanding `rmw`/`cmpxchg` into load + store of one address, not from separate Wasm accesses) |
| divrem, fib | 0 | - | - |

Over the three plain workloads, 1 of 10 accesses is redundant (10%); counting atomics
as well, 1 of 14 (7%). That clears 5% only because the sample is tiny and the one
hit is a load-modify-store of the same word, the textbook case. The other modules
compute addresses from loop counters (`matmul`) or from a loop index loaded once
(`hash`), so they share no root.

## Upper bound on the real gain (random, the only module with a hit)

Hand-edited `--typed-traps` output of `random`: the `w32` after the `r32` on the same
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

- The repository's own modules cannot settle the rate: they are 14 accesses in total
  and hand-written loop kernels, with no pointer-plus-field access patterns.
  The only redundant check they contain is already removed by LLVM.
- The one real-module figure we have (7.5% strict, 5.4% in loops, googlesql, from
  `docs/bounds-check-bench.md`) is near the 5% line, and the cases such an analysis
  would remove are the same kind LLVM already removes when the helper is inlined (same
  slice, same range, no intervening write to the memory vector).
- Upper bound on the whole idea: `unsafe_memory` vs typed is 1.00-1.04x on hash,
  random and divrem, and the matmul gap (1.4x) is from loop-counter addresses, not
  from repeated roots, so this analysis would not touch it.

Decision: do not implement. This repeats `docs/bounds-check-bench.md`'s conclusion
with a generated-source measurement, so the idea can be dropped without re-measuring.

## Next step (only if someone wants the number)

A rate on compiled code needs a module from an actual toolchain (the check above is
by hand on handwritten kernels). The cheapest honest test is: build a real Rust/C
module (e.g. with `wasm32-unknown-unknown` or wasi-sdk, which are not installed in
this environment), transpile with `--typed-traps`, then compare the object `.text`
of the output with the redundant checks removed by a throwaway script. If the delta
is under 1% on `.text`, the analysis cannot pay for itself.
