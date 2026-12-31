# Fuel and epoch interruption (design, #495, #497)

The only runtime guard before this was `--call-depth-limit`. This note fixes how an
opt-in instruction budget ("fuel") is generated, what it costs, and how it meets typed
traps, `--component` glue, wasi-threads and blocking host calls. Epoch-style
interruption (`--epoch`, #497) is the second mode, see "Epoch interruption".

## Goals / non-goals

- Off by default: without the flag the output is byte-identical and costs nothing.
- Every unbounded execution must hit a checkpoint, so a budget bounds infinite loops and
  unbounded recursion. Fuel is a *checkpoint count*, not an exact wasm instruction
  count (Wasmtime's fuel is also approximate).
- Out of fuel is a trap, typed like the other helper traps (`Wasm2RsTrap::OutOfFuel`).

## Checkpoints

A back-edge to a loop header and a call are the only ways for execution to be unbounded,
so charging 1 unit at each loop-header entry (once per iteration, since every
`br`/`br_if` to the loop lands on the header) and at the entry of each defined function
that has a loop or a call bounds the run (see "Leaf functions" and "Entry arm" below for the ones left out or moved). Charging per basic block would make fuel closer to an instruction count, but a
block's cost would be a compile-time constant added to the same decrement, so it can be
layered on later without changing the API: the first version charges `1`.

Cheaper subsets (charge only a feedback set of functions, as `call_depth_guards` does)
keep "terminates" but lose "metered", so the generated check is on every function and
every loop; the cycle-only variant is a possible later `--fuel=interrupt` mode.

## Where the counter lives (measured)

Hand-patched generated code (`rustc -O`, Apple M4 Max, median of 5, charge `1` at each
loop header, one `u64` compared against 0), against the unpatched build:

| counter | hash (latency-bound) | matmul (two loads/step) |
|---|---|---|
| none | 1.000 | 1.000 |
| `self.fuel: u64` (instance field) | 1.00 | 1.08-1.10 |
| `thread_local! Cell<u64>` | 1.00 | 1.12 |
| shared `AtomicU64`, relaxed load + store | 1.00 | 1.18 |
| shared `AtomicU64`, `fetch_sub` (RMW) | **1.75** | **5.4** |

A function-entry charge on `fib(40)` (pure call overhead, the worst case) costs about
**1.9-3x** as the instance field. That is the price of the per-call bookkeeping on a
workload that does nothing else; loop-bound code pays far less.

Decision: **a plain `fuel: u64` field on the `Instance`.** It is the cheapest, needs no
atomics, and is naturally the host API's home (`set_fuel` / `add_fuel` / `fuel`). A
module without state gets an `Instance` when fuel is on (as for memory or globals). The
atomic RMW is rejected outright: it serialises every iteration.

## Typed traps

`Wasm2RsTrap::OutOfFuel` ("all fuel consumed"), raised by an out-of-line `#[cold]
#[inline(never)]` `trap_out_of_fuel`, the same shape as `trap_call_stack_exhausted`. With
`--no-typed-traps` it is a string panic with the same text. The remaining fuel stays 0
after a trap, so an embedder catching the unwind and calling back in traps again until it
refuels.

## `--component` glue

The glue calls core exports of the same instance, so it consumes the same budget; no
separate counter (the option is passed through `ComponentOptions::transpile`; not covered
by a test yet, and a component whose core export is named `fuel`, `set_fuel` or `add_fuel`
is refused). The host reaches `set_fuel` on the core `Instance` inside the `Glue`, and the
default budget is `u64::MAX`, i.e. unlimited until it sets one. The option is threaded through `ComponentOptions` like
`call_depth_limit`. A canonical-ABI call (lowering a string, `cabi_realloc`) executes
guest code and is charged like any other. Glue traps stay `Wasm2RsGlueTrap`; `OutOfFuel`
passes through as the guest's `Wasm2RsTrap`.

## wasi-threads

A spawned thread runs a fresh sibling `Instance` over shared memory, so a field is
**per-thread budget** by construction. Copying the parent's remaining fuel into the child
would let a guest multiply its budget by spawning (N threads, N times the total), so the
budget is *distributed*, not copied: at spawn the child takes `parent / 2` and the parent
keeps the rest (`child = fuel / 2; fuel -= child`). The sum over all live threads never
exceeds what the host granted, so spawning cannot bypass the limit. Consequences: a
parent that spawns repeatedly sees its own budget shrink geometrically, and fuel a child
leaves unspent is not returned to the parent (the child is detached). A shared pool is
only available through the epoch mode below, because a shared decrement needs an RMW (5x
on the tight loop above). Out of fuel in a child ends the process, as every other child
trap. A test pins that the child's and parent's budgets sum to the original.

## Epoch interruption (`--epoch`, #497)

Fuel bounds *work*; an epoch bounds *wall-clock time*, because the host decides when time
passes. The host bumps a shared atomic from any thread; the guest compares it to a deadline
at the same checkpoints as fuel (every loop header and the entry of every defined function with a loop or a call) and traps
when `epoch >= deadline`, like Wasmtime's epoch interruption.

- State on the `Instance`: `epoch: Arc<AtomicU64>` (shared) and `epoch_deadline: u64`
  (per instance, default `u64::MAX`, i.e. never). The check is one relaxed *load* of the
  shared word and a compare, no store: the cheap row of the counter table above.
- Typed trap `Wasm2RsTrap::EpochDeadline` ("epoch deadline reached"), out of line and
  `#[cold]`, like `OutOfFuel`. The epoch is not reset by a trap: an embedder that catches
  the unwind and calls back in traps again until it raises the deadline.
- Host API (only with `--epoch`): `epoch() -> Arc<AtomicU64>` (the handle a timer thread
  keeps; `fetch_add(1, Relaxed)` bumps it), `bump_epoch(&self)` (the same, for a host that
  holds the instance), `set_epoch_deadline(&mut self, u64)`, `epoch_deadline(&self) -> u64`.
  The deadline is absolute, so "interrupt in N ticks" is `set_epoch_deadline(epoch + N)`.
- **wasi-threads**: a spawned sibling instance shares the same `Arc` and *copies* the
  deadline. Unlike fuel, nothing is consumed, so copying cannot multiply a budget: every
  thread sees the same clock and the same limit, and one bump interrupts all of them. A
  child that traps ends the process, as for every child trap.
- The deadline is a snapshot per thread: a child copies it at spawn, so a later
  `set_epoch_deadline` on the parent does not reach running children (the epoch is the
  shared part; raise the deadline before spawning, or bump less). The deadline is
  absolute, so a reused instance should set `epoch().load(Relaxed) + n`.
- **Start function**: `Instance::new` runs the start function and active segment copies
  before the host can set a deadline (or fuel), so neither limit covers instantiation.
  A host that must bound a hostile start function runs `new` on a thread it can abandon.
- **With fuel**: independent and combinable. A checkpoint runs the fuel check first and
  the epoch check second, so a function out of both reports `OutOfFuel`. Neither option
  changes the other's counter or API.
- **`--component`**: the glue calls core exports of the same instance, so it shares the
  epoch like it shares fuel; `epoch`, `bump_epoch`, `set_epoch_deadline` and
  `epoch_deadline` are reserved core export names (refused on a clash).
- **Continuations**: checked like fuel, see "Continuations" below.
- A *blocked* host call is interrupted too, see "Blocking host calls".

## Leaf functions (entry charge skipped)

A defined function whose body has **no `loop` and no call** (`call`, `call_indirect`,
`call_ref` and the `return_` forms) charges nothing on entry, for fuel and epoch alike.
It is a syntactic fact of the body (`FuncFacts::has_loop_or_call`), so it does not depend
on inlining or on the call graph.

Why the bound survives. Without a loop the body executes each instruction at most once, so
one invocation runs at most `size` steps. An invocation comes from the host (bounded by the
host, who also sets the budget) or from a `call*` in a caller, and that caller is a
function with a call, so it is itself charged on entry (or is reached through one, by
induction on the chain of callers, which must end at a charged function or the host).
Therefore an execution that takes `N` charged checkpoints performs at most
`N * (largest leaf body + 1)` steps between checkpoints plus the charged work: every
unbounded execution still needs a loop or a recursion, and each trip around either passes
a charge. In particular infinite recursion is still stopped, because a recursive function
contains a call and is charged.

What changes. The *count*, not the guarantee: a call to a leaf used to cost one unit and
now costs none, so a budget calibrated against the old numbers goes further (fuel was
never an instruction count; the first section says so). A caller that calls a leaf in a
loop is still charged per iteration. Tests pin the exact counts (`tests/it/fuel.rs`,
`skipping_leaf_entries_keeps_every_other_call_and_iteration_charged`).

Measured, same setup as the tables below (`--no-typed-traps`, `rustc -O`, M4 Max, median
of 7). `fibhelp` is `fib(40)` whose addition is a separate leaf function `$add`
(`(call $add (call $fib ..) (call $fib ..))`); "before" is the same output with the old
charge at `$add`'s entry added back:

| workload | off (ms) | fuel before | fuel after | epoch before | epoch after |
|---|---|---|---|---|---|
| `fibhelp` (leaf helper per call) | 188 | 3.00x | **2.01x** | 1.32x | **1.08x** |
| `fib` (self-recursive, no leaf) | 191 | 2.03x | 2.03x (leaf rule alone; 1.03x with the entry arm below) | 1.12x | 1.12x (1.02x) |

**A plain recursive `fib` is not a leaf**: it calls itself, so every activation that can
recurse must stay charged. That is what the next section addresses.

## Entry arm (the charge moves onto the path that needs it, #507)

`fib(n) = if n < 2 { n } else { fib(n-1) + fib(n-2) }` has a base case that calls nothing
and loops nowhere, and about 62% of its activations take it. Charging the entry pays for
those too; the exact fuel is the one thing the leaf rule cannot skip.

**The shape.** A body that is `<plain prefix> if .. [else ..] end <plain suffix>`, where the
prefix and suffix contain no control operator (`block`, `loop`, `try`, a second `if`...),
no call and no `resume`/`switch`/`suspend`, and **exactly one arm** of that `if` contains a
`loop` or a call (`FuncFacts::entry_arm`, a syntactic fact like `has_loop_or_call`). An
`if` without `else` qualifies when its `then` arm has the call (the implicit `else` is the
free path).

**The rule.** The entry charge (fuel and epoch alike) is emitted at the start of that arm
instead of at the function entry. A path through the free arm charges nothing; a path
through the other arm charges exactly once, before its first loop or call. Loop headers
are charged as before.

**Why the bound survives.** Same argument as the leaf rule, per path: a free path runs each
instruction at most once, so it executes at most `size` steps; any trip around a loop or a
recursion goes through a loop header or a call, and every call or loop is inside the
charged arm, behind its charge. Infinite recursion (`f` calling itself from the charged
arm) and infinite loops in the charged arm still stop, and so does a body whose arm hides
both. Tests: `tests/it/fuel.rs` (`a_budget_still_bounds_recursion_and_loops_that_hide_in_the_charged_arm`,
the continuation and wasi-threads variants) and `tests/it/epoch.rs`.

**What changes.**

- *Fewer units, never more.* A function in the shape now costs 1 per activation that takes
  the charged arm and 0 for one that takes the free arm (before: 1 for each). `fib(3)`: 5
  activations, 2 of them take the `else` arm, so 2 units instead of 5; `down(3)` in the
  tests costs 3 instead of 4. A budget calibrated against the old counts goes further;
  fuel is still a checkpoint count, not an instruction count (first section).
- *Where `OutOfFuel` / `EpochDeadline` is raised.* At the start of the charged arm, not at
  the entry. An activation that takes only the free arm succeeds on an empty budget or past
  the deadline (it did trap at entry before). Whatever it would have run is bounded and
  call-free.
- *Remaining fuel after the trap* is still 0, and a trap leaves the instance usable.

**Not covered (still charged at the entry, by design of the first version).**

- both arms with a call or loop; a call, loop or other control operator in the prefix; any
  operator after the `if` that calls or branches structurally (code after the `if` runs on
  both paths);
- an early exit written as `block` + `br_if` whose *own body* calls (nothing to sink past; the
  leading-construct rule above covers the call-free ones);
- a function with a trampolined tail call (`return_call`) or a `br` to the function label
  (the body is wrapped in a synthetic frame), and step functions of continuations, which
  have their own per-resume charge. If the `if` is never lowered (dead code) the entry
  keeps the charge, so a missed pattern can only cost fuel, never lose a checkpoint.

Measured, same setup as below (`fib(40)`, `--no-typed-traps`, `rustc -O -C target-cpu=native`,
M4 Max, median of 5):

| workload | off (ms) | fuel before | fuel after | epoch before | epoch after |
|---|---|---|---|---|---|
| `fib` (self-recursive) | 173 | 2.07x | **1.03x** | 1.10x | **1.02x** |

### Early exit behind leading constructs (`EntryArm::After`, #507)

Measured first (`googlesql.wasm`, a 13 MB C++/emscripten module, 40k defined functions, static
census of the entry shape): 49% start with a call and 25% with a loop (the charge sits right
before the first call or loop anyway, nothing to move), 4% are leaves, 4% are the `if` shape
above. **A body whose calls sit in both arms of its `if` has no free path, so no placement of
the charge can save anything there**; that part of #507 is closed as not worth doing. What is
left is the LLVM form of a base case: `block; cond; br_if 0; ..; return; end; <recursion>`,
8% of the functions (and the common shape of a hand-optimised recursive function). The
`fib(40)` written that way (`fibblk`, below) paid 2.2x for fuel, because the `if` rule does not
see a `block`.

**The shape.** `<plain> (block|if)+ <rest>`: the body starts with one or more top-level `block`
or `if` constructs that contain no `loop`, call, `try` or `resume`/`switch`/`suspend`, and the
first thing after them (an operator, or a construct that does contain one of those) runs guest
code. `FuncFacts::entry_arm = Some(EntryArm::After(n))` with `n` the number of leading
constructs; the `if` rule above wins when both match (they are disjoint: it needs its first
construct to run guest code).

**The rule.** The checkpoint (fuel and epoch alike) is emitted right after the `n`-th leading
construct's `end`, at function level. A path that leaves the function from inside them
(`return`; a `br` to the function label wraps the body, which is excluded) charges nothing.
A path that falls out of, or branches to the end of, the constructs charges once, before `<rest>`.

**Why the bound survives.** Every loop and call is in `<rest>` (or in a construct after it),
and structured control flow reaches `<rest>` only by falling out of the last leading construct,
where the charge sits: the constructs run in order at function level, and a branch out of one
of them targets either its own `end` or an enclosing label, and the only enclosing label is the
function's (a `return`, no way back). The leading constructs have no loop, so each runs its
instructions at most once per activation (at most `size` steps, the leaf argument), and no
call, so they cannot recurse. Hence an unbounded execution passes the charge once per
activation that reaches a call or loop, and one that never reaches it is bounded.
Infinite recursion and loops behind the constructs still stop (`tests/it/fuel.rs`,
`a_budget_still_bounds_what_hides_behind_a_leading_construct`; `tests/it/epoch.rs`).

**What changes.** Fewer units, never more: the free exits cost 0 where they cost 1 (`fib(3)` in
that form: 2 units, was 5). `OutOfFuel`/`EpochDeadline` is raised after the leading
constructs, not at the entry, so an activation that leaves from inside them succeeds on an empty
budget or past the deadline, and a trap in a leading construct (a division, a bounds check)
is reported ahead of an exhausted budget. Not covered, they keep the entry charge: a `try` or a
call in a leading construct (the construct is not leading then), constructs that never fall out
(the code after them is dead, the entry keeps the charge), wrapped bodies and step
functions, as for the `if` shape.

Measured with `rustc -O -C target-cpu=native`, `--no-typed-traps`, M4 Max, median of 5 (a noisier
harness than the tables below: the "off" time includes process start), `fibblk(42)`:

| workload | fuel before | fuel after | epoch before | epoch after |
|---|---|---|---|---|
| `fibblk` (`block`/`br_if`/`return` base case) | 2.18x | **1.21x** | 1.31x | **1.23x** |
| `fib` (`if` form, unchanged) | 1.09x | 1.09x | 1.05x | 1.05x |

Output without `--fuel`/`--epoch` is byte-identical (checked on `googlesql.wasm`);
`fuzz-diff` with `FUZZ_FUEL=1` (fuel and epoch on, unlimited budget) matches wasmtime.

Things measured and rejected for `fib` (#507): charging every k-th activation with a `u32`
counter (1.99x: the counter is itself a load, a decrement and a store on `self`, so it keeps
the dependency chain it was meant to remove); `overflowing_sub` instead of compare and
decrement (2.05x); caching the epoch word's address or the deadline in a local (matmul
`--epoch` unchanged, 1.27x); and charging only a feedback set of the call graph (`fib` is
its own cycle, so nothing drops out; it would only help acyclic non-leaf callers).

## Continuations (stack-switching)

A continuation body, and any function it reaches across a `suspend`, is compiled to a
step function `cont_step_func{N}` that `cont_step` re-enters, so it has no function entry
to charge. The model still bounds every execution, because step functions never drive other
continuations and a cycle in the call graph must pass through an ordinary function. The
checkpoints are:

- every `loop` header, in step functions as in ordinary ones (the generic loop lowering);
- **one charge per resume step**, at the top of `cont_step`, before the continuation is
  taken out of its slot. This is *per drive*, not per frame: a step that re-drives a nested
  checkpoint callee frame is charged once, whereas the same call chain in ordinary
  functions is charged once per function. A trap here leaves the continuation parked, so it
  can be resumed after a refuel;
- the `'drive` trampoline of `resume ... (on $t switch)` needs none of its own: each trip
  calls `cont_step`, so two continuations that switch back and forth pay one unit per hop;
- an ordinary function with a `resume`/`switch` counts as having a call (it runs guest
  code), so the leaf rule above does not skip it. Without this, `f -> resume -> step -> f`
  would be an unmetered cycle.

**A continuation that traps is not resumable.** An unwind out of a step function (an
out-of-fuel or epoch trap at a loop header inside it, or any other trap) drops the object
that `cont_step` had taken out of its slot, so a later resume of that handle traps as a
consumed continuation. `cont_step` catches the unwind (in every build, metered or not),
frees the slot (so repeated traps cannot exhaust the continuation table) and re-raises it.
Only a trap at the `cont_step` entry charge leaves the continuation intact and resumable.
On a later hop of a `switch` trampoline the switching continuation is parked and only the
target is about to receive a reference to it. A trap before the target runs (a consumed or
null target, or the entry charge) therefore frees the switcher's slot. Once the target runs,
it may have stored the reference, so a trap inside it, or later in the chain, leaves the
earlier switchers parked and their slots taken.

The argument above depends on two restrictions the transpiler enforces today: a step
function never contains `resume` (or `try`/`return_call` across a continuation), and the
chain of `checkpoint_callee` frames a step re-drives is acyclic (so its length is at most
the number of step functions). Lifting either needs checkpoints in the step functions. Tests: `tests/it/fuel.rs`,
`tests/it/epoch.rs`.

## Blocking host calls

`poll_oneoff`, `sleep` and a blocked read do not run guest code, so they consume no fuel
and fuel cannot interrupt them. This matches Wasmtime (fuel is not a wall-clock bound). The
epoch mode is the tool for a wall-clock limit, and with `--epoch` the blocking calls are
cut short by a bump instead of waiting for their own timeout. A bump cannot wake an OS
sleep, so each wait is **sliced**: it sleeps at most 10 ms at a time and compares the
epoch with the deadline between slices (latency up to 10 ms, and a wakeup every 10 ms for a
blocked thread), then traps like a checkpoint (`EpochDeadline`). The deadline is also
checked before the first slice, so a call made after the deadline traps without sleeping.

| blocked in | interrupted by `--epoch` |
|---|---|
| native preview1 `poll_oneoff` (clock and opened-file subscriptions) | yes: `@SLEEP@`, or `@SLICE@` in a module with a file table (`wasi_parts.tpl`) |
| `memory.atomic.wait32/64` | yes: `SharedMemory::wait_epoch` (emitted only with `--epoch`); a woken or timed-out waiter is unaffected, an interrupted one leaves the wait queue first |
| `wasm2rs-wasi` `poll`, `pollable.block`, blocking stream reads (`WasiHost::wait_any`) | yes, if the host is built with `WasiHostBuilder::interrupt_on_epoch(epoch, deadline)`; it unwinds with `WasiTrap::EpochDeadline` (the guest's own checks raise `Wasm2RsTrap::EpochDeadline`), so a host that classifies traps checks both |
| socket write / flush waits (`flush_until`), HTTP body/response waits | no (follow-up) |
| native preview1 `fd_read` on stdin | yes: `wasi_stdin_epoch` (emitted only with `--epoch`). An OS `read` cannot be woken, so a detached helper thread does the blocking read (of at most the requested size, nothing is read ahead) and the caller waits for it in 10 ms slices. A read abandoned by the trap stays pending in a process-wide bridge and answers the next `fd_read`, so no byte is lost or reordered; if the guest never reads again, that one chunk is consumed from the process's stdin. std-only, so it works on Windows too. A blocking `fd_read` on an opened FIFO (no `NONBLOCK`) waits in the OS and is not interrupted |

The `WasiHost` deadline is a **separate copy** of the instance's `epoch_deadline` (they are not shared): changing the instance's `set_epoch_deadline` requires updating `WasiHost::set_epoch_deadline` as well, or the host traps at the old value. Sharing one cell is possible later if there is demand.

Without `--epoch` the generated code is unchanged (the plain `wait` and one `sleep`).
`--fuel` does not interrupt blocking calls (they consume no fuel), as in Wasmtime.

## Host API

On the stateful `Instance` (only with fuel on): `set_fuel(u64)`, `add_fuel(u64)` (refill,
saturating), `fuel() -> u64`. The default is `u64::MAX` (effectively unlimited) so
`Instance::new()` runs until the host sets a budget.

## Measured overhead of the implementation

`--fuel` against the same module without it, `--no-typed-traps`, `rustc -O`, Apple M4
Max, median of 7 runs (the workloads of `benches/memory/` plus a recursive `fib(40)`):

| workload | off (ms) | `--fuel` (ms) | ratio |
|---|---|---|---|
| hash | 963.8 | 988.4 | 1.026 |
| matmul | 1032.8 | 1149.7 | 1.113 |
| random | 841.9 | 846.4 | 1.005 |
| divrem | 173.7 | 179.4 | 1.033 |
| fib (call-bound) | 171.7 | 359.8 | 2.096 (1.03 with the entry arm, #507) |

Loop-bound code pays 0.5-11%; the worst case is code that is nothing but calls. Without
`--fuel` there is no cost and no trace in the output (`tests/it/fuel.rs` pins the output
byte for byte).

## Measured overhead of `--epoch`

Same setup as the fuel table (`--no-typed-traps`, `rustc -O`, Apple M4 Max, median of 7,
variants interleaved; `benches/memory/`, `fib.wat` is `fib(40)`); `--epoch` is a relaxed
load through the instance's `Arc` plus a compare at every checkpoint, never triggered:

| workload | off (ms) | `--fuel` | `--epoch` |
|---|---|---|---|
| hash | 878.5 | 1.003 | 1.003 |
| matmul | 1016.0 | 1.105 | 1.326 |
| random | 752.4 | 1.026 | 1.026 |
| divrem | 156.8 | 1.026 | 1.034 |
| fib (call-bound) | 157.5 | 2.182 | **1.200** (fuel 1.03, epoch 1.02 with the entry arm, #507) |

Epoch is cheaper than fuel where the entry check dominates (`fib`: no store, no
dependency chain between calls) and dearer on `matmul`, whose inner loop is short and
memory-bound enough that the extra pointer chase (`self.epoch` -> atomic word, then the
deadline) shows. Caching the word's address in a local per function, or keeping the
deadline next to the counter, are possible follow-ups; neither was needed for the
first version. Without `--epoch` there is no cost and no trace in the output
(`tests/it/epoch.rs` pins it byte for byte).

## Implementation notes

- A module that has no state otherwise becomes stateful when `--fuel` is on (the field
  lives on the `Instance`).
- A spawn that fails to start its thread gives the child's share back to the parent.
- Function entries of leaves are not charged, see "Leaf functions"; the charge of a function
  of the `if` shape sits in its charged arm, see "Entry arm".
- `fuel`, `set_fuel` and `add_fuel` are reserved names for `--named-exports`.
