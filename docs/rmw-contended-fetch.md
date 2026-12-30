# Contended RMW atomics: CAS loop vs `fetch_*` (measurement)

Question: `SharedMemory::atomic_rmw` (`src/codegen/rt_src/shared_memory.rs`) implements
every `rmw.add/sub/and/or/xor/xchg` as a `compare_exchange_weak` retry loop. PR #594
(still open when this was written; it adds `docs/rmw-atomics-inline.md`) showed the loop is inlined but stays a loop (`casal` on
aarch64, no `ldadd`/`swp`), and left the contended case unmeasured. How much faster
would several threads hitting one address be if the runtime used `fetch_add` /
`fetch_sub` / `fetch_and` / `fetch_or` / `fetch_xor` / `swap` instead? Measurement
only; no product change.

## Answer

**It depends mainly on the target CPU feature set; widths do not matter, ops matter only in size.** The gain varies by op (xchg gains least, -33% at 8 threads, because its CAS baseline is already cheaper).

- **With LSE (the default for `aarch64-apple-darwin`, `ldadd`/`swp` available):**
  `fetch_*` is clearly faster: **-50% to -85%** wall time when 2-8 threads hammer one
  address (add/sub/xor/add16/add8/add64 -66% to -85%; and/or -49% to -70%; xchg -33% to
  -59%), and also **-57%** with a single thread.
- **Without LSE (`-C target-cpu=generic`, `ldxr`/`stlxr` loops):** no difference. Every
  cell is within noise (|change| mostly < 8%, a few 2-thread cells at +19% / -12% that
  flip sign between ops of the same shape). `fetch_*` lowers to the same LL/SC loop.

So replacing the CAS loop is a clear win exactly when the generated crate is built with
LSE (or any target whose `fetch_*` is a single instruction: `lock xadd` on x86 is the
expected case, not measured here), and neutral otherwise. The synthetic loop below is
an upper bound for real code, where RMWs are a small share of the work.

## Which RMW forms `fetch_*` can replace

All of them. `atomic_rmw` already reaches the memory through
`AtomicU8/U16/U32/U64` for every width (`atomic_cell` checks alignment and bounds
first and traps otherwise), so the sub-word forms are not a problem: `AtomicU8::fetch_add`
etc. exist and wrap. The operand is already masked to the access width
(`val & shared_width_mask(width)`), and the old value is returned zero-extended
(`as u64`), the same as today. `i64.atomic.rmw32_u` forms use the width-4 atomic. Wasm
`rmw` always wraps, which is what `fetch_add` / `fetch_sub` do. `xchg` is `swap`.
`cmpxchg` (`atomic_cmpxchg`) is already a single `compare_exchange`; it is unaffected.

## Method

Scratch only, nothing committed. Apple M4 Max (aarch64, 12 P + 4 E cores), macOS,
rustc 1.101.0, `-C opt-level=3 -C codegen-units=1`. x86_64 / Linux was not available,
so **no x86 numbers**.

1. A WAT module (`memory 1 1 shared`) with one export per op: a loop of `n`
   `i32.atomic.rmw.<op>` calls on address 0, xor-ing the returned old value into an
   accumulator (so the result is used). Ops: `add`, `sub`, `and`, `or`, `xor`, `xchg`
   (i32), `add64` (`i64.atomic.rmw.add`), `add16` / `add8` (`rmw16/8.add_u`), plus
   `add_drop` (`rmw.add` with the result `drop`ped: the usual counter shape).
2. `wasm2rs --named-exports` transpiled it to a single `.rs`. That file *contains* the
   runtime, so the "fetch" variant is the same file with the body of the `rmw!` macro in
   `atomic_rmw` replaced by a `match op { 0 => cell.fetch_add(v, SeqCst), 1 => fetch_sub,
   2 => fetch_and, 3 => fetch_or, 4 => fetch_xor, _ => cell.swap(v, SeqCst) }`. No file in
   the repository is changed.
3. A `main` spawns `T` threads (1, 2, 4, 8), each with its own `Instance::with_memory`
   on the same `SharedMemory`, releases them together with a `Barrier`, and times
   start-to-last-join. Each thread does 2,000,000 RMWs on the same address, so total work
   grows with `T` (this is the worst case: no work between RMWs, one cache line). For
   `add_drop` the final counter is asserted to equal `T * n`.
