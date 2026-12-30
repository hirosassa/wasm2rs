# Pre-empting LLVM: `#[inline]` on helpers and a direct-zext effective address

Question: do two source-level hints, spelled out in the generated code instead of left
to LLVM, make the default (safe) build faster?

1. **Inline hint.** The memory helpers (`r*`/`w*`), `mem`/`mem_mut`, table accessors
   and `call_refN` carry `#[inline]` only under `unsafe_memory` (`#[inline(always)]`) and
   `--cgu` (`#[inline]`). Mark them `#[inline]` in the default mode too, hoping the
   `&mut self` `noalias` removes the reload of the memory pointer, length and the
   shadow stack pointer (`self.g0`) in callers.
2. **Direct-zext EA.** Replace `usize::try_from(addr as u32 as u64 + offset as u64)
   .unwrap_or(usize::MAX)` (`src/codegen/helpers.rs`) with
   `addr as u32 as usize + offset as usize` on 64-bit targets, hoping the range check
   becomes the single `a + 4 <= len` that SCEV/LICM can hoist.

Only a measurement was done. Both changes were prototyped behind a throwaway
environment switch, measured, and thrown away; nothing is written into the transpiler.

## Method

`examples/bench_memory.rs` (see `docs/bounds-check-bench.md`), safe mode
(`--no-typed-traps`), `rustc -O`, Apple M4 Max, rustc 1.99.1. Four builds of the same
workloads were kept with `BENCH_KEEP_DIR`: baseline, (1), (2), (1)+(2). Binaries were
timed interleaved, 7 runs each, median reported. The object file of each generated
module was also compiled alone with `--emit=asm` and diffed.

## Result

| workload | base (ms) | (1) inline | (2) EA | (1)+(2) | spread (min-max, base) |
|---|---|---|---|---|---|
| matmul | 1018.3 | 1.001 | 1.000 | 0.999 | 1016.8-1019.1 |
| hash | 878.1 | 1.000 | 1.000 | 1.000 | 877.8-882.9 |
| random | 751.8 | 0.999 | 0.999 | 1.000 | 749.2-760.6 |

(Columns 3-5 are ratios to the baseline median.) Noise is about ±0.1% (up to 1% for
`random`), and every variant is inside it.

The object sizes are byte-identical (matmul 2616, hash 2320, random 2352, divrem 1264).
For matmul the normalised assembly of all three variants differs from the baseline
only in the panic-location metadata strings (file name and a line number embedded in
`.asciz`); not one instruction differs, and the `cmp`/`ccmp` count is the same (10).

## Why

- LLVM already inlines these private one-to-five-line helpers at `opt-level=3`; an
  `#[inline]` hint changes nothing in a single crate. The `noalias` reload savings
  are therefore already realised in the baseline.
- `usize::try_from(u64).unwrap_or(usize::MAX)` is the identity on 64-bit targets, so
  LLVM already sees `zext(addr) + zext(offset)` and folds it exactly as the proposed
  spelling would. The check is already one compare.

## Verdict

Not adopted. Per the plan, the googlesql parse benchmark, `.text` size and rustc
time/RSS were **not** run, since the micro-benchmarks show no effect to extrapolate.

Limits of this conclusion: it covers the default single-crate output. A module split
across crates without `--cgu` (where `#[inline]` also governs cross-crate
availability) was not measured; `--cgu` already applies the hint. Do not re-propose
either change without a case where the helper is *not* inlined in the baseline asm.
