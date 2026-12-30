# Are RMW atomics left as helper calls? (measurement)

Question: is `SharedMemory::atomic_rmw` / `atomic_cmpxchg` (a `compare_exchange_weak`
loop in `src/codegen/rt_src/shared_memory.rs`) still a `call` in the generated code,
or is it inlined into the hot loop? Measurement only; no codegen change.

## Answer

**Inlined. No call remains at `opt-level` 1, 2, 3 or `s`** (measured on aarch64 only;
x86_64 is covered by the LLVM IR, not by asm). The only remaining `call` is at
`opt-level=0`, which is not a release configuration. So there is nothing to gain
from `#[inline(always)]` on the helpers, and the inlined-versus-call timing experiment
was not needed.

What is *not* a single hardware RMW instruction is `rmw.add` (and the other ops): the
loop is kept as a compare-exchange loop, see below.

## Method

`benches/memory/atomics.wat` (unshared) and `atomics_shared.wat` (`memory 1 1 shared`)
were transpiled with `--named-exports` in three modes (default, `--typed-traps`,
`--unsafe-memory`) and compiled as a library with
`rustc --edition 2024 -C opt-level=N --crate-type=lib --emit=asm` (and `--emit=llvm-ir`).
Both bench workloads only use `rmw.add` and `rmw.cmpxchg`, so a scratch module (not
committed) with every RMW op (`add/sub/and/or/xor/xchg/cmpxchg`) at every width
(`i32`, `i64`, and the `8_u`/`16_u` forms, `i64.32_u`): 49 sites in one shared memory,
default and `--typed-traps`, was built the same way. Apple M4 Max (aarch64, has LSE), rustc 1.101.0.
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
| unshared (safe, typed, unsafe) | 1, 2, s, 3 | 0 | 0 | none (plain `ldr`/`str`) |
| shared, typed | 1, 2, s, 3 | 0 | 0 | same as safe |
| scratch, all 49 RMW sites (safe, typed) | 1, 2, s, 3 | 0 | 0 | 49 `casal`, no `ldadd`/`swp`/`ldset`/`ldclr`/`ldeor` |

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
- LLVM IR at `opt-level=3`: the shared bench has `atomicrmw` 0, `cmpxchg weak` 1 (the
  `rmw.add` loop) and strong `cmpxchg` 1 (`rmw.cmpxchg`). The 49-site module has
  `atomicrmw` 0, `cmpxchg weak` 42 (the 6 loop ops x 7 forms) and strong `cmpxchg` 7.
  (At `opt-level=1`/`s` the only `atomicrmw`/`ldadd` is `Arc` refcounting, not an RMW op.)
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
  and width. The wasm semantics are the same (wrapping, old value returned, SeqCst), provided the
  operand is still masked to the access width and the old value zero-extended, as
  `atomic_rmw` does today (`shared_width_mask`).
  Whether it pays should be checked with a multi-threaded counter workload first,
  since the single-threaded `atomics_shared` cost is dominated by the SeqCst
  `casal`/`ldar`/`stlr` and `SharedMemory`'s per-access length check.

## Reproduce

```sh
cargo build --release
wasm-tools parse benches/memory/atomics_shared.wat -o atomics_shared.wasm
target/release/wasm2rs --named-exports atomics_shared.wasm atomics_shared_safe.rs  # + --typed-traps / --unsafe-memory
rustc --edition 2024 -C opt-level=3 -A warnings --crate-type=lib --emit=asm atomics_shared_safe.rs
grep -cE '\sbl\s.*atomic_(rmw|cmpxchg)' atomics_shared_safe.s   # 0 = inlined
```

This is a point-in-time check (no regression test pins it).
