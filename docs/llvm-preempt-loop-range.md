# Pre-empting LLVM: range facts for fixed-bound loop counters

Question: for a loop that exits with `br_if (i as u32) < C` (`C` a constant), does
telling LLVM `i < C` at the loop head (`assert_unchecked`) let SCEV see the addresses
as affine and so close the safe/unsafe gap that `docs/bounds-check-bench.md`
attributes to loop-counter addresses (matmul safe 1.48x)?

Only a measurement and a static count were done; nothing is written into the
transpiler. The prototype was a hand edit of the generated matmul source.

## Stage 1: upper bound on the effect (matmul, safe mode)

`--no-typed-traps`, `rustc -O`, Apple M4 Max, rustc 1.99.1, 7 interleaved runs, median.
The generated `run` was edited by hand: at the head of the innermost loop (`'l4`)
`assert_unchecked((l1 as u32) < 64)`, same for `l2` and `l3` (variant A); variant B also
asserts `l1`, `l2` at the head of the `j` loop.

| build | median (ms) | min-max |
|---|---|---|
| safe, baseline | 1014.4 | 1012.3-1017.1 |
| safe + hints, A | 685.6 | 685.1-690.6 |
| safe + hints, B | 686.0 | 684.6-687.0 |
| unsafe_memory | 684.9 | 683.2-685.9 |

The checksum is unchanged. The hints close the whole gap (-32%, equal to
`unsafe_memory`): the `cmp`/`ccmp` count of the object drops from 10 to 8 and the
checks leave the inner loop. No loop is vectorised in any build. So the idea *works
on the workload it targets*; the upper bound is the full 1.48x.

## Stage 2: how often does the pattern occur?

A throwaway `wasmparser` scan (not committed) counted loops by their back-edges: a loop
whose only back-edge is `local.get i; i32.const C; i32.lt_u; br_if` (the shape for
which `i < C` holds at the loop head on every back-edge), and of those the ones whose
entry is `i32.const c0; local.set i` with `c0 < C` in the straight-line code just
before the `loop`.

| module | loops | `i <u C` back-edge | single back-edge | known-in-range entry |
|---|---|---|---|---|
| googlesql.wasm (v0.5.0, 47306 functions) | 25097 | 3 | 0 | 0 |
| benches/memory/matmul | 5 | 4 | 4 | 3 |
| benches/memory/hash | 3 | 2 | 2 | 1 |
| benches/memory/random, divrem, atomics, fib | 0-1 | 0 | 0 | 0 |

In googlesql the loop-closing tests are overwhelmingly `local ne local`/`ne const`,
`eqz` of a call or a load, and pointer chasing; only 13 loops compare with a constant
by `ne` (which bounds nothing at the back-edge). The hand-written benchmark modules
contain the pattern because they were written as counted loops; compiler output
(clang/LLVM `-O2` canonicalises to `ne`/`eq` exit tests after strength reduction and
induction-variable simplification) practically does not.

## Soundness (not proved)

Stopped before the proof stage, since stage 2 removes the benefit. For the record, the
condition is simple: asserting `i <u C` at the loop head is sound iff it holds on entry
(a dominating `i32.const c0; local.set i`, `c0 <u C`, no write in between) and on every
back-edge (the loop's only back-edge is the `br_if` guarded by that very comparison;
any other `br`/`br_if`/`br_table` to the loop breaks it). Writes to `i` inside the body
do not matter, because the fact is about the value at the head, not about the variable.
The entry condition needs a dataflow fact; a loop entered with an unknown `i` (e.g. a
parameter) cannot be annotated.

## Verdict

Not adopted. The effect on a matching loop is the full safe/unsafe gap, but matching
loops are essentially absent from the one real module measured (3 of 25097, none
qualifying), so there is no end-to-end gain to extrapolate; the googlesql parse
benchmark, `.text` size and rustc time/RSS were therefore not run.

Revisit only if a profile of a real module shows hot constant-bound counted loops
(e.g. a numeric kernel compiled without LLVM's loop canonicalisation), in which case
the hint is cheap: one `assert_unchecked` per qualifying loop head, gated on the
entry/back-edge conditions above.
