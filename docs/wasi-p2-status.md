# WASI 0.2 support: status summary

This page is the entry point to wasm2rs's WASI preview2 (0.2.0) support: what works, which PR
brought it, how to use it, and what is still missing. The design details live in the documents
linked from each section.

## Where it stands

- The `wasm2rs-wasi` crate's `WasiHost` implements **all 199 methods of the official WASI 0.2.0
  WIT** (`cli`, `clocks`, `filesystem`, `http`, `io`, `random`, `sockets`), plus `wasi:cli/exit`'s `exit-with-code` from the 0.2.12 overlay (200 in all). `wasm2rs-wasi/src/generated.rs` is
  generated from the official WIT in `tests/wasi_p2_wit/` and a test fails on any difference.
- Traps: the generated code raises typed traps by default (`Wasm2RsTrap`; the glue's `Wasm2RsGlueTrap`; `--no-typed-traps` restores string panics). The host's own traps are string panics unless `WasiHostBuilder::typed_traps(true)` makes them a `wasm2rs_wasi::WasiTrap`; see [typed-host-design.md](typed-host-design.md).
- A `wasm32-wasip2` **component** can be turned into Rust source from the CLI
  (`wasm2rs --component`), from the library (`transpile_component`,
  `transpile_component_with_exports`), from `build.rs` (`transpile_component_to_out_dir`) and from
  a macro (`wasm2rs_macros::include_component!`). The output holds the program core module, the
  typed import `Glue` over `wasm2rs_wasi::Host`, and the typed `Exports` trait.
- Both directions work: a guest that exports `wasi:cli/run` is run with `Exports::...run`, and a
  guest that exports `wasi:http/incoming-handler` can be served over TCP.

## Features and the PRs that added them

| Feature | PRs | Design doc |
|---|---|---|
| Audit of the surface against the official WIT, and the regression test | #171 | [typed-host-design.md](typed-host-design.md) (`tests/it/wasip2_wit_regression.rs`) |
| Missing non-http methods (filesystem gaps and small gaps) | #170, #172 | [typed-host-design.md](typed-host-design.md) |
| A1: the `wasm2rs-wasi` library (`Host` trait, `--external-types`, `WasiHost` and its builder) | #175 to #180 | [wasm2rs-wasi-design.md](wasm2rs-wasi-design.md) |
| A2: component exports (`wit_exports`, the typed `Exports` trait, `wasip2_run` calls `run`) | #181 to #183, #187, #188 | [component-exports-design.md](component-exports-design.md) |
| `wasi:http` client and server methods (H1 to H5) | #189 to #194 | [wasi-http-design.md](wasi-http-design.md) |
| Serving a component over TCP (`wasip2_serve`) | #196, #210 | [wasi-http-design.md](wasi-http-design.md) |
| Core module linking (adapter components, exports from several modules, dylink-style components such as `componentize-py`) | L1 to L5 (#307 to #310, #312, #315), F2-1 to F2-5 (#322, #324, #326 to #328), #329 | [core-module-linking-design.md](core-module-linking-design.md), [f2-dynamic-linking-design.md](f2-dynamic-linking-design.md), [component-toolchain-survey.md](component-toolchain-survey.md) |
| A3: component input (`transpile_component`, the examples use it, `--component`, `transpile_component_to_out_dir`, `include_component!`, `transpile_component_with_exports`) | #198 to #201, #203, #212 | [component-input-design.md](component-input-design.md) |
| P3: stdin pollable lifecycle, preopen TOCTOU-safe file access | #202, #204 | [typed-host-design.md](typed-host-design.md) |
| `wasi:http` follow-ups (incoming side, streaming, client trailers) | #206, #210, #211 | [wasi-http-design.md](wasi-http-design.md) |
| `wit_exports` module index counts an imported core module | #208 | [component-exports-design.md](component-exports-design.md) |

## Entry points

| You want to | Use |
|---|---|
| Transpile a component from the shell | `wasm2rs --component component.wasm out.rs` (see the README for the flags it accepts) |
| Transpile in Rust code | `wasm2rs::transpile_component(&bytes, &ComponentOptions::default())`; `transpile_component_with_exports` also returns the lifted `Vec<WitExport>` |
| Transpile from `build.rs` | `wasm2rs::build::transpile_component_to_out_dir(path, &ComponentOptions::default())` (`transpile_component_to_dir` for an explicit directory) |
| Include the result | `wasm2rs_macros::include_component!("stem")`: the name is the input's file stem, without `.wasm` |
| Configure the host | `wasm2rs_wasi::WasiHost::builder()` (arguments, environment, preopens, `NetworkPolicy`, clock, random, stdio, `http_client`) |
| Make HTTP requests from a guest | `WasiHost::builder().http_client(UreqClient::new())` with the `http-client` feature |
| Run a `wasi:cli/run` component | `cargo run --release --example wasip2_run -- component.wasm` (`rustc` runs at `-C opt-level=1`; `WASM2RS_EXAMPLE_OPT_LEVEL` selects another level; `0` is needed for the JS guests) |
| Serve a `wasi:http/incoming-handler` component | `cargo run --release --example wasip2_serve -- component.wasm --listen 127.0.0.1:8080` (the handler may be exported at any `0.2.x` patch version) |

## Known limitations

Host behavior:

- A reader given as stdin is read on a thread that starts at the guest's first use of stdin. The
  thread stays until the reader returns, so a reader that blocks keeps it alive.
- `UreqClient` cannot send or receive trailers (`ureq` drops them): a request with non-empty
  trailers is refused with an explicit error, and a response never has a trailers reader.
  `Http1Client` sends and receives them, over plain `http://` only: no TLS (`https` is refused),
  no proxy, no connection reuse.
- If the guest finishes an incoming body before it has been read to its end, `future-trailers.get`
  answers `none`. wasmtime drains the body and delivers the trailers.
- A trailers reader that never returns holds back the end of the response body for the guest: the
  host has no timeout on it.
- `between-bytes-timeout` is approximated with a limit on the whole body in `UreqClient` (`ureq`
  has no per-read timeout), which is stricter than the specification.
- `HttpClientError` has a `#[non_exhaustive]` `HttpClientErrorKind` that maps onto the main
  `error-code` variants (DNS failure/timeout, connection refused/timeout/terminated, TLS certificate/protocol,
  HTTP protocol, response timeout, limit); `HttpClientError::new` is `Other`, which is still
  `internal-error` with the message. `DNS-error` carries no `rcode`/`info-code`, and `UreqClient`
  tells a failed lookup and a TLS failure from other I/O errors by the text of the `io::Error` (the lookup text is Unix's; on Windows it stays `Other`).
- File access is confined with `cap-std` (`openat` with `O_NOFOLLOW`). CI runs it on Unix and
  Windows (#205, see [windows.md](windows.md)); only the Unix runs check the symlink escape cases.
- The bullet above is about `wasm2rs-wasi`. The native WASI preview1 shim of the generated code does not use
  `cap-std`: it walks the path itself below the preopen with per-component `openat(O_NOFOLLOW)`, so a
  sibling wasi-threads guest thread or another host process cannot race it with a symlink swap. Unlike
  `cap-std`, it reads an absolute symlink target against the preopen root. It supports 64-bit Linux
  (x86_64, aarch64, riscv64) and arm64 macOS; on other targets (including Windows and x86_64 macOS) its
  path functions and `fd_readdir` fail (see [cli-reference.md](cli-reference.md)).

Transpilation of a component (errors that say why):

- `InvalidInput`: a core module as the input, a component with no core module, or an export-less
  component with several candidate modules that nothing tells apart.
- `Unsupported`: an export of a nested component, and `compact-utf16` strings (UTF-16 lifts and lowers are supported); a linked
  component (below) whose lifts allocate through different `realloc` functions of several core
  modules (#314, open); a linked core module other than the program that defines its own memory.
- Components whose core modules are wired to each other (a preview1 adapter with `wit-component`'s
  shim and fixup, exports lifted from several core modules, dylink-style libraries) are linked
  into one `Instance` instead of being refused; every other component keeps the single-module
  path, with unchanged output apart from typed traps now being the default (see `--no-typed-traps`). See [core-module-linking-design.md](core-module-linking-design.md) and
  [f2-dynamic-linking-design.md](f2-dynamic-linking-design.md). Which real toolchains work
  (Rust, Rust + preview1 adapter, Go, `jco`, `componentize-py`, `wasi:http` handlers) is in
  [component-toolchain-survey.md](component-toolchain-survey.md); JS and Python
  guests need a long `rustc` run (JS at `-C opt-level=1` takes about 345 s since #331).
- The CLI cannot turn `external_types` off (`--component` always uses a library, `wasm2rs_wasi`
  by default); only the library API can emit the types into the output.
- The component bytes are parsed several times inside one transpilation (layout scan,
  `wit_exports`, the glue); this only costs time.

## WASI 0.3 (p3): read and typed, not run

WASI 0.3.0 (released 2026-06-11) replaces `wasi:io` with the component model's async features.
WASI 0.3.3 (2026-12-08) adds the component model's cooperative threading: its `thread.*`
built-ins become mandatory for runtimes and toolchains that claim 0.3.3 or later. There are no
WIT syntax or WASI interface changes, and parallel spawning is not included; it also adds an
experimental HTTP filter world behind an unstable flag. wasm2rs does not claim 0.3.3, or runtime
support for any 0.3 release.
wasm2rs reads and types them and generates the glue's shape, but **has no scheduler yet**: an
async guest transpiles, it does not run (milestone M1 done, M2 open). Anything that cannot run is
either refused with an `Unsupported` error that says "WASI 0.3", or generated as code that says
so (`unimplemented!`/a panic naming the missing runtime). Nothing is silently mis-translated.

| Feature | State | Where |
|---|---|---|
| `async func` | read (`WitFunc::is_async`); a typed `Host` method, marked in its doc comment, that the host completes before returning | `src/wit/read.rs`, `src/wit/emit.rs` |
| `future<T>`, `stream<T>` | modelled (`WitType::Future`/`Stream`), typed as the handles `WitFuture<T>`/`WitStream<T>` (a `u32` table index); they have no read/write methods | `src/wit/emit.rs` |
| `canon lower ... async` of an import | glue calls the host, writes the result through the result pointer and returns the status `RETURNED` (2, no subtask); at most 4 flat parameters, else through memory | `src/wit/glue.rs` |
| `canon lift ... async (callback ...)` (callback ABI) | read (`WitExport::async_abi`); `Exports` gets `<name>_start`, `<name>_callback` and a driver `<name>` that loops "entry → callback(event) until `Exit`". The caller supplies the events; with none, the driver panics saying the async runtime is not implemented. A result is typed but the driver ends in `unimplemented!` (it arrives through `task.return`, not routed) | `src/wit/exports.rs`, `src/wit/glue.rs` |
| `canon lift ... async` (stackful ABI) | read; refused by the glue: a guest that blocks inside the host's scheduler needs suspension across `call_indirect`, which the `cont` backend does not support | `src/wit/glue.rs` |
| async lift with more than 4 flat parameters | refused (they would pass through memory) | `src/wit/glue.rs` |
| async exports with `exports: false` | refused: nothing would generate the callback loop | `src/component.rs` |
| `future<T>`/`stream<T>` in an import, with external types (`--component`) | refused: the library declares no handle types; exports are fine | `src/wit/emit.rs` |
| `error-context` | refused (`P3_ERROR_CONTEXT`) | `src/wit/read.rs` |
| `core-type` / `gc` canonical options | refused, component-model GC is not modelled | `src/wit/exports.rs` |

The `canon` built-ins of the async ABI (`task.*`, `subtask.*`, `waitable-set.*`, `stream.*`,
`future.*`, `context.*`, ...) are identified and classified by feature (`src/wit/builtin.rs`), but
not implemented (this includes `thread.*`, which 0.3.3 requires): a core module that
imports one (directly or through the linked shim) is an
`Unsupported` error naming the feature, since a plain `Imports` method would build into a program
that nothing implements. They are served by M2. The typed async glue (callback entries,
async-lowered imports) is tested on hand-written components; the `wit-bindgen` 0.63 Rust guest of
[wasi-p3-spike.md](wasi-p3-spike.md) is read (`wit_exports`) and refused for its built-ins. The `wasm2rs-wasi` host is built on `wasi:io` pollables and streams, so a 0.3 host would
be a separate surface. M2 (a single-threaded scheduler for the built-ins above, `task.return`
routing) and M3/M4 are a proposal, not a commitment. Whether to serve `thread.*` is part of the
#365 scope decision (#523).

Ecosystem versions current at 0.3.3 (2026-12, not tested with wasm2rs): Wasmtime 51, wit-bindgen 0.64, wasm-tools 1.264,
componentize-py 0.26, componentize-js 0.25, jco 1.44. The WASI release train is every two months;
the next release is expected in 2027-02.

## Not done yet

- Escape attempts through symlinks and junctions on Windows (everything else of #205 is done, see [windows.md](windows.md)).
- Trailers over `https` (`Http1Client` has no TLS and `UreqClient` has no trailers).
- Lifts that allocate through different `realloc` functions of several linked core modules (#314).