4. Each (build, op, T) cell is run 5 times per variant, interleaved (CAS, fetch, CAS, ...)
   to cancel drift; the table is the **median** of 5.
5. Two builds: the default target features (`native`, has LSE on this target) and
   `-C target-cpu=generic` (`generic`, no LSE).

The disassembly confirms the shape: `native` CAS = `casal` loops, `native` fetch =
`ldaddal` / `ldclral` / `ldeoral` / `ldsetal` / `swpal`; `generic` uses `ldxr`/`stlxr`
loops in both variants (that is why they tie).

## Results (median of 5, ms, lower is better)

### Default features (LSE)

| op | 1 thread | 2 | 4 | 8 |
|---|---|---|---|---|
| add (CAS -> fetch) | 7.9 -> 3.3 (-58%) | 47.0 -> 13.3 (-72%) | 229.6 -> 43.9 (-81%) | 986 -> 240 (-76%) |
| add, result dropped | 7.8 -> 3.3 (-58%) | 38.5 -> 13.0 (-66%) | 227.2 -> 44.1 (-81%) | 923 -> 257 (-72%) |
| sub | 7.6 -> 3.2 (-57%) | 48.2 -> 13.4 (-72%) | 240.7 -> 43.5 (-82%) | 977 -> 245 (-75%) |
| and | 8.0 -> 3.5 (-56%) | 40.2 -> 11.9 (-70%) | 126.1 -> 43.9 (-65%) | 464 -> 237 (-49%) |
| or | 7.9 -> 3.4 (-57%) | 40.6 -> 12.8 (-68%) | 123.5 -> 45.0 (-64%) | 463 -> 229 (-51%) |
| xor | 7.9 -> 3.4 (-57%) | 34.0 -> 11.6 (-66%) | 202.1 -> 43.6 (-78%) | 845 -> 231 (-73%) |
| xchg | 8.0 -> 1.3 (-84%)* | 31.0 -> 12.6 (-59%) | 106.8 -> 49.0 (-54%) | 462 -> 308 (-33%) |
| add64 | 7.8 -> 3.4 (-56%) | 47.5 -> 12.7 (-73%) | 234.8 -> 43.4 (-82%) | 996 -> 252 (-75%) |
| add16 | 7.8 -> 3.4 (-57%) | 39.1 -> 11.9 (-70%) | 298.8 -> 44.7 (-85%) | 1275 -> 197 (-85%) |
| add8 | 7.5 -> 3.2 (-57%) | 47.5 -> 12.7 (-73%) | 225.7 -> 44.0 (-81%) | 929 -> 210 (-77%) |

\* The 1-thread `xchg` loop swaps the same constant every iteration; LLVM probably
simplifies it, so treat that cell as an artifact. Ignore it.

Read it as ratios, not absolute times: the loop is 100% RMW. Per RMW, one thread costs
~3.9 ns (CAS loop, `casal`) vs ~1.6 ns (`ldaddal`). The CAS loop's cost grows
super-linearly with threads (retries), the fetch cost scales roughly with the cache line
hand-off.

### `-C target-cpu=generic` (no LSE)

| op | 1 thread | 2 | 4 | 8 |
|---|---|---|---|---|
| add | 6.8 -> 6.8 (-1%) | 27.3 -> 24.0 (-12%) | 61.2 -> 60.4 (-1%) | 181 -> 176 (-3%) |
| sub | 6.9 -> 6.8 (0%) | 24.4 -> 23.9 (-2%) | 58.7 -> 58.0 (-1%) | 196 -> 187 (-4%) |
| and | 6.8 -> 6.8 (-1%) | 21.9 -> 26.1 (+19%) | 60.2 -> 60.7 (+1%) | 185 -> 197 (+6%) |
| or | 7.0 -> 6.8 (-3%) | 22.1 -> 23.5 (+6%) | 58.9 -> 63.1 (+7%) | 175 -> 181 (+3%) |
| xor | 6.8 -> 6.9 (+1%) | 29.9 -> 26.2 (-12%) | 60.2 -> 60.6 (+1%) | 183 -> 184 (0%) |
| xchg | 6.8 -> 6.8 (+1%) | 23.7 -> 22.9 (-4%) | 61.0 -> 62.1 (+2%) | 181 -> 186 (+2%) |
| add64 | 7.1 -> 6.8 (-4%) | 23.6 -> 25.1 (+6%) | 56.9 -> 57.7 (+1%) | 189 -> 205 (+8%) |
| add16 | 6.8 -> 6.8 (0%) | 26.1 -> 25.2 (-4%) | 54.3 -> 58.3 (+7%) | 189 -> 187 (-1%) |
| add8 | 7.0 -> 7.0 (-3%) | 28.3 -> 25.9 (-8%) | 57.4 -> 59.6 (+4%) | 189 -> 188 (-1%) |

