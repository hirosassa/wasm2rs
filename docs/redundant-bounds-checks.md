# Redundant explicit bounds checks in `--typed-traps` output

Question: how many of the explicit memory checks that `--typed-traps` emits are
redundant, in the sense that an earlier check on the same address root already covers
them? An optimisation could drop those checks (the union of the spans of the dominating
checks proves the later access in range) instead of leaving all of it to LLVM. Only a
measurement was done; no analyser or optimisation was written into the transpiler.

Related: `docs/bounds-check-bench.md` surveyed this at the Wasm level (only bare
`local.get` bases, same block frame: 7.5% of accesses "strictly covered", 5.4% inside
loops) and measured `unsafe_memory` (every check dropped) as the upper bound of any
removal. This note measures the generated source of a large real module and the
run-time effect of removing the redundant checks.

## Subject

`googlesql.wasm` v0.5.0 from `goccy/googlesql-wasm` (13.9 MB, 40,525 functions;
sha256 `f2a0035e6937f7553ebc5924827272b54eb054d923f75ffb6099965ba9ac307c`, checked
before use, not committed), transpiled at the commit of this note with
`wasm2rs --call-depth-limit=1800 googlesql.wasm <dir> 200 0` (typed traps are the
default), the flags that the native guest of the consuming crate uses.

## Method

1. A throwaway script (not committed) reads the generated `funcs_N.rs`. Every memory
   access is a call of a checked helper (`r8u`, `r32`, `w64`, ...), so the explicit
   checks are the helper call sites: **764,523** of them in 47,306 functions
   (22,662, 3.0%, have an address or offset the script cannot read as
   expression-plus-constant and are never counted redundant; 3 calls spanning several
   lines are skipped).
2. It tracks, per brace scope, the facts `(root, [off, off+size))`, where the root is
   the address argument when it is a pure expression of locals/temps (`l5`,
   `(l5).wrapping_add(8i32)`). A later access is *redundant* when its span lies in
   the **union** of the spans of the facts for the same root. A fact dies when the scope
   closes, or when any local in its root is assigned (a loop first drops every local it
   assigns anywhere in its body). Memory only grows, so stores and calls do not
   invalidate a fact. Facts recorded on the right of `&&`/`||` or in a braceless match
   arm are not kept. Two numbers are reported: *same scope* (the fact was recorded in
   the innermost open scope, about a basic block) and *dominating* (any open scope).
3. It is conservative about aliasing: `let v1 = l2` makes `v1` and `l2` different roots,
   so the dominating count is a lower bound.
4. Spot checks of random functions confirmed that the flagged accesses are covered by
   an earlier access on the same unchanged local (for example `w64(l2, 24, ..)`
   followed, inside a loop that never assigns `l2`, by `r32(l2, 24)`).

## Count

| | accesses | share of all checks |
|---|---|---|
| explicit checks (helper call sites) | 764,523 | 100% |
| redundant, same scope | 78,554 | **10.3%** |
| redundant, dominating (any open scope) | 167,086 | **21.9%** |
| checks inside a loop (incl. flattened state machines) | 294,667 | 38.5% |
| redundant dominating, inside a loop | 71,028 | 24.1% of the loop checks |

The dominating figure is well above the 7.5% / 5.4% of the earlier Wasm-level survey,
which only reused a check within one block frame. The same-scope figure (10.3%) is
closest to it (the remaining difference is mostly roots that are temps or expressions
rather than a bare local).
The repository's own hand-written kernels (`benches/memory`) cannot say anything
about this: 17 accesses, address from counters, and the only redundant one (the `store`
after the `load` of the same word in `random`) was already folded by LLVM (749.6 vs
749.4 ms, identical `.text`, in an earlier hand-edit measurement).

## Upper bound of the gain: remove them, build, run

At 21.9% the threshold of 5% is passed, so the redundant checks were removed in a copy
of the generated source (still a throwaway: the script rewrites each flagged call to an
`u_`-prefixed helper whose body is the same access through `get_unchecked`/
`get_unchecked_mut`, 167,086 call sites). This removes every redundant check the
analysis finds in one go, so it is an upper bound of what a transpiler pass that
did the same could give, not a number for a safe implementation.

Both variants were built as the `guest-ffi` cdylib of the consuming crate
(`cargo build --release`, opt-level=3, thin LTO, codegen-units=1, panic=abort,
debuginfo off), the two builds running at the same time on one machine (Apple M4 Max
64 GB, rustc 1.99.1, one build each), then driven through the consuming crate's
criterion bench (`parse_simple`, `parse_join`, `native-ffi` backend), 3 rounds
interleaved, median of the criterion point estimates:

| metric | baseline | redundant checks removed | change |
|---|---|---|---|
| `parse_simple` (µs) | 21.084 | 20.834 | **-1.2%** |
| `parse_join` (µs) | 97.999 | 96.236 | **-1.8%** |
| `__TEXT` of the cdylib (bytes) | 53,215,232 | 51,920,896 | -2.4% |
| cdylib file (bytes) | 59,964,432 | 58,660,992 | -2.2% |
| generated source (bytes) | 132,773,653 | 133,113,561 | +0.3% (the `u_` prefix) |
| rustc max RSS (GB) | 17.16 | 17.97 | +4.7% (see below) |
| `cargo build` wall time | 35 m 17 s | 36 m 08 s | +2.4% (see below) |

Single measurements, so about 1% is noise: the build wall time and RSS are not
comparable (the two builds shared the machine and its memory bandwidth, and the
variant carries 23 more helpers), and say only that the build does not get cheaper.
The run-time rounds agree in sign (the variant is faster in all 3 rounds of both
benchmarks) with a spread comparable to the effect.

## Conclusion

- **Rate: 21.9% of all explicit checks are redundant by a dominating-span
  analysis (10.3% within one scope), and 24% of the checks inside loops**, well above the 5%
  bar and about 3x the earlier Wasm-level estimate.
- **Gain: small.** Removing all of them gives -1.2% to -1.8% on parse time and -2.4%
  on `.text`, against the whole `--unsafe-memory` gain of +17% on the same module
  (see `docs/bounds-check-bench.md`). LLVM already folds the repeated check wherever the
  helper is inlined and the range is visible, so what is left is mostly checks it
  cannot see through (across calls and loop back-edges).
- No effect on build cost to claim: RSS and wall time did not improve in this run.
- Trap order is kept by construction (only a later check covered by earlier ones is
  dropped), but the transpiler would need a dominance and alias-aware pass over
  its expression strings to do it, for a ceiling of about 1-2% run time and 2% size.

Decision: not implemented (the ceiling does not pay for the pass and its soundness
risk). Re-open only if a workload with long same-pointer access runs (a struct
field walk in a hot loop) shows a gap to `--unsafe-memory` that this analysis
explains.

## Reproducing

The analyser is a ~250-line script over the brace structure of `funcs_N.rs`; it is
not kept. To redo the measurement: transpile as above, count helper call sites with
facts per scope as described, rewrite flagged calls to unchecked twins of the
helpers in `lib.rs`, build `guest-ffi` for both trees, and run the consuming crate's
`cargo bench --bench queries` with `GUEST_FFI_LIB` pointing at each build.
