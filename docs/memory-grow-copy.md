# Copying in `memory.grow` (measurement)

Question: the `memory.grow` helper reserves with `try_reserve_exact`, so a loop that grows
one page at a time asks the allocator to reallocate on every call. Is that an O(n^2) copy,
and would an amortized `try_reserve` (falling back to the exact one) be faster?

## Answer

**Not worth changing.** On macOS and on Linux (glibc) large reallocations move pages
without copying them in proportion to the size, so the gain is small: a few milliseconds
in the short runs, and about 20% in the worst Linux runs. The amortized version can
double the reserved address space. No code change.

## Method

- A module exporting `memory.grow`, transpiled with `--named-exports`; a second copy of
  the output with `try_reserve_exact(extra)` replaced by
  `try_reserve(extra)` + exact fallback. Built with `rustc -C opt-level=3`.
- 1 page at a time, 1024 / 4096 / 16384 times (64 MiB to 1 GiB), 3 runs each, one process
  per run.
- "pair": two instances grown in turn, so that neither can simply be extended in place
  (16384 means 1 GiB each).
- macOS: Apple M4 Max, peak footprint and maximum RSS from `/usr/bin/time -l`.
  Linux: a GitHub-hosted x86_64 runner, glibc 2.43, `VmHWM` / `VmPeak`.
- "moves" counts the calls after which the buffer had a new address.

## Results (typical of 3 runs)

macOS:

| run | grows | exact: time, moves, peak footprint | amortized |
|---|---|---|---|
| single | 1024 | 7 to 13 ms, 1, 67 MiB | 5 to 7 ms, 1, 67 MiB |
| single | 4096 | 13 to 17 ms, 1, 259 MiB | 11 to 12 ms, 1, 259 MiB |
| single | 16384 | 45 ms, 1, 1027 MiB | 44 ms, 1, 1027 MiB |
| pair | 1024 | 12 ms, 45, 137 MiB | 9 ms, 21, 136 MiB |
| pair | 4096 | 25 ms, 97 to 98, 410 to 438 MiB | 23 ms, 25, 521 MiB |
| pair | 16384 | 96 ms, 126 to 139, 1810 to 1862 MiB | 92 ms, 29, 2058 MiB |

Linux:

| run | grows | exact: time, moves, VmHWM, VmPeak | amortized |
|---|---|---|---|
| single | 1024 | 22 ms, 10 to 16, 66 MiB, 67 MiB | 22 ms, 10, 66 MiB, 131 MiB |
| single | 4096 | 88 ms, 12 to 14, 258 MiB, 259 MiB | 87 ms, 12, 258 MiB, 515 MiB |
| single | 16384 | 355 ms, 14 to 26, 1026 MiB, 1027 MiB | 347 ms, 14, 1026 MiB, 2051 MiB |
| pair | 1024 | 45 ms, 23 to 37, 130 MiB, 131 MiB | 43 ms, 16, 130 MiB, 259 MiB |
| pair | 4096 | 179 ms, 25 to 35, 514 MiB, 515 MiB | 174 ms, 18 to 19, 514 MiB, 1027 MiB |
| pair | 16384 | 716 to 844 ms, 38 or 673, 2050 MiB, 2051 MiB | 692 to 700 ms, 21, 2050 MiB, 4099 MiB |

## Reading

- The number of moves stays far below the number of grows, and a move is cheap: in the
  macOS pair run the buffers add up to about 25 GiB over all moves, yet the run takes 96 ms,
  so the data cannot have been copied. glibc serves large blocks with `mmap` and resizes
  them with `mremap`, which moves page mappings. The Linux runs that moved 673 times
  were about 20% slower than the amortized ones; that is the largest difference seen.
- The time is dominated by the pages that `resize` zeroes, which both versions do.
- Amortized growth leaves up to as much spare capacity as the memory's length. It is not
  touched (resident size is the same on Linux), but it is reserved and counts against
  `ulimit -v` and strict overcommit, and on macOS the pair runs peaked higher.
- Not measured: other allocators (musl, Windows, a host's custom global allocator), where
  `realloc` may really copy.
