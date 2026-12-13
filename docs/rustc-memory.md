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
  `impl` is written (a `pub fn` in a sibling `mod` does land in its own unit). Free functions
  `fn funcN<H: Imports>(s: &mut Instance<H>, ..)` in 500-function `mod`s (the helpers `r32`.. marked
  `#[inline]`, the `self.funcN(..)` calls rewritten) do: Python 156 s -> **44 s** (CPU time the
  same, 6.87 -> 6.89 GB), JS 311 s -> **82 s** and 13.05 -> **11.6 GB**. Run-time cost unmeasured
  (calls across units do not inline).
- **Fewer MIR locals per line**: not measured. Most of them are the compiler's (the `&*self`
  autoref, the result and the block of each `wrapping_add` / `r32` call), not the `let vN` of the
  text (198 000 of 1.9 M lines). Replacing `.wrapping_add(..)` by `+` would remove calls from the
  MIR but changes the result under `-C overflow-checks`, which the user of the output sets.
- **Front end in other crates**: by the stub tables above a crate with half of the functions needs
  about half of the front end; not tried.

## What is left (not done here)

- The front end keeps 3.5-4.4 KB per line, so the next gain is fewer lines or fewer MIR locals
  per line, or running the front end for part of the code in another process (crate).
- JS's 13 GB at `opt-level=1` is 8-9 GB of front end plus LLVM on a single module (one codegen
  unit): see the free-function experiment above.
