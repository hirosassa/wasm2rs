# Support matrix

One page that answers "does wasm2rs support X, and what is the limit?". Rows were checked
against the code and the tests; the sources are the
[README](../README.md), [CLI reference](cli-reference.md), [WASI p2 status](wasi-p2-status.md),
[`tests/spec/README.md`](../tests/spec/README.md) and the [CHANGELOG](../CHANGELOG.md).
Issue numbers are open issues unless stated otherwise. Unsupported input is refused with
`TranspileError::Unsupported` (naming the feature), never mis-translated.

"Spec testsuite" is the state of the vendored files in `tests/spec` (replayed by
`tests/it/spec_wast.rs`); the exact lists and the skip reasons are in `tests/spec/README.md`.

## 1. WebAssembly proposals

| Proposal | Status | Spec testsuite (`tests/spec`) | Limits (open issue) |
|---|---|---|---|
| MVP, sign-extension, saturating float-to-int | supported | vendored | |
| Multi-value | partial | vendored | An imported function with more than one result is rejected; defined functions are fine. |
| Bulk memory, reference types | supported | vendored (`bulk*`, `memory_*`, `table_*`, `ref_*`) | |
| Multi-table | supported | vendored (`table-sub`, `table_copy_mixed`) | A shared table (defined or imported) is rejected. |
| Extended const | supported | no dedicated file; covered by `fuzz-diff` (`extended-const` profile, [differential-fuzzing.md](differential-fuzzing.md)) | A mutable global in a constant expression is rejected. |
| memory64 / table64 | supported | vendored (`*64.wast`, `memory64`) | Shared + memory64 is rejected. |
| Multi-memory | supported | vendored (`memory-multi`); imported memories at index > 0 are covered by `tests/it/imported_memory.rs` (the multi-memory import files `imports1`/`imports2` are not vendored) | Shared + multi-memory is rejected (an imported shared memory next to another memory too). |
| Custom page sizes | rejected | not vendored | A memory with a page size other than 64 KiB is rejected (`(pagesize 65536)` is accepted). |
| SIMD (128-bit) | supported | all `simd_*` vendored except `simd_linking`, `simd_memory-multi` (nothing executable); integer files replayed again with `--simd-intrinsics` | A `v128` exception payload or continuation value is rejected. |
| Relaxed SIMD | supported | vendored (`relaxed_*`, `i8x16_relaxed_swizzle`, `i16x8_relaxed_q15mulr_s`); results the spec lets vary are skipped | |
| Threads / atomics / shared memory | supported | vendored under `tests/spec/threads/` (`atomic`, `memory`, `imports`, `exports`); `atomic.wast` runs single-threaded, real threads in `tests/it/atomics_threads.rs` | Shared memory must be the module's only memory; no shared tables. |
| Exception handling, new (`try_table`, `throw`, `throw_ref`, `exnref`) | supported | vendored (`throw`, `throw_ref`, `try_table`, `unwind`); modules that import a tag or a table are replayed by linking them into one instance (#568, #569); what is still skipped is in `tests/spec/README.md` | Payloads of managed GC reference or `v128` type are rejected (funcref/externref/exnref are fine). |
| Exception handling, legacy (`try`, `catch`, `delegate`, `rethrow`) | supported | no testsuite file (`tests/it/exceptions.rs`) | Same payload limits. |
| Tail calls | supported | vendored (`return_call`, `return_call_indirect`, `return_call_ref`) | Not across a continuation. |
| Function references | supported | vendored (`call_ref`, `return_call_ref`, `br_on_null`, `br_on_non_null`, `ref_as_non_null`) | |
| GC | partial | vendored: `i31`, `ref_test`, `ref_cast`, `extern`, `br_on_cast*`, `struct`, `array*`, `ref_eq`, `type-*`; each file replays only the modules the transpiler can build, so `i31`, `ref_test`, `ref_cast` and `extern` execute nothing yet and `br_on_cast*` run only their `assert_invalid` modules | Tables of a GC reference type, global initializers `ref.i31`/`struct.new*`/`array.new*`, and element items other than `ref.func`/`ref.null`/`global.get` are rejected (#547; the spec files that depend on them are tracked in #538). Also rejected: a type with several supertypes, `array.new_data`/`init_data` with a reference element type, `array.new_elem`/`init_elem` on a non-funcref array. |
| Stack switching (`cont.new`, `resume`, `suspend`, `switch`) | partial | `switch` vendored; `tag` deliberately not (the proposal allows tag results) | Values are `i32`/`i64`/`f32`/`f64` only; no suspension across `call_indirect`/`call_ref`; `try`/`try_table`/nested `resume` inside a continuation body are rejected. |
| Wide arithmetic | supported | vendored (`wide-arithmetic`, 107 assertions) | Rejected in a module linked by `--component` (see section 2). |

What the testsuite harness cannot replay (details in `tests/spec/README.md`, "Linking"): a module that imports a table or tag and also needs the host (`spectest`), `get` of a global of a linked module, an instance that must be instantiated twice (these are replayed by linking, not as separate instances; #556), `assert_unlinkable` for a type mismatch (imports are typed Rust trait methods, so it is a compile-time error), and text-format `assert_malformed` (rejected by the `wast` parser itself). `register`, cross-module function/global/memory imports and, by linking the modules into one instance, shared tables and exception tags are replayed (`linking`, `imports2`, `imports4` are vendored).

## 2. WASI and components

| Area | Status | Notes |
|---|---|---|
| WASI preview1 (core module) | supported | Implemented natively in the generated code; other imports go to the generated `Imports` trait. Also under the wasm64 ABI (Emscripten `MEMORY64` layout). The preopen is confined with `openat(O_NOFOLLOW)`, so a wasi-threads sibling or a host process swapping a symlink cannot lead out of it. The path functions and `fd_readdir` work on 64-bit Linux (x86_64, aarch64, riscv64) and arm64 macOS only; on other targets (including Windows and x86_64 macOS) they fail ([cli-reference.md](cli-reference.md)). |
| wasi-threads | supported | Needs a shared memory and an exported `wasi_thread_start` ([wasi-threads-e2e.md](wasi-threads-e2e.md)). |
| Emscripten pthreads | supported | Needs a shared memory and a module-defined table; the fixed shared memory cannot grow. |
| WASI 0.2 components (`--component`) | supported | `wasm2rs-wasi` `WasiHost` implements all methods of the 0.2.0 WIT plus `wasi:cli/exit` `exit-with-code`; `wasi:http` client and server. Verified toolchains (Rust, Python, JS, TinyGo, wasi-sdk C/C++, ...) are in the [README](../README.md#verified-toolchains). |
| WASI 0.2.x additions after 0.2.0 | partial | `@unstable` items (`clocks/timezone`, `network-error-code`, `send-informational`) are not in `Host` (#342, [details](wasi-post-0.2.0-additions.md)). |
| Linked core modules in `--component` (adapters, dylink) | partial | There is no `--link` flag; the linker runs inside `--component`. Linked modules may use only MVP, sign-extension, saturating float-to-int, bulk-memory and reference-types operators (so no SIMD, atomics, EH, tail calls, wide arithmetic, GC, continuations, tags). Lifts that allocate through different `realloc` functions of several modules are refused (#314). |
| Large components | supported, slow | The jco (JS) component builds at `-C opt-level=1` in about 345 s and 11.5 GB since `--component` defaults to `--split-dispatch=512` (#331, closed). Go + preview1 adapter runs only with an empty environment, an adapter incompatibility that wasmtime shares (#311, closed). |
| WASI 0.3 (p3) | read and typed, **not run** | There is no scheduler: an async guest transpiles but does not run. The canonical built-ins (`task.*`, `subtask.*`, `stream.*`, `future.*`, `context.*`, `waitable-set.*`) are refused naming the feature (#365; `thread.*` is part of the #365 scope). Also: stackful async lifts and async lifts with more than 4 flat parameters are refused (#359), a function lowered both sync and async across linked shims is not detected (#360), an import-side `future<T>`/`stream<T>` is refused under `--component` (#362), `error-context` is refused. See [wasi-p2-status.md](wasi-p2-status.md#wasi-03-p3-read-and-typed-not-run). |
| Component-model types | partial | `compact-utf16` lifts, exports of a nested component, `map` and fixed-length-list types are refused. |

## 3. CLI flags

Authoritative text: `wasm2rs --help` and [cli-reference.md](cli-reference.md).

| Flag | Related feature |
|---|---|
| `--simd-intrinsics` | SIMD: NEON/SSE2 bodies for integer lane ops (generated code contains `unsafe`) |
| `--unsafe-memory` | Unchecked linear-memory access (not applied to shared memory) |
| `--typed-traps` / `--no-typed-traps` | Traps as `Wasm2RsTrap` payloads (default) or string panics |
| `--call-depth-limit=N`, `--fuel`, `--epoch` | Stack-depth, instruction-budget and wall-clock bounds |
| `--import-memory`, `--reentrant-imports`, `--named-exports`, `--named-imports` | Shape of the `Instance`/`Imports` API |
| `--entry-exports=a,b` | Emit only what the listed exports reach |
| `--jobs=N`, `--split-dispatch=N`, `--outline=N`, `--cgu=N`, `--split-crates=N`, `--time` | Generation speed and `rustc` time/memory on huge modules |
| `--hot-funcs=<file>`, `--profile-funcs` | Hot/cold split (mutually exclusive) |
| `[funcs_per_file] [max_bytes_per_file]`, `--data-files`, `--no-data-files` | Split output and data side files |
| `--component`, `--external-types=<path>` | WASI 0.2 components (`--component` refuses `--entry-exports`, `--import-memory`, `--named-*`, `--reentrant-imports`) |
| `--wit-host`, `--glue`, `--extract-core` | WIT host trait, glue and core-module extraction |
| `--dump` | Module summary including the proposals in use; generates no code |

## 4. Known unsupported items and limits

| Item | Where it is refused | Issue |
|---|---|---|
| GC-typed tables, GC global initializers, GC element items | parse / const-expr | #547 |
| `any.convert_extern` of a host `externref` traps or returns an unrelated boxed object | generated code, at run time | #615 |
| Spec harness: cross-module tables and exception tags are replayed only by linking the modules into one instance; the rest of #556 (imported-memory limits, instances that must stay separate) is open | tests | #556 |
| Linked lifts with several `realloc` functions | `--component` | #314 |
| WASI 0.2.x `@unstable` items in `Host` | `wasm2rs-wasi` | #342 |
| WASI 0.3 canonical built-ins / scheduler | `--component` | #365 |
| Stackful async ABI, async lifts with more than 4 flat params | glue | #359 |
| Sync/async lowering mismatch across linked shims | glue | #360 |
| Import-side `future<T>`/`stream<T>` with external types | glue | #362 |
