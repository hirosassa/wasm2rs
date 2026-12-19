# Hot/cold function splitting (#494)

Goal: cut LLVM time for huge outputs (the Python and JS components) at `-C opt-level=1` without
paying for it at run time. Since #331/#488 both components build (Python 185-196 s, JS 345 s);
this is about making them cheaper still.

## Measurements (Python, componentize-py 0.25.1, 18 MB, 13 571 functions, 1.26 M lines)

`rustc -C opt-level=1` on the generated `program.rs` (default `--split-dispatch=512`), Apple
Silicon, one run each, `rustc` only (no transpile, no `wasm2rs-wasi` build).

| variant | toolchain | build | peak RSS |
|---|---|---|---|
| baseline | stable 1.100.1 | 185 s | 7.6 GB |
| `#[cold] #[inline(never)]` on every function | stable | 208 s | 7.6 GB |
| `#[cold] #[inline(never)]` on the 7 162 functions of at most 40 lines | stable | 220 s | 7.6 GB |
| baseline | nightly 1.102 | 171 s | 9.1 GB |
| `#[optimize(size)]` on every function | nightly | 105 s | 9.0 GB |
| `#[optimize(none)]` on the 7 162 small functions | nightly | 159 s | 9.0 GB |
| `#[optimize(none)]` on every function | nightly | 69 s | 9.0 GB |

Findings:

- **Stable attributes do not help.** `#[cold]` and `#[inline(never)]` only change inlining and
  block placement; LLVM still runs every pass over every body, and the extra calls make it
  slower (+12-19%). `-C opt-level` is per crate on stable; there is no per-function level.
- **A separate crate does not help either.** `Instance<H>` and every function method are generic
  over the host `H`, so they are only compiled (at the opt level of the crate that instantiates
  them) where `Glue<WasiHost>` is named. Splitting the source into a crate changes nothing about
  where LLVM runs.
- **`#[optimize(size)]` / `#[optimize(none)]` (nightly, `feature(optimize_attribute)`) is the
  only per-function knob.** The cost is in the optimizer, not in the front end: peak RSS does
  not move.
- **The signal has to be a profile.** `call-graph reachability from exports` is useless for an
  interpreter: every function is reachable through the indirect-call table. A static size cut
  is weak too: functions of at most 40 lines are about half the functions but 1.5% of the lines
  (`optimize(none)` on them: -7%), and functions without a loop are 5% of the lines. The hot
  functions of the Python profile below are all loops, from 5 to 15 849 lines.

## Profile-driven split (Python, `fib(27)` + a 3 M-iteration loop)

The hot set is the functions that appear in a `sample(1)` of the `opt-level=0` binary (26
functions; 7 with self time; one is the 15 849-line eval loop). Every other function gets
`#[optimize(...)]`. Nightly, same `rustc` setup as above; run time is the median of 3 runs of
the built binary (a few runs were slower by about 0.5 s from machine noise).

| cold functions | build | peak RSS | run time |
|---|---|---|---|
| none (baseline) | 180 s | 9.0 GB | 0.71 s |
| `optimize(size)` | **105 s (-42%)** | 9.0 GB | 0.70 s |
| `optimize(none)` | 101 s (-44%) | 9.0 GB | 0.71 s |
| `optimize(size)` on every function | 118 s (-35%) | 9.0 GB | 1.27 s (+78%) |

So with a matching profile the cold functions cost nothing and the eval loop keeps full
optimization; naive "everything small" costs 78%. `size` and `none` build equally fast once the
hot set is excluded (the remaining time is the hot eval loop), so `size` is used: it keeps
cold code reasonably fast if the profile misses a path.

Caveat: the profile is of one workload. A function missing from it runs at `optimize(size)`
speed, never incorrectly.

## End to end with `--hot-funcs` (nightly, `--cfg wasm2rs_cold_opt`)

The flag below, `rustc +nightly -C opt-level=1`, a `fib(27)` + 3 M-iteration loop component per
language, the hot list from one `sample` of the `opt-level=0` build (Python 26 functions, JS 14).

| component | | build | peak RSS | run time |
|---|---|---|---|---|
| Python (13 571 functions) | no list | 180 s | 9.0 GB | 0.71 s |
| | `--hot-funcs` | **103 s (-43%)** | 9.2 GB | 0.70 s |
| JS (jco, StarlingMonkey, 2 M lines) | no list | 320 s | 12.9 GB | 1.02 s |
| | `--hot-funcs` | **200 s (-38%)** | 12.7 GB | 1.02 s |

