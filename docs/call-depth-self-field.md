# Moving the `--call-depth-limit` counter from TLS to a field of `self`

Question: does keeping the call-depth counter in `self.depth` instead of a
`thread_local!` `Cell` plus a `Drop` guard (`src/codegen/rt_src/call_depth.rs`) make
guarded recursion faster, by dropping the TLS access and the cleanup path so that
small functions on a call-graph cycle inline and SROA better?

The staged plan was followed and stopped after the upper-bound measurement. Nothing is
written into the transpiler; the prototype was hand-edited generated code.

## Stage 1: baseline

`benches/memory/fib.wat` (`run(42)`, pure call overhead), safe mode, `rustc -O`
(`opt-level=3`), Apple M4 Max, rustc 1.99.1. Each binary timed 7 times, median:

| build | median (ms) | min-max |
|---|---|---|
| no `--call-depth-limit` | 411 | 405-452 |
| `--call-depth-limit=100000` (TLS + `Drop` guard) | 1235 | 1225-1262 |

The guard is the whole cost of the guarded build (3.0x). Without it LLVM turns one of
the two recursive calls of `fib` into a loop; the guard's live counter and its cleanup
path block that, so the comparison is a worst case for the guard.

## Stage 2: semantics

A field of `self` changes what the option promises (`TranspileOptions::call_depth_limit`,
`docs/cli-reference.md`: "Per thread ... unwinds with the stack"):

- **Unwind.** The counter is restored by `Drop` while a trap or a caught exception
  unwinds (`an_exception_unwinding_through_guarded_frames_restores_the_depth`). A guard
  that holds `&mut self` cannot coexist with the body's own use of `self`; a guard
  holding a raw pointer to the field is unsound under `&mut self` aliasing and keeps
  the very cleanup path the idea wants to remove. The only sound field version has no
  guard, so a trap leaves the counter high. Every `try_table`/`catch_all` would have to
  save and restore it, and a host that catches a trap and calls the same `Instance`
  again would see a counter that never came back, trapping spuriously after enough
  trapped calls.
- **Native stack bound.** The limit exists to bound the *thread's* native stack. With a
  per-`Instance` counter, instance A calling the host which calls instance B on the same
  thread counts each instance separately, so the combined depth can reach
  `2 x limit`. Re-entry through the host (`--reentrant-imports`) has the same effect on
  one instance only if the host re-enters through a different path that is not
  counted; with several instances the sum is no longer bounded.
- **Stateless modules.** A module with no memory/globals/table emits free functions
  with no `self` (and `--cgu`/`--split-crates` outputs use free functions too). There
  is nowhere to put the field, so TLS would have to stay for them: two mechanisms.
- **Threads** (`wasi-threads`) already get one `Instance` each, so that case alone would
  be unchanged.

The first two are changes to the documented contract, not implementation details.

## Stage 3: upper bound

The generated `fib_on.rs` was edited by hand to the most favourable variant: a `depth:
u32` field, `if self.depth >= N { trap }; self.depth += 1;` on entry and `self.depth
-= 1;` before the return, no guard, no unwind restoration, no catch-site save/restore.
This is the best a field can do; a correct version adds work on top.

| build | median (ms) | min-max |
|---|---|---|
| TLS + `Drop` guard (current) | 1235 | 1225-1262 |
| `self.depth`, upper bound | 1170 | 1158-1181 |

-5% against the current guard and still 2.8x slower than no guard. Assembly
(`--emit=asm`, normalised): neither build inlines `func0` into itself or elsewhere;
the TLS build has the extra `__Unwind_Resume` landing pad and the `.tbss` slot, the field
build has a plain load/store of the counter around each call. So the hypothesis is
right about the mechanism (no cleanup path, no TLS) but the effect is small: the counter
read-modify-write per call, which no layout removes, dominates.

googlesql was not run: the stage-3 upper bound is a few percent on the worst-case
benchmark, guards exist only on cycle functions in real modules (less call overhead to
remove), and the semantic changes above are not acceptable.

## Verdict

Not adopted. The best case is -5% on a pure-call benchmark while giving up the
unwind-restored counter and the thread-wide stack bound, and it would need a second
mechanism for stateless modules. Do not re-propose a field-of-`self` counter unless the
contract is first relaxed (per-instance, no restoration after a caught trap), or a
guard-free design that restores on unwind appears.
