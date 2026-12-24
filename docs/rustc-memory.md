# Peak memory of `rustc` on huge outputs (#499)

The Python (componentize-py, 1.9 M lines) and JS (jco, 1.97 M lines) components need 9 and 13 GB
of `rustc`. `--hot-funcs` (#494) cut LLVM time by 40% and left that number alone. This is where
the memory is, what `--outline=N` takes out, and what it does not.

## Where the peak is

Apple Silicon, `rustc +nightly 1.102`, one run each, `peak memory footprint` of `/usr/bin/time -l`
(the resident size of a run is misleading: macOS compresses pages when several builds run
at once, which showed up as 7.7 GB for runs that need 8.9 GB). Python, `-C opt-level=1`.

| stopped after | peak |
|---|---|
| parse (`-Z parse-crate-root-only`) | 2.3 GB |
| expansion and name resolution (`-Z no-analysis`) | 2.9 GB |
| analysis (`-Z no-codegen`: type check, MIR build, borrowck) | **8.9 GB** |
| the whole build | 9.0 GB |

- **The peak is in the front end, not in LLVM.** `-C opt-level=0`, `-Z no-codegen`,
  `-C codegen-units=1/4/16`, `-Z inline-mir=no`, `-Z mir-opt-level` and `#[optimize(..)]` all
  leave it at 8.8-9.0 GB. (Output in one module is one codegen unit anyway: JS at `codegen-units`
  2/4/16 took 310 s and 12.8-13.1 GB each.)
- **Memory is about 3.5 KB per source line (4.4 KB for JS), except in huge functions.** Replacing
  the bodies by `loop {}` (so the rest of the front end is unchanged):

  | stubbed bodies (Python) | lines left | peak |
  |---|---|---|
  | none | 100% | 8.94 GB |
  | the one 25 039-line function | 98% | **6.61 GB** |
  | the 14 of 5 000+ lines | 92% | 6.22 GB |
  | the 94 of 1 000+ lines | 79% | 5.72 GB |
  | the 1 217 of 200+ lines | 46% | 4.30 GB |

  Past 1 000 lines a function costs 12 KB per line instead of 3.5: `rustc` keeps dataflow state
  of about *locals x basic blocks* while it borrow-checks one body. The 25 039-line function is
  `__wasm_apply_data_relocs`, 25 038 straight-line stores; its MIR has 146 000 locals (6 per
  statement: every sub-expression and `&mut *self` reborrow is one) and 71 000 blocks (every
  `wrapping_add` and `r32` call ends one), and it alone makes up 2.3 GB.
- **JS has no such function.** Its largest bodies are flattened state machines
  (`loop { match pc { … } }`, 9 300 lines, 285 loops), the front end is 8.0 GB, and the other 5 GB
  of its 13.0 GB are LLVM on top of the 9 GB `rustc` holds by then. Stubbing the 265 functions of
  1 000+ lines (33% of the lines) takes the front end from 8.0 to 5.3 GB, which is the linear
  cost above, not a transient.

## `--outline=N`

Runs of sibling statements of a function body longer than `N` lines move into immediately-called
closures of about `N` lines (`let () = (|| { … })();`). A closure is a body of its own, so the
dataflow state is per closure; LLVM inlines a closure that is called once. Opt-in; `0` (the
default) is the output as before, byte for byte (pinned by a test).

- A branch out of a closure (`break`/`continue`/`br_table` to a label outside it) and a function
  `return` go back through its result: `Ok(code)` (`0` = fell through) or `Err(result)`, then a
  `match` that re-issues them. Closures nest; a branch out of two closures is passed on by both.
- A run is not outlined when it holds a `try`, when a `let` in it is used after it (the closure
  would hide the binding), when the `let` outlives a closure (its uses are more than `2N` lines
  away), or when it is the last node of its body (a body ending in `return` or a trap diverges
  there, which `rustc` would no longer see through a closure).
- Not applied to a flattened dispatch (a `loop { match pc }`, its parts), a function with tail
  calls, a continuation step function, or a function `--hot-funcs` keeps fully optimized.
- Fuel and epoch checks stay at function entry (once; skipped for a function with no loop and no call) and at each loop iteration; both are
  ordinary statements of the body. Typed traps, `--split-dispatch` and the other options are
  unaffected (tests: `tests/it/outline.rs`).

### What it buys

Python component, `rustc +nightly`, footprint (`rustc` only):

| | baseline | `--outline=1000` |
|---|---|---|
| analysis only (`-Z no-codegen`) | 8.94 GB | **6.78 GB (-24%)** |
| `-C opt-level=0`, whole build | 8.95 GB, 47 s | **7.37 GB (-18%)**, 46 s |
| `-C opt-level=1`, whole build | 8.96 GB, 172 s | 8.32 GB (-7%), 182 s |

At `opt-level=1` the front end still holds 6.8 GB when LLVM starts, so the whole build is bound
by that plus LLVM, not by the analysis transient. **JS gains nothing** (`opt-level=1`: 13.05 ->
13.20 GB, 311 -> 328 s; `opt-level=0`: 8.90 -> 9.12 GB): its memory is linear in the lines, in
bodies that are flattened or whose `let`s live too long to chunk.

| N (Python, `-Z no-codegen`) | 100 | 200 | 400 | 1000 | 2000 | 4000 |
|---|---|---|---|---|---|---|
| peak | 7.74 GB | 7.17 GB | 7.10 GB | 6.74 GB | 6.63 GB | 6.67 GB |

A smaller `N` makes more closures, and each adds MIR (captures, the result `match`); 1 000-2 000
is where it stops paying. **Recommended: `--outline=1000`.** Almost all of the gain is the one
straight-line function; the rest of the 1 000+ line functions (5.72 GB if they were free) are
mostly flattened, which this does not touch.
`--split-dispatch` below 512 does not help either (128: 7.09 GB with `--outline`, 9.41 GB
without; the part functions' state structs cost more than the smaller bodies save).

### Run-time cost

Python, `fib(27)` + a 3 M-iteration loop, median of 5 runs, the same build with and without
`--outline=1000`:

| | baseline | `--outline=1000` |
|---|---|---|
| `-C opt-level=1` | 0.764 s | 0.752 s |
| `-C opt-level=0` | 11.11 s | 11.19 s (+0.8%) |

No cost: the outlined functions are initialisers that run once, and the hot loop is a flattened
function. At `opt-level=0` a closure is not inlined and the locals it captures are reached
through a reference, so a *hot* nested function would pay for it; list such a function in
`--hot-funcs` and it is not outlined.

## Differential check

`FUZZ_OUTLINE=N` makes `fuzz-diff` transpile with `--outline=N` (see
[differential-fuzzing.md](differential-fuzzing.md)); with `N = 2`, which outlines even the short
bodies `wasm-smith` makes, seeds 0-299 agree with wasmtime in the profiles base (279 match, 21 skip),
exceptions (281, 19), multi-table (277, 23), memory64 (277, 23), simd (281, 19), tail-call (271, 29)
and multi-memory (276, 24): the same counts as without `--outline`, no mismatch and nothing that
does not compile. (The first run of `exceptions` found a `try` dispatch split across a closure and
a name used only inside a `try`; both are fixed and pinned.)

## One dispatch `match` per signature (#503)

`call_ref_t{ti}` (the `call_indirect` dispatcher of function type `ti`) is a `match` with one arm
per function of that signature in the table. A language runtime has hundreds of types of one
signature: componentize-py has 457 `call_ref_t` in 48 signatures, each of the 148 `(i32, i32) ->
i32` ones with the same 2 146 arms, **443 000 of the 1.89 M lines**. Arms cost about 6 KB of
`rustc` memory each (typeck and MIR of a `match` with thousands of calls), more than the 3.5 KB of
an average line. Types with the same signature and the same targets (and the same call-depth
guard / `_tc` variant) now share the arms: the first keeps them, the others keep only their own
host arm (it names its own type) and forward everything else to it. The `Imports` trait and the
public `call_ref_t{ti}` methods are unchanged. This changes the default output (not byte for
byte), but only where two types match; a module without such types is as before (pinned by
`tests/it/dispatch_targets.rs`, `tests/it/dispatch_dedup.rs`).

| Python component (`rustc +nightly`, footprint) | before | after |
|---|---|---|
| lines of the generated source | 1 890 812 | 1 456 570 (-23%) |
| analysis only (`-Z no-codegen`) | 8.94 GB, 36 s | **6.36 GB (-29%)**, 27 s |
| `-C opt-level=1`, whole build | 8.97 GB, 171 s | **6.87 GB (-23%)**, 156 s |
| with `--outline=1000`, analysis only | 6.78 GB | **5.26 GB** |

A forwarding method is one more call (and native stack frame) on an indirect call of a type that is not the first of its group; `-C opt-level=1` inlines it, at `opt-level=0` it is a real frame (run-time cost not measured). With `--call-depth-limit` the counter is entered once, by the forwarder.

JS has 59 types in 44 signatures (12 949 lines, 0.7%): unchanged (7.94 GB analysis).

## Measured, not done (#503)

Estimated with text transformations of the generated source of the two components (footprint, one
run each); none of them is in the generator.

- **Flattened state machines (JS).** Replacing the 89 functions with a `'sm: loop` (278 531 lines,
  14%) by `loop {}` takes the analysis from 7.94 to 6.60 GB: 4.8 KB per line, the same as any other
  line, so chunking them could win a third of that at best (about 0.5 GB), not the 3-4 GB the
  1 000+ line functions' 12 KB/line suggested. Not worth a design of its own.
- **Several `mod`s do not give several codegen units.** One `mod` per 1 000 functions, Python
  `-C opt-level=1`: 163 s against 171 s, 8.97 GB. `rustc` names the codegen unit of a method after
  the module of its *self type* (`Instance`), so every method lands in one unit wherever its
  `impl` is written (a free function in a sibling `mod` does land in its own unit). This is what
  `--cgu=N` below works around.
- **Fewer MIR locals per line**: not measured. Most of them are the compiler's (the `&*self`
  autoref, the result and the block of each `wrapping_add` / `r32` call), not the `let vN` of the
  text (198 000 of 1.9 M lines). Replacing `.wrapping_add(..)` by `+` would remove calls from the
  MIR but changes the result under `-C overflow-checks`, which the user of the output sets.
- **Front end in other crates**: by the stub tables above a crate with half of the functions needs
  about half of the front end; done as `--split-crates` below.

## `--cgu=N`: one codegen unit per `mod` (#503)

Opt-in (`TranspileOptions::cgu`); `0`, the default, is the output as before, byte for byte
(`tests/it/cgu.rs`). A stateful module's functions are emitted as free functions
`fn funcN<H: Imports>(__inst: &mut Instance<H>, ..)` in `mod cgu_{k}` of `N` functions (in a split
output each chunk file already is a module and holds its functions this way), and `Instance::funcN`
stays as an `#[inline]` forwarder, so the API, the dispatch methods and the exports do not change.
The memory helpers (`r32`, `w32`, the table and memory accessors) are `#[inline]` too, so each unit
gets a copy instead of a call into the one unit that holds them. A function's `--hot-funcs`
attributes, `--fuel`/`--epoch` checkpoints, typed traps, tail calls (`_tc`), flattened and split
dispatches (`_partK`), `--outline` and continuations are as without it (tests in `tests/it/cgu.rs`;
`FUZZ_CGU=2` in `fuzz-diff`, seeds 0-299 of the seven profiles: the same match/skip counts as without
it, no mismatch). A stateless module is not changed (its functions are free already).

Build, Apple Silicon, `rustc +nightly`, footprint, one run each (the dispatch dedup above is in both):

| | plain | `--cgu=500` |
|---|---|---|
| Python, `-C opt-level=1` | 155 s, 6.92 GB | **46 s (-70%)**, 6.62 GB |
| Python, `-C opt-level=0` | 34.5 s, 6.39 GB | 31.3 s, 6.57 GB (+3% memory) |
| JS, `-C opt-level=1` | 313 s, 12.6 GB | **82 s (-74%)**, 11.7 GB |
| JS, `-C opt-level=0` | 55.7 s, 8.85 GB | 47.7 s, 8.74 GB |

The CPU time is the same (Python O1: 161 s user plain, 148 s with `--cgu`): LLVM runs on the cores
that were idle. The front end is not changed, so the Python peak (6.9 GB) is still the front end
plus LLVM, and a machine with fewer cores gains less. `N` hardly matters because `rustc` merges the
modules into `-C codegen-units` (16) units: Python O1 build 43.9 s at `N = 100` (7.17 GB), 45.7 s at
500, 54.6 s at 2 000 (6.64 GB).

Run time, Python `fib(27)` and a 3 M-iteration loop (`componentize-py` 0.25.1, median of 5
interleaved runs, the same source with and without `--cgu=500`):

| | plain | `--cgu=500` |
|---|---|---|
| `-C opt-level=1` `fib(27)` | 0.145 s | 0.146 s (+0.7%) |
| `-C opt-level=1` loop | 0.765 s | **0.789 s (+3.1%)**, ranges do not overlap |
| `-C opt-level=0` `fib(27)` | 2.184 s | 2.187 s (+0.1%) |
| `-C opt-level=0` loop | 12.30 s | 12.37 s (+0.6%, inside the noise) |

A call across two units does not inline, so a hot path that spans units pays: 3% on the CPython
loop at `opt-level=1`, the same cost class as `--split-dispatch` (5-6%). `N = 100` and `2 000` give
the same +3.5%. JS run time was not measured (no benchmark component). **Recommended: `--cgu=500`
when the `opt-level=1` build time matters more than a few percent of speed; leave it off for a
build that is run for a long time.**

## Where the JS front end's 8 GB goes (#512)

JS component (jco, `wasip2_run` program, 1 967 147 lines, 117 MB, 13 831 functions), `rustc
+nightly 1.102`, `-Z no-codegen`, footprint, one run each. Text transformations of the generated
source, none of them is in the generator.

| variant | peak |
|---|---|
| as generated | 8.08 GB, 45 s |
| parse only / no analysis | 2.55 / 3.19 GB |
| every function body `loop {}` (the floor) | 2.79 GB |
| 1 function in 2 stubbed (about half the lines) | 5.10 GB |
| 3 functions in 4 stubbed | 3.65 GB |
| the 373 053 `self.r32/r8u/r8s/r16u/r16s(..)` calls replaced by `0i32` | 6.49 GB (-1.6 GB) |
| the 234 118 `self.w32/w16/w8(..)` calls replaced by `()` | 6.76 GB (-1.3 GB) |
| all 728 439 `self.r*/w*(..)` calls made on a `Copy` unit struct instead of `self` | 7.57 GB (-0.5 GB) |
| 42 009 adjacent `let vN = e; use(vN)` inlined | 7.72 GB, but 5 871 borrow errors (two-phase borrows) |

- **The cost is the call, not the borrow of `self`.** A memory helper call costs about 4.5 KB;
  making it not borrow `self` at all (no reborrow, no loan) saves 0.7 KB of that. Fewer `&mut *self`
  reborrows is not a lever. The calls cannot go away either: a helper is the bounds check.
- **Inlining the `let vN` temporaries does not work**: the 269 000 `let`s are what keeps nested
  `self.f(self.r32(..))` from a second mutable borrow; inlining only the adjacent ones (42 000)
  already breaks 5 871 sites and saves 0.4 GB at best.
- **The front end is linear in the bodies.** 2.8 GB are the module itself (AST, signatures,
  dispatch); 5.3 GB is 2.7 KB per body line. Half of the functions give 5.1 GB, a quarter 3.65 GB:
  a crate with 1/k of the functions needs about `2.8 + 5.3 / k` GB if it also has to read the whole
  source, less if it holds only its own part.
- `wrapping_add`/`wrapping_sub` (275 000 calls) were not measured: the replacement by `+` changes
  the result under `-C overflow-checks` anyway.

## `--split-crates=N`: the front end in several `rustc` processes (#512)

Opt-in (`wasm2rs --split-crates=N`, `wasm2rs::split_crates`); without it nothing changes (the
default output is the same, pinned by `tests/it/split_crates.rs` and the existing `--cgu` tests).
It takes the text of a `--cgu` output of a stateful module and writes it as crates:

| crate | holds |
|---|---|
| `wasm2rs_core` | the `Imports` trait, `Instance` with its fields and memory/table helpers, `trait Funcs` (one associated function per function of the module and per `call_ref_tN` dispatcher) |
| `wasm2rs_part{k}` | a share of the functions (about `1/N` of the estimated cost, see below; in module order), each `fn funcN<H: Imports, F: Funcs<H>>(__inst, ..)`; a call is `F::funcM(__inst, ..)` |
| `wasm2rs_top` | `struct Top` implementing `Funcs` (the part of each function, the dispatchers), `trait Api` (`new`, the exports, `funcN`: the methods that need the functions) and what followed the functions (the glue of a component) |

The call graph has cycles, so the parts cannot depend on each other; they go through `F`, and
`Top` is the `F` of every call, so each call is static again once the top crate instantiates the
generic code (everything is generic over the host already, so the code was instantiated by the
user's crate before as well). The parts need the core only and build in parallel; the CLI writes
`build.sh`. Changes visible to a user: `Instance::new`, the exports and `funcN` are methods of
`Api` (`use` it where they are called), and the output is a directory.

### Which function goes to which part (#582)

The parts used to be runs of `1/N` of the *lines*, which is not an even share of `rustc` time
and memory: the cost of a function is superlinear in its size (the dataflow state of the borrow
checker is about locals x blocks). On the GoogleSQL module (2.36 M lines, `--call-depth-limit=1800
--split-crates=8`, `-C opt-level=0`, `rustc` only, one run each, parts built one after the other)
part 6 held a 92 923-line flattened dispatch and took 37.8 s and 5.3 GB (that function alone:
28.6 s and 4.2 GB; with its body stubbed to `loop {}` the part is 9.3 s and 1.1 GB), part 2 held
three of 17 000 to 56 000 lines and took 21.2 s and 3.0 GB, and the other six parts 5.8-9.4 s and
1.0-1.4 GB. The critical path (core + the slowest part + top) was 58.8 s.

Now the functions are dealt out greedily: the most costly first, each to the part with the least
cost so far (the longest-processing-time rule), the cost of a function of `n` lines being
`n + n^2 / 10 000` (it matches the stubbing measurements above). The heaviest part is at most the
mean plus the heaviest function; the result depends on the sizes only, and the functions of a
part keep their order in the module. On the module above:

| | slowest part | critical path |
|---|---|---|
| lines in runs (before) | 37.8 s | 58.8 s |
| by estimated cost | 28.5 s (the 93 000-line function alone) | 49.7 s |
| by estimated cost, `--split-dispatch=512` | 16.2 s | 37.3 s |

The cost formula is fitted to this one module at `-C opt-level=0` (and the times are of parts built
one after the other; `build.sh` runs them in parallel, where memory and core contention matter), so
it is an estimate, not a model of `rustc`. Moving one function can reshuffle many others between
parts (the parts are no longer runs of the module), so a part's text is not stable across small
changes of the input.

A function is never cut, so the biggest one bounds the critical path: only `--split-dispatch`
(a flattened dispatch) or `--outline` (a plain body) make it smaller. `--split-crates` does not
turn `--split-dispatch` on; the last row is what it gives together with the balancing.

Do not turn `--split-dispatch` on for a production (optimized) build: it is an opt-in for a dev (`opt-level=0`)
build that wants build time and memory first (#582). On the GoogleSQL module `--split-dispatch=512`
takes the `opt-level=0` part builds from 52 s to 42 s (-19%) and the peak from 4.45 to 3.49 GB,
but the run time of a release build (the pinned v0.4.0 wasm) gets much worse: parse about 2x,
format about 4x, analyze +8-12% (the same for `N` = 256, 512, 1024 and 2048). `N = 4096` costs
nothing at run time (+1%), but the `opt-level=0` part builds take 121 s instead of 52 s (about
2.3x) and the memory does not improve. The `opt-level=3` build of the final crate takes 26-29
minutes with or without it.

Apple Silicon, `rustc +nightly 1.102`, `-C opt-level=1`, footprint, one run each, the JS
component (jco, `--cgu=500`, 13 003 functions, 1.97 M lines) and the Python one (componentize-py,
1.50 M lines):

| | one source | `--split-crates=4` |
|---|---|---|
| JS, the parts (parallel) | | 2.3 / 2.1 / 2.0 / 2.3 GB, 9-14 s each |
| JS, the top (`rustc` that instantiates everything, links) | | 7.4 GB, 94 s |
| **JS, the largest `rustc`** | 12.0 GB, 81 s | **7.4 GB (-38%)** |
| JS, `--split-crates=8` | | parts 1.0-1.3 GB, top 8.3 GB (noisy, one run) |
| Python, the parts | | 3.8 (the 25 000-line function) / 1.5 / 1.3 / 1.4 GB |
| Python, the top | | 4.3 GB, 36 s |
| **Python, the largest `rustc`** | 6.5 GB, 49 s | **4.3 GB (-34%)** |

- **The parts are cheap**: a crate with a quarter of the functions needs a quarter of the front
  end (`-Z no-codegen` of the whole JS source is 8 GB; one part is 2.1-2.3 GB with its MIR
  optimized and encoded). More parts only shrink the parts.
- **The top is what is left**: it decodes the MIR of every function from the rlibs and runs LLVM
  on 16 codegen units, which is 7.4 GB for JS whatever `N` is. That is why `N = 4` is
  recommended and 8 is not better. The CPU time is the same (user: 319 s in the parts and the top,
  316 s in the one source), but the wall time of the JS build is about 14 s (parts) + 94 s (top)
  instead of 81 s: the single process had all cores busy in LLVM already.
- **Run time is unchanged**: the JS `fib(27)` + 3 M-iteration loop, median of 5 runs: 345 / 768 ms
  with one source, 341 / 746 ms split (inside the noise); `hello` of both components prints the
  same. Every call goes through a trait of a ZST, so it is direct and inlinable in the top crate.
- **Differential check**: `FUZZ_SPLIT_CRATES=3` in `fuzz-diff`, seeds 0-299 of the seven profiles:
  the same match/skip counts as without it (see `docs/differential-fuzzing.md`).
- Not covered: a split output (`funcs_per_file`) and a module whose `Instance` has other
  generics are not understood (an error, not wrong code); a stateless module is one crate.

### The top crate (#520)

The top crate (7.4-7.6 GB, 96 s on JS) was not bounded by what the first measurement guessed.
Experiments on the same `--split-crates=4` crates, JS component, `opt-level=1`, footprint, one
run each (`-Z time-passes`: 72 of the 96 s are `LLVM_thinlto`):

| top crate | peak | wall |
|---|---|---|
| as in #519 (16 codegen units) | 7.47 GB | 96 s |
| `-C codegen-units=4` / `8` / `64` | 7.63 / - / 7.61 GB | 97 s / - / 96 s |
| `-Z share-generics=yes` | 7.48 GB | 96 s |
| `-C lto=off` | 9.53 GB | 56 s |
| `-C opt-level=0` | 3.77 GB | 9 s |

`-C codegen-units` did nothing because there were only 8 units whatever it said: the instances
of generic functions of another crate go to a unit per `mod` of that crate, and a part was one
`mod` of 5-6 thousand functions, so the top crate had four huge units (and the 13 000 forwarders
of `impl Funcs for Top` in one more). **Each part is now written as `mod cgu_j { .. }` of
about 25 000 lines (`pub use cgu_j::*;` keeps the paths), and `build.sh` gives the top crate
`-C codegen-units=64`** (`TOP_OPT`; the default 16 gives the units but holds 8.5 GB, since all
16 run LLVM at once):

| JS, top crate | peak | wall |
|---|---|---|
| parts as one `mod` (#519) | 7.57 GB | 96 s |
| parts in `mod`s, 16 units | 8.48 GB | 39 s |
| parts in `mod`s, 64 units | **4.16 GB (-45%)** | **30 s** |
| (same, 128 / 256 units, first prototype with 300-function `mod`s) | 4.9 / 4.8 GB | 30 s |

The run time is unchanged: JS `fib(27)` / 3 M-iteration loop, median of 5, 345 / 743 ms before and
346 / 752 ms after. What remains in the top crate is its front end (about 1.1 GB), the MIR it decodes
(`monomorphization_collector_graph_walk` +1.6 GB) and the LLVM IR of all units (+1.1 GB).

## What is left (not done here)

- The front end keeps 3.5-4.4 KB per line, so the next gain is fewer lines or fewer MIR locals
  per line, or running the front end for part of the code in another process (crate).
- JS's 11.7 GB at `opt-level=1` with `--cgu` was 8 GB of front end plus the LLVM of 16 units; the
  front end in other crates is `--split-crates` above (4.2 GB for the top crate since #520). What
  remains is the MIR the top crate decodes and the LLVM IR of its units.