**Peak RSS does not move**, so a build that is out of memory stays out of memory. The memory is
in `rustc` itself (MIR, LLVM IR for the whole crate), not in the optimizer; that is a different
problem (very large functions and one huge crate), measured in [rustc-memory.md](rustc-memory.md)
(#499).

## Design

An opt-in profile, PGO style, and no static heuristic (none of them selects enough):

- `TranspileOptions::hot_funcs: Option<Vec<u32>>` and `--hot-funcs=<file>`: the functions that
  stay fully optimized. `None` (the default, and without the flag) generates exactly what it did
  before. With a list, every defined function not in it, with the parts and the `_tc` companion of
  its dispatch, is emitted with `#[allow(unexpected_cfgs)] #[cfg_attr(wasm2rs_cold_opt,
  optimize(size))]`. An index that names no function is ignored. It also works with `--component`
  (the indices are those of the generated `funcN` names of the program module).
- `optimize(size)` is not stable, so **the saving exists only on a nightly `rustc`**; a stable
  build compiles the same output (the cfg is unset) and gets nothing. Whoever builds the output
  provides what the attribute needs, because the generated source may be a module, where an inner
  `#![feature]` is an error: pass `--cfg wasm2rs_cold_opt` to `rustc` and put
  `#![cfg_attr(wasm2rs_cold_opt, feature(optimize_attribute))]` at the crate root. The generator
  never writes either.

### Getting the list

The list is the functions that run in your workload; the rest is cold.

#### Exact profile: `--profile-funcs` (#500)

Transpile the program once with `--profile-funcs` (`TranspileOptions::profile_funcs`). Every
defined function then sets a flag on entry (one relaxed byte store into a module-level `static`,
shared by every instance and thread; also for a module without state), and the generated
`pub fn wasm2rs_profile_hot_funcs() -> String` returns the functions that ran as a `--hot-funcs`
file (one full function index per line). It is exact (a function that ran for a microsecond is
in it), needs no symbols, so the build can use any `-C opt-level` and any platform, and costs
nothing measurable: a recursive `fib(42)` through `call_indirect` (433 M calls) ran in the same
time with and without it at `opt-level` 1 and 3 (0.86 s and 0.75 s, within noise).

- With `wasip2_run`, set `WASM2RS_PROFILE_OUT=<file>`: the program is built with the flag and
  writes the list when the process ends, however it ends (`proc_exit`, a trap's exit code 134,
  the end of `main`):
  `WASM2RS_PROFILE_OUT=hot.txt cargo run --release --example wasip2_run -- app.wasm`.
- With `wasip2_serve`, set `WASM2RS_PROFILE_OUT=<file>` too. A server ends on a signal, which
  runs no `atexit` handler, so **SIGINT/SIGTERM writes the list once and exits 128 + the signal**
  (Ctrl-C, `kill`). It covers every request served up to then (the profile is process-wide and
  accumulates; there is no per-request dump). Unix only. Send the workload's requests, then
  stop the server: `WASM2RS_PROFILE_OUT=hot.txt cargo run --release --example wasip2_serve -- app.wasm`.
- In your own program, call `wasm2rs_profile_hot_funcs()` where the workload is done. A guest
  that ends through `std::process::exit` (the generated `wasi_proc_exit`, and a host's
  `wasi:cli/exit`) never returns to your code: register the dump with C's `atexit` (see
  `PROFILE_HOOK` in `examples/wasip2_run.rs`), which `exit` runs.
- Several workloads: `cat a.txt b.txt | sort -u > hot.txt`; duplicate lines are fine.
- **`--profile-funcs` and `--hot-funcs` cannot be combined** (transpile fails): the first
  makes the list, the second uses it, in a second transpile of the same input. Function indices
  must come from the same input and the same linking, so profile the exact `.wasm` you give
  to `--hot-funcs`.
- Threads: the flags are shared, so threads that run the same function write the same cache
  line; a threaded profile run can be slower than the real one. It is a collection run, not a
  timing run. Checking the flag before storing was measured and is worse (+30-50% on a
  call-bound `fib`, single-threaded) than the plain store.
- Not recorded: the `cont_step_func*` functions of stack-switching output (they are not marked
  cold either).

#### With a sampling profiler

Needs no new transpile option (macOS `sample`; on Linux use `perf record` + `perf report`, or
any profiler that prints the symbols), but only sees functions that were on a stack when
sampled:

1. Build the program once without optimization so the symbols survive and it builds in a minute:
   `WASM2RS_EXAMPLE_OPT_LEVEL=0 WASIP2_WORK_DIR=work cargo run --release --example wasip2_run -- app.wasm`
   (for a library or a core module, `rustc -C opt-level=0` on your own crate).
2. Run the workload you care about and sample it while it runs:
   `./work/program x & sleep 1; sample $! 10 -file prof.txt`
3. Take every function that appears on a stack:
   `grep -oE 'func[0-9]+' prof.txt | sort -u > hot.txt` (`funcN_partK` and `funcN_tc` count as
   `funcN`; a line is an index or a name, `#` starts a comment).
4. `wasm2rs --component --hot-funcs=hot.txt app.wasm > program.rs`, then
   `rustc +nightly --cfg wasm2rs_cold_opt -C opt-level=1 ...`.

A workload that misses a path leaves its functions at `optimize(size)` speed (slower, never
wrong), so profile everything that has to be fast.

Not marked: the `cont_step_func*` functions of stack-switching (typed continuations) output, which
are emitted on their own path.

### Status

#494 is only partly met: build time is down by 38-43% for the Python and JS components at
`opt-level=1` with no measured run-time cost, but only on nightly, only with a profile, and the
peak RSS is unchanged.
