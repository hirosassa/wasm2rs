# Pre-empting LLVM: hoisting the memory slice out of loops

Question: if the generated code takes the memory slice once before a loop
(`let m = self.mem_mut()` / `self.mem()`) and the loop body indexes only that slice,
does LLVM's LICM get a head start, i.e. do the `ptr`/`len` reloads (and the `self.g0`
reload) that the `&self` / `&mut self` `r*`/`w*` helpers might leave in the loop
disappear, and does safe mode get faster?

Only a measurement was done; nothing is written into the transpiler. The prototype was
a hand edit of the generated source (`--no-typed-traps`).

## Stage 1: upper bound on the effect

`rustc -O`, Apple M4 Max, rustc 1.99.1, 9 interleaved runs (same harness as
`docs/bounds-check-bench.md`: `#[inline(never)]` driver on a `black_box`ed instance, so
the memory length stays opaque). Variants:

- **hoist**: the slice is taken right before each loop that uses memory
  (`self.mem()` before a read-only loop, `self.mem_mut()` before a loop that stores);
  the loop body uses free functions on that slice only.
- **whole** (matmul): one `self.memory.as_mut_slice()` at function entry, every access
  in the function goes through it. This is the most favourable form of the idea.

| workload | build | median (ms) | min-max | cmp/ccmp in object |
|---|---|---|---|---|
| matmul | safe, baseline | 1020.7 | 1016.2-1040.9 | 10 |
| matmul | safe + hoist | 1019.2 | 999.3-1047.7 | 10 |
| matmul | safe + whole-function slice | 1018.0 | 997.8-1061.0 | 10 |
| matmul | unsafe_memory | 689.7 | 688.2-714.4 | 12 |
| hash | safe, baseline | 884.7 | 880.7-886.7 | 8 |
| hash | safe + hoist | 884.6 | 880.3-923.1 | 8 |
| hash | unsafe_memory | 885.2 | 882.7-895.4 | 4 |
| random (load+store) | safe, baseline | 756.0 | 751.5-792.8 | 4 |
| random (load+store) | safe + whole-function slice | 756.4 | 753.1-794.9 | 4 |
| random (load+store) | unsafe_memory | 746.7 | 744.1-772.3 | n/a |

Checksums are identical in every build. Every hoisted variant is inside the noise of the
baseline (the baseline's own spread is 1-5%; the differences are 0.0-0.2%).

## asm

The `matmul` safe and hoist objects differ only in instruction scheduling (one
`add x4, x4, #4` moves by a few lines); same instruction count class, same number of
`cmp`/`ccmp` (10), same four panic references. The inner loop of the baseline already
holds `ptr` and `len` in registers: `&self` on a read-only loop lets LLVM hoist the
`Vec` header loads, and `&mut self` stores cannot alias the header either, because
`self` is `noalias`. So the reload this idea targets does not exist in the baseline.
What separates safe from unsafe in matmul is the address check itself
(`docs/llvm-preempt-loop-range.md`), which a pre-hoisted slice does not change: the
bounds are still `len` against a computed address.

## Stage 2 and later

Not done, since stage 1 removes the benefit. For the record, the shape would have been
awkward: while a slice borrowed from `self.memory` is live, `self.g0` (the stack
pointer), the other globals and any call back into `self` are unusable, so the
generated code would need either a split borrow of `self` or locals for globals. The
frequency count (loops with no `call` / `memory.grow`) was skipped for the same reason.

## Verdict

Not adopted. The hoist has no measurable effect on the three memory-bound workloads
(0.0-0.2% against a 1-5% noise band) and does not change the object code beyond
scheduling, because LLVM already keeps `ptr`/`len` out of the loops. Do not re-propose
unless a profile of a real module shows `ptr`/`len`/`g0` reloads inside hot loops in the
asm.
