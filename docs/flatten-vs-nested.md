# Run-time cost of flattening vs. nested output

Functions nested deeper than `FLATTEN_DEPTH_THRESHOLD` (40, `src/codegen/ir.rs`) are emitted as a
`let mut pc; 'sm: loop { match pc { … } }` state machine so `rustc`'s recursive-descent parser does
not overflow its stack. This measures what that costs at run time against emitting the same
functions as nested Rust, to decide whether restoring structure for them (the "Beyond Relooper"
idea, Ramsey, ICFP 2022) is worth building. Nothing was implemented; this is measurement only.

## Conclusion

**Not worth it for this module.** On the large real module the flattened functions are 0.1–4 % of CPU time, and
emitting them nested changes run time by −4 % … +1 % (noise-level; flat is slower only on the one
parse-heavy path). The ceiling a structure-recovery pass could reclaim is therefore under the 5 %
bar, and in the analyzer paths it is ~0. Revisit only if a module appears whose hot path *is* a
deeply nested function; the check is cheap: transpile with the knob below, run `sample` on the hot
loop and see whether the flattened indices show up in the profile.

## Method

- Module: `googlesql.wasm` v0.5.0 (sha256 `f2a0035e6937f7553ebc5924827272b54eb054d923f75ffb6099965ba9ac307c`, release v0.5.0 of goccy/googlesql-wasm, 40,525 functions, WASI reactor), transpiled
  with `--call-depth-limit=1800 … 200 0` and built through the `native` backend of hirosassa/googlesql-rs at v0.6.0 (`benches/queries.rs`): `cargo bench --no-default-features --features native --bench queries`, release,
  `RUSTFLAGS="-C debuginfo=0 -C link-arg=-fuse-ld=lld"`.
- Two transpiles of the same wasm with the same wasm2rs, differing only in the flatten threshold.
  A temporary, uncommitted knob read `WASM2RS_FLATTEN_DEPTH` (default 40; 100000 = never flatten)
  in the two places that compare `max_depth` to the threshold (`would_flatten` and the flatten
  decision in `calls.rs`):

  ```rust
  fn tmp_threshold() -> usize {
      std::env::var("WASM2RS_FLATTEN_DEPTH").ok().and_then(|v| v.parse().ok())
          .unwrap_or(FLATTEN_DEPTH_THRESHOLD)
  }
  // would_flatten / finish: `self.max_depth > tmp_threshold() && can_flatten(&self.cur)`
  ```

  The nested build needs a large stack for `rustc`
  (`RUST_MIN_STACK=4294967296`, `ulimit -s 65520`); it built without overflow even at depth 3125.
- Timing: criterion, 2 s warm-up, 5 s measurement, three rounds with flat and nested interleaved
  to cancel thermal drift; the table shows the median of three. Apple M-series, 16 cores.
- Occupancy: `sample` (15 s) on the flat binary while `parse_join` / `analyze_trivial` loop,
  attributing top-of-stack samples to the flattened function indices (self time).

## What gets flattened

116 of 40,525 functions exceed depth 40 (all of them satisfy `can_flatten`, so none stay nested by
default). Depth: min 41, median 322, max 3125. About 677 k of the ~2.89 M generated lines are in
these functions when flattened (≈ 581 k nested). Nested output is much larger in bytes because of
indentation (≈ 947 MB vs ≈ 29 MB for these functions), but the stripped benchmark binary is
~6 % *smaller* nested (62.0 MB vs 65.7 MB).

## Run time (µs, lower is better)

| bench | flat (default) | nested | nested / flat |
|---|---|---|---|
| syntax/parse_simple | 20.2 | 19.7 | 0.98 |
| syntax/parse_join | 91.5 | 89.0 | 0.97 |
| syntax/format | 38.1 | 36.5 | 0.96 |
| analyzer/analyze_trivial | 1376.9 | 1387.1 | 1.01 |
| analyzer/output_columns | 1481.5 | 1489.2 | 1.00 |
| analyzer/referenced_tables | 1501.0 | 1509.5 | 1.01 |
| analyzer/resolved_tree | 1524.9 | 1528.9 | 1.00 |

Share of self time in flattened functions (flat build): `parse_join` 3.9 % (almost all in
`func43224`, `func45555`), `analyze_trivial` 0.06 %. This matches the table: the parse benches
are the only ones where nesting could help, and the gain (2–4 %) is bounded by that share.

## Caveats

- One module, one machine, three rounds; differences under ~1 % are noise.
- `sample` attributes inlined callees to their caller, so the flattened share is approximate.
- Build time and `rustc` memory of the two variants were not compared (they were built
  concurrently). The nested variant needs the large stack above and ~947 MB of source for these
  116 functions, so its build cost could outweigh any run-time gain; this was not quantified.
- Continuations (`cont_step_func`) are always state machines and are outside this comparison.

## Next step

None for this module. If run time of deep functions ever matters, the earlier reduction of state
count (fewer dispatch arms in the largest flattened function) paid off far more than nesting
did; that is the lever to try first, and this document does not measure it.