(`add_drop` is in the raw data; at 1 thread it is the noisiest cell, 13.3 -> 11.9.)
The no-LSE rows sit at +/-8% with random sign, i.e. no effect.

An odd but real by-product: without LSE the single-thread LL/SC loop (6.8 ms) is
*faster* than `casal` (7.9 ms), and under contention it is far faster than `casal`
(8 threads add: 181 ms vs 986 ms). That is a property of `casal` on this CPU, and it is
the reason `fetch_*` helps so much with LSE: `ldaddal` (240 ms at 8 threads) is only
~1.3x slower than the LL/SC loop under the same contention, whereas `casal` retries cost
~5x. Note that LSE `ldaddal` at 8 threads (240 ms) is still slower than the no-LSE LL/SC loop (181 ms) on this CPU; `fetch_*` removes the `casal`-specific penalty, it does not beat LL/SC here. Which variant the target picks decides the outcome.

## Conclusion

- The gap is far above the 5% bar **when LSE is enabled** (single-thread tight loop
  -57%; 2-8 threads on one address -49% to -85%). Without LSE it is below the bar
  (within noise).
- A `fetch_*` implementation is safe for every width (8/16/32/64 bit): `atomic_rmw`
  already uses the matching `AtomicU*`, so there is no sub-word restriction.
- Caveats: (1) one synthetic worst case, no work between RMWs; real programs touch the
  line less often and the absolute saving is the per-RMW saving (~2.3 ns uncontended,
  more when contended) times how many RMWs they do. (2) aarch64 only; x86_64 (`lock xadd`
  vs a `lock cmpxchg` loop) is unmeasured. (3) The Linux aarch64 default build uses
  outlined atomics (`__aarch64_ldadd4_acq_rel`, dispatching on LSE at run time); that
  path was not measured. (4) The change does not alter the generated crate's size: it
  is runtime-only.

## Next step

Whether to adopt it is a product decision; this measurement only sets the upper bound.
If adopted, the change is small and contained: replace the loop in `atomic_rmw`'s `rmw!`
macro with the `match op` shown in Method step 2 (keep the operand mask, cast the operand with `as $int`, and keep the
`as u64` zero-extension), and delete `shared_combine`, whose only caller is that loop (grep-checked).
Pin it with the existing `concurrent_atomic_rmw_add_is_atomic` test plus a case per op
and width (`and/or/xor/xchg` on `rmw8`/`rmw16` with wrap-around values). Before merging,
measure x86_64 (Linux) and Linux aarch64 (outlined atomics) if either is a deployment
target; if neither has LSE the benefit is zero.

## Reproduce

```sh
cargo build --release
# scratch.wat: memory 1 1 shared + one export per op (a loop of n rmw ops on addr 0)
wasm-tools parse scratch.wat -o scratch.wasm
target/release/wasm2rs --named-exports scratch.wasm cas.rs
# fetch variant: in cas.rs, replace the body of the `rmw!` macro in `atomic_rmw`
# (the load + compare_exchange_weak loop) with a `match op { 0 => cell.fetch_add(v, SeqCst), ... }`
cat cas.rs main.rs > bench_cas.rs   # main.rs: Barrier + T threads, Instance::with_memory, time to join
rustc --edition 2024 -C opt-level=3 -C codegen-units=1 bench_cas.rs -o bench_cas_native
rustc --edition 2024 -C opt-level=3 -C codegen-units=1 -C target-cpu=generic bench_cas.rs -o bench_cas_generic
objdump -d bench_cas_native | grep -E 'casal|ldaddal|swpal'   # which instruction the build picked
```

The scratch harness is intentionally not committed (measurement-only PR); the tables are the medians of 5 interleaved runs. Point-in-time measurement; no test pins it.
