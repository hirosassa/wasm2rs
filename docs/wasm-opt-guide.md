# Pre-optimizing the input with Binaryen's `wasm-opt`

wasm2rs does not call `wasm-opt`, and there is no `--wasm-opt` flag. Running
`wasm-opt` over the input first shrinks the generated Rust only slightly, and
the common `-O*` levels can make the Rust build **much slower**. This page
records the measurements behind that decision and the one flag set that is safe.

## Measurements

Input: wasm2rs's own library compiled with `rustc --target wasm32-wasip1`
(release, no `wasm-opt` run, 2.8 MB), transpiled with `--named-exports` and
built with `rustc -C opt-level=3 -C codegen-units=1 -C panic=abort`
(Binaryen 134, Apple M-series, one run each).

| Input                                                    | wasm      | Generated Rust | rustc time | Binary  |
| -------------------------------------------------------- | --------- | -------------- | ---------- | ------- |
| as built                                                 | 2.80 MB   | 21.2 MB        | 46 s       | 4.85 MB |
| `-O2`                                                    | 1.93 MB   | 19.7 MB (-7%)  | **910 s**  | 6.58 MB |
| `-Os`                                                    | 1.91 MB   | 19.6 MB (-8%)  | **> 300 s** (stopped) | -  |
| `--vacuum --dce --remove-unused-module-elements --simplify-locals-nostructure --coalesce-locals --reorder-locals` | 2.07 MB | 20.5 MB (-3%) | 48 s | 4.86 MB |

On a smaller (1.9 MB) wasm the picture was the same: source -22% (`-O2`) and
-9% (`-O3`), while `rustc` time, binary size and run time stayed within
noise (about 2 s and 0.09 s).

An emscripten `-O2` output has already been through Binaryen; running `-O2`
again changed the wasm by less than 3%.

## Why the `-O*` levels hurt

The optimizing levels inline functions. LLVM already inlines in the generated
Rust, so wasm-opt saves little source but hands rustc far larger functions,
which is what its time and memory are spent on. The final binary does not get
smaller either: LLVM removes the same dead code.

## Advice

- Do not run `-O1`/`-O2`/`-O3`/`-Os`/`-Oz` over the input to speed up the Rust
  build. Measure first if you do.
- If you want a smaller generated source, the non-inlining set above gives about
  -3% for no build-time cost. Use `--vacuum --dce --remove-unused-module-elements`
  alone for dead code, or wasm2rs's own `--entry-exports=a,b`, which removes
  unreachable functions without touching the rest.
- `wasm-opt` drops the name section unless you pass `-g`; without it the
  generated functions lose the names that wasm2rs writes into comments. `-g`
  also keeps the section from being stripped but adds its size back.
- Pass `--all-features` (or the matching `--enable-*`) so SIMD, GC, exceptions
  and threads inputs are accepted instead of rejected.
- The output depends on the Binaryen version. Pin it if you need byte-identical
  generated code. wasm2rs itself stays deterministic for a given input,
  independent of `--jobs`.
