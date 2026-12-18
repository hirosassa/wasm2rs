# Transpile timing (`--time`)

`wasm2rs --time ...` prints, to stderr, how long each phase of the transpile took, then the total.
The output is byte-identical with and without the flag, and without it nothing is measured (each
probe is one relaxed atomic load). The library side is `wasm2rs::timing` (`enable`, `report`).

## Measuring a big module

Use the release binary, and a module large enough that the phases are not noise. The `--time`
report goes to stderr, so the generated source can go anywhere:

```bash
cargo build --release
# a Python component (17-18 MB), see component-toolchain-survey.md case E
uvx componentize-py@0.25.1 -d wit -w w componentize app -o py-hello.wasm

target/release/wasm2rs --time --component py-hello.wasm out.rs                  # one file
target/release/wasm2rs --time --component --split-crates=8 py-hello.wasm crates # --cgu=500 is implied
target/release/wasm2rs --time --component py-hello.wasm chunks 2000             # chunk files
```

Run each case a few times and take the median: the first run reads the input cold. `--jobs=1`
shows the per-function work without the thread overlap.

## Reading the report

| Line | Covers | Where |
|---|---|---|
| `read input` | reading the `.wasm` | `main.rs` |
| `component: scan + wit_exports` | `--component` only: the component's layout and lifted exports | `component.rs` |
| `parse (validate + parse)` | the whole-module validator, then the IR (per core module for a linked component) | `parse.rs` `parse_module` |
| `link: rewrite_bodies`, `link: link` | `--component` with several core modules: merging them into one unit | `component/link.rs` |
| `wit glue` | `--component`: the `Glue`/`Exports` source | `component.rs`, `component/link.rs` |
| `live_functions` | `--entry-exports` only: reachability | `codegen/reach.rs` |
| `build_ctx`, `build_ctx: scan_bodies` | the module context; the single pass over every body inside it | `codegen/driver.rs` |
| `codegen (wall)` | wall time of `for_each_function`: the workers' codegen and the in-order hand-over | `codegen/parallel.rs` |
| `per function: render (cpu)` | summed over the worker threads: flatten and render each body | `generate_function_into` |
| `per function: strip parens (cpu)` | summed over the worker threads: the redundant-parentheses pass | `codegen/parens.rs` |
| `per function: cgu split (cpu)` | summed over the worker threads: the `--cgu` free-function split | `codegen/cgu.rs` |
| `consume (concat, in order)` | the consuming thread appending each function in order (inside `codegen (wall)`) | `codegen/driver.rs` |
| `of which deps.merge` | inside `consume`: merging a function's helper dependencies |
| `of which concat (append to the output buffer)` | inside `consume`: appending the function's source to the output buffer | `codegen/driver.rs` |
| `freeing consumed pieces (outside consume)` | the consuming thread freeing each piece after `consume` (parallel path only) | `codegen/parallel.rs` |
| `emit (chunk flush, incl. the last)` | handing a finished chunk to the sink (chunk and split output); the last flush runs after `codegen (wall)` ends, so this is not part of `consume` | `codegen/driver.rs` |
| `consumer waiting for a piece` | the consuming thread asleep until the next function in order lands: large means generation is the limit | `codegen/parallel.rs` |
| `workers throttled (cpu)` | summed over the workers: asleep past the window or the byte budget: large means the in-order hand-over is the limit (or one slow function holds the window) | `codegen/parallel.rs` |
| `discarded first pass of regenerated fns (cpu)`, `regenerated (tc flatten) functions` | the first, thrown-away generation of a function whose tail-call variant would flatten, and how many there were; this is what deciding it up front would save | `codegen/driver.rs` |
| `per function <10us` ... `>=100ms` | a histogram of the whole per-function generation time (render, parens, cgu split): count and summed time per bucket | `generate_function_into` |
| `slowest function` | the one slowest function and its index: a floor under `codegen (wall)` | `generate_function_into` |
| `worker busy` | (all runs of the process, so a split output mixes its parallel renders) the least and the most busy worker thread (time in function generation): the spread is the load imbalance | `codegen/parallel.rs` |
| `finish (helpers, head, tail)` | after the last function: helpers, module head and tail, the `--cgu` `mod`s (in a split output, the `lib.rs` root, including its `emit`) | `codegen/driver.rs` |
| `split_crates` | `--split-crates` only: splitting the finished source into crates | `split_crates.rs` |
| `write` | writing the output files | `main.rs` |
| `total` | wall time from the start of option parsing | |

The `(cpu)` lines sum over the threads, so with `--jobs>1` they exceed the wall time of
`codegen (wall)`; compare them with each other to see what the workers spend their time on. A
line can contain another (an indented line is inside the one above it; in a split output `write`
also runs inside `consume`), so the lines do not add up to `total`. What no line covers (dropping
the IR, assembling the output text, and for a component the module info reads) is the gap.

## Results

The numbers of the run that introduced the flag are in the description of the PR that added it;
rerun the commands above for your machine. `--time` only measures; it changes no phase.
