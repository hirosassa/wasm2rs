# Float SIMD lane ops: what LLVM vectorizes, and the gain from intrinsics (measurement)

Question: the float lane helpers are scalar loops over the lanes. Does LLVM vectorize
them, and where it does not, would `core::arch` bodies be worth emitting? The bar was
1.2x on a real loop.

## Method

- A module with one function per float op, each a loop of `v128.load` x 2 (or 1, or 3),
  the op, `v128.store` over 4096 vectors, transpiled with the default flags and built
  with `rustc -C opt-level=3 -C codegen-units=1`. The asm was read for aarch64 and for
  x86_64 (both the SSE2 baseline of `x86_64-unknown-linux-gnu`, `-C target-cpu=x86-64`,
  and a target with SSE4.1).
- For the ops left scalar, a copy of the generated source with hand-written intrinsic
  helpers was built beside it. Both were timed on the helper alone (over an array of
  `u128`) and on the generated loop, best of 7 runs, after checking that they give the
  same bytes. Inputs are random finite values with 1/64 each of NaN, `+0` and `-0`.
- Machines: Apple M4 Max (aarch64), and a GitHub-hosted Linux runner (Intel Xeon 6975P-C,
  rustc 1.100.1).

## Vectorization

| op | aarch64 | x86_64 SSE2 | x86_64 SSE4.1 |
|---|---|---|---|
| `f32x4` add/sub/mul/div, pmin/pmax, sqrt, relaxed (n)madd | vector | vector | vector |
| `f32x4` min/max | scalar | scalar | scalar |
| `f32x4` ceil/floor/trunc/nearest | vector | 4 libm calls | vector |
| `f64x2` add/sub/mul, pmin/pmax, relaxed (n)madd | scalar | scalar | scalar |
| `f64x2` div | scalar | vector | vector |
| `f64x2` min/max | scalar | scalar | scalar |
| `f64x2` sqrt | scalar | vector (quiet step scalar) | vector (quiet step scalar) |
| `f64x2` ceil/floor/trunc/nearest | scalar | 2 libm calls | scalar `roundsd` |

## Timing on the loop (scalar time / intrinsic time)

| op | aarch64 | x86_64 Linux, baseline | x86_64 Linux, `target-cpu=native` |
|---|---|---|---|
| `f32x4` min / max | 2.9 / 3.2 | 8.6 / 7.4 | 11.9 / 12.0 |
| `f32x4` ceil / floor / trunc / nearest | (vector) | 4.5 / 4.5 / 4.6 / 14.0 | 1.5 / 1.4 / 1.9 / 1.9 |
| `f64x2` min / max | 2.1 / 2.2 | 2.7 / 3.9 | 2.2 / 2.5 |
| `f64x2` sqrt | 2.15 | 1.03 | 1.01 |
| `f64x2` ceil / floor / trunc / nearest | 1.04 / 1.04 / 1.01 / 0.99 | 2.05 / 2.05 / 2.07 / 6.3 | **0.62 / 0.63 / 0.85** / 0.99 |
| `f64x2` add / sub / mul / div / pmin / pmax | 0.95 to 1.05 | 1.02 to 1.09 | 1.00 to 1.11 |
| `f64x2` relaxed madd / nmadd | 1.13 / 1.12 | 1.09 / 1.05 | 1.20 / 1.21 |

The `target-cpu=native` column uses the same SSE2 bodies for the intrinsic side.

## Decision

Mapped under `--simd-intrinsics` (`float_arch_blocks` in `src/codegen/simd_rt.rs`):

- `f32x4` / `f64x2` min and max, on NEON and SSE2.
- `f64x2.sqrt` on NEON only.
- `f32x4` / `f64x2` rounding in SSE2, only when the target lacks SSE4.1: with it, the
  SSE2 emulation is slower than what LLVM emits for `f64x2`.

Not mapped: everything below 1.2x. The two-lane `f64x2` arithmetic is scalar but there is
nothing to gain on the loop. `f64x2` relaxed (n)madd reaches the bar only with
`target-cpu=native` (1.20x / 1.21x) and not on the other two targets, so it was left alone.

Also tried and rejected: rewriting `min`/`max` as branch-free safe Rust, which would have
helped the default output. It gets `f32x4` vectorized but is no faster on aarch64 (0.92x)
and only 1.7x on x86_64 (Rosetta), against 3x to 9x for the intrinsics; `f64x2` stays
scalar.

The default output is unchanged. Bit equality with the scalar loop is checked by
`tests/it/simd_intrinsics.rs` (special values, on the host's architecture) and the float
spec files. The SSE2 rounding bodies were also compared once with the scalar loop on all
2^32 `f32` inputs, and on special values plus 100 million random `f64x2` pairs.
