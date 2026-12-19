# Differential fuzzing against wasmtime

`fuzz-diff/` is a separate crate (its own workspace, so wasmtime is not a
dependency of wasm2rs or of its CI) that runs random modules through both
wasmtime and the Rust wasm2rs generates, and reports any difference.

```
cd fuzz-diff
cargo run --release -- [first_seed] [count]       # default: 100 seeds from 0
cargo run --release --example one -- file.wasm    # both reports for one module
wasm-tools shrink ./shrink.sh finding.wasm -o small.wasm   # minimize a finding
cargo test --release                              # harness tests
```

## What is compared

`wasm-smith` builds a module from the seed (deterministic): MVP plus multi-value,
bulk memory, reference types, sign-extension and saturating conversions; no
imports, no SIMD/threads/exceptions/GC/memory64/tail calls. Every exported function
with numeric parameters and results is called twice with fixed arguments, then
memory 0 is hashed. Each side prints one line per call (`ok` plus the values, or
`trap KIND`: `unreachable`, `div-zero`, `int-overflow`, `invalid-conv`, `memory-oob` (also a misaligned atomic access: wasmtime and the spec order its alignment and bounds checks differently), `table-trap` (out-of-range table access, null or mistyped `call_indirect` target; wasmtime and wasm2rs classify an out-of-range index differently),
`null-ref`, `cast-failure` or `other`; wasmtime's `Trap` and wasm2rs's typed `Wasm2RsTrap` payload map to the same
kind, so two engines trapping for different reasons mismatch), `init-trap` if instantiation fails, and the memory hash. NaNs print as
`nan` (payloads are not deterministic across implementations).

wasmtime runs with fuel; a module that exhausts it or overflows the stack is
skipped. The Rust side is compiled with `rustc -C opt-level=0` (overflow checks on,
so an arithmetic panic shows up as a spurious trap) and killed after 20 s.

Outcomes: `match`, `skip`, `unsupported` (wasm2rs rejected the module),
`MISMATCH`, `BROKEN` (does not compile, crashes or hangs). Findings are written to
`fuzz-diff/findings/seed-N.{wasm,txt}`.

`FUZZ_OUTLINE=N` runs the same modules through `TranspileOptions::outline` (`N = 2` outlines even
these short bodies), so the closures of `--outline` are checked against wasmtime too. `FUZZ_CGU=N` does the same for
`--cgu` (`N = 2`: a `mod` per two functions). `FUZZ_SPLIT_CRATES=N` builds them as `N` crates (`wasm2rs::split_crates`; `--cgu=2` unless `FUZZ_CGU` says), see [rustc-memory.md](rustc-memory.md).

## Feature profiles

`cargo run --release -- FIRST COUNT --profile NAME` widens the generator beyond the
base feature set. Findings of a non-base profile are saved as
`findings/<profile>-seed-N.{wasm,txt}`.

Re-run of every profile with seeds 1–300 after the exception-handling work (`try_table`,
`exnref`, `br_table` out of a `try`): no `unsupported` module in any profile, and the
only mismatch was the declared-maximum one below (since fixed in 0.3.0).

| Profile | Adds | Seeds 1–300 |
| --- | --- | --- |
| `base` | the default set above | 279 match, 21 skip |
| `multi-memory` | up to 3 memories | 276 match, 24 skip |
| `multi-table` | up to 3 tables | 277 match, 23 skip |
| `memory64` | 64-bit memories and tables | 276 match, 23 skip, 1 mismatch |
| `simd` | SIMD | 281 match, 19 skip |
| `tail-call` | `return_call`, `return_call_indirect` | 271 match, 29 skip |
| `extended-const` | arithmetic in constant expressions | 278 match, 22 skip (was 36 unsupported, now supported) |
| `exceptions` | `try_table`, `throw`, `exnref` | 281 match, 19 skip, no mismatch (was 6 unsupported: `br_table` out of a `try`) |
| `wide-arithmetic` | `i64.add128`, `i64.sub128`, `i64.mul_wide_s/u` | 277 match, 23 skip |
| `threads` | atomics and shared memories | 3300 seeds (not 1–300) all agree with wasmtime; atomic accesses are also covered by a table-driven differential test (below) |

Only memory 0 is hashed (a shared memory 0 too: both sides read its bytes), so a bug
confined to another memory shows up only through a call's result or trap.

`memory64` findings:

- 81 modules were `unsupported` because the profile also turns on 64-bit tables.
  These are now supported (a defined `table i64`; an imported 64-bit table is not).
- The one mismatch (seed 258) was the declared-maximum bug above: `(memory 3 4)` grew
  past its maximum (fixed in 0.3.0).

New-profile findings (seeds 0–299):

- `simd`: 93 modules were `unsupported` because of a `v128.const` global initializer.
  These are now supported and the profile has no findings.
- `extended-const`: 36 modules were `unsupported` for `i32`/`i64` `add`, `sub` or `mul` in
  a global initializer. These are now supported and the profile has no findings.
- `exceptions`: `try_table` (including `catch_ref` / `catch_all_ref`), `exnref` values,
  tables and globals, `ref.null exn`, `throw_ref`, and `funcref`/`externref`/`exnref`
  exception payloads are now supported, as is a `br_table` whose arms leave a `try`
  body. The profile has no `unsupported` modules left (seeds 1–300).
- `tail-call`: no findings.
- `threads`: wasm-smith generates atomics and shared memories; the harness enables
  wasmtime's shared memory and hashes a shared memory 0 on both sides. A table-driven
  test (`atomic_accesses_on_an_unshared_memory_agree_with_wasmtime`) runs every atomic
  access family (loads, stores, all rmw operations, cmpxchg, wait, notify, fence) on an
  unshared memory, 32-bit and memory64, at the harness's wild addresses and at fixed
  aligned, misaligned and out-of-bounds cells; a second test checks that every family
  reaches both a value and a trap (the waits only trap, the fence never does). No findings in 3300 seeds.
