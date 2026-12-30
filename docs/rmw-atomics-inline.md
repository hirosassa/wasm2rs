# Are RMW atomics left as helper calls? (measurement)

Question: is `SharedMemory::atomic_rmw` / `atomic_cmpxchg` (a `compare_exchange_weak`
loop in `src/codegen/rt_src/shared_memory.rs`) still a `call` in the generated code,
or is it inlined into the hot loop? Measurement only; no codegen change.

## Answer

**Inlined. No call remains at `opt-level` 1, 2, 3 or `s`.** The only remaining `call`
is at `opt-level=0`, which is not a release configuration. So there is nothing to gain
from `#[inline(always)]` on the helpers, and the inlined-versus-call timing experiment
was not needed.

What is *not* a single hardware RMW instruction is `rmw.add` (and the other ops): the
loop is kept as a compare-exchange loop, see below.

## Method

`benches/memory/atomics.wat` (unshared) and `atomics_shared.wat` (`memory 1 1 shared`)
were transpiled with `--named-exports` in three modes (default, `--typed-traps`,
`--unsafe-memory`) and compiled as a library with
`rustc --edition 2024 -C opt-level=N --crate-type=lib --emit=asm` (and `--emit=llvm-ir`).
Both workloads only use `rmw.add` and `rmw.cmpxchg`; the other ops (`sub/and/or/xor/xchg`)
go through the same routine with another constant op code (`shared_combine`), so they
were not given a module of their own. Apple M4 Max (aarch64, has LSE), rustc 1.101.0.
x86_64 was not built (the target is not installed here); for it, the LLVM IR below is
the evidence.

## Results

`shared` = `atomics_shared`, `bl atomic_*` = calls to `atomic_rmw` / `atomic_cmpxchg`
in the asm of the whole module.

| module | opt-level | `bl atomic_rmw` | `bl atomic_cmpxchg` | atomic instructions in `run` |
|---|---|---|---|---|
| shared (safe, unsafe) | 0 | 1 | 1 | not inlined |
| shared (safe, unsafe) | 1 | 0 | 0 | `ldar` + `casal` loop (add), `casal` (cmpxchg) |
| shared (safe, unsafe) | 2, s, 3 | 0 | 0 | same |
| unshared (safe, unsafe) | 1, 3 | 0 | 0 | none (plain `ldr`/`str`) |

- Shared, `opt-level=3`: `run` contains `stlr`, `ldar`, a `casal` retry loop for
  `rmw.add` (`add; casal; cmp; b.ne`), and one `casal` for `rmw.cmpxchg`. The op
  code, width and mask are all folded to constants, so there is no `match` left.
- Unshared: the instance owns its memory, so `rmw` is a plain load, `combine`, store,
  behind an alignment test and a bounds check. No atomic instruction is emitted at all
  (by design, see `atomic_rmw` in `src/codegen/func/memvals.rs`).
- `unsafe_memory` produces identical asm to the safe build for the shared module (as
  `bounds-check-bench.md` already notes: every shared access goes through
  `SharedMemory`).
- `-C target-cpu=generic` (no LSE) turns `casal` into `ldaxr`/`stlxr` loops; still no call.
- LLVM IR of the shared module at `opt-level=3`: `atomicrmw` count 0, `cmpxchg weak`
  count 10 (`opt-level=1`: one `atomicrmw`, from `Arc` refcounting, not from RMW ops).
  LLVM does not re-fuse the `load + cmpxchg weak` loop into `atomicrmw add`. On x86_64
  this lowers to a `lock cmpxchg` loop rather than a single `lock xadd` (inferred from
  the IR, not built).

## Conclusion and next step

- The "call → inline intrinsic" improvement is already in effect: nothing to change for
  call overhead.
- The remaining difference is the *shape* of the inlined RMW: a compare-exchange retry
  loop (load, combine, `cmpxchg`, retry) instead of one fetch-op instruction
  (`ldadd` / `lock xadd`, and `swp` / `xchg` for xchg). Uncontended it costs an extra
  load and a compare per RMW; under contention the retry loop can spin where a
  fetch-op would not. `atomics_shared` is single-threaded (see
  `bounds-check-bench.md`), so it cannot show the contention case.
- Candidate (not tried, not measured): in `SharedMemory::atomic_rmw`, use
  `fetch_add` / `fetch_sub` / `fetch_and` / `fetch_or` / `fetch_xor` / `swap` per op
  and width. The wasm semantics are the same (wrapping, old value returned, SeqCst).
  Whether it pays should be checked with a multi-threaded counter workload first,
  since the single-threaded `atomics_shared` cost is dominated by the SeqCst
  `casal`/`ldar`/`stlr` and `SharedMemory`'s per-access length check.
